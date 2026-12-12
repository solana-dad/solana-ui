//! Port of raze-charts `src/engine/interaction/limits.ts`.
//!
//! One viewport policy for every interactive range writer (drag, wheel, pinch,
//! time-axis drag, keyboard):
//!   - zoom limits: the span stays between plotW / MAX_BAR_SPACING and
//!     plotW / time_scale.min_bar_spacing, and a zoom-out never shrinks a span
//!     that another writer (ALL preset, setVisibleRange) left above the limit;
//!   - pan bounds: at least min(3 bars, 10% of the span) stays inside the plot,
//!     and time_scale.fix_left_edge / fix_right_edge pin the data edges.

use crate::chart::Chart;
use crate::core::context::{ChartOptions, IndexRange, ViewportChangeReason};
use crate::engine::layout::{MAX_BAR_SPACING, MIN_BAR_SPACING};
use crate::studies::console;
use crate::studies::js::json_number;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeScalePolicy {
    pub min_bar_spacing: f64,
    pub fix_left_edge: bool,
    pub fix_right_edge: bool,
}

const DEFAULT_POLICY: TimeScalePolicy =
    TimeScalePolicy { min_bar_spacing: MIN_BAR_SPACING, fix_left_edge: false, fix_right_edge: false };

/// Validated `time_scale` options; each invalid key warns once.
///
/// The options are typed here, so only `min_bar_spacing` can be invalid (not
/// in `(0, MAX_BAR_SPACING]`). The TypeScript warned once per options object;
/// options have no identity here, so each distinct warning is given once.
pub fn time_scale_policy(options: &ChartOptions) -> TimeScalePolicy {
    let Some(raw) = options.time_scale else { return DEFAULT_POLICY };
    let mut next = DEFAULT_POLICY;
    if let Some(value) = raw.min_bar_spacing {
        if value > 0. && value <= MAX_BAR_SPACING {
            next.min_bar_spacing = value;
        } else {
            let message = format!(
                "[raze-charts] time_scale.min_bar_spacing: expected px in (0, {}]; ignored {}.",
                json_number(MAX_BAR_SPACING),
                json_number(value)
            );
            console::warn_once(message);
        }
    }
    if let Some(value) = raw.fix_left_edge {
        next.fix_left_edge = value;
    }
    if let Some(value) = raw.fix_right_edge {
        next.fix_right_edge = value;
    }
    next
}

/// Narrowest and widest span (in bars) the plot may show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpanLimits {
    pub min: f64,
    pub max: f64,
}

/// Narrowest and widest span (in bars) the plot may show.
pub fn span_limits(h: &Chart) -> SpanLimits {
    let plot_w = h.renderer.plot_w;
    let min = plot_w / MAX_BAR_SPACING;
    SpanLimits { min, max: min.max(plot_w / time_scale_policy(&h.context.options).min_bar_spacing) }
}

/// Apply a zoom factor (> 1 zooms out) inside the limits. The result is
/// monotonic: zooming out never shrinks the span and zooming in never grows
/// it, even when the starting span already lies outside the limits.
pub fn zoom_span(h: &Chart, span: f64, factor: f64) -> f64 {
    let limits = span_limits(h);
    if factor > 1. {
        return span.max(limits.max.min(span * factor));
    }
    if factor < 1. {
        return span.min(limits.min.max(span * factor));
    }
    span
}

/// `Math.sign`: 0 for zero (`f64::signum` gives 1).
fn sign(x: f64) -> f64 {
    if x > 0. {
        1.
    } else if x < 0. {
        -1.
    } else {
        0.
    }
}

/// Shift that brings `range` inside the pan bounds (0 when it already is).
fn bounds_shift(range: IndexRange, bars: usize, policy: &TimeScalePolicy) -> f64 {
    if bars == 0 {
        return 0.;
    }
    let bars = bars as f64;
    let IndexRange { from, to } = range;
    // Bar i's centre is on screen while from - 0.5 <= i <= to - 0.5.
    let keep = bars.min(3.).min(1_f64.max(((to - from) * 0.1).ceil()));
    let mut shift = 0.;
    if from > bars - keep + 0.5 {
        shift = bars - keep + 0.5 - from;
    } else if to < keep - 0.5 {
        shift = keep - 0.5 - to;
    }
    if policy.fix_right_edge && to + shift > bars {
        shift = bars - to;
    }
    if policy.fix_left_edge && from + shift < 0. {
        shift = -from;
    }
    shift
}

