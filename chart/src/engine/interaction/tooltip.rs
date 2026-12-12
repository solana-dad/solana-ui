//! Port of raze-charts `src/engine/interaction/tooltip.ts`.
//!
//! Hover tooltip for canvas targets (timescale-mark badges, trading lines).
//! It renders in the chart's overlay layer instead of the canvas `title`
//! attribute: themed, placed next to the target inside the chart, and never
//! intercepting the pointer.
//!
//! There is no DOM element: the tooltip is state on the gesture controller
//! ([`CanvasTooltip`]) that the host paints each frame, with the look of the
//! TypeScript's stylesheet in the constants below and the placement in
//! [`CanvasTooltip::place`] once the host has measured the text. The
//! `aria-describedby` link is dropped with the other screen-reader output.

use crate::chart::Chart;

/// `max-width: 320px`.
pub const CANVAS_TOOLTIP_MAX_WIDTH: f64 = 320.;
/// `padding: 5px 8px` (vertical).
pub const CANVAS_TOOLTIP_PADDING_Y: f64 = 5.;
/// `padding: 5px 8px` (horizontal).
pub const CANVAS_TOOLTIP_PADDING_X: f64 = 8.;
/// `border-radius: var(--raze-radius-sm, 4px)`.
pub const CANVAS_TOOLTIP_RADIUS: f64 = 4.;
/// `font-size: 12px`.
pub const CANVAS_TOOLTIP_FONT_SIZE: f64 = 12.;
/// `line-height: 1.35`; lines break at `\n` (`white-space: pre-line`).
pub const CANVAS_TOOLTIP_LINE_HEIGHT: f64 = 1.35;
/// `background: var(--raze-tooltip-background, #e0e3eb)`.
pub const CANVAS_TOOLTIP_BACKGROUND: &str = "#e0e3eb";
/// `color: var(--raze-tooltip-text, #131722)`.
pub const CANVAS_TOOLTIP_TEXT: &str = "#131722";

/// The tooltip to show: `text` (lines separated by `\n`) for the target at
/// canvas point (`x`, `y`).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasTooltip {
    pub text: String,
    pub x: f64,
    pub y: f64,
}

impl CanvasTooltip {
    /// Top-left corner of the tooltip box (`width` x `height` CSS px, as the
    /// host measured it) inside a chart `parent_width` wide (`None` when
    /// unknown): centred above the target, or below it when there is no
    /// room, and kept 4 px inside the chart's left and right edges.
    pub fn place(&self, width: f64, height: f64, parent_width: Option<f64>) -> (f64, f64) {
        let above = self.y - height - 12.;
        let right = parent_width.filter(|w| *w != 0.).unwrap_or(f64::INFINITY) - width - 4.;
        let left = 4_f64.max((self.x - width / 2.).min(right));
        let top = if above < 4. { self.y + 18. } else { above };
        (left, top)
    }
}

/// Show `text` centred above canvas point (x, y), or below it when there is no room. Empty text hides it.
pub fn show_canvas_tooltip(host: &mut Chart, text: &str, x: f64, y: f64) {
    if text.is_empty() {
        return hide_canvas_tooltip(host);
    }
    host.gestures.tooltip = Some(CanvasTooltip { text: text.to_string(), x, y });
}

pub fn hide_canvas_tooltip(host: &mut Chart) {
    host.gestures.tooltip = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tooltip_sits_above_its_target_or_below_without_room() {
        let tip = CanvasTooltip { text: "Earnings".into(), x: 250., y: 338. };
        assert_eq!(tip.place(100., 30., Some(640.)), (200., 296.));
        let high = CanvasTooltip { text: "x".into(), x: 10., y: 20. };
        assert_eq!(high.place(100., 30., Some(640.)), (4., 38.), "no room above: below, and 4px from the left edge");
        let right = CanvasTooltip { text: "x".into(), x: 630., y: 300. };
        assert_eq!(right.place(100., 30., Some(640.)).0, 536., "kept 4px from the right edge");
        assert_eq!(right.place(100., 30., None).0, 580., "no known width: only the left edge clamps");
    }
}
