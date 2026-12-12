//! Port of raze-charts `src/engine/interaction/types.ts`.
//!
//! Contracts shared by the gesture coordinator (`../gestures.rs`) and the
//! interaction handlers registered in `./handlers.rs`.
//!
//! The TypeScript `GestureHost` (the renderer state the interaction layer
//! reads and writes) is [`crate::chart::Chart`]: its `renderer` holds the
//! plot box, the hover state and the painted hit lists, its stores and
//! context are fields beside it.
//!
//! There is no DOM: the host (a GPUI window) hands in plain pointer, wheel
//! and key events, in the chart element's CSS pixels.

use crate::chart::Chart;
use crate::drawings::types::DrawingCursor;

/// `mouse`, `pen` or `touch` (`PointerEvent.pointerType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerType {
    #[default]
    Mouse,
    Pen,
    Touch,
}

impl PointerType {
    /// The DOM name.
    pub fn as_str(self) -> &'static str {
        match self {
            PointerType::Mouse => "mouse",
            PointerType::Pen => "pen",
            PointerType::Touch => "touch",
        }
    }
}

/// One pointer sample (DOM `PointerEvent`), in the chart element's CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointerEvent {
    pub x: f64,
    pub y: f64,
    /// Identifies one contact while it is down (one per finger for touch).
    pub pointer_id: i64,
    pub pointer_type: PointerType,
    /// The button that changed (`MouseEvent.button`: 0 primary, 1 middle, 2 secondary).
    pub button: i32,
    /// The buttons held (`MouseEvent.buttons` bit mask: 1 primary, 2 secondary, 4 middle).
    pub buttons: u32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// `WheelEvent.deltaMode`: 0 pixels, 1 lines, 2 pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeltaMode {
    #[default]
    Pixel,
    Line,
    Page,
}

/// One wheel sample (DOM `WheelEvent`), in the chart element's CSS pixels.
/// A trackpad pinch arrives as a ctrl wheel, as browsers send it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WheelEvent {
    pub x: f64,
    pub y: f64,
    pub delta_x: f64,
    pub delta_y: f64,
    pub delta_mode: DeltaMode,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// One key press (DOM `KeyboardEvent`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyEvent {
    /// DOM key names: `"ArrowLeft"`, `"Escape"`, `"Delete"`, `"Backspace"`,
    /// `"Enter"`, `"z"`, `"+"`, ...
    pub key: String,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl KeyEvent {
    /// A key press without modifiers.
    pub fn key(key: &str) -> KeyEvent {
        KeyEvent { key: key.to_string(), ..Default::default() }
    }
}

/// The CSS cursor the chart wants over the pointer (`canvas.style.cursor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Cursor {
    #[default]
    Default,
    Pointer,
    Move,
    Grab,
    Text,
    Crosshair,
    EwResize,
    NsResize,
    NwseResize,
    NeswResize,
}

impl Cursor {
    /// The CSS cursor name.
    pub fn as_str(self) -> &'static str {
        match self {
            Cursor::Default => "default",
            Cursor::Pointer => "pointer",
            Cursor::Move => "move",
            Cursor::Grab => "grab",
            Cursor::Text => "text",
            Cursor::Crosshair => "crosshair",
            Cursor::EwResize => "ew-resize",
            Cursor::NsResize => "ns-resize",
            Cursor::NwseResize => "nwse-resize",
            Cursor::NeswResize => "nesw-resize",
        }
    }
}

impl From<DrawingCursor> for Cursor {
    fn from(cursor: DrawingCursor) -> Cursor {
        match cursor {
            DrawingCursor::Pointer => Cursor::Pointer,
            DrawingCursor::Move => Cursor::Move,
            DrawingCursor::Grab => Cursor::Grab,
            DrawingCursor::Text => Cursor::Text,
            DrawingCursor::Crosshair => Cursor::Crosshair,
            DrawingCursor::EwResize => Cursor::EwResize,
            DrawingCursor::NsResize => Cursor::NsResize,
            DrawingCursor::NwseResize => Cursor::NwseResize,
            DrawingCursor::NeswResize => Cursor::NeswResize,
        }
    }
}

