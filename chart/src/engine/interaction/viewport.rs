//! Port of raze-charts `src/engine/interaction/viewport.ts`.
//!
//! Viewport navigation: drag to pan, wheel to zoom around the pointer,
//! double-click to reset scaling, and F / + / - / arrow keys. Every write goes
//! through `./limits.rs`, so pan bounds and zoom limits are the same for each.
//!
//! The screen-reader announcements ("Zoomed in.", "Start of the data.", ...)
//! are dropped.

use crate::chart::Chart;
use crate::core::context::{IndexRange, ScaleChangeReason, ScaleModePatch, ViewportChangeReason};
use crate::engine::plot_scale::bar_spacing;

use super::limits::{apply_range, zoom_span};
use super::types::{DragSession, InteractionHandler, KeyEvent, PointerDownResult, PointerInput, WheelEvent};
use super::wheel::wheel_zoom_factor;

/// Zoom by `factor` (> 1 zooms out) keeping the bar under plot fraction `fx`
/// (0 = left edge, 1 = right edge) at the same screen position. `reason` is
/// `Zoom`, `Keyboard` or `Pinch`; `start` defaults to the current range.
pub fn zoom_around(h: &mut Chart, fx: f64, factor: f64, reason: ViewportChangeReason, start: Option<IndexRange>) {
    let IndexRange { from, to } = start.unwrap_or(h.context.visible_range);
    let span = to - from;
    if span.is_nan() || span <= 0. {
        return;
    }
    let next = zoom_span(h, span, factor);
    let left = from + fx * (span - next);
    apply_range(h, IndexRange { from: left, to: left + next }, reason, start);
}

/// Drag to pan: the range follows the pointer by whole plot pixels per bar.
struct PanSession {
    x: f64,
    start: IndexRange,
}

impl DragSession for PanSession {
    fn kind(&self) -> &'static str {
        "pan"
    }

    fn move_to(&mut self, h: &mut Chart, move_x: f64, _y: f64) {
        let dx_bars = (move_x - self.x) / bar_spacing(&h.plot_scale());
        let start = self.start;
        apply_range(h, IndexRange { from: start.from - dx_bars, to: start.to - dx_bars }, ViewportChangeReason::Pan, Some(start));
    }

    fn cancel(&mut self, h: &mut Chart) -> bool {
        apply_range(h, self.start, ViewportChangeReason::Cancel, None)
    }
}

/// Lowest-priority fallback: a press that nothing else claimed clears the selection and pans.
fn pointer_down(h: &mut Chart, input: &PointerInput) -> PointerDownResult {
    let PointerInput { x, y, .. } = *input;
    let ctx = &mut h.context;
    ctx.selected_shape_id = None;
    ctx.selected_trading_line_id = None;
    let r = &h.renderer;
    if x > r.plot_l + r.plot_w || y > r.plot_t + r.plot_h {
        return PointerDownResult::Handled;
    }
    let start = h.context.visible_range;
    PointerDownResult::Session(Box::new(PanSession { x, start }))
}

fn wheel(h: &mut Chart, input: &PointerInput, e: &WheelEvent) -> bool {
    // A purely horizontal trackpad gesture belongs to the surrounding page;
    // treating deltaY === 0 as zoom-in made sideways scrolling unexpectedly
    // consume and magnify the chart.
    if e.delta_y == 0. {
        return false;
    }
    let fx = (input.x - h.renderer.plot_l) / h.renderer.plot_w;
    let factor = wheel_zoom_factor(e, h.renderer.plot_h);
    zoom_around(h, fx, factor, ViewportChangeReason::Zoom, None);
    true
}

fn dbl_click(h: &mut Chart, input: &PointerInput) -> bool {
    h.context.set_scale_mode(ScaleModePatch { auto_scale: Some(true), ..Default::default() }, ScaleChangeReason::AxisReset);
    if !input.zone.in_price_axis {
        h.fit_content();
    } else {
        h.request_paint();
    }
    true
}

fn key_down(h: &mut Chart, e: &KeyEvent) -> bool {
    let IndexRange { from, to } = h.context.visible_range;
    let span = to - from;
    match e.key.as_str() {
        "f" | "F" => {
            h.fit_content();
        }
        "+" | "=" | "-" | "_" => {
            let zoom_in = e.key == "+" || e.key == "=";
            zoom_around(h, 1., if zoom_in { 1. / 1.15 } else { 1.15 }, ViewportChangeReason::Keyboard, None);
        }
        "ArrowLeft" | "ArrowRight" => {
            let left = e.key == "ArrowLeft";
            let shift = span * 0.08 * if left { -1. } else { 1. };
            apply_range(h, IndexRange { from: from + shift, to: to + shift }, ViewportChangeReason::Keyboard, None);
        }
        _ => return false,
    }
    h.request_paint();
    true
}

pub const VIEWPORT_HANDLER: InteractionHandler = InteractionHandler {
    pointer_down: Some(pointer_down),
    wheel: Some(wheel),
    dbl_click: Some(dbl_click),
    key_down: Some(key_down),
    ..InteractionHandler::new("viewport", 1000)
};
