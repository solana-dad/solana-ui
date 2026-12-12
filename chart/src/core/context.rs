//! Port of raze-charts `src/core/context.ts`.
//!
//! Shared mutable state threaded through the widget's subsystems (engine, data
//! manager, toolbar, shapes). One ChartContext exists per chart.
//!
//! The widget's delegates are events here: a writer calls
//! [`ChartContext::emit`], and the chart drains them ([`ChartContext::take_events`])
//! and hands each to the subsystems that subscribed to it (the study store,
//! the host). `requestPaint()` sets a flag the host reads after the event.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::core::ids::IdAllocator;
use crate::types::{
    Bar, ChartStyleName, LibrarySymbolInfo, Mark, ResolutionString, SidebarToolId, TimescaleMark, VolumeMode,
};
use crate::util::format::{create_price_formatter, PriceFormatFn};

/// The colours every painter reads. CSS colour strings, as the canvas takes
/// them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeColors {
    pub pane_background: String,
    pub vert_grid: String,
    pub horz_grid: String,
    pub crosshair: String,
    pub scale_text: String,
    pub scale_background: String,
    pub scale_line: String,
    pub candle_up: String,
    pub candle_down: String,
    pub border_up: String,
    pub border_down: String,
    pub wick_up: String,
    pub wick_down: String,
    pub vol_up: String,
    pub vol_down: String,
    /// Line/area series colour; falls back to candleUp when unset.
    pub line_color: Option<String>,
    /// Default colour for new drawings from both UI and API.
    pub drawing_default: Option<String>,
    /// Drawing handle fill; painters fall back to paneBackground.
    pub handle_fill: Option<String>,
    /// Drawing handle border; painters fall back to the drawing colour.
    pub handle_stroke: Option<String>,
    /// Backdrop behind drawing labels (measure, text); must keep 4.5:1 with labelText.
    pub label_background: Option<String>,
    /// Drawing label text colour; painters fall back to scaleText.
    pub label_text: Option<String>,
    pub show_price_scale_crosshair_label: bool,
    pub show_time_scale_crosshair_label: bool,
}

/// Logical visible range expressed in bar-index space (fractional allowed).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct IndexRange {
    /// Leftmost visible bar index (fractional, can be negative for empty space).
    pub from: f64,
    /// Rightmost visible bar index (fractional, can exceed bars.length).
    pub to: f64,
}

/// Active drawing tool (left sidebar). `cursor` = pan / select.
pub type DrawingTool = SidebarToolId;

/// Main series render style.
pub type ChartStyle = ChartStyleName;

// ── Seam vocabularies ───────────────────────────────────────────────────────

macro_rules! reasons {
    ($(#[$m:meta])* $name:ident { $($v:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($v),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$v => $s),+
                }
            }
        }
    };
}

reasons! {
    /// Why the visible range changed. Two reasons stay local to the pane and do
    /// not fire the public time-space `viewportChanged` by default (see
    /// [`ViewportChangeReason::is_local`]): `rebase` re-anchors indices after bars
    /// were prepended or replaced while the visible *time* window stays the
    /// same, and `resize` keeps a pane's bar spacing when its width changes.
    ViewportChangeReason {
        Initial = "initial",
        Pan = "pan",
        Zoom = "zoom",
        Pinch = "pinch",
        Keyboard = "keyboard",
        Fit = "fit",
        Reset = "reset",
        Preset = "preset",
        Timeframe = "timeframe",
        Api = "api",
        Load = "load",
        Sync = "sync",
        Realtime = "realtime",
        Rebase = "rebase",
        Resize = "resize",
        Cancel = "cancel",
    }
}

impl ViewportChangeReason {
    /// Reasons whose range changes stay local to one pane: `set_viewport` does
    /// not fire `viewportChanged` for them unless `notify: true` is passed,
    /// while `rangeChanged` still fires with the reason. A `resize` adjustment
    /// must not reach layout sync: every pane rescales by its own width ratio,
    /// and relaying one pane's rescaled range to a sibling that is about to
    /// rescale too would apply the ratio twice.
    pub fn is_local(self) -> bool {
        matches!(self, ViewportChangeReason::Rebase | ViewportChangeReason::Resize)
    }
}

