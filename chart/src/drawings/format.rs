//! Port of raze-charts `src/drawings/format.ts`.
//!
//! Localised labels shared by drawing tools (the measure tool's duration line,
//! and DrawingEnv.format_duration for host tools). i18n is not ported: these
//! are the English messages (the `t()` fallbacks, and English plural rules).

use crate::util::format::{js_number_to_string, js_round};

const MINUTE: f64 = 60.;
const HOUR: f64 = 60. * MINUTE;
const DAY: f64 = 24. * HOUR;

/// A compact span: `45s`, `12m`, `3h 20m`, `5d 4h`, `42d`. Two units at most,
/// and the minor unit is dropped once the major one reaches double digits
/// (days) so long spans stay short.
pub fn humanize_span(seconds: f64) -> String {
    let n = |v: f64| js_number_to_string(v);
    let s = js_round((if seconds.is_finite() { seconds } else { 0. }).abs());
    if s < MINUTE {
        return format!("{}s", n(s));
    }
    if s < HOUR {
        return format!("{}m", n(js_round(s / MINUTE)));
    }
    if s < DAY {
        let hours = (s / HOUR).floor();
        let minutes = js_round((s - hours * HOUR) / MINUTE);
        return if minutes > 0. && minutes < 60. {
            format!("{}h {}m", n(hours), n(minutes))
        } else {
            format!("{}h", n(js_round(s / HOUR)))
        };
    }
    let days = (s / DAY).floor();
    let hours = js_round((s - days * DAY) / HOUR);
    if days < 10. && hours > 0. && hours < 24. {
        format!("{}d {}h", n(days), n(hours))
    } else {
        format!("{}d", n(js_round(s / DAY)))
    }
}

/// `42 bars, 42d` (a negative count for a right-to-left measurement).
pub fn format_bars_duration(bars: f64, seconds: f64) -> String {
    let abs = bars.abs();
    // English plural rules: "one" for exactly 1.
    let count = if abs == 1. { format!("{} bar", js_number_to_string(abs)) } else { format!("{} bars", js_number_to_string(abs)) };
    let bars_text = if bars < 0. { format!("−{count}") } else { count };
    format!("{bars_text}, {}", humanize_span(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    // tests/drawing-tools.mjs, "Measure".
    #[test]
    fn bar_counts_pluralise_and_spans_humanise() {
        assert_eq!(format_bars_duration(42., 42. * 86400.), "42 bars, 42d");
        assert_eq!(format_bars_duration(1., 60.), "1 bar, 1m");
        assert_eq!(format_bars_duration(-3., 3. * 3600. + 1200.), "−3 bars, 3h 20m");
        assert_eq!(humanize_span(45.), "45s");
        assert_eq!(humanize_span(-720.), "12m");
        assert_eq!(humanize_span(5. * 86400. + 4. * 3600.), "5d 4h");
        assert_eq!(humanize_span(3. * 3600.), "3h");
        assert_eq!(humanize_span(f64::NAN), "0s");
    }
}
