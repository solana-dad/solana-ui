//! Port of raze-charts `src/engine/interaction/touch.ts`.
//!
//! Multi-touch gestures: two-finger pinch zoom anchored at the midpoint, and
//! the long-press that turns a touch into a crosshair probe.
//!
//! The contacts arrive as pointer events, one `pointer_id` per finger. There
//! are no timers: a long press is armed with a deadline, and the host's
//! timer calls [`TouchGestures::poll`] (through
//! `GestureController::poll`) once [`TouchGestures::long_press_deadline`]
//! has passed.

use std::time::{Duration, Instant};

use crate::chart::Chart;
use crate::core::context::{DrawingTool, IndexRange, ViewportChangeReason};
use crate::engine::paint::view::{Crosshair, ScreenPoint};

use super::limits::apply_range;
use super::types::PointerType;
use super::viewport::zoom_around;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinchState {
    pub start_span_px: f64,
    pub start: IndexRange,
    /// Plot fraction under the finger midpoint.
    pub anchor: f64,
}

pub const LONG_PRESS_MS: u64 = 300;
pub const LONG_PRESS_SLOP_PX: f64 = 8.;

#[derive(Debug, Clone, Default)]
pub struct TouchGestures {
    /// Active contacts by pointer id, in canvas CSS pixels, in press order
    /// (the TypeScript's Map).
    pointers: Vec<(i64, ScreenPoint)>,
    pub pinch: Option<PinchState>,
    /// True after a long press: touch moves drive the crosshair instead of panning.
    pub crosshair: bool,
    /// When the pending long press fires (the TypeScript's timer).
    long_press_deadline: Option<Instant>,
    long_press_start: ScreenPoint,
}

impl TouchGestures {
    /// Number of contacts down.
    pub fn pointer_count(&self) -> usize {
        self.pointers.len()
    }

    /// The contacts down, in press order.
    pub fn pointers(&self) -> impl Iterator<Item = (i64, ScreenPoint)> + '_ {
        self.pointers.iter().copied()
    }

    /// `pointers.set(id, point)`: a contact went down (or moved, if tracked).
    pub fn set_pointer(&mut self, pointer_id: i64, point: ScreenPoint) {
        match self.pointers.iter_mut().find(|(id, _)| *id == pointer_id) {
            Some((_, tracked)) => *tracked = point,
            None => self.pointers.push((pointer_id, point)),
        }
    }

    /// `pointers.delete(id)`.
    pub fn remove_pointer(&mut self, pointer_id: i64) {
        self.pointers.retain(|(id, _)| *id != pointer_id);
    }

    /// Update a tracked contact; false when the pointer is not pressed.
    pub fn track(&mut self, pointer_id: i64, x: f64, y: f64) -> bool {
        match self.pointers.iter_mut().find(|(id, _)| *id == pointer_id) {
            Some((_, tracked)) => {
                *tracked = ScreenPoint { x, y };
                true
            }
            None => false,
        }
    }

    /// A single contact went down: hide a stale crosshair and arm the long press.
    pub fn press(h: &mut Chart, x: f64, y: f64, pointer_type: PointerType) {
        if pointer_type == PointerType::Mouse {
            return;
        }
        if h.renderer.crosshair.active && !h.gestures.touch.crosshair {
            h.renderer.crosshair.active = false;
            h.request_paint();
        }
        if h.context.drawing_tool == DrawingTool::Cursor
            && h.renderer.hover_shape_id.is_none()
            && h.renderer.hover_trading_line_id.is_none()
        {
            h.gestures.touch.arm_long_press(x, y);
        }
    }

    /// A second contact turns the gesture into a pinch anchored at the midpoint.
    pub fn start_pinch(h: &mut Chart) {
        let touch = &mut h.gestures.touch;
        touch.clear_long_press();
        touch.crosshair = false;
        let (Some(&(_, a)), Some(&(_, b))) = (touch.pointers.first(), touch.pointers.get(1)) else { return };
        touch.pinch = Some(PinchState {
            start_span_px: 10_f64.max((a.x - b.x).hypot(a.y - b.y)),
            start: h.context.visible_range,
            anchor: ((a.x + b.x) / 2. - h.renderer.plot_l) / h.renderer.plot_w,
        });
    }

    /// Apply a pinch move; false when no pinch is active.
    pub fn update_pinch(h: &mut Chart) -> bool {
        let touch = &h.gestures.touch;
        let Some(pinch) = touch.pinch else { return false };
        if touch.pointers.len() < 2 {
            return false;
        }
        let (a, b) = (touch.pointers[0].1, touch.pointers[1].1);
        let span_px = 10_f64.max((a.x - b.x).hypot(a.y - b.y));
        zoom_around(h, pinch.anchor, pinch.start_span_px / span_px, ViewportChangeReason::Pinch, Some(pinch.start));
        true
    }

    /// Restore the range the pinch started from.
    pub fn cancel_pinch(h: &mut Chart) {
        let Some(pinch) = h.gestures.touch.pinch else { return };
        apply_range(h, pinch.start, ViewportChangeReason::Cancel, None);
        h.gestures.touch.pinch = None;
    }

    /// Pointer cancel: drop every contact, restore a pinch and leave crosshair mode.
    pub fn reset(h: &mut Chart) {
        h.gestures.touch.clear_long_press();
        TouchGestures::cancel_pinch(h);
        let touch = &mut h.gestures.touch;
        touch.pointers.clear();
        touch.crosshair = false;
    }

    fn arm_long_press(&mut self, x: f64, y: f64) {
        self.clear_long_press();
        self.long_press_start = ScreenPoint { x, y };
        self.long_press_deadline = Some(Instant::now() + Duration::from_millis(LONG_PRESS_MS));
    }

    /// When the pending long press fires, if one is armed.
    pub fn long_press_deadline(&self) -> Option<Instant> {
        self.long_press_deadline
    }

    /// The timer callback: once the deadline has passed at `now`, engage the
    /// crosshair at the press point. Drops the pending one-finger drag (the
    /// TypeScript's `onLongPress`). Returns whether it fired.
    pub fn poll(h: &mut Chart, now: Instant) -> bool {
        let touch = &mut h.gestures.touch;
        if !touch.long_press_deadline.is_some_and(|deadline| now >= deadline) {
            return false;
        }
        touch.long_press_deadline = None;
        touch.crosshair = true;
        let start = touch.long_press_start;
        h.gestures.drag.drop_session();
        h.renderer.crosshair = Crosshair { x: start.x, y: start.y, active: true };
        h.request_paint();
        true
    }

    /// A pending long press is abandoned once the finger travels past the slop.
    pub fn track_move(&mut self, x: f64, y: f64) {
        if self.long_press_deadline.is_some()
            && (x - self.long_press_start.x).hypot(y - self.long_press_start.y) > LONG_PRESS_SLOP_PX
        {
            self.clear_long_press();
        }
    }

    pub fn clear_long_press(&mut self) {
        self.long_press_deadline = None;
    }
}
