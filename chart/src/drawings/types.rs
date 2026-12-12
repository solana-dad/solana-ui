//! Port of raze-charts `src/drawings/types.ts`.
//!
//! Drawing-tool plugin contract (AD-03), fixed before any implementation so the
//! registry (W1B-11), interaction (W1B-10) and store (W1B-20) packages can be
//! built in parallel against one interface. Built-in tools implement exactly
//! the same contract as host tools registered through `define_drawing_tool()`.
//!
//! Coordinates: [`ShapePoint`]s are data space (Unix seconds + price);
//! everything a tool paints or hit-tests is CSS pixels in the chart canvas. The
//! runtime maps between them and hands tools only the mapped geometry plus a
//! small read-only environment, so tools never reach into engine internals.
//!
//! In Rust a tool definition is a struct whose hooks are `Rc<dyn Fn>`s (the
//! TypeScript's methods), so a definition is `Clone`, shared by the registry
//! as an `Rc`, and a hit closure can keep it past the frame. Props are erased
//! to a JSON object ([`DrawingProps`]) as in the registry's
//! `RegisteredDrawingTool`.

use std::ops::Deref;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::canvas::Canvas;
use crate::drawings::tools::common::BuiltinEnvExtras;
use crate::engine::paint::view::{AxisBand, AxisTag, AxisTagSource, Rect, ScreenPoint, TagAxis};
use crate::types::ShapePoint;

/// A string-literal union as an enum: variants with the literal as their
/// serde name, `as_str()` returning it, `parse()` and `ALL`.
macro_rules! string_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $($(#[$vm])* #[serde(rename = $s)] $v),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];

            /// The literal as the TypeScript writes it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$v => $s),+
                }
            }

            pub fn parse(s: &str) -> Option<$name> {
                match s {
                    $($s => Some($name::$v),)+
                    _ => None,
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use string_enum;

/// TradingView line style numbering: 0 solid, 1 dotted, 2 dashed, 3 large
/// dashed, 4 sparse dotted.
pub type DrawingLineStyle = u8;

string_enum! {
    /// Sidebar grouping for the tool picker.
    DrawingToolGroup {
        Lines = "lines",
        Fibonacci = "fibonacci",
        Shapes = "shapes",
        Annotation = "annotation",
        Measure = "measure",
        Patterns = "patterns",
        Projection = "projection",
        Custom = "custom",
    }
}

string_enum! {
    /// How a free-form draft is finished (Escape always cancels).
    DrawingAnchorFinish {
        DoubleClick = "double-click",
        Enter = "enter",
        Either = "either",
    }
}

/// How many anchors a tool collects while drafting: a fixed count (one click
/// per anchor), or a free-form path with a minimum that is finished by
/// double-click and/or Enter (Escape always cancels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawingAnchorSpec {
    /// The TypeScript's plain `number`.
    Count(usize),
    /// `{ min, max?, finish }`.
    Path { min: usize, max: Option<usize>, finish: DrawingAnchorFinish },
}

string_enum! {
    /// Cursor a hit requests while hovered.
    DrawingCursor {
        Pointer = "pointer",
        Move = "move",
        Grab = "grab",
        Text = "text",
        Crosshair = "crosshair",
        EwResize = "ew-resize",
        NsResize = "ns-resize",
        NwseResize = "nwse-resize",
        NeswResize = "nesw-resize",
    }
}

/// Result of a tool hit test. `Anchor` drags one anchor, `Body` moves every
/// anchor by the same bar/price delta, `Label` targets the text (double-click
/// edits it inline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawingHit {
    Anchor { index: usize, cursor: Option<DrawingCursor> },
    Body { cursor: Option<DrawingCursor> },
    Label { cursor: Option<DrawingCursor> },
}

impl DrawingHit {
    /// The TypeScript's `kind`: `anchor`, `body` or `label`.
    pub fn kind(&self) -> &'static str {
        match self {
            DrawingHit::Anchor { .. } => "anchor",
            DrawingHit::Body { .. } => "body",
            DrawingHit::Label { .. } => "label",
        }
    }

    pub fn cursor(&self) -> Option<DrawingCursor> {
        match *self {
            DrawingHit::Anchor { cursor, .. } | DrawingHit::Body { cursor } | DrawingHit::Label { cursor } => cursor,
        }
    }

    /// The anchor index of an `Anchor` hit.
    pub fn anchor_index(&self) -> Option<usize> {
        match *self {
            DrawingHit::Anchor { index, .. } => Some(index),
            _ => None,
        }
    }
}

