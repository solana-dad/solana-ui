//! Port of raze-charts `src/data/TimeIndex.ts`.
//!
//! Maps the chart's real timestamps to its continuous logical (bar-index) axis.
//!
//! A financial time axis deliberately removes closed sessions and missing bars:
//! adjacent bars stay one logical unit apart even when their timestamps are a
//! weekend (or a larger data gap) apart. Values between two bars are linearly
//! interpolated so drawing a point and painting it back is reversible.
//!
//! `points` must be sorted by ascending timestamp. The canonical series
//! already guarantees this and de-duplicates equal timestamps.
//!
//! The index borrows the points, so it cannot watch the series grow the way
//! the TypeScript one (holding the array) did: build a new one after an
//! append, which costs nothing.

use crate::util::time::zone::{TimeZone, DAY_MS};

/// Anything with a time in milliseconds since the Unix epoch (the
/// TypeScript's `TimePoint`, the same shape as the time core's `TimedPoint`).
pub use crate::util::time::calendar_ticks::TimedPoint as TimePoint;

/// A time zone as the time core models it: UTC instant → local wall milliseconds.
pub trait WallClockZone {
    fn to_wall(&self, utc_ms: f64) -> f64;
}

impl WallClockZone for TimeZone {
    fn to_wall(&self, utc_ms: f64) -> f64 {
        TimeZone::to_wall(self, utc_ms)
    }
}

#[derive(Clone, Copy, Default)]
pub struct SessionBreakOptions<'a> {
    /// Zone whose local midnights split round-the-clock intraday sessions
    /// (the TypeScript also took an IANA id: resolve it with `get_time_zone`).
    pub time_zone: Option<&'a dyn WallClockZone>,
    /// First logical index to report (default: the whole series).
    pub from: Option<f64>,
    /// Last logical index to report (default: the whole series).
    pub to: Option<f64>,
}

/// Local day number of an instant in `zone`.
fn local_day(zone: &dyn WallClockZone, utc_ms: f64) -> f64 {
    (zone.to_wall(utc_ms) / DAY_MS).floor()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

pub struct TimeIndex<'a, P: TimePoint> {
    points: &'a [P],
    expected_step_ms: f64,
}

