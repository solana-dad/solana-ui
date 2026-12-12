//! Port of raze-charts `src/studies/types.ts`, and of the study declarations
//! of `src/types/tv/studies.d.ts` it re-exports (plus `StudyPlotStyles` from
//! `src/types/tv/chart-api.d.ts`, which the store applies).
//!
//! Indicator plugin contract v2 (AD-03), fixed before any implementation so
//! the study store (W1B-15), DOM legend (W1B-16), pane layout (W1B-17) and
//! later the catalogue packs build against one interface. Built-in
//! indicators implement the same contract as host indicators registered
//! through `define_indicator()`.
//!
//! The v1 [`StudyDefinition`] (length/color shorthand + full-array compute)
//! stays supported; the store adapts it onto this contract.
//!
//! From `studies.d.ts`: indicator definitions (built-in and
//! `raze.custom_studies`), the typed input schema and execution context
//! shared by both study contracts, and the Indicators panel presets. Two
//! contracts are supported:
//!   - v1 `StudyDefinition`: length/color shorthand plus a full-array
//!     compute(). It may declare a typed `inputs` schema that validates,
//!     clamps and forwards every input.
//!   - v2 `IndicatorDefinition` (registered through `define_indicator()`):
//!     typed inputs, plot/fill/level descriptors, and either a full-array
//!     compute() or pure init()/update() steps that run once per tick.
//!
//! Rust shapes: a JavaScript object keyed by id whose order shows (schemas,
//! defaults, input values) is an [`InputMap`]; an input descriptor is one
//! [`StudyInput`] struct whose [`StudyInputKind`] carries the type-specific
//! fields; the TypeScript's type parameters (`S`, `P`, `TState`) are erased:
//! values are [`StudyInputValues`], plot ids are strings, and an incremental
//! indicator's state is a [`StudyState`] (`Rc<dyn Any>`).

use std::any::Any;
use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::context::IndexRange;
use crate::types::{Bar, LibrarySymbolInfo};

// ── Ordered maps ────────────────────────────────────────────────────────────

/// A string-keyed map that keeps insertion order: a JavaScript object's own
/// entries. Schemas (declaration order is TradingView's `in_N` order),
/// defaults and input values are ordered, as in the TypeScript.
#[derive(Clone, PartialEq)]
pub struct InputMap<V> {
    entries: Vec<(String, V)>,
}

impl<V> Default for InputMap<V> {
    fn default() -> InputMap<V> {
        InputMap { entries: Vec::new() }
    }
}

impl<V: fmt::Debug> fmt::Debug for InputMap<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.entries.iter().map(|(k, v)| (k, v))).finish()
    }
}