/// A fib/level row edited in the settings dialog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawingLevel {
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}

// ── Property schema (drives defaults, validation, the settings dialog and save/load) ──

string_enum! {
    /// Settings-dialog tab of a property.
    DrawingPropGroup {
        Style = "style",
        Text = "text",
        Coordinates = "coordinates",
        Visibility = "visibility",
    }
}

/// One choice of a `select` field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawingSelectOption {
    pub value: String,
    pub title: String,
}

/// A field's `type`, with what that type adds to the common fields.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawingPropFieldType {
    /// `color`: a CSS colour string; empty follows the theme.
    Color,
    /// `number`.
    Number { min: Option<f64>, max: Option<f64>, step: Option<f64> },
    /// `lineWidth`.
    LineWidth,
    /// `lineStyle`: a [`DrawingLineStyle`].
    LineStyle,
    /// `boolean`.
    Boolean,
    /// `text`.
    Text { multiline: Option<bool>, max_length: Option<usize> },
    /// `select`: one of `options`.
    Select { options: Vec<DrawingSelectOption> },
    /// `levels`: an array of [`DrawingLevel`]s.
    Levels,
}

impl DrawingPropFieldType {
    /// The `type` as the TypeScript writes it.
    pub fn as_str(&self) -> &'static str {
        match self {
            DrawingPropFieldType::Color => "color",
            DrawingPropFieldType::Number { .. } => "number",
            DrawingPropFieldType::LineWidth => "lineWidth",
            DrawingPropFieldType::LineStyle => "lineStyle",
            DrawingPropFieldType::Boolean => "boolean",
            DrawingPropFieldType::Text { .. } => "text",
            DrawingPropFieldType::Select { .. } => "select",
            DrawingPropFieldType::Levels => "levels",
        }
    }
}

/// One property of a tool. The TypeScript types `default` per field type;
/// with props erased it is a JSON value, checked at registration
/// (`fieldProblem`).
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingPropField {
    /// The field's `type`.
    pub field_type: DrawingPropFieldType,
    /// Settings-dialog label; translated through t() by the dialog.
    pub title: String,
    pub default: serde_json::Value,
    /// Dialog tab. Defaults to `style`.
    pub group: Option<DrawingPropGroup>,
    /// Short help text shown by the dialog.
    pub description: Option<String>,
}

impl DrawingPropField {
    fn new(field_type: DrawingPropFieldType, title: &str, default: serde_json::Value) -> DrawingPropField {
        DrawingPropField { field_type, title: title.to_string(), default, group: None, description: None }
    }

    pub fn color(title: &str, default: &str) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::Color, title, default.into())
    }

    pub fn number(title: &str, default: f64, min: Option<f64>, max: Option<f64>) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::Number { min, max, step: None }, title, default.into())
    }

    pub fn line_width(title: &str, default: f64) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::LineWidth, title, default.into())
    }

    pub fn line_style(title: &str, default: DrawingLineStyle) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::LineStyle, title, default.into())
    }

    pub fn boolean(title: &str, default: bool) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::Boolean, title, default.into())
    }

    pub fn text(title: &str, default: &str) -> DrawingPropField {
        DrawingPropField::new(DrawingPropFieldType::Text { multiline: None, max_length: None }, title, default.into())
    }

    pub fn levels(title: &str, default: &[DrawingLevel]) -> DrawingPropField {
        let value = serde_json::to_value(default).unwrap_or_else(|_| serde_json::Value::Array(Vec::new()));
        DrawingPropField::new(DrawingPropFieldType::Levels, title, value)
    }

    /// The same field on another dialog tab.
    pub fn in_group(mut self, group: DrawingPropGroup) -> DrawingPropField {
        self.group = Some(group);
        self
    }
}

/// One field per property, in dialog order; the schema's defaults are the
/// tool's defaults.
pub type DrawingPropSchema = Vec<(String, DrawingPropField)>;

/// A drawing's props as the runtime hands them to a tool (schema defaults
/// merged with the drawing's overrides): the TypeScript's erased
/// `Record<string, unknown>`.
pub type DrawingProps = serde_json::Map<String, serde_json::Value>;

