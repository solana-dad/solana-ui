//! Port of raze-charts `src/engine/interaction/keyboard.ts`.
//!
//! Canvas keyboard focus: a guaranteed high-contrast ring for keyboard focus,
//! no ring for pointer focus, and key dispatch to the interaction handlers.
//!
//! The ring is state the host paints ([`KeyboardFocus::ring`]: a 2 px solid
//! outline in the theme's scale text colour, inset by 2 px), and a press asks
//! the host to focus the chart ([`KeyboardFocus::take_focus_request`]).

use crate::chart::Chart;

use super::registry::first_handled;
use super::types::KeyEvent;

/// Width of the keyboard focus ring (CSS px): `outline: 2px solid`.
pub const FOCUS_RING_WIDTH: f64 = 2.;
/// The ring's `outline-offset` (CSS px): drawn inside the chart's edge.
pub const FOCUS_RING_OFFSET: f64 = -2.;

/// The keyboard focus ring to paint around the chart.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusRing {
    pub color: String,
    pub width: f64,
    pub offset: f64,
}

#[derive(Debug, Clone, Default)]
pub struct KeyboardFocus {
    /// True while focus came from a pointer so the UA/keyboard ring stays off.
    pointer_focus: bool,
    /// The ring is shown (`canvas.style.outline` set).
    ring: bool,
    /// A press asked for focus (`canvas.focus()`); the host takes it.
    focus_request: bool,
}

impl KeyboardFocus {
    pub fn on_focus(&mut self) {
        if self.pointer_focus {
            self.hide_ring();
        } else {
            self.show_ring();
        }
    }

    pub fn on_blur(&mut self) {
        self.pointer_focus = false;
        self.hide_ring();
    }

    /// Focus the chart for a pointer press without showing the keyboard ring.
    pub fn focus_from_pointer(&mut self) {
        self.pointer_focus = true;
        self.focus_request = true;
        // Pointer focus should not masquerade as keyboard focus. A subsequent key
        // press restores the guaranteed high-contrast ring.
        self.hide_ring();
    }

    pub fn show_ring(&mut self) {
        self.ring = true;
    }

    pub fn hide_ring(&mut self) {
        self.ring = false;
    }

    /// Whether the ring is shown.
    pub fn ring_visible(&self) -> bool {
        self.ring
    }

    /// The ring to paint, in the theme's scale text colour.
    pub fn ring(&self, chart: &Chart) -> Option<FocusRing> {
        self.ring.then(|| FocusRing {
            color: chart.context.theme.scale_text.clone(),
            width: FOCUS_RING_WIDTH,
            offset: FOCUS_RING_OFFSET,
        })
    }

    /// Whether a press asked the host to focus the chart since the last call; clears it.
    pub fn take_focus_request(&mut self) -> bool {
        std::mem::take(&mut self.focus_request)
    }

    /// Route a key press on the chart to the first handler that consumes it.
    /// The host calls this while the chart has focus (the TypeScript's
    /// `e.target === canvas`).
    pub fn dispatch(chart: &mut Chart, e: &KeyEvent) -> bool {
        chart.gestures.focus.show_ring();
        first_handled(|handler| handler.key_down.filter(|key_down| key_down(chart, e)).map(|_| ())).is_some()
    }
}