impl<V> InputMap<V> {
    pub fn new() -> InputMap<V> {
        InputMap { entries: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    /// Set `key`, keeping its position when it exists (a JavaScript
    /// assignment); returns the previous value.
    pub fn insert(&mut self, key: impl Into<String>, value: V) -> Option<V> {
        let key = key.into();
        match self.entries.iter_mut().find(|(k, _)| *k == key) {
            Some((_, slot)) => Some(std::mem::replace(slot, value)),
            None => {
                self.entries.push((key, value));
                None
            }
        }
    }

    /// `delete object[key]`.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(index).1)
    }

    /// The entry at a declaration position.
    pub fn get_index(&self, index: usize) -> Option<(&str, &V)> {
        self.entries.get(index).map(|(k, v)| (k.as_str(), v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.iter_mut().map(|(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut V)> {
        self.entries.iter_mut().map(|(k, v)| (k.as_str(), v))
    }

    /// Keep the entries `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &V) -> bool) {
        self.entries.retain(|(k, v)| keep(k, v));
    }
}

impl<K: Into<String>, V> FromIterator<(K, V)> for InputMap<V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> InputMap<V> {
        let mut map = InputMap::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl<K: Into<String>, V> Extend<(K, V)> for InputMap<V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl<V> IntoIterator for InputMap<V> {
    type Item = (String, V);
    type IntoIter = std::vec::IntoIter<(String, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<V: Serialize> Serialize for InputMap<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.entries.len()))?;
        for (k, v) in &self.entries {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for InputMap<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<InputMap<V>, D::Error> {
        struct OrderedVisitor<V>(PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for OrderedVisitor<V> {
            type Value = InputMap<V>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<InputMap<V>, A::Error> {
                let mut map = InputMap::new();
                while let Some((k, v)) = access.next_entry::<String, V>()? {
                    map.insert(k, v);
                }
                Ok(map)
            }
        }
        deserializer.deserialize_map(OrderedVisitor(PhantomData))
    }
}

// ── Input schema ────────────────────────────────────────────────────────────

/// Price source selectable by `source` inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StudySource {
    #[serde(rename = "open")]
    Open,
    #[serde(rename = "high")]
    High,
    #[serde(rename = "low")]
    Low,
    #[default]
    #[serde(rename = "close")]
    Close,
    #[serde(rename = "hl2")]
    Hl2,
    #[serde(rename = "hlc3")]
    Hlc3,
    #[serde(rename = "ohlc4")]
    Ohlc4,
    #[serde(rename = "hlcc4")]
    Hlcc4,
    #[serde(rename = "volume")]
    Volume,
}

impl StudySource {
    /// The source as TradingView writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            StudySource::Open => "open",
            StudySource::High => "high",
            StudySource::Low => "low",
            StudySource::Close => "close",
            StudySource::Hl2 => "hl2",
            StudySource::Hlc3 => "hlc3",
            StudySource::Ohlc4 => "ohlc4",
            StudySource::Hlcc4 => "hlcc4",
            StudySource::Volume => "volume",
        }
    }

    /// The source named exactly `value` (inputs lower-case and trim first).
    pub fn parse(value: &str) -> Option<StudySource> {
        STUDY_SOURCES.iter().copied().find(|source| source.as_str() == value)
    }
}

impl fmt::Display for StudySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Any value an input can hold (after validation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StudyInputPrimitive {
    Number(f64),
    String(String),
    Bool(bool),
}

impl StudyInputPrimitive {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            StudyInputPrimitive::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            StudyInputPrimitive::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            StudyInputPrimitive::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// A source value (`StudySource` inputs hold their name).
    pub fn as_source(&self) -> Option<StudySource> {
        self.as_str().and_then(StudySource::parse)
    }
}

impl From<f64> for StudyInputPrimitive {
    fn from(value: f64) -> StudyInputPrimitive {
        StudyInputPrimitive::Number(value)
    }
}

impl From<i32> for StudyInputPrimitive {
    fn from(value: i32) -> StudyInputPrimitive {
        StudyInputPrimitive::Number(value.into())
    }
}

impl From<bool> for StudyInputPrimitive {
    fn from(value: bool) -> StudyInputPrimitive {
        StudyInputPrimitive::Bool(value)
    }
}

impl From<&str> for StudyInputPrimitive {
    fn from(value: &str) -> StudyInputPrimitive {
        StudyInputPrimitive::String(value.to_string())
    }
}

impl From<String> for StudyInputPrimitive {
    fn from(value: String) -> StudyInputPrimitive {
        StudyInputPrimitive::String(value)
    }
}

impl From<StudySource> for StudyInputPrimitive {
    fn from(value: StudySource) -> StudyInputPrimitive {
        StudyInputPrimitive::String(value.as_str().to_string())
    }
}

/// One option of a select input: a plain string (`title` None) or a
/// `{ value, title }` object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudySelectOption {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl StudySelectOption {
    /// `{ value, title }`.
    pub fn titled(value: &str, title: &str) -> StudySelectOption {
        StudySelectOption { value: value.to_string(), title: Some(title.to_string()) }
    }
}

impl From<&str> for StudySelectOption {
    fn from(value: &str) -> StudySelectOption {
        StudySelectOption { value: value.to_string(), title: None }
    }
}

/// The type of an input and the fields only that type has (the TypeScript's
/// `StudyIntInput`, `StudyFloatInput`, … interfaces).
#[derive(Debug, Clone, PartialEq)]
pub enum StudyInputKind {
    /// Integer input. Out-of-range values clamp to `min`/`max`; fractions
    /// round to the nearest integer.
    Int { min: Option<f64>, max: Option<f64>, step: Option<f64> },
    /// Decimal input. Out-of-range values clamp to `min`/`max`.
    Float { min: Option<f64>, max: Option<f64>, step: Option<f64> },
    Bool,
    Source,
    /// One of a fixed list of string values.
    Select { options: Vec<StudySelectOption> },
    /// CSS colour string.
    Color,
    /// TradingView session string, for example `0930-1600`,
    /// `0930-1600:23456` or `24x7`.
    Session,
    /// Unix seconds.
    Time,
    /// A price level in the symbol's units.
    Price { min: Option<f64>, max: Option<f64>, step: Option<f64> },
    Symbol,
    Resolution,
    Text,
}

/// The `type` of an input descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyInputType {
    Int,
    Float,
    Bool,
    Source,
    Select,
    Color,
    Session,
    Time,
    Price,
    Symbol,
    Resolution,
    Text,
}

impl StudyInputType {
    /// The type as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            StudyInputType::Int => "int",
            StudyInputType::Float => "float",
            StudyInputType::Bool => "bool",
            StudyInputType::Source => "source",
            StudyInputType::Select => "select",
            StudyInputType::Color => "color",
            StudyInputType::Session => "session",
            StudyInputType::Time => "time",
            StudyInputType::Price => "price",
            StudyInputType::Symbol => "symbol",
            StudyInputType::Resolution => "resolution",
            StudyInputType::Text => "text",
        }
    }