reasons! {
    /// Why price-scale state (mode, autoscale, manual range) changed.
    ScaleChangeReason {
        Initial = "initial",
        ScaleBar = "scale-bar",
        AxisDrag = "axis-drag",
        AxisReset = "axis-reset",
        Keyboard = "keyboard",
        Fit = "fit",
        Preset = "preset",
        ChartType = "chart-type",
        Compare = "compare",
        Load = "load",
        Api = "api",
        Cancel = "cancel",
        ContextMenu = "context-menu",
        Reset = "reset",
    }
}

reasons! {
    /// Why the main series style changed.
    ChartTypeChangeReason {
        Initial = "initial",
        Sidebar = "sidebar",
        Header = "header",
        Api = "api",
        Load = "load",
        Override = "override",
        ContextMenu = "context-menu",
    }
}

/// Configured display timezone: an IANA zone id, `exchange` (the symbol's
/// session zone), or `None` to follow the symbol like an unset option.
pub type TimezoneSetting = Option<String>;

/// Price-scale mode. `log` and `percent` are mutually exclusive by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PriceScaleMode {
    #[default]
    Normal,
    Log,
    Percent,
}

impl PriceScaleMode {
    pub const ALL: [PriceScaleMode; 3] = [PriceScaleMode::Normal, PriceScaleMode::Log, PriceScaleMode::Percent];

    pub fn as_str(self) -> &'static str {
        match self {
            PriceScaleMode::Normal => "normal",
            PriceScaleMode::Log => "log",
            PriceScaleMode::Percent => "percent",
        }
    }
}

/// Manual price window (price units, before percent/log display mapping).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PriceRange {
    pub min: f64,
    pub max: f64,
}

/// Snapshot of the price-scale state derived from the context's legacy flags.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleState {
    pub mode: PriceScaleMode,
    pub auto_scale: bool,
    pub price_range: Option<PriceRange>,
}

/// Partial update for `set_scale_mode()`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScaleModePatch {
    pub mode: Option<PriceScaleMode>,
    /// `Some(true)` re-fits every frame and clears `price_range`.
    pub auto_scale: Option<bool>,
    /// A manual window implies `auto_scale: false` unless auto_scale is given
    /// explicitly. `Some(None)` clears the window.
    pub price_range: Option<Option<PriceRange>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportChange {
    pub range: IndexRange,
    pub previous: IndexRange,
    pub reason: ViewportChangeReason,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleChange {
    pub state: ScaleState,
    pub previous: ScaleState,
    pub reason: ScaleChangeReason,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChartTypeChange {
    pub style: ChartStyle,
    pub previous: ChartStyle,
    pub reason: ChartTypeChangeReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SetViewportOptions {
    /// Fire the public time-space `viewportChanged` event (visible-range
    /// events, layout sync). Defaults to true for every reason except the local
    /// ones, `rebase` and `resize`.
    pub notify: Option<bool>,
}

/// One delegate firing of the widget's context, queued for the chart to hand
/// out.
#[derive(Debug, Clone, PartialEq)]
pub enum ChartEvent {
    /// The interval changed (`intervalChanged`).
    IntervalChanged { resolution: ResolutionString },
    /// A data mutation that should trigger a repaint (`dataChanged`).
    DataChanged,
    /// A drawing event (`drawingEvent`): the entity id and the event type
    /// (`create`, `remove`, `points_changed`, …).
    Drawing { id: String, event: String },
    /// An order/position line event (`tradingEvent`): the line id and the
    /// event type.
    Trading { id: String, event: String },
    /// Public time-space range, Unix seconds (`viewportChanged`).
    ViewportChanged { from: f64, to: f64 },
    /// `crosshairMoved`.
    CrosshairMoved { unix_time: f64, price: f64, active: bool },
    /// Index-space range change with its reason (`rangeChanged`).
    RangeChanged(ViewportChange),
    /// Price-scale state change (`scaleChanged`).
    ScaleChanged(ScaleChange),
    /// Main series style change (`chartTypeChanged`).
    ChartTypeChanged(ChartTypeChange),
    /// `timezoneChanged`: the new setting and the previous one.
    TimezoneChanged { zone: TimezoneSetting, previous: TimezoneSetting },
}

/// Bars shown by the initial view and by "reset view" while the plot width is unknown.
pub const DEFAULT_VISIBLE_BARS: f64 = 120.;

/// Target bar spacing (CSS px per bar) of the initial and reset view, as in
/// TradingView and lightweight-charts. The renderer turns it into a bar count
/// for the current plot width.
pub const DEFAULT_BAR_SPACING: f64 = 6.;

/// Every main-series style the painters implement.
pub const CHART_STYLES: &[ChartStyle] = ChartStyleName::ALL;

/// An `overrides` value (TradingView's open map of chart properties).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OverrideValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

impl OverrideValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            OverrideValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            OverrideValue::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            OverrideValue::Text(s) => Some(s),
            _ => None,
        }
    }
}

