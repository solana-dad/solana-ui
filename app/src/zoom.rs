//! The window's zoom: Ctrl + and Ctrl − step it, Ctrl 0 puts it back, as a
//! browser zooms a page. Every size the app writes is this module's
//! [`px`]: the design's pixels times the zoom. gpui-component's sizes
//! follow the rem, which is the theme's font size ([`crate::theme::apply`]),
//! zoomed too.
//!
//! The zoom the trader picked is kept as far as the window holds it: the
//! design's smallest window ([`MIN_W`] × [`MIN_H`]) always fits, so a
//! window made smaller zooms out with it, and back in when it grows.
//!
//! What GPUI measures (an element's bounds, the pointer, a wheel's pixels)
//! is in the window's own pixels: [`logical`] brings it back to the
//! design's before it meets the app's constants. A scroll offset read and
//! written back stays in the window's pixels (`gpui_kit::px`).

use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::{App, KeyBinding, Pixels, Size};

gpui_kit::actions!(zoom, [
    /// The window a step bigger.
    In,
    /// A step smaller.
    Out,
    /// Back to the design's size.
    Reset,
]);

/// Ctrl + (with or without Shift, or the numpad's), Ctrl −, Ctrl 0; Cmd on
/// a Mac. Bound for the whole app: a key reaches them with nothing focused.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-=", In, None),
        KeyBinding::new("secondary-+", In, None),
        KeyBinding::new("secondary--", Out, None),
        KeyBinding::new("secondary-0", Reset, None),
    ]);
}

/// The smallest window the design holds, in its pixels: the window's own
/// minimum, at 100%.
pub const MIN_W: f32 = 980.;
pub const MIN_H: f32 = 620.;

/// The zooms Ctrl + and Ctrl − go through, a browser's.
pub const STEPS: [f32; 11] = [0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2.];

/// The zoom, an `f32`'s bits: 1.0 until the prefs are read.
static ZOOM: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn get() -> f32 {
    f32::from_bits(ZOOM.load(Ordering::Relaxed))
}

/// Set within the steps' range; what was set.
pub fn set(z: f32) -> f32 {
    let z = if z.is_finite() { z.clamp(STEPS[0], STEPS[STEPS.len() - 1]) } else { 1. };
    ZOOM.store(z.to_bits(), Ordering::Relaxed);
    z
}

/// The step after `z` toward bigger (`dir > 0`) or smaller: `z` at either end.
pub fn next(z: f32, dir: i32) -> f32 {
    const EPS: f32 = 0.001;
    if dir > 0 {
        STEPS.iter().copied().find(|s| *s > z + EPS).unwrap_or(z)
    } else {
        STEPS.iter().rev().copied().find(|s| *s < z - EPS).unwrap_or(z)
    }
}

/// The largest zoom a window this size holds: 1 at its minimum.
pub fn fit(viewport: Size<Pixels>) -> f32 {
    (f32::from(viewport.width) / MIN_W).min(f32::from(viewport.height) / MIN_H)
}

/// The design's `v` pixels at the zoom.
#[inline]
pub fn px(v: f32) -> Pixels {
    gpui_kit::px(v * get())
}

/// A measured length in the design's pixels.
#[inline]
pub fn logical(p: Pixels) -> f32 {
    f32::from(p) / get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_walk_and_stop_at_the_ends() {
        assert_eq!(next(1., 1), 1.1);
        assert_eq!(next(1., -1), 0.9);
        assert_eq!(next(1.05, 1), 1.1, "between steps, the next one up");
        assert_eq!(next(1.05, -1), 1.);
        assert_eq!(next(2., 1), 2.);
        assert_eq!(next(0.5, -1), 0.5);
    }

    #[test]
    fn the_smallest_window_always_fits() {
        assert_eq!(fit(gpui_kit::size(gpui_kit::px(MIN_W), gpui_kit::px(MIN_H))), 1.);
        assert_eq!(fit(gpui_kit::size(gpui_kit::px(2. * MIN_W), gpui_kit::px(1.5 * MIN_H))), 1.5);
    }

    #[test]
    fn a_zoom_is_kept_in_range() {
        assert_eq!(set(9.), 2.);
        assert_eq!(set(f32::NAN), 1.);
        assert_eq!(set(0.1), 0.5);
        set(1.);
    }
}