// ── Runtime-facing shapes ───────────────────────────────────────────────────

/// Read-only drawing state handed to a tool.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingState {
    pub id: String,
    pub tool_id: String,
    /// Data-space anchors (Unix seconds, price).
    pub points: Vec<ShapePoint>,
    pub props: DrawingProps,
    pub text: String,
    /// Integer z-order; larger paints later and hit-tests first (W1B-20). A
    /// draft paints at `f64::INFINITY`.
    pub z: f64,
    pub locked: bool,
    pub hidden: bool,
}

/// Anchors mapped to CSS pixels for this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingGeometry {
    /// 1:1 with `points`; `None` when a point cannot be mapped (for example
    /// before its history loads).
    pub anchors: Vec<Option<ScreenPoint>>,
    /// Main price plot; tools clip to it (rays and extended lines intersect
    /// it exactly).
    pub plot: Rect,
}

/// Theme tokens every tool paints with, so the light theme stays readable.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingThemeTokens {
    pub drawing_default: String,
    pub handle_fill: String,
    pub handle_stroke: String,
    pub label_background: String,
    pub label_text: String,
    pub pane_background: String,
}

/// Frame state of one drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DrawingInteractionState {
    pub selected: bool,
    pub hovered: bool,
    /// True while the anchors are still being placed.
    pub draft: bool,
}

/// Read-only services available while painting and hit-testing. The
/// functions are `Rc`s so an environment is `Clone` and can outlive the
/// frame inside a hit closure.
#[derive(Clone)]
pub struct DrawingEnv {
    pub plot: Rect,
    /// Device pixels per CSS pixel, for crisp bitmap-space strokes.
    pub dpr: f64,
    pub font_family: String,
    pub theme: DrawingThemeTokens,
    pub state: DrawingInteractionState,
    /// Symbol-aware price formatter (pricescale, custom_formatters).
    pub format_price: Rc<dyn Fn(f64) -> String>,
    /// Localised duration label for a bar count and time span (`42 bars, 42d`).
    pub format_duration: Rc<dyn Fn(f64, f64) -> String>,
    /// Resolution of one bar in milliseconds.
    pub bar_ms: f64,
    /// Width of one bar slot in CSS pixels.
    pub bar_spacing: f64,
    pub time_to_x: Rc<dyn Fn(f64) -> Option<f64>>,
    pub price_to_y: Rc<dyn Fn(f64) -> f64>,
    pub x_to_time: Rc<dyn Fn(f64) -> f64>,
    pub y_to_price: Rc<dyn Fn(f64) -> f64>,
    /// Engine-provided extras only the built-in tools read (the TypeScript's
    /// `BuiltinEnv = DrawingEnv & BuiltinEnvExtras`).
    pub extras: BuiltinEnvExtras,
}

impl std::fmt::Debug for DrawingEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrawingEnv")
            .field("plot", &self.plot)
            .field("dpr", &self.dpr)
            .field("font_family", &self.font_family)
            .field("theme", &self.theme)
            .field("state", &self.state)
            .field("bar_ms", &self.bar_ms)
            .field("bar_spacing", &self.bar_spacing)
            .finish_non_exhaustive()
    }
}

impl DrawingEnv {
    /// Symbol-aware price formatter.
    pub fn format_price(&self, price: f64) -> String {
        (self.format_price)(price)
    }

    /// `42 bars, 42d`.
    pub fn format_duration(&self, bars: f64, seconds: f64) -> String {
        (self.format_duration)(bars, seconds)
    }

    pub fn time_to_x(&self, unix_seconds: f64) -> Option<f64> {
        (self.time_to_x)(unix_seconds)
    }

    pub fn price_to_y(&self, price: f64) -> f64 {
        (self.price_to_y)(price)
    }

    pub fn x_to_time(&self, x: f64) -> f64 {
        (self.x_to_time)(x)
    }

    pub fn y_to_price(&self, y: f64) -> f64 {
        (self.y_to_price)(y)
    }
}

/// An [`AxisTag`] without its source (`Omit<AxisTag, "source">`): what a tool
/// queues; the runtime adds the source.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingAxisTag {
    pub axis: TagAxis,
    /// CSS px along the axis: y for the price axis, x for the time axis.
    pub coord: f64,
    pub text: String,
    pub background: String,
    pub color: String,
    pub bold: bool,
    /// Band the pill is clamped into (CSS px along the axis). Defaults to the main plot.
    pub clamp: Option<AxisBand>,
    /// De-collision priority; defaults to the source kind's priority.
    pub priority: Option<f64>,
}