/// `time_scale`: the pan and zoom limits of the time axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TimeScaleOptions {
    /// The narrowest bar the zoom reaches (CSS px); MIN_BAR_SPACING when unset.
    pub min_bar_spacing: Option<f64>,
    /// The oldest bar cannot leave the left edge.
    pub fix_left_edge: Option<bool>,
    /// The latest bar cannot leave the right edge.
    pub fix_right_edge: Option<bool>,
}

/// The widget options the engine reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChartOptions {
    /// `mainSeriesProperties.…` and the other TradingView override keys.
    pub overrides: HashMap<String, OverrideValue>,
    pub enabled_features: Vec<String>,
    pub disabled_features: Vec<String>,
    /// The display timezone the chart starts with.
    pub timezone: Option<String>,
    pub time_scale: Option<TimeScaleOptions>,
    /// `raze.snap_drawings_to_bars`: drawing anchors snap to bar times.
    /// `None` is true.
    pub snap_drawings_to_bars: Option<bool>,
}

/// Chrome featuresets that are ON unless listed in `disabled_features`.
pub const FEATURE_DEFAULTS_ON: &[&str] = &[
    "header_widget",
    "header_resolutions",
    "header_symbol_search",
    "time_frames_toolbar",
    "timezone_display",
    "countdown",
    "left_toolbar",
    "legend_widget",
    "scale_bar",
];

/// Optional featureset policy for [`build_feature_set`]: lets the chrome owner
/// add default-on features and canonical aliases (for example TradingView's
/// `timeframes_toolbar`).
#[derive(Debug, Clone, Default)]
pub struct FeatureSetConfig {
    /// Extra features that are on unless disabled.
    pub defaults_on: Vec<String>,
    /// alias -> canonical name; both enabled and disabled lists are canonicalised first.
    pub aliases: HashMap<String, String>,
}

pub fn build_feature_set(opts: &ChartOptions, config: &FeatureSetConfig) -> HashSet<String> {
    let mut set: HashSet<String> = FEATURE_DEFAULTS_ON.iter().map(|s| s.to_string()).collect();
    set.extend(config.defaults_on.iter().cloned());
    let canonical = |name: &String| config.aliases.get(name).cloned().unwrap_or_else(|| name.clone());
    for f in &opts.enabled_features {
        set.insert(canonical(f));
    }
    for f in &opts.disabled_features {
        set.remove(&canonical(f));
    }
    set
}

/// A compare overlay: another symbol's bars over the main series.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareSeries {
    pub id: String,
    pub symbol: String,
    pub bars: Vec<Bar>,
    pub color: String,
    /// The resolution the bars were loaded at, so a stale series can be
    /// detected and reloaded.
    pub resolution: Option<ResolutionString>,
}

/// Crosshair mirrored from another chart. The horizontal line only syncs
/// between charts showing the same instrument (`symbol`) while the time line
/// always syncs.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncedCrosshair {
    pub unix_time: f64,
    pub price: f64,
    pub active: bool,
    pub symbol: Option<String>,
}

/// The chart's shared state.
pub struct ChartContext {
    pub options: ChartOptions,
    pub locale: String,
    pub font_family: String,

    pub symbol: String,
    pub resolution: ResolutionString,
    pub symbol_info: Option<LibrarySymbolInfo>,

    pub theme: ThemeColors,
    pub features: HashSet<String>,

    /// Rebuilt on symbol resolve ([`apply_symbol_info`]).
    pub format_price: PriceFormatFn,

    /// The full bar series for the current (symbol, resolution), ascending by time.
    pub bars: Vec<Bar>,

    /// Bar marks for the current visible range (rendered when `mark_on_bars` is on).
    pub marks: Vec<Mark>,
    pub timescale_marks: Vec<TimescaleMark>,