impl<'a, P: TimePoint> TimeIndex<'a, P> {
    /// `expected_step_ms` is the bar duration (the TypeScript default, 0,
    /// means unknown: edges then extrapolate with the outermost bar step).
    pub fn new(points: &'a [P], expected_step_ms: f64) -> TimeIndex<'a, P> {
        TimeIndex {
            points,
            expected_step_ms: if expected_step_ms.is_finite() && expected_step_ms > 0. { expected_step_ms } else { 0. },
        }
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    fn time(&self, i: usize) -> f64 {
        self.points[i].time()
    }

    /// Return the fractional logical index for `time_ms`.
    ///
    /// Exact bar timestamps always return their exact array index. Timestamps in
    /// session gaps interpolate only between the two adjacent bars, rather than
    /// manufacturing logical bars for every missing wall-clock interval.
    pub fn index_at(&self, time_ms: f64) -> Option<f64> {
        if !time_ms.is_finite() || self.points.is_empty() {
            return None;
        }

        let n = self.points.len();
        let first_time = self.time(0);
        if n == 1 {
            return Some((time_ms - first_time) / self.edge_step(Side::Right));
        }

        if time_ms < first_time {
            return Some((time_ms - first_time) / self.edge_step(Side::Left));
        }

        let last_index = n - 1;
        let last_time = self.time(last_index);
        if time_ms > last_time {
            return Some(last_index as f64 + (time_ms - last_time) / self.edge_step(Side::Right));
        }

        let right = self.lower_bound(time_ms);
        if right < n && self.time(right) == time_ms {
            return Some(right as f64);
        }
        if right == 0 {
            return Some(0.);
        }
        if right >= n {
            return Some(last_index as f64);
        }

        let left = right - 1;
        let left_time = self.time(left);
        let right_time = self.time(right);
        let duration = right_time - left_time;
        if duration.is_nan() || duration <= 0. {
            return Some(left as f64);
        }
        Some(left as f64 + (time_ms - left_time) / duration)
    }

    /// Return the timestamp in milliseconds at a fractional logical index.
    /// This is the inverse of `index_at` for the chart's continuous time axis.
    pub fn time_at(&self, index: f64) -> Option<f64> {
        if !index.is_finite() || self.points.is_empty() {
            return None;
        }

        let n = self.points.len();
        let first_time = self.time(0);
        if n == 1 {
            return Some(first_time + index * self.edge_step(Side::Right));
        }
        if index < 0. {
            return Some(first_time + index * self.edge_step(Side::Left));
        }

        let last_index = n - 1;
        let last_time = self.time(last_index);
        if index > last_index as f64 {
            return Some(last_time + (index - last_index as f64) * self.edge_step(Side::Right));
        }

        let left = index.floor();
        let left_i = left as usize;
        if left_i >= last_index || index == left {
            return Some(self.time(left_i));
        }
        let fraction = index - left;
        let left_time = self.time(left_i);
        let right_time = self.time(left_i + 1);
        Some(left_time + (right_time - left_time) * fraction)
    }

    /// Return the closest real bar index, clamped to the available series.
    pub fn nearest_index(&self, time_ms: f64) -> Option<usize> {
        let logical = self.index_at(time_ms)?;
        let rounded = crate::util::format::js_round(logical);
        Some(rounded.clamp(0., (self.points.len() - 1) as f64) as usize)
    }

    /// Indices of bars that open a new session.
    ///
    /// A bar after a data gap (more than 1.6 bar steps since the previous bar)
    /// always opens one: an overnight or weekend close, a daily maintenance
    /// break or an outage. With `time_zone`, intraday bars also break at each
    /// local midnight of that zone inside a round-the-clock session: a gap-free
    /// run of bars that spans more than a day, such as a forex week or 24x7
    /// crypto between two outages. A session of a day or less (a 6.5 h equity
    /// session across Tokyo midnight, a 23 h futures session) breaks only at its
    /// open. A session cut off by the start or end of the loaded bars is judged
    /// by its neighbour across the gap, and counts as round-the-clock when no
    /// gap is near enough to judge by. Daily and coarser bars only break at gaps.
    ///
    /// `from` / `to` (inclusive, fractional allowed) limit the result to a
    /// logical range. Judging a session reads at most about two days of bars
    /// beyond the range. A non-finite `from` or `to` is an error.
    pub fn session_breaks(&self, options: &SessionBreakOptions) -> Result<Vec<usize>, String> {
        let n = self.points.len();
        if n < 2 || self.expected_step_ms <= 0. {
            return Ok(Vec::new());
        }
        let mut zone = options.time_zone;
        for (key, value) in [("from", options.from), ("to", options.to)] {
            if let Some(value) = value {
                if !value.is_finite() {
                    return Err(format!(
                        "sessionBreaks() {key} must be a finite logical index; received {}.",
                        crate::util::format::js_number_to_string(value)
                    ));
                }
            }
        }
        if self.expected_step_ms >= DAY_MS {
            zone = None;
        }
        let first = options.from.unwrap_or(1.).floor().max(1.);
        let last = ((n - 1) as f64).min(options.to.unwrap_or((n - 1) as f64).ceil());
        let mut out: Vec<usize> = Vec::new();
        if first > last {
            return Ok(out);
        }
        let (first, last) = (first as usize, last as usize);
        let mut prev_day = match zone {
            Some(zone) => local_day(zone, self.time(first - 1)),
            None => 0.,
        };
        // Whether the session the walk is in runs round the clock; judged at its first midnight.
        let mut round_the_clock: Option<bool> = None;
        for i in first..=last {
            let day = match zone {
                Some(zone) => local_day(zone, self.time(i)),
                None => 0.,
            };
            if self.is_gap(i) {
                out.push(i);
                round_the_clock = None;
            } else if day != prev_day {
                let rtc = *round_the_clock.get_or_insert_with(|| self.is_round_the_clock(i));
                if rtc {
                    out.push(i);
                }
            }
            prev_day = day;
        }
        Ok(out)
    }

    /// `true` when more than 1.6 bar steps separate bar `i` from the bar before it.
    fn is_gap(&self, i: usize) -> bool {
        self.time(i) - self.time(i - 1) > self.expected_step_ms * 1.6
    }

    /// The last bar reached walking from bar `i` in direction `forward` without
    /// crossing a gap. The walk stops early at the first bar more than `limit`
    /// ms away from bar `i`.
    fn reach(&self, i: usize, forward: bool, limit: f64) -> usize {
        let n = self.points.len();
        let mut k = i;
        loop {
            let next = if forward {
                if k + 1 >= n {
                    break;
                }
                k + 1
            } else {
                match k.checked_sub(1) {
                    Some(next) => next,
                    None => break,
                }
            };
            if (self.time(k) - self.time(i)).abs() > limit || self.is_gap(if forward { next } else { k }) {
                break;
            }
            k = next;
        }
        k
    }

    /// Whether the session holding bars `i - 1` and `i` runs round the clock:
    /// it spans more than a day (plus two bar steps of slack). A session cut
    /// off by the edge of the loaded bars takes the verdict of its neighbour
    /// across the gap; with no complete neighbour it counts as round-the-clock.
    fn is_round_the_clock(&self, i: usize) -> bool {
        let last = self.points.len() - 1;
        let long = DAY_MS + 2. * self.expected_step_ms;
        let spans_day = |a: usize, b: usize| (self.time(b) - self.time(a)).abs() > long;
        let start = self.reach(i - 1, false, long);
        if spans_day(start, i - 1) {
            return true;
        }
        let end = self.reach(start, true, long);
        if spans_day(start, end) {
            return true;
        }
        if start > 0 && end < last {
            return false;
        }
        // An edge session: its neighbour across the gap decides.
        if start > 0 {
            let neighbour = self.reach(start - 1, false, long);
            return spans_day(neighbour, start - 1) || neighbour == 0;
        }
        if end < last {
            let neighbour = self.reach(end + 1, true, long);
            return spans_day(end + 1, neighbour) || neighbour == last;
        }
        true
    }

    fn lower_bound(&self, time_ms: f64) -> usize {
        self.points.partition_point(|p| p.time() < time_ms)
    }

    fn edge_step(&self, side: Side) -> f64 {
        if self.expected_step_ms > 0. {
            return self.expected_step_ms;
        }
        let n = self.points.len();
        if n >= 2 {
            let step = |i: usize| self.time(i) - self.time(i - 1);
            let found = match side {
                Side::Left => (1..n).map(step).find(|&s| s > 0.),
                Side::Right => (1..n).rev().map(step).find(|&s| s > 0.),
            };
            if let Some(step) = found {
                return step;
            }
        }
        // A deterministic non-zero fallback keeps the API finite for a singleton.
        1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::time::zone::{get_time_zone, wall_from_fields, Disambiguation};

    const MIN: f64 = 60_000.;
    const HOUR: f64 = 3_600_000.;

    fn utc(y: i32, m: i32, d: i32, h: i32, min: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), 0., 0.)
    }

    fn series(start: f64, end: f64, step: f64, weekdays: bool) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = start;
        while t < end {
            let wd = crate::util::time::zone::fields_from_wall(t).weekday;
            if !(weekdays && (wd == 0. || wd == 6.)) {
                out.push(t);
            }
            t += step;
        }
        out
    }

