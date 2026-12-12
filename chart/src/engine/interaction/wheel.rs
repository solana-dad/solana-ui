//! Port of raze-charts `src/engine/interaction/wheel.ts`.
//!
//! Wheel-to-zoom curve. The span scales by exp(deltaPx * gain), so zoom is
//! proportional to how far the wheel or trackpad actually travelled: a 100 px
//! mouse notch zooms about 11%, while the dozens of 1-2 px events a trackpad
//! emits per gesture add up to a gentle zoom instead of a 3x jump. Line and
//! page deltas (Firefox, some mice) are converted to pixels first, and a
//! ctrlKey wheel (a trackpad pinch in Chrome, Edge and Safari) follows the
//! pinch curve, where deltaY is 100 * ln(1 / scale).

use super::types::{DeltaMode, WheelEvent};

/// Pixels per line for deltaMode 1: three lines (one notch) equal one 100 px pixel-mode notch.
pub const WHEEL_LINE_PX: f64 = 100. / 3.;

/// Gain for pixel deltas: a 100 px notch multiplies the span by 1.11.
pub fn wheel_gain() -> f64 {
    1.11_f64.ln() / 100.
}

/// Gain for ctrl+wheel pinch deltas: the span follows the finger distance like a touch pinch.
pub const PINCH_WHEEL_GAIN: f64 = 0.01;

/// Largest zoom step one event may apply (ln 1.5), so accelerated flicks cannot jump.
fn max_log_step() -> f64 {
    1.5_f64.ln()
}

/// Vertical wheel delta in CSS pixels; `page_px` is the height of one page.
pub fn wheel_delta_px(e: &WheelEvent, page_px: f64) -> f64 {
    let unit = match e.delta_mode {
        DeltaMode::Line => WHEEL_LINE_PX,
        DeltaMode::Page => page_px,
        DeltaMode::Pixel => 1.,
    };
    e.delta_y * unit
}

/// The default page height of [`wheel_zoom_factor`] (the TypeScript's `pagePx = 800`).
pub const DEFAULT_WHEEL_PAGE_PX: f64 = 800.;

/// Multiplier for the visible span (> 1 zooms out) for one wheel event.
pub fn wheel_zoom_factor(e: &WheelEvent, page_px: f64) -> f64 {
    let step = wheel_delta_px(e, page_px) * if e.ctrl { PINCH_WHEEL_GAIN } else { wheel_gain() };
    let max = max_log_step();
    step.clamp(-max, max).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    fn wheel(delta_y: f64, delta_mode: DeltaMode, ctrl: bool) -> WheelEvent {
        WheelEvent { delta_y, delta_mode, ctrl, ..Default::default() }
    }

    #[test]
    fn delta_modes_are_normalised() {
        assert!(
            near(
                wheel_zoom_factor(&wheel(3., DeltaMode::Line, false), DEFAULT_WHEEL_PAGE_PX),
                wheel_zoom_factor(&wheel(100., DeltaMode::Pixel, false), DEFAULT_WHEEL_PAGE_PX),
                1e-9
            ),
            "deltaMode LINE is normalised: a three-line notch equals a 100 px notch"
        );
        assert!(
            near(
                wheel_zoom_factor(&wheel(1., DeltaMode::Page, false), 300.),
                wheel_zoom_factor(&wheel(300., DeltaMode::Pixel, false), DEFAULT_WHEEL_PAGE_PX),
                1e-9
            ),
            "deltaMode PAGE is normalised to the plot height"
        );
    }

    #[test]
    fn ctrl_wheel_follows_the_pinch_curve_and_flicks_are_capped() {
        let pinch_scale = 1.25_f64;
        assert!(
            near(
                wheel_zoom_factor(&wheel(100. * pinch_scale.ln(), DeltaMode::Pixel, true), DEFAULT_WHEEL_PAGE_PX),
                pinch_scale,
                1e-9
            ),
            "ctrl+wheel follows the pinch curve (span scales with the finger distance)"
        );
        assert!(
            wheel_zoom_factor(&wheel(5000., DeltaMode::Pixel, false), DEFAULT_WHEEL_PAGE_PX) <= 1.5 + 1e-12,
            "one accelerated flick cannot zoom by more than 1.5x"
        );
        let notch = wheel_zoom_factor(&wheel(100., DeltaMode::Pixel, false), DEFAULT_WHEEL_PAGE_PX);
        assert!(near(notch, 1.11, 1e-12), "a 100 px notch multiplies the span by 1.11");
    }
}