    /// Current visible range in bar-index space. Write through set_viewport().
    pub visible_range: IndexRange,
    /// When true the price scale auto-fits the visible bars each frame. Write through set_scale_mode().
    pub auto_scale_price: bool,
    /// Manual price range override (set when the user drags the price axis). Write through set_scale_mode().
    pub price_range: Option<PriceRange>,

    /// Main series style. Write through set_chart_type().
    pub chart_style: ChartStyle,
    /// Logarithmic price scale. Write through set_scale_mode().
    pub log_scale: bool,
    /// Percent scale (relative to first visible close). Write through set_scale_mode().
    pub percent_scale: bool,
    pub volume_mode: VolumeMode,
    pub magnet: bool,
    pub stay_in_drawing_mode: bool,
    /// View toggle of the `hideAllDrawingTools` action: when true no drawing is
    /// painted or hit-tested. Each drawing's own `hidden` flag is untouched.
    pub drawings_hidden: bool,
    /// True while host chrome (the price-scale toggles) covers the price-axis ×
    /// time-axis corner cell; the timezone caption then paints in the
    /// time-axis row beside it instead.
    pub axis_corner_taken: bool,
    /// Compare overlays.
    pub compare: Vec<CompareSeries>,
    /// Crosshair mirrored from another chart.
    pub synced_crosshair: Option<SyncedCrosshair>,
    /// Active left-toolbar drawing tool.
    pub drawing_tool: DrawingTool,
    /// Currently selected shape entity id (for delete / highlight), or None.
    pub selected_shape_id: Option<String>,
    /// Currently selected broker/order primitive, kept separate from drawings.
    pub selected_trading_line_id: Option<String>,

    /// Per-context id allocator.
    pub ids: IdAllocator,

    timezone: TimezoneSetting,
    server_offset_ms: f64,
    clock: Box<dyn Fn() -> f64>,
    events: RefCell<Vec<ChartEvent>>,
    paint_requested: Cell<bool>,
    default_bars: Cell<Option<f64>>,
}

impl std::fmt::Debug for ChartContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChartContext")
            .field("symbol", &self.symbol)
            .field("resolution", &self.resolution)
            .field("bars", &self.bars.len())
            .field("visible_range", &self.visible_range)
            .field("chart_style", &self.chart_style)
            .finish_non_exhaustive()
    }
}

/// What a chart supplies to [`create_chart_context`].
pub struct ChartContextInit {
    pub options: ChartOptions,
    pub locale: String,
    pub font_family: String,
    pub symbol: String,
    pub resolution: ResolutionString,
    pub theme: ThemeColors,
    pub chart_style: ChartStyle,
    pub volume_mode: VolumeMode,
}

/// Wall clock in epoch milliseconds.
pub fn system_clock() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0., |d| d.as_secs_f64() * 1000.)
}

/// Build a context with every seam. `clock` is the base wall clock in epoch
/// milliseconds (tests inject a fake); `None` is [`system_clock`].
pub fn create_chart_context(init: ChartContextInit, clock: Option<Box<dyn Fn() -> f64>>) -> ChartContext {
    let features = build_feature_set(&init.options, &FeatureSetConfig::default());
    let format_price = create_price_formatter(None);
    let timezone = init.options.timezone.clone();
    ChartContext {
        options: init.options,
        locale: init.locale,
        font_family: init.font_family,
        symbol: init.symbol,
        resolution: init.resolution,
        symbol_info: None,
        theme: init.theme,
        features,
        format_price,
        bars: Vec::new(),
        marks: Vec::new(),
        timescale_marks: Vec::new(),
        visible_range: IndexRange { from: 0., to: DEFAULT_VISIBLE_BARS },
        auto_scale_price: true,
        price_range: None,
        chart_style: init.chart_style,
        log_scale: false,
        percent_scale: false,
        volume_mode: init.volume_mode,
        magnet: false,
        stay_in_drawing_mode: false,
        drawings_hidden: false,
        axis_corner_taken: false,
        compare: Vec::new(),
        synced_crosshair: None,
        drawing_tool: SidebarToolId::Cursor,
        selected_shape_id: None,
        selected_trading_line_id: None,
        ids: IdAllocator::new(),
        timezone,
        server_offset_ms: 0.,
        clock: clock.unwrap_or_else(|| Box::new(system_clock)),
        events: RefCell::new(Vec::new()),
        paint_requested: Cell::new(true),
        default_bars: Cell::new(None),
    }
}