impl DrawingAxisTag {
    /// The full tag, from `source`.
    pub fn with_source(self, source: AxisTagSource) -> AxisTag {
        AxisTag {
            axis: self.axis,
            coord: self.coord,
            text: self.text,
            background: self.background,
            color: self.color,
            bold: self.bold,
            clamp: self.clamp,
            priority: self.priority,
            source,
        }
    }
}

/// Paint-time services: [`DrawingEnv`] plus the axis-tag sink.
pub struct DrawingPaintEnv<'a> {
    pub env: DrawingEnv,
    axis_tag_sink: Box<dyn FnMut(DrawingAxisTag) + 'a>,
}

impl<'a> DrawingPaintEnv<'a> {
    pub fn new(env: DrawingEnv, axis_tag_sink: impl FnMut(DrawingAxisTag) + 'a) -> DrawingPaintEnv<'a> {
        DrawingPaintEnv { env, axis_tag_sink: Box::new(axis_tag_sink) }
    }

    /// Queue a price/time axis pill, painted after the axes (never under them).
    pub fn push_axis_tag(&mut self, tag: DrawingAxisTag) {
        (self.axis_tag_sink)(tag);
    }
}

impl Deref for DrawingPaintEnv<'_> {
    type Target = DrawingEnv;

    fn deref(&self) -> &DrawingEnv {
        &self.env
    }
}

impl std::fmt::Debug for DrawingPaintEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrawingPaintEnv").field("env", &self.env).finish_non_exhaustive()
    }
}

/// Arguments for an anchor-constraint hook (for example Shift snaps to 45 degrees).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawingConstrainInput<'a> {
    pub index: usize,
    pub point: ShapePoint,
    pub points: &'a [ShapePoint],
    pub shift_key: bool,
}

/// One problem `validate_props` found: a path into the props and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawingPropIssue {
    pub path: String,
    pub message: String,
}

// ── The tool definition ─────────────────────────────────────────────────────

/// Paint one drawing. Called inside a save()/restore() pair.
pub type DrawingPaintFn = Rc<dyn Fn(&mut Canvas<'_>, &DrawingState, &DrawingGeometry, &mut DrawingPaintEnv<'_>)>;
/// Hit-test against exactly what paint() drew. `None` for a miss.
pub type DrawingHitTestFn = Rc<dyn Fn(ScreenPoint, &DrawingState, &DrawingGeometry, &DrawingEnv, f64) -> Option<DrawingHit>>;
/// Handle positions; defaults to the mapped anchors.
pub type DrawingHandlesFn = Rc<dyn Fn(&DrawingState, &DrawingGeometry, &DrawingEnv) -> Vec<ScreenPoint>>;
/// Adjust a dragged or drafted anchor.
pub type DrawingConstrainFn = Rc<dyn Fn(&DrawingConstrainInput<'_>) -> ShapePoint>;
/// Validate and normalise untrusted props.
pub type DrawingValidatePropsFn = Rc<dyn Fn(&DrawingProps) -> Vec<DrawingPropIssue>>;
/// Accessible description.
pub type DrawingDescribeFn = Rc<dyn Fn(&DrawingState, &DrawingEnv) -> String>;

/// A drawing tool. The registry's `RegisteredDrawingTool` is this type: the
/// props are always erased.
#[derive(Clone)]
pub struct DrawingToolDefinition {
    /// Unique id: `[a-z][a-z0-9_]*`. Stored in snapshots, so never rename a published id.
    pub id: String,
    /// Sidebar/tooltip/objects-tree title (English default; translated through t()).
    pub title: String,
    /// Inline SVG markup for an 18px icon; sanitised by the registry.
    pub icon: String,
    pub group: Option<DrawingToolGroup>,
    /// Other names accepted by createShape (TradingView names such as `extended`).
    pub aliases: Vec<String>,
    pub anchors: DrawingAnchorSpec,
    /// Property schema; its defaults seed new drawings and the settings dialog.
    pub props: DrawingPropSchema,
    /// Whether the tool carries user text (enables inline editing on double-click).
    pub text: bool,
    /// Paint one drawing. Called inside a save()/restore() pair.
    pub paint: DrawingPaintFn,
    /// Hit-test against exactly what paint() drew. Return `None` for a miss.
    pub hit_test: DrawingHitTestFn,
    /// Handle positions; defaults to the mapped anchors. Painted only when hovered or selected.
    pub handles: Option<DrawingHandlesFn>,
    /// Adjust a dragged or drafted anchor (angle snapping, horizontal locks).
    pub constrain: Option<DrawingConstrainFn>,
    /// Validate and normalise untrusted props from createShape/load (return path errors).
    pub validate_props: Option<DrawingValidatePropsFn>,
    /// Accessible description for the objects tree and live-region announcements.
    pub describe: Option<DrawingDescribeFn>,
}

impl std::fmt::Debug for DrawingToolDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrawingToolDefinition")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("group", &self.group)
            .field("aliases", &self.aliases)
            .field("anchors", &self.anchors)
            .field("props", &self.props)
            .field("text", &self.text)
            .finish_non_exhaustive()
    }
}

