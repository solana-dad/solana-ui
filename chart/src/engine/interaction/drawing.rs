//! Port of raze-charts `src/engine/interaction/drawing.ts`.
//!
//! Drawing interactions: placing a new drawing point by point with the active
//! tool (the text tool opens the inline editor), and selecting, dragging,
//! re-editing, cancelling and deleting existing drawings.
//!
//! A drag on an anchor moves that anchor; a drag on the body or a label moves
//! every anchor by the same whole-bar and price delta. Movement inside the
//! drag slop (3 px mouse, 6 px touch) is a click: it fires `click`, leaves the
//! points untouched and adds no undo entry. A drag fires `move` at most once
//! per frame and commits one `points_changed` and one undo entry.
//!
//! The inline text editor is the host's: the gesture controller holds what
//! to edit ([`TextEdit`]), the host shows an editor for it (Enter commits,
//! Shift+Enter adds a line, Escape cancels, focus loss commits; keys typed in
//! it never reach the chart) and calls [`commit_text_edit`] or
//! [`cancel_text_edit`]. The TypeScript opened its editor on a timer after
//! the press (so the browser's focus change did not commit it); here it is
//! state from the press on. Announcements are dropped.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::canvas::Rect;
use crate::chart::Chart;
use crate::core::context::{ChartEvent, DrawingTool};
use crate::core::shape_store::{ShapeCreateInput, ShapeProperties, StoredShape};
use crate::core::theme::DEFAULT_DRAWING_COLOR;
use crate::data::time_index::TimeIndex;
use crate::drawings::registry::drawing_tool_defaults;
use crate::drawings::tools::text::TEXT_PAD;
use crate::drawings::types::DrawingHit;
use crate::engine::paint::shapes::{needed_points, point_xy};
use crate::engine::paint::view::{DraftShape, ScreenPoint};
use crate::engine::plot_scale::{bar_spacing, from_display, to_display};
use crate::studies::js;
use crate::types::ShapePoint;
use crate::util::format::js_round;
use crate::util::resolution::resolution_to_ms;

use super::coords::time_price_at;
use super::hit_test::hovered_shape_part;
use super::types::{DragSession, InteractionHandler, KeyEvent, PointerDownResult, PointerInput, PointerType};

/// A double-click this soon after placing a draft point belongs to the drafting clicks.
const DRAFT_DBLCLICK_MS: u64 = 600;

/// Accessible name of the inline editor (`drawing.text.editor`).
pub const TEXT_EDITOR_LABEL: &str = "Drawing text";
/// Placeholder of the inline editor (`drawing.text.placeholder`).
pub const TEXT_EDITOR_PLACEHOLDER: &str = "Text";
/// The editor's `line-height`.
pub const TEXT_EDITOR_LINE_HEIGHT: f64 = 1.3;

/// What a committed edit does.
#[derive(Debug, Clone, PartialEq)]
enum TextEditDone {
    /// Place a new text drawing at these points, then hand the tool back.
    Create { points: Vec<ShapePoint> },
    /// Change an existing drawing's text (one undo step).
    Edit { id: String },
}

/// The inline text editor the host shows over the chart.
#[derive(Debug, Clone, PartialEq)]
pub struct TextEdit {
    /// The drawing whose text is re-edited; `None` while placing a new text drawing.
    pub shape_id: Option<String>,
    /// Left edge of the text, canvas CSS px (the painted label's text start).
    pub x: f64,
    /// Top of the first line of text, canvas CSS px.
    pub y: f64,
    /// The text: the initial value, which the host may keep in sync while
    /// the user types (an editor replaced by another one commits this).
    pub text: String,
    /// CSS px.
    pub font_size: f64,
    pub font_family: String,
    done: TextEditDone,
}

impl TextEdit {
    /// The editor box (`textarea` with a 1 px border and 2 px / 5 px padding)
    /// for `width` CSS px of text inside a chart `parent_width` wide (`None`
    /// when unknown): its text starts at (`x`, `y`) like the painted label,
    /// kept 4 px inside the chart.
    pub fn editor_rect(&self, width: f64, parent_width: Option<f64>) -> Rect {
        let lines = self.text.split('\n').count().max(1) as f64;
        let w = width + 2. * (1. + 5.);
        let h = lines * self.font_size * TEXT_EDITOR_LINE_HEIGHT + 2. * (1. + 2.);
        let right = parent_width.filter(|pw| *pw != 0.).unwrap_or(f64::INFINITY) - w - 4.;
        Rect { x: 4_f64.max((self.x - 6.).min(right)), y: 0_f64.max(self.y - 3.), w, h }
    }
}

/// Teardown: drop a scheduled text editor and discard an open one without
/// creating, changing or resetting anything, so a chart destroyed mid-edit
/// never writes into its torn-down stores or calls back into the widget.
pub fn cancel_text_editing(h: &mut Chart) {
    h.gestures.text_edit = None;
}