    pub fn parse(value: &str) -> Option<StudyInputType> {
        STUDY_INPUT_TYPES.iter().copied().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for StudyInputType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One input descriptor: the fields shared by every input
/// (`StudyInputBase`) and its [`StudyInputKind`].
#[derive(Debug, Clone, PartialEq)]
pub struct StudyInput {
    /// Settings-dialog label, shown verbatim: plugins localise their own
    /// titles, groups and tooltips. An empty title is filled from the input
    /// id (`fastLength` -> `Fast length`) when the definition is registered.
    pub title: String,
    pub default: StudyInputPrimitive,
    /// Dialog section heading.
    pub group: Option<String>,
    /// Inputs sharing an `inline` key render on one dialog row.
    pub inline: Option<String>,
    pub tooltip: Option<String>,
    /// Include the value in the legend label (`MACD 12 26 hl2 9`). Defaults
    /// to true for int, float and price inputs, and for a source input only
    /// while it differs from its default (`EMA 9`, then `EMA 9 hl2`). See
    /// `studies::label`.
    pub in_label: Option<bool>,
    pub kind: StudyInputKind,
}

impl StudyInput {
    /// The descriptor's `type`.
    pub fn input_type(&self) -> StudyInputType {
        match self.kind {
            StudyInputKind::Int { .. } => StudyInputType::Int,
            StudyInputKind::Float { .. } => StudyInputType::Float,
            StudyInputKind::Bool => StudyInputType::Bool,
            StudyInputKind::Source => StudyInputType::Source,
            StudyInputKind::Select { .. } => StudyInputType::Select,
            StudyInputKind::Color => StudyInputType::Color,
            StudyInputKind::Session => StudyInputType::Session,
            StudyInputKind::Time => StudyInputType::Time,
            StudyInputKind::Price { .. } => StudyInputType::Price,
            StudyInputKind::Symbol => StudyInputType::Symbol,
            StudyInputKind::Resolution => StudyInputType::Resolution,
            StudyInputKind::Text => StudyInputType::Text,
        }
    }

    /// `(min, max, step)` of an int, float or price input.
    pub fn bounds(&self) -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
        match self.kind {
            StudyInputKind::Int { min, max, step }
            | StudyInputKind::Float { min, max, step }
            | StudyInputKind::Price { min, max, step } => Some((min, max, step)),
            _ => None,
        }
    }

    /// The options of a select input.
    pub fn options(&self) -> Option<&[StudySelectOption]> {
        match &self.kind {
            StudyInputKind::Select { options } => Some(options),
            _ => None,
        }
    }
}

/// Input id -> descriptor. Ids are `[A-Za-z][A-Za-z0-9_]*` and are stored in
/// snapshots.
pub type StudyInputSchema = InputMap<StudyInput>;

/// Typed input values for a schema; what compute/init/update receive.
pub type StudyInputValues = InputMap<StudyInputPrimitive>;

// ── Execution context ───────────────────────────────────────────────────────

/// What a study may react to besides new bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyDependency {
    VisibleRange,
    Symbol,
    Resolution,
    Timezone,
}

impl StudyDependency {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyDependency::VisibleRange => "visibleRange",
            StudyDependency::Symbol => "symbol",
            StudyDependency::Resolution => "resolution",
            StudyDependency::Timezone => "timezone",
        }
    }
}

