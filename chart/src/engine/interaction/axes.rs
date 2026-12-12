//! Port of raze-charts `src/engine/interaction/axes.ts`.
//!
//! Axis drags: vertical drag on the price axis stretches the price range around
//! its centre; horizontal drag on the time axis stretches the bar span with the
//! same zoom limits as the wheel (`./limits.rs`).

use crate::chart::Chart;
use crate::core::context::{IndexRange, PriceRange, ScaleChangeReason, ScaleModePatch, ScaleState, ViewportChangeReason};
use crate::engine::plot_scale::from_display;

use super::limits::{apply_range, zoom_span};
use super::types::{DragSession, InteractionHandler, PointerDownResult, PointerInput};

/// Drag on the price axis: stretch the displayed price window around its centre.
struct PriceScaleSession {
    start_y: f64,
    start_min: f64,
    start_max: f64,
    previous: ScaleState,
}

impl DragSession for PriceScaleSession {
    fn kind(&self) -> &'static str {
        "priceScale"
    }

    fn move_to(&mut self, h: &mut Chart, _x: f64, y: f64) {
        let factor = 20_f64.min(0.05_f64.max(1. + (y - self.start_y) / (h.renderer.plot_h * 0.5)));
        let center = (self.start_min + self.start_max) / 2.;
        let half = ((self.start_max - self.start_min) / 2.) * factor;
        let scale = h.plot_scale();
        let range = PriceRange { min: from_display(&scale, center - half), max: from_display(&scale, center + half) };
        h.context.set_scale_mode(ScaleModePatch { price_range: Some(Some(range)), ..Default::default() }, ScaleChangeReason::AxisDrag);
    }

    fn cancel(&mut self, h: &mut Chart) -> bool {
        let previous = self.previous;
        let patch = if previous.auto_scale {
            ScaleModePatch { auto_scale: Some(true), ..Default::default() }
        } else {
            ScaleModePatch { auto_scale: Some(false), price_range: Some(previous.price_range), ..Default::default() }
        };
        h.context.set_scale_mode(patch, ScaleChangeReason::Cancel);
        true
    }
}

fn price_axis_pointer_down(h: &mut Chart, input: &PointerInput) -> PointerDownResult {
    if !input.zone.in_price_axis {
        return PointerDownResult::Unhandled;
    }
    let start_y = input.y;
    let start_min = h.renderer.price_min;
    let start_max = h.renderer.price_max;
    let previous = h.context.scale_state();
    let s = h.plot_scale();
    let range = PriceRange { min: from_display(&s, start_min), max: from_display(&s, start_max) };
    h.context.set_scale_mode(ScaleModePatch { price_range: Some(Some(range)), ..Default::default() }, ScaleChangeReason::AxisDrag);
    PointerDownResult::Session(Box::new(PriceScaleSession { start_y, start_min, start_max, previous }))
}

pub const PRICE_AXIS_HANDLER: InteractionHandler =
    InteractionHandler { pointer_down: Some(price_axis_pointer_down), ..InteractionHandler::new("price-axis", 400) };

/// Drag on the time axis: stretch the bar span, keeping the right edge.
struct TimeScaleSession {
    start_x: f64,
    start: IndexRange,
}

impl DragSession for TimeScaleSession {
    fn kind(&self) -> &'static str {
        "timeScale"
    }

    fn move_to(&mut self, h: &mut Chart, x: f64, _y: f64) {
        let factor = 20_f64.min(0.05_f64.max(1. - (x - self.start_x) / (h.renderer.plot_w * 0.5)));
        let start = self.start;
        let span = zoom_span(h, start.to - start.from, factor);
        apply_range(h, IndexRange { from: start.to - span, to: start.to }, ViewportChangeReason::Zoom, Some(start));
    }

    fn cancel(&mut self, h: &mut Chart) -> bool {
        apply_range(h, self.start, ViewportChangeReason::Cancel, None)
    }
}

fn time_axis_pointer_down(h: &mut Chart, input: &PointerInput) -> PointerDownResult {
    if !input.zone.in_time_axis {
        return PointerDownResult::Unhandled;
    }
    PointerDownResult::Session(Box::new(TimeScaleSession { start_x: input.x, start: h.context.visible_range }))
}

pub const TIME_AXIS_HANDLER: InteractionHandler =
    InteractionHandler { pointer_down: Some(time_axis_pointer_down), ..InteractionHandler::new("time-axis", 500) };