/// The editor committed `text` (Enter, or focus moved away).
pub fn commit_text_edit(h: &mut Chart, text: &str) {
    finish_text_edit(h, Some(text));
}

/// The editor was cancelled (Escape): the edit is discarded.
pub fn cancel_text_edit(h: &mut Chart) {
    finish_text_edit(h, None);
}

fn finish_text_edit(h: &mut Chart, text: Option<&str>) {
    // cancel_text_editing (teardown) removed the session: drop the result.
    let Some(edit) = h.gestures.text_edit.take() else { return };
    match edit.done {
        TextEditDone::Create { points } => {
            if let Some(text) = text.filter(|text| !js::trim(text).is_empty()) {
                create(h, DrawingTool::Text, &points, text);
            }
            reset_tool(h);
        }
        TextEditDone::Edit { id } => {
            let Some(text) = text else { return h.request_paint() };
            let unchanged = h.shapes.get(&id).is_none_or(|shape| js::trim(text).is_empty() || text == shape.text);
            if !unchanged {
                let before = h.shapes.capture(&id);
                if let Some(shape) = h.shapes.get_mut(&id) {
                    shape.text = text.to_string();
                }
                h.shapes.commit_update(&mut h.context, &mut h.commands, &id, before);
            }
        }
    }
    h.request_paint();
}

/// Places draft points while a drawing tool is armed; Escape cancels everything.
fn draft_pointer_down(h: &mut Chart, input: &PointerInput) -> PointerDownResult {
    let PointerInput { x, y, zone, .. } = *input;
    let tool = h.context.drawing_tool;
    if tool == DrawingTool::Cursor || !zone.in_plot || zone.in_price_axis || zone.in_time_axis {
        return PointerDownResult::Unhandled;
    }
    if tool != DrawingTool::Text {
        h.gestures.last_draft_point_at = Some(Instant::now());
    }
    let tp = time_price_at(h, x, y);
    let point = ShapePoint { time: tp.unix_time, price: Some(tp.price) };
    let draft = match h.renderer.draft.take() {
        Some(mut draft) if draft.tool == tool => {
            draft.points.push(point);
            draft
        }
        _ => DraftShape { tool, points: vec![point] },
    };
    let complete = draft.points.len() >= needed_points(tool.as_str());
    h.renderer.draft = Some(draft);
    if complete {
        finish_draft(h, x, y);
    }
    h.request_paint();
    PointerDownResult::Handled
}

fn draft_dbl_click(h: &mut Chart, input: &PointerInput) -> bool {
    let zone = input.zone;
    // Rapid clicks that place anchors must not refit the chart.
    if !zone.in_plot || zone.in_price_axis || zone.in_time_axis {
        return false;
    }
    let recent = h
        .gestures
        .last_draft_point_at
        .is_some_and(|at| at.elapsed() < Duration::from_millis(DRAFT_DBLCLICK_MS));
    h.gestures.last_draft_point_at = None;
    h.context.drawing_tool != DrawingTool::Cursor || recent
}

fn draft_key_down(h: &mut Chart, e: &KeyEvent) -> bool {
    if e.key != "Escape" {
        return false;
    }
    h.renderer.draft = None;
    h.context.drawing_tool = DrawingTool::Cursor;
    h.context.selected_shape_id = None;
    h.context.selected_trading_line_id = None;
    h.tool_done(DrawingTool::Cursor);
    h.request_paint();
    true
}

pub const DRAWING_DRAFT_HANDLER: InteractionHandler = InteractionHandler {
    pointer_down: Some(draft_pointer_down),
    dbl_click: Some(draft_dbl_click),
    key_down: Some(draft_key_down),
    ..InteractionHandler::new("drawing-draft", 100)
};

/// Back to the cursor once a drawing is placed, unless stay-in-drawing-mode is on.
fn reset_tool(h: &mut Chart) {
    if h.context.stay_in_drawing_mode {
        return;
    }
    h.context.drawing_tool = DrawingTool::Cursor;
    h.tool_done(DrawingTool::Cursor);
}