/// Assign symbol info and rebuild the on-canvas price formatter.
pub fn apply_symbol_info(ctx: &mut ChartContext, info: Option<LibrarySymbolInfo>) {
    ctx.format_price = create_price_formatter(info.as_ref());
    ctx.symbol_info = info;
}

/// Resolve the IANA zone the time axis should display: `exchange` means the
/// symbol's zone, an unset setting follows the symbol, and everything falls
/// back to Etc/UTC.
pub fn resolve_timezone(setting: Option<&str>, symbol_info: Option<&LibrarySymbolInfo>) -> String {
    let symbol_zone = symbol_info.map(|s| s.timezone.as_str()).filter(|z| !z.is_empty());
    match setting {
        Some("exchange") => symbol_zone.unwrap_or("Etc/UTC").to_string(),
        Some(z) if !z.is_empty() => z.to_string(),
        _ => symbol_zone.unwrap_or("Etc/UTC").to_string(),
    }
}

/// Map an index range to the Unix-second window of the nearest real bars.
/// This is the payload of the public `viewportChanged` event.
pub fn visible_unix_range(bars: &[Bar], range: &IndexRange) -> (f64, f64) {
    let idx = |i: f64| -> f64 {
        if bars.is_empty() {
            return 0.;
        }
        let clamped = (crate::util::format::js_round(i)).clamp(0., (bars.len() - 1) as f64) as usize;
        (bars[clamped].time / 1000.).floor()
    };
    (idx(range.from), idx(range.to))
}

/// Derive the effective scale state from a context's legacy flags, matching
/// the painters: percent wins over log, and a manual range is ignored while
/// autoscale is on.
pub fn read_scale_state(ctx: &ChartContext) -> ScaleState {
    let range = if ctx.auto_scale_price { None } else { ctx.price_range };
    ScaleState {
        mode: if ctx.percent_scale {
            PriceScaleMode::Percent
        } else if ctx.log_scale {
            PriceScaleMode::Log
        } else {
            PriceScaleMode::Normal
        },
        auto_scale: ctx.auto_scale_price,
        price_range: range,
    }
}

impl ChartContext {
    /// Queue a delegate firing for the chart to hand out.
    pub fn emit(&self, event: ChartEvent) {
        self.events.borrow_mut().push(event);
    }

    /// The events queued since the last call, in order.
    pub fn take_events(&self) -> Vec<ChartEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    /// Request a repaint. The host repaints the whole chart (it has no
    /// separate overlay layer), so this is also `requestOverlayPaint()`.
    pub fn request_paint(&self) {
        self.paint_requested.set(true);
    }

    pub fn request_overlay_paint(&self) {
        self.request_paint();
    }

    /// Whether a repaint was requested since the last call; clears it.
    pub fn take_paint_request(&self) -> bool {
        self.paint_requested.replace(false)
    }

    /// Bars shown by the initial and reset view. The renderer installs a
    /// width-aware count that keeps DEFAULT_BAR_SPACING px per bar; without
    /// one (or while the plot width is unknown) it is DEFAULT_VISIBLE_BARS.
    pub fn default_visible_bars(&self) -> f64 {
        self.default_bars.get().unwrap_or(DEFAULT_VISIBLE_BARS)
    }

    /// The renderer's width-aware default bar count (`None` while the plot
    /// width is unknown).
    pub fn set_default_visible_bars(&self, count: Option<f64>) {
        self.default_bars.set(count);
    }

    /// Wall-clock milliseconds corrected by the datafeed server offset. Use
    /// this for countdowns, presets and the initial history window.
    pub fn now(&self) -> f64 {
        (self.clock)() + self.server_offset_ms
    }

    /// serverMs - clientMs, once the feed knows it.
    pub fn set_server_time_offset(&mut self, offset_ms: f64) {
        if offset_ms.is_finite() {
            self.server_offset_ms = offset_ms;
        }
    }

    /// Configured display timezone; resolve with [`resolve_timezone`].
    pub fn timezone(&self) -> Option<&str> {
        self.timezone.as_deref()
    }

