//! The desktop's, not raze-charts': a continuous series. A market that trades
//! now and then has buckets without a trade, and a bar that opens at its own
//! first trade; on a short resolution that is a row of dashes with holes
//! between them. Kept continuous, every bucket from the first bar to the last
//! (and on to the bucket of now) holds a bar, a bucket without a trade a flat
//! one at the close before it, and each bar opens at the close of the one
//! before, its high and low widened to hold that open.
//!
//! The bars the host gave stay the source ([`crate::chart::Chart`] keeps
//! them): a bar that arrives later replaces a flat one, and the bars after it
//! are built again from its close.

use chrono::{DateTime, Months};

use crate::types::Bar;
use crate::util::resolution::{parse_resolution, ResolutionKind};

/// The most flat bars one hole is filled with: a wider hole (a market quiet
/// for a day on a second chart) is left a hole, its two sides still joined.
pub const MAX_FILL: usize = 50_000;

/// From one bucket to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Ms(f64),
    Months(u32),
}

impl Step {
    /// The step of a resolution; `None` for one that does not parse.
    pub fn of(resolution: &str) -> Option<Step> {
        let p = parse_resolution(resolution).ok()?;
        Some(match p.kind {
            ResolutionKind::Months => Step::Months(p.amount as u32),
            _ => Step::Ms(p.ms),
        })
    }

    /// The bucket after the one opening at `t`. Months are calendar months
    /// in UTC, as the server buckets them.
    pub fn next(self, t: f64) -> f64 {
        match self {
            Step::Ms(ms) => t + ms,
            Step::Months(n) => DateTime::from_timestamp_millis(t as i64)
                .and_then(|d| d.checked_add_months(Months::new(n)))
                .map_or(f64::INFINITY, |d| d.timestamp_millis() as f64),
        }
    }

    /// Buckets strictly between `a` and `b`, roughly for months: whether a
    /// hole is small enough to fill.
    fn between(self, a: f64, b: f64) -> f64 {
        let ms = match self {
            Step::Ms(ms) => ms,
            Step::Months(n) => n as f64 * 30. * 86_400_000.,
        };
        ((b - a) / ms).ceil() - 1.
    }
}

fn flat(time: f64, price: f64) -> Bar {
    Bar { time, open: price, high: price, low: price, close: price, volume: Some(0.) }
}

/// Flat bars after `out`'s last, while they open at `until` or before.
/// Returns how many.
pub fn fill_until(out: &mut Vec<Bar>, step: Step, until: f64) -> usize {
    let Some(&last) = out.last() else { return 0 };
    if !(step.between(last.time, until) < MAX_FILL as f64) {
        return 0;
    }
    let before = out.len();
    let mut t = step.next(last.time);
    while t <= until {
        out.push(flat(t, last.close));
        t = step.next(t);
    }
    out.len() - before
}

/// Append `bars` (sorted, one per time, all after `out`'s last) to `out`,
/// continuously; then flat bars up to the bucket of `until`. Without `fill`,
/// the bars are only joined: no flat bar in a hole, none up to `until`.
pub fn extend(out: &mut Vec<Bar>, bars: &[Bar], step: Step, until: Option<f64>, fill: bool) {
    out.reserve(bars.len());
    for &b in bars {
        let bar = match out.last().copied() {
            Some(prev) => {
                if fill && step.between(prev.time, b.time) < MAX_FILL as f64 {
                    let mut t = step.next(prev.time);
                    while t < b.time {
                        out.push(flat(t, prev.close));
                        t = step.next(t);
                    }
                }
                let open = prev.close;
                Bar { open, high: b.high.max(open), low: b.low.min(open), ..b }
            }
            None => b,
        };
        out.push(bar);
    }
    if let Some(until) = until.filter(|_| fill) {
        fill_until(out, step, until);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: f64 = 1_000.;

    fn bar(t: f64, open: f64, close: f64) -> Bar {
        Bar { time: t * S, open, high: open.max(close), low: open.min(close), close, volume: Some(1.) }
    }

    #[test]
    fn holes_are_flat_and_every_bar_opens_at_the_close_before() {
        let mut out = Vec::new();
        extend(&mut out, &[bar(0., 1., 2.), bar(3., 5., 5.), bar(4., 4., 3.)], Step::Ms(S), Some(6.5 * S), true);
        let times: Vec<f64> = out.iter().map(|b| b.time / S).collect();
        assert_eq!(times, vec![0., 1., 2., 3., 4., 5., 6.]);
        assert_eq!((out[1].open, out[1].close, out[1].volume), (2., 2., Some(0.)));
        assert_eq!((out[3].open, out[3].low, out[3].close), (2., 2., 5.), "joined to the close before");
        assert_eq!((out[4].open, out[4].high), (5., 5.));
        assert_eq!((out[6].open, out[6].close), (3., 3.), "flat up to the bucket of now");
    }

    #[test]
    fn a_hole_too_wide_stays_a_hole_but_joined() {
        let mut out = Vec::new();
        let far = (MAX_FILL + 10) as f64;
        extend(&mut out, &[bar(0., 1., 2.), bar(far, 7., 8.)], Step::Ms(S), None, true);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].open, 2.);
    }

    #[test]
    fn without_fill_the_bars_are_only_joined() {
        let mut out = Vec::new();
        extend(&mut out, &[bar(0., 1., 2.), bar(3., 5., 5.), bar(4., 4., 3.)], Step::Ms(S), Some(6.5 * S), false);
        let times: Vec<f64> = out.iter().map(|b| b.time / S).collect();
        assert_eq!(times, vec![0., 3., 4.]);
        assert_eq!((out[1].open, out[1].low, out[1].close), (2., 2., 5.), "joined to the close before");
        assert_eq!((out[2].open, out[2].high), (5., 5.));
    }

    #[test]
    fn months_step_by_the_calendar() {
        let jan = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap().timestamp_millis() as f64;
        let feb = DateTime::parse_from_rfc3339("2026-02-01T00:00:00Z").unwrap().timestamp_millis() as f64;
        let mar = DateTime::parse_from_rfc3339("2026-03-01T00:00:00Z").unwrap().timestamp_millis() as f64;
        assert_eq!(Step::of("1M"), Some(Step::Months(1)));
        assert_eq!(Step::Months(1).next(jan), feb);
        assert_eq!(Step::Months(1).next(feb), mar);
        assert_eq!(Step::of("5S"), Some(Step::Ms(5_000.)));
    }
}