    /// Equity-style 1-minute sessions (09:30-16:00 local, weekdays).
    fn sessions(days: usize, zone_id: &str, start: f64) -> Vec<f64> {
        let zone = get_time_zone(zone_id).unwrap();
        let mut bars = Vec::new();
        let mut day = start;
        while bars.len() < days * 390 {
            let d = crate::util::time::zone::fields_from_wall(day);
            day += DAY_MS;
            if d.weekday == 0. || d.weekday == 6. {
                continue;
            }
            let open = zone.from_wall(wall_from_fields(d.year, d.month, d.day, 9., 30., 0., 0.), Disambiguation::Compatible);
            for i in 0..390 {
                bars.push(open + f64::from(i) * MIN);
            }
        }
        bars
    }

    // time-index.mjs
    #[test]
    fn uniform_and_gapped_indices() {
        let minute = 60_000.;
        let points = [0., minute, 2. * minute, 3. * minute];
        let index = TimeIndex::new(&points, minute);
        assert_eq!(index.index_at(1.5 * minute), Some(1.5), "uniform timestamps preserve fractional indices");
        assert_eq!(index.time_at(1.5), Some(1.5 * minute), "uniform logical indices preserve timestamps");
        assert_eq!(index.index_at(-minute), Some(-1.), "left gutter preserves resolution spacing");
        assert_eq!(index.time_at(4.), Some(4. * minute), "right gutter preserves resolution spacing");

        // Friday 16:00 -> Monday 09:00 is one adjacent logical step, not 65 bars.
        let friday = utc(2026, 8, 4, 16, 0);
        let monday = utc(2026, 8, 7, 9, 0);
        let tuesday = utc(2026, 8, 8, 9, 0);
        let points = [friday, monday, tuesday];
        let index = TimeIndex::new(&points, HOUR);
        assert_eq!(index.index_at(friday), Some(0.));
        assert_eq!(index.index_at(monday), Some(1.), "an exact post-gap bar maps to its real logical index");
        assert_eq!(index.index_at(tuesday), Some(2.));
        let midpoint = friday + (monday - friday) / 2.;
        assert_eq!(index.index_at(midpoint), Some(0.5), "a timestamp inside a closed session interpolates adjacent bars");
        assert_eq!(index.time_at(0.5), Some(midpoint), "gap interpolation is reversible");
        assert_eq!(index.nearest_index(midpoint - 1.), Some(0));
        assert_eq!(index.nearest_index(midpoint), Some(1));
        assert_eq!(index.session_breaks(&SessionBreakOptions::default()).unwrap(), vec![1, 2], "gaps larger than 1.6x the expected step are session breaks");
        assert_eq!(index.time_at(3.), Some(tuesday + HOUR), "future whitespace uses the expected resolution");

        let mut live = vec![1_000.];
        assert_eq!(TimeIndex::new(&live, 1_000.).index_at(2_000.), Some(1.));
        live.push(5_000.);
        assert_eq!(TimeIndex::new(&live, 1_000.).index_at(5_000.), Some(1.), "an appended bar maps to its index");
        assert_eq!(TimeIndex::new(&live, 1_000.).index_at(f64::NAN), None);
        assert_eq!(TimeIndex::<f64>::new(&[], 0.).time_at(0.), None);
    }