    /// The IANA zone the axis shows now.
    pub fn resolved_timezone(&self) -> String {
        resolve_timezone(self.timezone(), self.symbol_info.as_ref())
    }

    /// Change the display timezone. Returns false when unchanged or invalid
    /// (an empty id).
    pub fn set_timezone(&mut self, zone: TimezoneSetting) -> bool {
        if zone.as_deref().is_some_and(|z| z.trim().is_empty()) {
            return false;
        }
        if zone == self.timezone {
            return false;
        }
        let previous = std::mem::replace(&mut self.timezone, zone.clone());
        self.emit(ChartEvent::TimezoneChanged { zone, previous });
        self.request_paint();
        true
    }

    /// Current price-scale state derived from the legacy flags.
    pub fn scale_state(&self) -> ScaleState {
        read_scale_state(self)
    }

    /// The only sanctioned writer of `visible_range`. Ignores a non-finite or
    /// inverted range; stores a fresh copy, fires `RangeChanged` and (unless
    /// suppressed) the public `ViewportChanged`, then requests a repaint.
    /// Returns false when the range is unchanged or invalid, in which case
    /// nothing fires.
    pub fn set_viewport(&mut self, range: IndexRange, reason: ViewportChangeReason) -> bool {
        self.set_viewport_with(range, reason, SetViewportOptions::default())
    }

    pub fn set_viewport_with(
        &mut self,
        range: IndexRange,
        reason: ViewportChangeReason,
        opts: SetViewportOptions,
    ) -> bool {
        if !(range.from.is_finite() && range.to.is_finite()) || range.from > range.to {
            return false;
        }
        let previous = self.visible_range;
        if previous.from == range.from && previous.to == range.to {
            return false;
        }
        self.visible_range = range;
        self.emit(ChartEvent::RangeChanged(ViewportChange { range, previous, reason }));
        if opts.notify.unwrap_or(!reason.is_local()) {
            let (from, to) = visible_unix_range(&self.bars, &range);
            self.emit(ChartEvent::ViewportChanged { from, to });
        }
        self.request_paint();
        true
    }

    /// The only sanctioned writer of `log_scale`, `percent_scale`,
    /// `auto_scale_price` and `price_range`. Returns false when nothing
    /// changed, or when the patch is invalid (an empty or inverted window, a
    /// window together with `auto_scale: true`).
    pub fn set_scale_mode(&mut self, patch: ScaleModePatch, reason: ScaleChangeReason) -> bool {
        if let Some(Some(r)) = patch.price_range {
            // A zero-height window maps every price to one pixel row and
            // divides by zero in the price-to-pixel mapping.
            if !(r.min.is_finite() && r.max.is_finite()) || r.min >= r.max || patch.auto_scale == Some(true) {
                return false;
            }
        }
        let previous = read_scale_state(self);
        let mode = patch.mode.unwrap_or(previous.mode);
        let auto_scale = patch
            .auto_scale
            .unwrap_or(if matches!(patch.price_range, Some(Some(_))) { false } else { previous.auto_scale });
        let price_range = if auto_scale {
            None
        } else {
            match patch.price_range {
                Some(r) => r,
                None => previous.price_range,
            }
        };
        let state = ScaleState { mode, auto_scale, price_range };
        if previous == state {
            return false;
        }
        self.log_scale = mode == PriceScaleMode::Log;
        self.percent_scale = mode == PriceScaleMode::Percent;
        self.auto_scale_price = auto_scale;
        self.price_range = price_range;
        self.emit(ChartEvent::ScaleChanged(ScaleChange { state, previous, reason }));
        self.request_paint();
        true
    }

    /// The only sanctioned writer of `chart_style`. Returns false when unchanged.
    pub fn set_chart_type(&mut self, style: ChartStyle, reason: ChartTypeChangeReason) -> bool {
        let previous = self.chart_style;
        if previous == style {
            return false;
        }
        self.chart_style = style;
        self.emit(ChartEvent::ChartTypeChanged(ChartTypeChange { style, previous, reason }));
        self.request_paint();
        true
    }