/// Create the drawing a finished draft describes and select it.
fn create(h: &mut Chart, tool: DrawingTool, points: &[ShapePoint], text: &str) {
    // The draft preview paints with the tool's schema defaults and the theme's
    // drawingDefault; the committed drawing keeps exactly that look. Text
    // keeps the theme label colour (>= 4.5:1 on its backdrop), as API text does.
    let defaults = drawing_tool_defaults(tool.as_str());
    let number_or = |key: &str, fallback: f64| defaults.get(key).and_then(Value::as_f64).unwrap_or(fallback);
    let mut overrides = ShapeProperties::new();
    if tool != DrawingTool::Text {
        let color = h.context.theme.drawing_default.clone().unwrap_or_else(|| DEFAULT_DRAWING_COLOR.to_string());
        overrides.insert("linecolor".into(), Value::String(color));
    }
    overrides.insert("linewidth".into(), Value::from(number_or("linewidth", 1.)));
    overrides.insert("linestyle".into(), Value::from(number_or("linestyle", 0.)));
    overrides.insert("showPrice".into(), Value::Bool(tool == DrawingTool::HorizontalLine));
    let options = ShapeCreateInput {
        shape: Some(tool.as_str().to_string()),
        text: Some(text.to_string()),
        lock: Some(false),
        overrides: Some(overrides),
        ..Default::default()
    };
    // A rejected drawing is warned about by the store; the TypeScript's
    // promise rejection went unhandled.
    if let Ok(id) = h.shapes.create_points(&mut h.context, &mut h.commands, points, &options) {
        h.context.selected_shape_id = Some(id);
        h.request_paint();
    }
}

fn finish_draft(h: &mut Chart, x: f64, y: f64) {
    let Some(DraftShape { tool, points }) = h.renderer.draft.take() else { return };
    if tool == DrawingTool::Text {
        let anchor = points.first().and_then(|point| point_xy(&h.finance_view(), point)).unwrap_or(ScreenPoint { x, y });
        edit_text(h, anchor, String::new(), text_font_size(None), TextEditDone::Create { points });
    } else {
        if tool != DrawingTool::Measure {
            create(h, tool, &points, "");
        }
        reset_tool(h);
    }
    h.request_paint();
}

/// The painted font size of a text drawing (the text tool's schema default when unset).
fn text_font_size(size: Option<&Value>) -> f64 {
    let value = match size.and_then(Value::as_f64).filter(|size| size.is_finite()) {
        Some(size) => size,
        None => drawing_tool_defaults("text").get("fontsize").and_then(Value::as_f64).unwrap_or(14.),
    };
    value.clamp(6., 200.)
}

/// Open the inline editor over the chart at a text drawing's anchor (its
/// label box's top-left corner); `done` says what the committed text does.
fn edit_text(h: &mut Chart, at: ScreenPoint, value: String, font_size: f64, done: TextEditDone) {
    // Opening first commits an editor already open in this overlay.
    if let Some(open) = h.gestures.text_edit.as_ref().map(|edit| edit.text.clone()) {
        commit_text_edit(h, &open);
    }
    let shape_id = match &done {
        TextEditDone::Edit { id } => Some(id.clone()),
        TextEditDone::Create { .. } => None,
    };
    h.gestures.text_edit = Some(TextEdit {
        shape_id,
        // `at` is the top-left corner of the painted label box; its text starts TEXT_PAD inside it.
        x: at.x + TEXT_PAD,
        y: at.y + TEXT_PAD,
        text: value,
        font_size,
        font_family: h.context.font_family.clone(),
        done,
    });
}

/// Re-edit a drawing's text in place: one undo entry and `properties_changed`.
fn edit_shape_text(h: &mut Chart, shape: &StoredShape) {
    let Some(first) = shape.points.first() else { return };
    let at = point_xy(&h.finance_view(), first);
    if let Some(at) = at {
        let size = text_font_size(shape.overrides.get("fontsize"));
        edit_text(h, at, shape.text.clone(), size, TextEditDone::Edit { id: shape.id.clone() });
    }
}

/// Selects the hovered drawing and drags its anchor or body; Delete removes the selection.
fn edit_pointer_down(h: &mut Chart, input: &PointerInput) -> PointerDownResult {
    let (Some(id), Some(part)) = (h.renderer.hover_shape_id.clone(), hovered_shape_part(h)) else {
        return PointerDownResult::Unhandled;
    };
    h.context.selected_shape_id = Some(id.clone());
    h.context.selected_trading_line_id = None;
    h.request_paint();
    let slop = if input.pointer_type == PointerType::Touch { 6. } else { 3. };
    PointerDownResult::Session(Box::new(shape_drag(h, id, part, input.x, input.y, slop)))
}

fn edit_dbl_click(h: &mut Chart, _input: &PointerInput) -> bool {
    let Some(id) = h.renderer.hover_shape_id.clone() else { return false };
    let Some(shape) = h.shapes.get(&id).cloned() else { return false };
    h.context.selected_shape_id = Some(id);
    let on_label = hovered_shape_part(h).is_some_and(|part| matches!(part, DrawingHit::Label { .. }));
    if shape.shape == "text" || (!shape.text.is_empty() && on_label) {
        edit_shape_text(h, &shape);
    }
    h.request_paint();
    true
}

fn edit_key_down(h: &mut Chart, e: &KeyEvent) -> bool {
    if e.key != "Delete" && e.key != "Backspace" {
        return false;
    }
    let Some(id) = h.context.selected_shape_id.clone() else { return false };
    h.shapes.remove(&mut h.context, &mut h.commands, &id);
    h.request_paint();
    true
}