    // time-axis.mjs: "Session breaks in the display zone".
    #[test]
    fn session_breaks_in_the_display_zone() {
        let tokyo = get_time_zone("Asia/Tokyo").unwrap();
        let ny = get_time_zone("America/New_York").unwrap();
        let utc_zone = get_time_zone("Etc/UTC").unwrap();
        let with = |zone: &'static TimeZone| SessionBreakOptions { time_zone: Some(zone), ..SessionBreakOptions::default() };

        // Round-the-clock 5-minute bars break at each local midnight of the zone.
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 18, 0, 0), 5. * MIN, false);
        let idx = TimeIndex::new(&bars, 5. * MIN);
        assert!(idx.session_breaks(&SessionBreakOptions::default()).unwrap().is_empty(), "without a zone a gapless series has no breaks");
        let breaks = idx.session_breaks(&with(tokyo)).unwrap();
        assert!(
            breaks.len() == 3 && breaks.iter().all(|&i| tokyo.wall_parts(bars[i]).hour == 0. && tokyo.wall_parts(bars[i]).minute == 0.),
            "Tokyo midnights ({breaks:?})"
        );
        let b1 = breaks[1] as f64;
        let ranged = idx.session_breaks(&SessionBreakOptions { from: Some(b1 - 10.), to: Some(b1 + 10.), ..with(tokyo) }).unwrap();
        assert_eq!(ranged, vec![breaks[1]], "a range only scans its bars");
        let err = idx.session_breaks(&SessionBreakOptions { from: Some(f64::NAN), ..SessionBreakOptions::default() }).unwrap_err();
        assert!(err.contains("finite logical index"), "a non-finite range is rejected");

        // Equity sessions: one break per session open, whatever the zone.
        let eq = sessions(4, "America/New_York", utc(2024, 0, 2, 0, 0));
        let eq_idx = TimeIndex::new(&eq, MIN);
        assert_eq!(eq_idx.session_breaks(&with(tokyo)).unwrap(), eq_idx.session_breaks(&SessionBreakOptions::default()).unwrap(), "gapped sessions break at their opens only");

        // A futures session opening at 18:00 New York after a one-hour pause is not split again at midnight.
        let mut fut = Vec::new();
        for day in 15..=18 {
            let open = ny.from_wall(wall_from_fields(2024., 0., f64::from(day - 1), 18., 0., 0., 0.), Disambiguation::Compatible);
            let mut i = 0.;
            while i < 23. * 60. {
                fut.push(open + i * MIN);
                i += 5.;
            }
        }
        let fut_breaks = TimeIndex::new(&fut, 5. * MIN).session_breaks(&with(ny)).unwrap();
        assert!(fut_breaks.len() == 3 && fut_breaks.iter().all(|&i| ny.wall_parts(fut[i]).hour == 18.), "futures break at 18:00 opens only ({fut_breaks:?})");

        // The live futures session (open at 18:00, not closed yet) is judged by the complete one before it.
        let live = &fut[..fut.len() - 12 * 60 / 5];
        let live_breaks = TimeIndex::new(live, 5. * MIN).session_breaks(&with(ny)).unwrap();
        assert!(live_breaks.iter().all(|&i| ny.wall_parts(live[i]).hour == 18.) && live_breaks.len() == 3, "a live futures session is not split at midnight");

        // Forex 24x5 (Sunday 17:00 to Friday 17:00 New York): a break at the Sunday open and at every
        // local midnight inside the week, Monday included, in every week and every display zone.
        let mut fx = Vec::new();
        let mut t = utc(2024, 0, 7, 22, 0);
        while t < utc(2024, 0, 27, 0, 0) {
            let p = ny.wall_parts(t);
            if !(p.weekday == 6. || (p.weekday == 5. && p.hour >= 17.) || (p.weekday == 0. && p.hour < 17.)) {
                fx.push(t);
            }
            t += 5. * MIN;
        }
        let fx_idx = TimeIndex::new(&fx, 5. * MIN);
        let label = |zone: &TimeZone, i: usize| {
            let p = zone.wall_parts(fx[i]);
            format!("{}{:02}:{:02}", &"SMTWTFS"[p.weekday as usize..p.weekday as usize + 1], p.hour, p.minute)
        };
        let week = |open: &str, midnights: [&str; 5]| -> Vec<String> {
            std::iter::once(open.to_string()).chain(midnights.iter().map(|d| format!("{d}00:00"))).collect()
        };
        let ny_weeks: Vec<String> = fx_idx.session_breaks(&with(ny)).unwrap().into_iter().map(|i| label(ny, i)).collect();
        let mut expected: Vec<String> = ["M00:00", "T00:00", "W00:00", "T00:00", "F00:00"].iter().map(|s| s.to_string()).collect();
        expected.extend(week("S17:00", ["M", "T", "W", "T", "F"]));
        expected.extend(week("S17:00", ["M", "T", "W", "T", "F"]));
        assert_eq!(ny_weeks, expected, "forex in New York breaks at every in-session midnight, Monday included");
        let tokyo_weeks: Vec<String> = fx_idx.session_breaks(&with(tokyo)).unwrap().into_iter().map(|i| label(tokyo, i)).collect();
        let mut expected: Vec<String> = ["T00:00", "W00:00", "T00:00", "F00:00", "S00:00"].iter().map(|s| s.to_string()).collect();
        expected.extend(week("M07:00", ["T", "W", "T", "F", "S"]));
        expected.extend(week("M07:00", ["T", "W", "T", "F", "S"]));
        assert_eq!(tokyo_weeks, expected, "forex in Tokyo breaks at every in-session Tokyo midnight");
        // Windowing reads the same verdicts as a whole-series walk.
        let fx_all = fx_idx.session_breaks(&with(ny)).unwrap();
        let mut from = 0;
        while from < fx.len() {
            let to = from + 400;
            let window = fx_idx.session_breaks(&SessionBreakOptions { from: Some(from as f64), to: Some(to as f64), ..with(ny) }).unwrap();
            let filtered: Vec<usize> = fx_all.iter().copied().filter(|&i| i >= from && i <= to).collect();
            assert_eq!(window, filtered, "a window from {from} matches the full walk");
            from += 211;
        }

        // 24x7 crypto with a 30-minute outage keeps the midnight breaks on the days either side of it.
        let crypto: Vec<f64> = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 6, 0, 0), 5. * MIN, false)
            .into_iter()
            .filter(|&t| !(t >= utc(2024, 0, 3, 12, 0) && t < utc(2024, 0, 3, 12, 30)))
            .collect();
        let crypto_breaks: Vec<(f64, f64, f64)> = TimeIndex::new(&crypto, 5. * MIN)
            .session_breaks(&with(utc_zone))
            .unwrap()
            .into_iter()
            .map(|i| {
                let p = utc_zone.wall_parts(crypto[i]);
                (p.day, p.hour, p.minute)
            })
            .collect();
        assert_eq!(crypto_breaks, vec![(2., 0., 0.), (3., 0., 0.), (3., 12., 30.), (4., 0., 0.), (5., 0., 0.)], "an outage opens a session without erasing the nearby midnights");
        // Less than a day of gapless bars has no complete session to judge by: it counts as round-the-clock.
        let short = series(utc(2024, 0, 1, 18, 0), utc(2024, 0, 2, 6, 0), MIN, false);
        let short_breaks: Vec<f64> = TimeIndex::new(&short, MIN).session_breaks(&with(utc_zone)).unwrap().into_iter().map(|i| utc_zone.wall_parts(short[i]).hour).collect();
        assert_eq!(short_breaks, vec![0.], "a short gapless window still breaks at midnight");

        // Daily bars keep gap-only breaks.
        let daily = series(utc(2024, 0, 1, 0, 0), utc(2024, 1, 1, 0, 0), DAY_MS, true);
        let daily_idx = TimeIndex::new(&daily, DAY_MS);
        assert_eq!(daily_idx.session_breaks(&with(tokyo)).unwrap(), daily_idx.session_breaks(&SessionBreakOptions::default()).unwrap(), "daily bars ignore the zone");
    }
}