/// Read-only environment handed to compute/init/update.
///
/// The TypeScript hands out one frozen object of live getters per study; here
/// the store builds one for each call from the chart context, borrowing it,
/// so it is as current as the getters were. `request_recompute()` applies to
/// the study the context was built for; a recompute wanted later (after an
/// asynchronous resource resolves) goes through
/// `StudyStore::request_recompute`.
pub struct StudyComputeContext<'a> {
    pub symbol: &'a str,
    pub symbol_info: Option<&'a LibrarySymbolInfo>,
    pub resolution: &'a str,
    /// Resolved IANA zone used for session anchoring (VWAP, pivots).
    pub timezone: String,
    /// Visible bar-index window (fractional). Present only when the
    /// definition lists `visibleRange` in `dependsOn`; such studies recompute
    /// (throttled) when the chart pans or zooms.
    pub visible_range: Option<IndexRange>,
    /// Symbol-aware price formatter.
    pub format_price: &'a dyn Fn(f64) -> String,
    /// Server-corrected wall clock in milliseconds.
    pub now: &'a dyn Fn() -> f64,
    recompute: Cell<bool>,
}

impl<'a> StudyComputeContext<'a> {
    /// Every field; `define_indicator::create_study_context` fills neutral
    /// defaults.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        symbol: &'a str,
        symbol_info: Option<&'a LibrarySymbolInfo>,
        resolution: &'a str,
        timezone: String,
        visible_range: Option<IndexRange>,
        format_price: &'a dyn Fn(f64) -> String,
        now: &'a dyn Fn() -> f64,
    ) -> StudyComputeContext<'a> {
        StudyComputeContext {
            symbol,
            symbol_info,
            resolution,
            timezone,
            visible_range,
            format_price,
            now,
            recompute: Cell::new(false),
        }
    }

    /// `formatPrice(price)`.
    pub fn format_price(&self, price: f64) -> String {
        (self.format_price)(price)
    }

    /// `now()`.
    pub fn now(&self) -> f64 {
        (self.now)()
    }

    /// Ask for a throttled full recompute (for example after an async
    /// resource resolves).
    pub fn request_recompute(&self) {
        self.recompute.set(true);
    }

    /// Whether `request_recompute()` was called (the store reads it after
    /// each call).
    pub fn recompute_requested(&self) -> bool {
        self.recompute.get()
    }
}

impl fmt::Debug for StudyComputeContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StudyComputeContext")
            .field("symbol", &self.symbol)
            .field("resolution", &self.resolution)
            .field("timezone", &self.timezone)
            .field("visible_range", &self.visible_range)
            .finish_non_exhaustive()
    }
}

// ── Plots, fills and levels ─────────────────────────────────────────────────

/// How a plot is drawn. The current study painter draws `histogram` and
/// `columns` as bars and every other style as a line (see
/// docs/capabilities.md); the requested style travels on
/// `StudySeries::plot_style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StudyPlotStyle {
    Line,
    Step,
    Histogram,
    Columns,
    Area,
    Circles,
    Cross,
    Shapes,
}

impl StudyPlotStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyPlotStyle::Line => "line",
            StudyPlotStyle::Step => "step",
            StudyPlotStyle::Histogram => "histogram",
            StudyPlotStyle::Columns => "columns",
            StudyPlotStyle::Area => "area",
            StudyPlotStyle::Circles => "circles",
            StudyPlotStyle::Cross => "cross",
            StudyPlotStyle::Shapes => "shapes",
        }
    }
}

/// TradingView numbering: 0 solid, 1 dotted, 2 dashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StudyLineStyle {
    #[default]
    Solid = 0,
    Dotted = 1,
    Dashed = 2,
}

impl StudyLineStyle {
    /// TradingView's number.
    pub fn as_number(self) -> u8 {
        self as u8
    }

    pub fn from_number(value: f64) -> Option<StudyLineStyle> {
        match value {
            0. => Some(StudyLineStyle::Solid),
            1. => Some(StudyLineStyle::Dotted),
            2. => Some(StudyLineStyle::Dashed),
            _ => None,
        }
    }
}

impl Serialize for StudyLineStyle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(self.as_number())
    }
}

impl<'de> Deserialize<'de> for StudyLineStyle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<StudyLineStyle, D::Error> {
        let value = f64::deserialize(deserializer)?;
        StudyLineStyle::from_number(value)
            .ok_or_else(|| serde::de::Error::custom("lineStyle must be 0 (solid), 1 (dotted) or 2 (dashed)"))
    }
}

// ── v1 contract ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StudyPaneLevel {
    pub value: f64,
    /// Draw the guide dashed (e.g. the RSI 50 midline).
    pub dashed: bool,
    /// Show the value on the sub-pane's right axis.
    pub axis_label: bool,
}

