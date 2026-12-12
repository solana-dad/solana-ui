//! Port of raze-charts `src/engine/paint/view.ts`.
//!
//! Shared view passed to every finance paint function. Built each frame by
//! the renderer so draw code never reaches into private fields.

use crate::core::context::{ChartContext, DrawingTool};
use crate::core::shape_store::{ShapeStore, StoredShape};
use crate::core::trading_store::{StoredTradingLine, TradingStore};
use crate::drawings::types::DrawingHit;
use crate::engine::layout::{SubPaneGeom, VolumePane};
use crate::engine::plot_scale::PlotScale;
use crate::studies::study_store::StudyStore;
use crate::types::{Bar, Mark, ShapePoint, TimescaleMark};

pub use crate::canvas::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Crosshair {
    pub x: f64,
    pub y: f64,
    pub active: bool,
}

/// Screen-space point in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScreenPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarkHit {
    pub mark: Mark,
    pub x: f64,
    pub y: f64,
    pub r: f64,
}

/// Hit target for a painted timescale-mark badge.
#[derive(Debug, Clone, PartialEq)]
pub struct TimescaleMarkHit {
    pub mark: TimescaleMark,
    pub x: f64,
    pub y: f64,
    pub r: f64,
}

/// What part of a drawing a hit names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeHitKind {
    Body,
    P0,
    P1,
}

impl ShapeHitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ShapeHitKind::Body => "body",
            ShapeHitKind::P0 => "p0",
            ShapeHitKind::P1 => "p1",
        }
    }
}

/// A drawing's exact hit test against what was painted: the point, the
/// tolerance in CSS px.
pub type ShapeHitTest = Box<dyn Fn(ScreenPoint, f64) -> Option<DrawingHit>>;

/// A painted drawing's hit target.
pub struct ShapeHit {
    pub shape: StoredShape,
    pub y: f64,
    pub hit: ShapeHitKind,
    /// Paint-order z of the drawing so hit-testing can walk topmost-first.
    /// `None` means "paint order".
    pub z: Option<f64>,
    /// Exact hit test against the geometry that was painted this frame.
    /// Consumers fall back to `y` proximity when a producer does not provide it.
    pub hit_test: Option<ShapeHitTest>,
}

impl std::fmt::Debug for ShapeHit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShapeHit")
            .field("shape", &self.shape.id)
            .field("y", &self.y)
            .field("hit", &self.hit)
            .field("z", &self.z)
            .field("hit_test", &self.hit_test.is_some())
            .finish()
    }
}

/// What part of a trading line a hit names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradingHitKind {
    Body,
    Cancel,
}

impl TradingHitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TradingHitKind::Body => "body",
            TradingHitKind::Cancel => "cancel",
        }
    }
}

/// A painted trading line's hit target.
#[derive(Debug, Clone)]
pub struct TradingHit {
    pub line: StoredTradingLine,
    pub y: f64,
    pub x1: f64,
    pub x2: f64,
    pub hit: TradingHitKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DraftShape {
    pub tool: DrawingTool,
    pub points: Vec<ShapePoint>,
}

/// What queued an axis tag; used for de-collision priority, hit-testing and a11y text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AxisTagSourceKind {
    Drawing,
    Trading,
    Study,
    Compare,
    Series,
    Crosshair,
    Custom,
}

impl AxisTagSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AxisTagSourceKind::Drawing => "drawing",
            AxisTagSourceKind::Trading => "trading",
            AxisTagSourceKind::Study => "study",
            AxisTagSourceKind::Compare => "compare",
            AxisTagSourceKind::Series => "series",
            AxisTagSourceKind::Crosshair => "crosshair",
            AxisTagSourceKind::Custom => "custom",
        }
    }
}

/// Default de-collision priority by source: higher-priority tags keep their
/// exact position and paint last. The crosshair tag always wins.
pub fn axis_tag_priority(kind: AxisTagSourceKind) -> f64 {
    match kind {
        AxisTagSourceKind::Custom => 0.,
        AxisTagSourceKind::Drawing => 10.,
        AxisTagSourceKind::Study => 20.,
        AxisTagSourceKind::Compare => 30.,
        AxisTagSourceKind::Trading => 40.,
        AxisTagSourceKind::Series => 50.,
        AxisTagSourceKind::Crosshair => 100.,
    }
}

/// Which axis a tag sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagAxis {
    Price,
    Time,
}

/// A band along an axis (CSS px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisBand {
    pub start: f64,
    pub end: f64,
}

/// What queued a tag.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisTagSource {
    pub kind: AxisTagSourceKind,
    pub id: Option<String>,
}

/// A label pill queued for the price or time axis during the frame. Painters
/// push tags instead of drawing into the axis gutter directly, because the
/// axis background is painted after them (the hidden horizontal-line price
/// tag bug). The axis-overlay pass de-collides and paints them after the axes.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisTag {
    pub axis: TagAxis,
    /// CSS px along the axis: y for the price axis, x for the time axis.
    pub coord: f64,
    pub text: String,
    pub background: String,
    pub color: String,
    pub bold: bool,
    /// Band the pill is clamped into (CSS px along the axis). Defaults to the main plot.
    pub clamp: Option<AxisBand>,
    /// De-collision priority; defaults to `axis_tag_priority(source.kind)`.
    pub priority: Option<f64>,
    pub source: AxisTagSource,
}

/// What every finance paint function reads: the scale, the chart's state and
/// stores, this frame's geometry, and the hit lists and axis tags the
/// painters fill. Built by `Chart::finance_view`, so draw code never reaches
/// into the renderer's private fields. The TypeScript view extends the plot
/// scale; here the scale is `scale`.
pub struct FinanceView<'a> {
    pub scale: PlotScale,
    pub context: &'a ChartContext,
    pub css_width: f64,
    pub css_height: f64,
    /// Device pixels per CSS pixel for bitmap-space snapping.
    pub dpr: f64,
    pub price_axis_w: f64,
    /// The study panes; `draw_sub_panes` writes each pane's value range.
    pub sub_panes: &'a mut Vec<SubPaneGeom>,
    pub volume_pane: Option<VolumePane>,
    pub series_bars: &'a [Bar],
    pub studies: &'a StudyStore,
    pub shapes: &'a ShapeStore,
    pub trading: &'a TradingStore,
    /// The renderer's hit lists: cleared before the main paint, filled by the
    /// painters, read by the interaction layer until the next frame.
    pub mark_screen: &'a mut Vec<MarkHit>,
    pub shape_screen: &'a mut Vec<ShapeHit>,
    pub trading_screen: &'a mut Vec<TradingHit>,
    pub timescale_mark_screen: &'a mut Vec<TimescaleMarkHit>,
    pub crosshair: Crosshair,
    pub hover_mark: Option<Mark>,
    pub hover_timescale_mark: Option<TimescaleMark>,
    /// Handles paint only for the hovered or selected drawing.
    pub hover_shape_id: Option<String>,
    pub draft: Option<DraftShape>,
    pub selected_shape_id: Option<String>,
    pub selected_trading_line_id: Option<String>,
    pub font_family: String,
    /// Axis tags queued this frame (drawings, trading, studies), painted by
    /// the axis-overlay pass.
    pub axis_tags: Vec<AxisTag>,
    /// The reserved price-axis × time-axis corner cell, the only place the
    /// timezone/countdown chrome may paint, so it never overprints ticks.
    pub axis_chrome_rect: Rect,
}