pub const DRAWING_EDIT_HANDLER: InteractionHandler = InteractionHandler {
    pointer_down: Some(edit_pointer_down),
    dbl_click: Some(edit_dbl_click),
    key_down: Some(edit_key_down),
    ..InteractionHandler::new("drawing-edit", 300)
};

/// Drag of a drawing's anchor or body.
struct ShapeDrag {
    id: String,
    part: DrawingHit,
    x0: f64,
    y0: f64,
    slop: f64,
    before: Option<StoredShape>,
    dragging: bool,
    /// The animation frame a `move` event was last fired in (the
    /// TypeScript's `moveQueued`, reset by requestAnimationFrame).
    move_frame: Option<u64>,
}

fn shape_drag(h: &Chart, id: String, part: DrawingHit, x0: f64, y0: f64, slop: f64) -> ShapeDrag {
    let before = h.shapes.capture(&id);
    ShapeDrag { id, part, x0, y0, slop, before, dragging: false, move_frame: None }
}

impl ShapeDrag {
    fn fire_move(&mut self, h: &mut Chart) {
        let frame = h.gestures.frame;
        if self.move_frame == Some(frame) {
            return;
        }
        self.move_frame = Some(frame);
        h.context.emit(ChartEvent::Drawing { id: self.id.clone(), event: "move".into() });
    }
}

impl DragSession for ShapeDrag {
    fn kind(&self) -> &'static str {
        "shape"
    }

    fn move_to(&mut self, h: &mut Chart, x: f64, y: f64) {
        let Some(before) = &self.before else { return };
        let Some(kind) = h.shapes.get(&self.id).map(|shape| shape.shape.clone()) else { return };
        if !self.dragging && (x - self.x0).hypot(y - self.y0) <= self.slop {
            return;
        }
        self.dragging = true;
        let horizontal = kind == "horizontal_line";
        // A horizontal line is one price: it follows the pointer (and the magnet).
        let anchor = match self.part {
            DrawingHit::Anchor { index, .. } => Some(index),
            _ if horizontal => Some(0),
            _ => None,
        };
        if let Some(anchor) = anchor {
            if h.shapes.get(&self.id).is_none_or(|shape| shape.points.get(anchor).is_none()) {
                return;
            }
            let tp = time_price_at(h, x, y);
            if let Some(point) = h.shapes.get_mut(&self.id).and_then(|shape| shape.points.get_mut(anchor)) {
                point.price = Some(tp.price);
                if !horizontal {
                    point.time = tp.unix_time;
                }
            }
        } else {
            let points = move_body(h, &kind, &before.points, x - self.x0, y - self.y0);
            if let Some(shape) = h.shapes.get_mut(&self.id) {
                shape.points = points;
            }
        }
        h.request_paint();
        self.fire_move(h);
    }

    fn commit(&mut self, h: &mut Chart) {
        if self.dragging {
            h.shapes.commit_update(&mut h.context, &mut h.commands, &self.id, self.before.clone());
        } else {
            h.context.emit(ChartEvent::Drawing { id: self.id.clone(), event: "click".into() });
        }
    }

    fn cancel(&mut self, h: &mut Chart) -> bool {
        // Put the captured points back in place: no drawing_event, no undo entry.
        // A press still inside the slop moved nothing, so there is nothing to undo.
        let (true, Some(before)) = (self.dragging, &self.before) else { return false };
        let Some(shape) = h.shapes.get_mut(&self.id) else { return false };
        shape.points = before.points.clone();
        h.request_paint();
        true
    }
}

/// Every anchor shifted by the same bar delta (whole bars unless free placement) and display-price delta.
fn move_body(h: &Chart, shape: &str, start: &[ShapePoint], dx: f64, dy: f64) -> Vec<ShapePoint> {
    let s = h.plot_scale();
    let ctx = &h.context;
    let raw_bars = dx / bar_spacing(&s);
    let d_bars = if ctx.options.snap_drawings_to_bars == Some(false) { raw_bars } else { js_round(raw_bars) };
    let d_display = (-dy / s.plot_h) * (s.price_max - s.price_min);
    let time_index = TimeIndex::new(&ctx.bars, resolution_to_ms(&ctx.resolution));
    start
        .iter()
        .map(|point| {
            let mut next = *point;
            let index = if shape == "horizontal_line" { None } else { time_index.index_at(point.time * 1000.) };
            if let Some(time) = index.and_then(|index| time_index.time_at(index + d_bars)) {
                next.time = time / 1000.;
            }
            if let Some(price) = point.price {
                if shape != "vertical_line" {
                    next.price = Some(from_display(&s, to_display(&s, price) + d_display));
                }
            }
            next
        })
        .collect()
}