impl DrawingToolDefinition {
    /// Paint one drawing (see [`DrawingToolDefinition::paint`]).
    pub fn paint(&self, ctx: &mut Canvas<'_>, drawing: &DrawingState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
        (self.paint)(ctx, drawing, geometry, env)
    }

    /// Hit-test one drawing (see [`DrawingToolDefinition::hit_test`]).
    pub fn hit_test(
        &self,
        point: ScreenPoint,
        drawing: &DrawingState,
        geometry: &DrawingGeometry,
        env: &DrawingEnv,
        tolerance_px: f64,
    ) -> Option<DrawingHit> {
        (self.hit_test)(point, drawing, geometry, env, tolerance_px)
    }

    /// The handles to paint: the tool's own, else the mapped anchors.
    pub fn handles_or_anchors(&self, drawing: &DrawingState, geometry: &DrawingGeometry, env: &DrawingEnv) -> Vec<Option<ScreenPoint>> {
        match &self.handles {
            Some(handles) => handles(drawing, geometry, env).into_iter().map(Some).collect(),
            None => geometry.anchors.clone(),
        }
    }
}

string_enum! {
    /// Built-in tool ids, closed so createShape can reject unknown kinds with this list.
    BuiltinDrawingToolId {
        TrendLine = "trend_line",
        HorizontalLine = "horizontal_line",
        VerticalLine = "vertical_line",
        Ray = "ray",
        ExtendedLine = "extended_line",
        Measure = "measure",
        FibRetracement = "fib_retracement",
        Rectangle = "rectangle",
        Text = "text",
    }
}

/// The anchor count a spec requires before a draft can be committed.
pub fn min_anchors(spec: DrawingAnchorSpec) -> usize {
    match spec {
        DrawingAnchorSpec::Count(n) => n,
        DrawingAnchorSpec::Path { min, .. } => min,
    }
}

/// Whether a draft with `count` anchors must stop collecting points.
pub fn anchors_complete(spec: DrawingAnchorSpec, count: usize) -> bool {
    match spec {
        DrawingAnchorSpec::Count(n) => count >= n,
        DrawingAnchorSpec::Path { max, .. } => max.is_some_and(|max| count >= max),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_specs_count_like_the_typescript() {
        assert_eq!(min_anchors(DrawingAnchorSpec::Count(2)), 2);
        let path = DrawingAnchorSpec::Path { min: 3, max: Some(5), finish: DrawingAnchorFinish::Either };
        assert_eq!(min_anchors(path), 3);
        assert!(!anchors_complete(path, 4) && anchors_complete(path, 5));
        let open = DrawingAnchorSpec::Path { min: 2, max: None, finish: DrawingAnchorFinish::Enter };
        assert!(!anchors_complete(open, 1000), "a path without max never completes on its own");
        assert!(anchors_complete(DrawingAnchorSpec::Count(1), 1));
    }

    #[test]
    fn literals_round_trip() {
        assert_eq!(DrawingCursor::NsResize.as_str(), "ns-resize");
        assert_eq!(DrawingAnchorFinish::parse("double-click"), Some(DrawingAnchorFinish::DoubleClick));
        assert_eq!(serde_json::to_string(&DrawingToolGroup::Fibonacci).unwrap(), "\"fibonacci\"");
        assert_eq!(DrawingHit::Body { cursor: None }.kind(), "body");
    }
}