/// Where a canvas point falls relative to the main pane and its axes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointerZone {
    /// Right of the plot and above the bottom of the main pane.
    pub in_price_axis: bool,
    /// At or below the content bottom and left of the price axis.
    pub in_time_axis: bool,
    /// Left of the price axis and vertically inside the main pane.
    pub in_plot: bool,
    /// Top edge of the time axis (below any volume or study sub-panes).
    pub content_bottom: f64,
}

/// One pointer, wheel or double-click sample in canvas CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointerInput {
    pub x: f64,
    pub y: f64,
    /// `mouse`, `pen` or `touch`; `mouse` for wheel and double-click input.
    pub pointer_type: PointerType,
    pub zone: PointerZone,
}

/// A gesture claimed by a handler on pointer down. The coordinator routes
/// every later move to it, commits on the final pointer up and cancels it on
/// pointer cancel, on Escape, or when a second contact turns the gesture into
/// a pinch. After a cancel, moves are ignored until every pointer is up.
pub trait DragSession {
    /// Stable name for diagnostics and tests (`pan`, `shape`, `priceScale`, ...).
    fn kind(&self) -> &'static str;
    fn move_to(&mut self, chart: &mut Chart, x: f64, y: f64);
    /// The gesture ended normally.
    fn commit(&mut self, _chart: &mut Chart) {}
    /// Roll every partial change back so no lifecycle is left half-applied.
    /// Return false when the gesture had not changed anything yet (a press that
    /// never left the drag slop): Escape then keeps its normal meaning instead
    /// of being consumed as a cancelled drag.
    fn cancel(&mut self, _chart: &mut Chart) -> bool {
        true
    }
}

/// What a handler's `pointer_down` returns: the TypeScript's
/// `DragSession | boolean | void`.
pub enum PointerDownResult {
    /// Not this handler's press (`undefined` / `false`): the next one runs.
    Unhandled,
    /// Consumed without a drag (`true`).
    Handled,
    /// Consumed, and the session owns the drag.
    Session(Box<dyn DragSession>),
}

impl PointerDownResult {
    /// The TypeScript's truthiness: whether the press was consumed.
    pub fn handled(&self) -> bool {
        !matches!(self, PointerDownResult::Unhandled)
    }
}

impl std::fmt::Debug for PointerDownResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PointerDownResult::Unhandled => f.write_str("Unhandled"),
            PointerDownResult::Handled => f.write_str("Handled"),
            PointerDownResult::Session(session) => write!(f, "Session({})", session.kind()),
        }
    }
}

/// An interaction handler. Handlers run in ascending `priority`; the first
/// one that returns a truthy value consumes the event. Every hook is optional.
///
/// Built-in priorities: drawing draft 100, trading lines 200, drawing
/// selection/drag 300, price axis 400, time axis 500, viewport 1000.
///
/// The DOM event a TypeScript hook received is gone: `preventDefault()` is
/// the returned `true`, and the wheel hook reads the [`WheelEvent`].
#[derive(Clone, Copy)]
pub struct InteractionHandler {
    /// Unique id; duplicates are rejected when the coordinator loads.
    pub id: &'static str,
    pub priority: i32,
    /// Primary-button or touch press after hover hit-testing. Return a session to own the drag.
    pub pointer_down: Option<fn(&mut Chart, &PointerInput) -> PointerDownResult>,
    /// Mouse hover without a drag. Return a cursor to override the built-in cursor.
    pub cursor: Option<fn(&mut Chart, &PointerInput) -> Option<Cursor>>,
    pub dbl_click: Option<fn(&mut Chart, &PointerInput) -> bool>,
    pub wheel: Option<fn(&mut Chart, &PointerInput, &WheelEvent) -> bool>,
    /// Key press while the chart itself has focus.
    pub key_down: Option<fn(&mut Chart, &KeyEvent) -> bool>,
}

impl InteractionHandler {
    /// A handler with no hooks yet.
    pub const fn new(id: &'static str, priority: i32) -> InteractionHandler {
        InteractionHandler { id, priority, pointer_down: None, cursor: None, dbl_click: None, wheel: None, key_down: None }
    }
}

impl std::fmt::Debug for InteractionHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InteractionHandler").field("id", &self.id).field("priority", &self.priority).finish_non_exhaustive()
    }
}