/// Painter style: `band` pairs fill between the first two band series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StudySeriesStyle {
    Line,
    Histogram,
    Band,
}

impl StudySeriesStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            StudySeriesStyle::Line => "line",
            StudySeriesStyle::Histogram => "histogram",
            StudySeriesStyle::Band => "band",
        }
    }
}

/// One painted series of a study. `values` align 1:1 with the chart's bars;
/// `None` (or a NaN) is a gap.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StudySeries {
    pub values: Vec<Option<f64>>,
    pub style: Option<StudySeriesStyle>,
    pub color: Option<String>,
    pub name: Option<String>,
    /// Plot id from the definition (v2 indicators).
    pub id: Option<String>,
    /// Requested plot style (v2 indicators); `style` is the painter fallback.
    pub plot_style: Option<StudyPlotStyle>,
    pub line_width: Option<f64>,
    /// TradingView numbering: 0 solid, 1 dotted, 2 dashed.
    pub line_style: Option<StudyLineStyle>,
    /// Histogram/columns baseline.
    pub base: Option<f64>,
    /// false hides the plot while keeping its values (data window, legend).
    pub visible: Option<bool>,
    /// false keeps the series out of legend value lists (fill edges, helper
    /// series).
    pub in_legend: Option<bool>,
    /// Set on the two `band` series that paint a fill: the fill descriptor id.
    pub fill: Option<String>,
}

/// Input bag handed to a v1 compute(): every declared input plus the length
/// shorthand (key `length`).
pub type StudyInputs = InputMap<StudyInputPrimitive>;

/// What a v1 compute() returns: one line, or several series (MACD/bands).
#[derive(Debug, Clone, PartialEq)]
pub enum StudyComputeResult {
    Values(Vec<Option<f64>>),
    Series(Vec<StudySeries>),
}

impl StudyComputeResult {
    /// The values of series `index` (`Values` is series 0).
    pub fn series_values(&self, index: usize) -> Option<&[Option<f64>]> {
        match self {
            StudyComputeResult::Values(values) => (index == 0).then_some(values.as_slice()),
            StudyComputeResult::Series(series) => series.get(index).map(|s| s.values.as_slice()),
        }
    }
}

/// "overlay" plots on the price pane; "pane" renders in its own sub-pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StudyPane {
    #[default]
    Overlay,
    Pane,
}

impl StudyPane {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyPane::Overlay => "overlay",
            StudyPane::Pane => "pane",
        }
    }
}

/// A fixed sub-pane value range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StudyRange {
    pub min: f64,
    pub max: f64,
}