/// Keep `next` inside the pan bounds. When `previous` (default: the current
/// range) was already out of bounds on the same side (a host set it), moves
/// back toward the data are allowed and moves further out are held, so
/// nothing snaps.
pub fn clamp_range(h: &Chart, next: IndexRange, previous: Option<IndexRange>) -> IndexRange {
    let previous = previous.unwrap_or(h.context.visible_range);
    let policy = time_scale_policy(&h.context.options);
    let bars = h.context.bars.len();
    let shift = bounds_shift(next, bars, &policy);
    if shift == 0. {
        return next;
    }
    let before = bounds_shift(previous, bars, &policy);
    let allowed = if sign(before) == sign(shift) { shift - before } else { shift };
    if sign(allowed) != sign(shift) {
        return next;
    }
    IndexRange { from: next.from + allowed, to: next.to + allowed }
}

/// Clamp, write through the reason-tagged setter, and page in history when the
/// left edge nears. Returns whether the viewport changed, so a cancelled pan
/// that never moved reports that it had nothing to restore.
pub fn apply_range(h: &mut Chart, next: IndexRange, reason: ViewportChangeReason, previous: Option<IndexRange>) -> bool {
    let range = if reason == ViewportChangeReason::Cancel { next } else { clamp_range(h, next, previous) };
    let changed = h.context.set_viewport(range, reason);
    if changed && reason != ViewportChangeReason::Cancel {
        h.maybe_load_more_history();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::context::TimeScaleOptions;

    #[test]
    fn invalid_time_scale_options_warn_once_with_guidance_and_fall_back_to_defaults() {
        let options = ChartOptions {
            time_scale: Some(TimeScaleOptions { min_bar_spacing: Some(-1.), ..Default::default() }),
            ..Default::default()
        };
        let ((policy, _), warnings) = console::capture(|| (time_scale_policy(&options), time_scale_policy(&options)));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("[raze-charts] time_scale.min_bar_spacing: expected px in (0, 64]; ignored -1."));
        assert!(!policy.fix_left_edge && policy.min_bar_spacing == 1.5);
    }

    #[test]
    fn valid_time_scale_options_are_taken() {
        let options = ChartOptions {
            time_scale: Some(TimeScaleOptions {
                min_bar_spacing: Some(5.),
                fix_left_edge: Some(true),
                fix_right_edge: Some(false),
            }),
            ..Default::default()
        };
        assert_eq!(
            time_scale_policy(&options),
            TimeScalePolicy { min_bar_spacing: 5., fix_left_edge: true, fix_right_edge: false }
        );
        assert_eq!(time_scale_policy(&ChartOptions::default()), DEFAULT_POLICY);
    }

    #[test]
    fn bounds_keep_three_bars_and_pin_the_edges() {
        let policy = DEFAULT_POLICY;
        assert_eq!(bounds_shift(IndexRange { from: 0., to: 100. }, 0, &policy), 0., "no bars, no bounds");
        assert_eq!(bounds_shift(IndexRange { from: 100., to: 200. }, 300, &policy), 0.);
        // Past the end: 3 bars stay (bars - keep + 0.5 = 297.5).
        assert_eq!(bounds_shift(IndexRange { from: 300., to: 400. }, 300, &policy), -2.5);
        // Before the start: to must reach keep - 0.5 = 2.5.
        assert_eq!(bounds_shift(IndexRange { from: -100., to: 0. }, 300, &policy), 2.5);
        let right = TimeScalePolicy { fix_right_edge: true, ..policy };
        assert_eq!(bounds_shift(IndexRange { from: 220., to: 320. }, 300, &right), -20.);
        let left = TimeScalePolicy { fix_left_edge: true, ..policy };
        assert_eq!(bounds_shift(IndexRange { from: -10., to: 90. }, 300, &left), 10.);
    }
}