    /// An `overrides` value by its TradingView key.
    pub fn override_value(&self, key: &str) -> Option<&OverrideValue> {
        self.options.overrides.get(key)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn theme() -> ThemeColors {
        ThemeColors {
            pane_background: "#131722".into(),
            vert_grid: "#1e222d".into(),
            horz_grid: "#1e222d".into(),
            crosshair: "#9598a1".into(),
            scale_text: "#b2b5be".into(),
            scale_background: "#131722".into(),
            scale_line: "#2a2e39".into(),
            candle_up: "#26a69a".into(),
            candle_down: "#ef5350".into(),
            border_up: "#26a69a".into(),
            border_down: "#ef5350".into(),
            wick_up: "#26a69a".into(),
            wick_down: "#ef5350".into(),
            vol_up: "rgba(38,166,154,0.5)".into(),
            vol_down: "rgba(239,83,80,0.5)".into(),
            line_color: None,
            drawing_default: None,
            handle_fill: None,
            handle_stroke: None,
            label_background: None,
            label_text: None,
            show_price_scale_crosshair_label: true,
            show_time_scale_crosshair_label: true,
        }
    }

    pub fn context() -> ChartContext {
        create_chart_context(
            ChartContextInit {
                options: ChartOptions::default(),
                locale: "en".into(),
                font_family: "sans-serif".into(),
                symbol: "TEST".into(),
                resolution: "1".into(),
                theme: theme(),
                chart_style: ChartStyleName::Candles,
                volume_mode: VolumeMode::Overlay,
            },
            Some(Box::new(|| 1_700_000_000_000.)),
        )
    }

    #[test]
    fn set_viewport_fires_once_per_change_and_keeps_local_reasons_local() {
        let mut c = context();
        c.take_events();
        assert!(c.set_viewport(IndexRange { from: 0., to: 10. }, ViewportChangeReason::Pan));
        assert!(!c.set_viewport(IndexRange { from: 0., to: 10. }, ViewportChangeReason::Pan));
        let ev = c.take_events();
        assert_eq!(ev.len(), 2, "rangeChanged and viewportChanged");
        assert!(c.set_viewport(IndexRange { from: 1., to: 11. }, ViewportChangeReason::Resize));
        assert_eq!(c.take_events().len(), 1, "a resize stays local");
        assert!(!c.set_viewport(IndexRange { from: 5., to: 1. }, ViewportChangeReason::Pan), "inverted");
        assert!(!c.set_viewport(IndexRange { from: f64::NAN, to: 1. }, ViewportChangeReason::Pan));
    }

    #[test]
    fn scale_mode_follows_the_widgets_rules() {
        let mut c = context();
        let r = PriceRange { min: 1., max: 2. };
        assert!(c.set_scale_mode(
            ScaleModePatch { price_range: Some(Some(r)), ..Default::default() },
            ScaleChangeReason::AxisDrag
        ));
        let s = c.scale_state();
        assert!(!s.auto_scale && s.price_range == Some(r), "a manual window turns autoscale off");
        assert!(c.set_scale_mode(
            ScaleModePatch { auto_scale: Some(true), ..Default::default() },
            ScaleChangeReason::AxisReset
        ));
        assert_eq!(c.scale_state().price_range, None, "autoscale clears the window");
        assert!(!c.set_scale_mode(
            ScaleModePatch { price_range: Some(Some(PriceRange { min: 2., max: 2. })), ..Default::default() },
            ScaleChangeReason::Api
        ), "an empty window is refused");
        assert!(c.set_scale_mode(
            ScaleModePatch { mode: Some(PriceScaleMode::Percent), ..Default::default() },
            ScaleChangeReason::ScaleBar
        ));
        assert!(c.percent_scale && !c.log_scale);
    }

    #[test]
    fn timezone_resolves_like_the_axis_chrome() {
        let info = LibrarySymbolInfo { timezone: "America/New_York".into(), ..Default::default() };
        assert_eq!(resolve_timezone(Some("exchange"), Some(&info)), "America/New_York");
        assert_eq!(resolve_timezone(None, Some(&info)), "America/New_York");
        assert_eq!(resolve_timezone(Some("Europe/Rome"), Some(&info)), "Europe/Rome");
        assert_eq!(resolve_timezone(None, None), "Etc/UTC");
    }

    #[test]
    fn features_default_on_unless_disabled() {
        let opts = ChartOptions { disabled_features: vec!["countdown".into()], ..Default::default() };
        let f = build_feature_set(&opts, &FeatureSetConfig::default());
        assert!(f.contains("legend_widget") && !f.contains("countdown"));
    }
}