/// A v1 compute(): values aligned 1:1 with `bars`. An error is the
/// TypeScript's throw (the store reports it on the study).
pub type StudyComputeFn =
    Box<dyn Fn(&[Bar], &StudyInputs, &StudyComputeContext<'_>) -> Result<StudyComputeResult, String>>;

/// A legend value formatter.
pub type StudyFormatValueFn = Box<dyn Fn(f64) -> String>;

/// A v1 legend label formatter. An error (or an empty label) falls back to
/// the default label with one warning.
pub type StudyFormatLabelFn = Box<dyn Fn(&StudyInputs) -> Result<String, String>>;

/// A pluggable indicator: built-ins (EMA/SMA/RSI) and `raze.custom_studies`
/// share this shape. Shared as `Rc<StudyDefinition>`; instances and sub-panes
/// compare definitions with `Rc::ptr_eq` (the TypeScript's identity).
pub struct StudyDefinition {
    /// Canonical name — matched case-insensitively by createStudy(); shown
    /// in the legend.
    pub name: String,
    /// Legend/objects-tree title, for example `BB` for Bollinger Bands.
    /// Defaults to `name`.
    pub short_title: Option<String>,
    /// Exact-match lookup aliases (e.g. "moving average exponential").
    pub aliases: Vec<String>,
    /// Search terms for pickers (`search_studies()`); never used to resolve
    /// createStudy()/load() names.
    pub keywords: Vec<String>,
    /// "overlay" plots on the price pane; "pane" renders in its own sub-pane.
    pub pane: StudyPane,
    /// Default input values. `length` and `color` are the classic shorthand;
    /// every other entry is forwarded to compute() unless the caller
    /// overrides it.
    pub defaults: StudyInputs,
    /// Typed input schema. When present, createStudy()/load() inputs are
    /// validated against it: unknown ids and wrongly typed values are a
    /// `StudyInputError`, numbers clamp to `min`/`max` (with a warning), and
    /// compute() receives every input with its default filled in.
    pub inputs: Option<StudyInputSchema>,
    /// Recompute on these changes as well as on new bars.
    pub depends_on: Vec<StudyDependency>,
    /// Fixed sub-pane value range (e.g. RSI 0–100). Auto-fits to visible
    /// values when omitted.
    pub range: Option<StudyRange>,
    /// Horizontal guide levels drawn in the sub-pane.
    pub levels: Vec<StudyPaneLevel>,
    /// Sub-pane corner label; defaults to `name`.
    pub label: Option<String>,
    /// Legend value formatter; defaults to price formatting (overlay) or 1
    /// decimal (pane).
    pub format_value: Option<StudyFormatValueFn>,
    /// Legend and objects-tree label for the effective inputs (defaults
    /// merged in). Without it the label is `short_title` plus the `in_label`
    /// input values (a v2 or built-in schema), else every numeric `defaults`
    /// input, or `short_title` alone when `compute` ignores its inputs
    /// argument.
    pub format_label: Option<StudyFormatLabelFn>,
    /// Values aligned 1:1 with `bars`; None = warm-up gap. A `Values` result
    /// stays one line; `Series` carries MACD/bands. `ctx` exposes the symbol,
    /// resolution, timezone and (for `depends_on: [VisibleRange]`) the
    /// visible range. The store always passes it; code that calls compute()
    /// itself builds one with `create_study_context()`.
    pub compute: StudyComputeFn,
    /// The TypeScript read `compute.length < 2` (a `compute(bars)` that cannot
    /// read its inputs, so none of them belongs in the label). Rust closures
    /// have no arity: such a definition says so here.
    pub ignores_inputs: bool,
    /// The v2 definition behind an adapter returned by `define_indicator()`.
    /// The store runs it directly (typed inputs, plot descriptors,
    /// incremental update()); `compute` above is its full-array fallback.
    pub indicator: Option<Rc<IndicatorDefinition>>,
}

impl StudyDefinition {
    /// A definition with its required fields; set the others on the result.
    pub fn new(
        name: impl Into<String>,
        pane: StudyPane,
        compute: impl Fn(&[Bar], &StudyInputs, &StudyComputeContext<'_>) -> Result<StudyComputeResult, String> + 'static,
    ) -> StudyDefinition {
        StudyDefinition {
            name: name.into(),
            short_title: None,
            aliases: Vec::new(),
            keywords: Vec::new(),
            pane,
            defaults: InputMap::new(),
            inputs: None,
            depends_on: Vec::new(),
            range: None,
            levels: Vec::new(),
            label: None,
            format_value: None,
            format_label: None,
            compute: Box::new(compute),
            ignores_inputs: false,
            indicator: None,
        }
    }

    /// Run `compute`.
    pub fn compute(
        &self,
        bars: &[Bar],
        inputs: &StudyInputs,
        ctx: &StudyComputeContext<'_>,
    ) -> Result<StudyComputeResult, String> {
        (self.compute)(bars, inputs, ctx)
    }

    /// Whether `depends_on` lists `dependency`.
    pub fn depends_on(&self, dependency: StudyDependency) -> bool {
        self.depends_on.contains(&dependency)
    }
}

impl fmt::Debug for StudyDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StudyDefinition")
            .field("name", &self.name)
            .field("short_title", &self.short_title)
            .field("pane", &self.pane)
            .field("defaults", &self.defaults)
            .field("inputs", &self.inputs)
            .field("range", &self.range)
            .field("levels", &self.levels)
            .field("indicator", &self.indicator.as_ref().map(|indicator| &indicator.name))
            .finish_non_exhaustive()
    }
}

// ── v2 contract ─────────────────────────────────────────────────────────────

/// Values aligned 1:1 with bars. None or NaN is a gap (warm-up or missing
/// data). `Float` is the TypeScript's `Float64Array` (NaN gaps), converted
/// to `Option`s by the runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum StudyValues {
    Nullable(Vec<Option<f64>>),
    Float(Vec<f64>),
}

impl StudyValues {
    pub fn len(&self) -> usize {
        match self {
            StudyValues::Nullable(values) => values.len(),
            StudyValues::Float(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl From<Vec<Option<f64>>> for StudyValues {
    fn from(values: Vec<Option<f64>>) -> StudyValues {
        StudyValues::Nullable(values)
    }
}

impl From<Vec<f64>> for StudyValues {
    fn from(values: Vec<f64>) -> StudyValues {
        StudyValues::Float(values)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StudyPlotDescriptor {
    pub id: String,
    pub title: String,
    pub style: StudyPlotStyle,
    /// Default colour; the store rotates the palette when omitted.
    pub color: Option<String>,
    pub line_width: Option<f64>,
    /// TradingView numbering: 0 solid, 1 dotted, 2 dashed.
    pub line_style: Option<StudyLineStyle>,
    /// Histogram/columns baseline. Defaults to 0.
    pub base: Option<f64>,
    /// Hidden plots still compute and appear in the data window.
    pub visible: Option<bool>,
    /// Show the latest value as an axis tag.
    pub track_price: Option<bool>,
    /// Include in the legend row. Defaults to true.
    pub in_legend: Option<bool>,
}

impl StudyPlotDescriptor {
    /// `{ id, title, style }`.
    pub fn new(id: &str, title: &str, style: StudyPlotStyle) -> StudyPlotDescriptor {
        StudyPlotDescriptor {
            id: id.to_string(),
            title: title.to_string(),
            style,
            color: None,
            line_width: None,
            line_style: None,
            base: None,
            visible: None,
            track_price: None,
            in_legend: None,
        }
    }
}

/// What a fill spans: two plots, or two levels.
#[derive(Debug, Clone, PartialEq)]
pub enum StudyFillBetween {
    Plots(String, String),
    Levels(f64, f64),
}

/// Fill between two plots or two levels (Bollinger/Keltner bands, RSI zone).
#[derive(Debug, Clone, PartialEq)]
pub struct StudyFillDescriptor {
    pub id: String,
    pub title: Option<String>,
    pub between: StudyFillBetween,
    pub color: String,
}

/// Horizontal guide level in the study pane.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StudyLevelDescriptor {
    pub value: f64,
    pub title: Option<String>,
    pub color: Option<String>,
    pub dashed: Option<bool>,
    /// Show the level on the pane's price axis.
    pub axis_label: Option<bool>,
}

/// Full-array result: one series per plot id.
pub type StudyOutputs = InputMap<StudyValues>;
/// Single-bar result from update(): one value per plot id.
pub type StudyPointValues = InputMap<Option<f64>>;

/// How update() is being asked to advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyUpdateMode {
    Append,
    ReplaceLast,
}

impl StudyUpdateMode {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyUpdateMode::Append => "append",
            StudyUpdateMode::ReplaceLast => "replace-last",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StudyUpdateInput<'a> {
    pub bar: &'a Bar,
    pub index: usize,
    pub bars: &'a [Bar],
    pub mode: StudyUpdateMode,
}

/// An incremental indicator's state. update() receives it shared and returns
/// the next one, so it cannot mutate the committed state (the TypeScript
/// froze it and failed loudly; here the borrow forbids it).
pub type StudyState = Rc<dyn Any>;

/// What update() returns.
pub struct StudyUpdateStep {
    pub state: StudyState,
    pub values: StudyPointValues,
}

/// init(): the initial state.
pub type StudyInitFn = Box<dyn Fn(&StudyInputValues, &StudyComputeContext<'_>) -> Result<StudyState, String>>;

/// Incremental step. It must be pure: return the next state instead of
/// mutating the given one. The runtime keeps the state committed before the
/// forming bar and re-runs update() from it for every `replace-last` tick.
pub type StudyUpdateFn = Box<
    dyn Fn(&StudyUpdateInput<'_>, &StudyState, &StudyInputValues, &StudyComputeContext<'_>) -> Result<StudyUpdateStep, String>,
>;

/// A v2 full-array compute().
pub type IndicatorComputeFn =
    Box<dyn Fn(&[Bar], &StudyInputValues, &StudyComputeContext<'_>) -> Result<StudyOutputs, String>>;

/// A v2 legend label formatter.
pub type IndicatorFormatLabelFn = Box<dyn Fn(&StudyInputValues) -> String>;

/// Legend/axis precision: decimals, or `price` to use the symbol formatter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudyPrecision {
    Decimals(u32),
    Price,
}

/// A v2 indicator (`IndicatorDefinitionBase` plus the compute or init/update
/// members). Full-array (`ComputeIndicatorDefinition`): `compute` set,
/// `init`/`update` None; recomputed after structural data changes.
/// Incremental (`IncrementalIndicatorDefinition`): `init` + `update` per
/// bar, `compute` optional (without it the runtime replays update() from
/// init() for full recomputes). `define_indicator()` checks the combination.
#[derive(Default)]
pub struct IndicatorDefinition {
    /// Canonical name matched exactly (case-insensitive) by createStudy().
    pub name: String,
    /// Legend/objects-tree title, for example `BB` for Bollinger Bands.
    pub short_title: Option<String>,
    /// Exact-match aliases (TradingView names such as `Moving Average
    /// Exponential`).
    pub aliases: Vec<String>,
    /// Search keywords for the indicators dialog; never used for
    /// createStudy() resolution.
    pub keywords: Vec<String>,
    pub description: Option<String>,
    pub pane: StudyPane,
    pub inputs: StudyInputSchema,
    pub plots: Vec<StudyPlotDescriptor>,
    pub fills: Vec<StudyFillDescriptor>,
    pub levels: Vec<StudyLevelDescriptor>,
    /// Fixed pane range (RSI 0-100); auto-fits the visible values when
    /// omitted.
    pub range: Option<StudyRange>,
    /// Legend/axis precision: decimals, or `price` to use the symbol
    /// formatter.
    pub precision: Option<StudyPrecision>,
    pub depends_on: Vec<StudyDependency>,
    /// Custom legend label; the default is `short_title` plus the `in_label`
    /// input values.
    pub format_label: Option<IndicatorFormatLabelFn>,
    pub compute: Option<IndicatorComputeFn>,
    pub init: Option<StudyInitFn>,
    pub update: Option<StudyUpdateFn>,
}

impl fmt::Debug for IndicatorDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndicatorDefinition")
            .field("name", &self.name)
            .field("pane", &self.pane)
            .field("inputs", &self.inputs)
            .field("plots", &self.plots)
            .field("fills", &self.fills)
            .field("levels", &self.levels)
            .field("incremental", &self.update.is_some())
            .finish_non_exhaustive()
    }
}

// ── Presets ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct IndicatorPreset {
    /// Row label; defaults to `"<name> <length>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Study name resolved against built-ins + `custom_studies`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

// ── Plot styles (chart-api.d.ts) ────────────────────────────────────────────

/// Style of one study plot, set through createStudy overrides or
/// `studies_overrides`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPlotStyleOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Line width in CSS pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f64>,
    /// `false` hides the plot; it still computes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}

/// Per-plot styles of one study, keyed by plot reference: the plot index
/// (`"0"` is the primary plot) or the lower-case plot name (`"signal"`; a
/// last word such as `"upper"` also matches `BB upper`). `save()` keeps them.
pub type StudyPlotStyles = InputMap<StudyPlotStyleOverride>;

// ── Inputs ──────────────────────────────────────────────────────────────────

pub const STUDY_SOURCES: &[StudySource] = &[
    StudySource::Open,
    StudySource::High,
    StudySource::Low,
    StudySource::Close,
    StudySource::Hl2,
    StudySource::Hlc3,
    StudySource::Ohlc4,
    StudySource::Hlcc4,
    StudySource::Volume,
];

pub const STUDY_INPUT_TYPES: &[StudyInputType] = &[
    StudyInputType::Int,
    StudyInputType::Float,
    StudyInputType::Bool,
    StudyInputType::Source,
    StudyInputType::Select,
    StudyInputType::Color,
    StudyInputType::Session,
    StudyInputType::Time,
    StudyInputType::Price,
    StudyInputType::Symbol,
    StudyInputType::Resolution,
    StudyInputType::Text,
];

// ── Store change stream (legend, objects tree, data window, persistence) ────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyChangeKind {
    Add,
    Remove,
    Inputs,
    Style,
    Visibility,
    Values,
    Order,
    Error,
}

impl StudyChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyChangeKind::Add => "add",
            StudyChangeKind::Remove => "remove",
            StudyChangeKind::Inputs => "inputs",
            StudyChangeKind::Style => "style",
            StudyChangeKind::Visibility => "visibility",
            StudyChangeKind::Values => "values",
            StudyChangeKind::Order => "order",
            StudyChangeKind::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StudyChange {
    pub kind: StudyChangeKind,
    pub id: String,
    /// Present for `error`: why compute/update failed (surfaced in the legend).
    pub error: Option<String>,
}

/// The default value of every input in a schema.
pub fn default_input_values(schema: &StudyInputSchema) -> StudyInputValues {
    schema.iter().map(|(id, input)| (id, input.default.clone())).collect()
}

/// Whether a definition advances bar by bar.
pub fn is_incremental_indicator(definition: &IndicatorDefinition) -> bool {
    definition.update.is_some()
}
