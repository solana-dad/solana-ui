//! Port of raze-charts `src/util/time/calendarTicks.ts`.
//!
//! Weighted calendar ticks shared by the financial widget and native `/chart`.
//!
//! Every candidate tick carries a *weight*: the highest calendar boundary it
//! sits on (or, for bars, the highest boundary crossed since the previous
//! bar) on a ladder that runs from 1 ms to 1000 years:
//!
//! ```text
//!   ms 1/2/5/10/20/50/100/200/500 < s 1/2/5/10/15/30 < min 1/2/5/10/15/30
//!     < h 1/2/3/6/12 < day 1/2 < week < half month < month 1/3/6
//!     < year 1/2/5/10/20/…/1000
//! ```
//!
//! Multi-day rungs count days of the month (see [`floor_wall`]): "2 days"
//! marks the odd days 1, 3, …, 31 and "half month" (`day` step 14) marks the
//! 1st and the 15th, so both nest in months. Adjacent rungs are at most 3.5x
//! apart, which bounds how far the label count can jump when the axis
//! narrows by a few pixels (it can never fall from ten labels to one).
//!
//! The ladder is not one chain: 2 min does not divide 5 min, 10 min does not
//! divide 15 min, and weeks do not nest in half months. Selection therefore
//! runs on three nested *tracks* and keeps the densest result (ties go to the
//! first):
//!
//! ```text
//!   quarter  1/5/15/30 s and min, 1/3/6/12 h, weeks, 5-year rungs (TradingView's ladder)
//!   decimal  1/5/10/30 s and min, 1/3/6/12 h, weeks, 5-year rungs
//!   binary   1/2/10/30 s and min, 1/2/6/12 h, odd days, half months, 2-year rungs
//! ```
//!
//! Within a track, selection walks the ladder from the top and admits a level
//! as a whole or not at all: the first level whose own calendar rhythm no
//! longer fits the minimum spacing is refused and finer levels are not
//! considered, so labels stay calendar-regular ("2025 Apr Jul Oct 2026", never
//! "Jan Feb Apr May"). Collisions that come from the data rather than the
//! calendar (a 09:30 session open beside 10:00) only drop the finer tick (see
//! `admit_level`).
//!
//! Two fallbacks keep the axis from going blank. Irregular data (sparse bars)
//! can leave holes much wider than the typical gap, including at the axis
//! edges; those holes are filled greedily from the refused levels. And when
//! the regular result has fewer than two ticks although the axis has room for
//! two (a narrow card, or a few sessions squeezed into 120 px), the refused
//! levels are admitted greedily, heaviest first, until it does.
//!
//! All calendar math happens in wall time for a [`TimeZone`], so ticks sit
//! on local midnights, month and year starts, and DST days never duplicate or
//! skip labels (a repeated fall-back hour is labelled twice, a skipped
//! spring-forward hour not at all).
//!
//! The TypeScript took a zone as a `TimeZone`, an IANA id or `null` (UTC);
//! here it is a `&TimeZone` (resolve an id with
//! [`get_time_zone`](super::zone::get_time_zone), UTC is
//! [`utc_zone`](super::zone::utc_zone)). A `RangeError` is an `Err` with the
//! same message.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};

use super::zone::{civil_from_days, days_from_civil, utc_zone, wall_from_fields, Disambiguation, TimeZone, DAY_MS, HOUR_MS, MAX_DATE_MS, MINUTE_MS, SECOND_MS};
use crate::types::Bar;
use crate::util::format::js_number_to_string;
use crate::util::intl::{date_time_format, resolve_locale, DateTimeFormat, DateTimeFormatOptions, HourCycle, MonthStyle, NumericStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TickUnit {
    Millisecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl TickUnit {
    pub const ALL: &'static [TickUnit] =
        &[TickUnit::Millisecond, TickUnit::Second, TickUnit::Minute, TickUnit::Hour, TickUnit::Day, TickUnit::Week, TickUnit::Month, TickUnit::Year];

    /// The name as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            TickUnit::Millisecond => "millisecond",
            TickUnit::Second => "second",
            TickUnit::Minute => "minute",
            TickUnit::Hour => "hour",
            TickUnit::Day => "day",
            TickUnit::Week => "week",
            TickUnit::Month => "month",
            TickUnit::Year => "year",
        }
    }

    pub fn parse(s: &str) -> Option<TickUnit> {
        TickUnit::ALL.iter().copied().find(|u| u.as_str() == s)
    }
}

impl std::fmt::Display for TickUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickLevel {
    /// 1-based rank on the ladder; a higher weight is a more significant boundary.
    pub weight: u8,
    pub unit: TickUnit,
    /// Step in `unit`s. Day steps above 1 count days of the month (see [`floor_wall`]).
    pub step: u64,
    /// Nominal duration (months and years use the mean Gregorian length).
    pub nominal_ms: f64,
}

/// Weight of a bar that crosses no boundary (a duplicate or non-finite timestamp).
pub const NO_TICK: u8 = 0;

/// Default minimum distance between two tick positions, in CSS pixels.
pub const DEFAULT_TICK_SPACING: f64 = 40.;

const YEAR_MS: f64 = 365.2425 * DAY_MS;
const MONTH_MS: f64 = YEAR_MS / 12.;

const fn unit_ms(unit: TickUnit) -> f64 {
    match unit {
        TickUnit::Millisecond => 1.,
        TickUnit::Second => SECOND_MS,
        TickUnit::Minute => MINUTE_MS,
        TickUnit::Hour => HOUR_MS,
        TickUnit::Day => DAY_MS,
        TickUnit::Week => 7. * DAY_MS,
        TickUnit::Month => MONTH_MS,
        TickUnit::Year => YEAR_MS,
    }
}

/// Rungs in ascending nominal length (the half month sits between the week and the month).
const LADDER: [(TickUnit, u64); 43] = {
    use TickUnit::*;
    [
        (Millisecond, 1), (Millisecond, 2), (Millisecond, 5), (Millisecond, 10), (Millisecond, 20), (Millisecond, 50),
        (Millisecond, 100), (Millisecond, 200), (Millisecond, 500),
        (Second, 1), (Second, 2), (Second, 5), (Second, 10), (Second, 15), (Second, 30),
        (Minute, 1), (Minute, 2), (Minute, 5), (Minute, 10), (Minute, 15), (Minute, 30),
        (Hour, 1), (Hour, 2), (Hour, 3), (Hour, 6), (Hour, 12),
        (Day, 1), (Day, 2),
        (Week, 1),
        (Day, 14),
        (Month, 1), (Month, 3), (Month, 6),
        (Year, 1), (Year, 2), (Year, 5), (Year, 10), (Year, 20), (Year, 50), (Year, 100), (Year, 200), (Year, 500), (Year, 1000),
    ]
};

/// The tick ladder in ascending weight order (`TICK_LEVELS[w - 1].weight == w`).
pub const TICK_LEVELS: [TickLevel; 43] = {
    let mut out = [TickLevel { weight: 0, unit: TickUnit::Millisecond, step: 0, nominal_ms: 0. }; 43];
    let mut i = 0;
    while i < LADDER.len() {
        let (unit, step) = LADDER[i];
        out[i] = TickLevel { weight: (i + 1) as u8, unit, step, nominal_ms: unit_ms(unit) * step as f64 };
        i += 1;
    }
    out
};

/// `tick_weight` for constants: the weight of a rung known to be on the ladder.
const fn rung(unit: TickUnit, step: u64) -> u8 {
    let mut i = 0;
    while i < LADDER.len() {
        if LADDER[i].0 as u8 == unit as u8 && LADDER[i].1 == step {
            return (i + 1) as u8;
        }
        i += 1;
    }
    panic!("not a ladder rung")
}

/// Weight of the `(unit, step)` ladder rung (the TypeScript's default step
/// is 1). An error for a rung that is not on the ladder.
pub fn tick_weight(unit: TickUnit, step: u64) -> Result<u8, String> {
    if let Some(level) = TICK_LEVELS.iter().find(|l| l.unit == unit && l.step == step) {
        return Ok(level.weight);
    }
    let rungs: Vec<String> = TICK_LEVELS.iter().filter(|l| l.unit == unit).map(|l| l.step.to_string()).collect();
    let rungs = if rungs.is_empty() { "none".to_string() } else { rungs.join(", ") };
    Err(format!("No {unit} tick level with step {step}. Available {unit} steps: {rungs}."))
}

/// The level for a weight, or `None` for [`NO_TICK`] and out-of-range weights.
pub fn tick_level(weight: u8) -> Option<&'static TickLevel> {
    TICK_LEVELS.get(usize::from(weight).checked_sub(1)?)
}

/// Weights of the first rung of each unit, for "is this at least a day
/// boundary?" comparisons (`TickWeight::DAY`).
pub struct TickWeight;

impl TickWeight {
    pub const MILLISECOND: u8 = rung(TickUnit::Millisecond, 1);
    pub const SECOND: u8 = rung(TickUnit::Second, 1);
    pub const MINUTE: u8 = rung(TickUnit::Minute, 1);
    pub const HOUR: u8 = rung(TickUnit::Hour, 1);
    pub const DAY: u8 = rung(TickUnit::Day, 1);
    pub const WEEK: u8 = rung(TickUnit::Week, 1);
    pub const MONTH: u8 = rung(TickUnit::Month, 1);
    pub const YEAR: u8 = rung(TickUnit::Year, 1);
}

// ---------------------------------------------------------------------------
// Wall-time calendar arithmetic
// ---------------------------------------------------------------------------

/// Weekday a week starts on: 0 = Sunday … 6 = Saturday. ISO weeks (the default) start on Monday.
pub type WeekStart = u8;
pub const DEFAULT_WEEK_START: WeekStart = 1;

fn assert_step(unit: TickUnit, step: u64) -> Result<(), String> {
    if step < 1 {
        return Err(format!("Calendar step for \"{unit}\" must be a positive integer; received {step}."));
    }
    Ok(())
}

/// Shared validator (also used by the financial time axis).
pub fn assert_week_start(week_start: WeekStart) -> Result<(), String> {
    if week_start > 6 {
        return Err(format!("weekStart must be an integer from 0 (Sunday) to 6 (Saturday); received {week_start}."));
    }
    Ok(())
}

fn modulo(a: f64, n: f64) -> f64 {
    ((a % n) + n) % n
}

/// Days in a month (`month` 1-12).
fn days_in_month(year: f64, month: f64) -> f64 {
    if month == 12. {
        31.
    } else {
        days_from_civil(year, month + 1., 1.) - days_from_civil(year, month, 1.)
    }
}

/// First day (1-based) of the `step`-day period of the month that contains
/// `day`. Periods start on the 1st; a period shorter than half a step at the
/// end of the month joins the previous one (step 14 gives the 1st and 15th).
fn day_of_month_floor(day: f64, step: f64, month_length: f64) -> f64 {
    let mut start = 1. + ((day - 1.) / step).floor() * step;
    if start > 1. && month_length - start + 1. < step / 2. {
        start -= step;
    }
    start
}

/// Start of the `step × unit` bucket containing a wall time.
///
/// Sub-day steps that do not divide a day are aligned to the wall epoch
/// (1970-01-01 00:00). Day steps above 1 count days of the month like d3's
/// `timeDay.every(n)`: periods start on the 1st, and a period shorter than
/// half a step at the month end joins the previous one, so step 2 gives the
/// odd days and step 14 gives the 1st and 15th. Periods that run across
/// month ends (for example n-day bars) are plain day arithmetic instead.
///
/// The TypeScript defaults are `step = 1` and [`DEFAULT_WEEK_START`].
pub fn floor_wall(wall_ms: f64, unit: TickUnit, step: u64, week_start: WeekStart) -> f64 {
    let step_f = step as f64;
    match unit {
        TickUnit::Millisecond | TickUnit::Second | TickUnit::Minute | TickUnit::Hour => {
            let size = unit_ms(unit) * step_f;
            (wall_ms / size).floor() * size
        }
        TickUnit::Day => {
            let days = (wall_ms / DAY_MS).floor();
            if step == 1 || !days.is_finite() {
                return days * DAY_MS;
            }
            let c = civil_from_days(days);
            (days - c.day + day_of_month_floor(c.day, step_f, days_in_month(c.year, c.month))) * DAY_MS
        }
        TickUnit::Week => {
            // Week q starts on day 7q - 4 + weekStart (1970-01-01 was a Thursday).
            let ws = f64::from(week_start);
            let week = (((wall_ms / DAY_MS).floor() + 4. - ws) / 7.).floor();
            (((week / step_f).floor() * step_f) * 7. - 4. + ws) * DAY_MS
        }
        TickUnit::Month => {
            let c = civil_from_days((wall_ms / DAY_MS).floor());
            let index = ((c.year * 12. + c.month - 1.) / step_f).floor() * step_f;
            wall_from_fields((index / 12.).floor(), modulo(index, 12.), 1., 0., 0., 0., 0.)
        }
        TickUnit::Year => {
            let c = civil_from_days((wall_ms / DAY_MS).floor());
            wall_from_fields((c.year / step_f).floor() * step_f, 0., 1., 0., 0., 0., 0.)
        }
    }
}

/// Add `count × step × unit` to a wall time (calendar-aware for months and
/// years). The TypeScript defaults are `step = 1`, `count = 1`.
pub fn add_wall(wall_ms: f64, unit: TickUnit, step: u64, count: f64) -> f64 {
    let step_f = step as f64;
    if unit == TickUnit::Month || unit == TickUnit::Year {
        let days = (wall_ms / DAY_MS).floor();
        let c = civil_from_days(days);
        let months = if unit == TickUnit::Month { step_f * count } else { step_f * count * 12. };
        let target = c.year * 12. + c.month - 1. + months;
        let ty = (target / 12.).floor();
        let tm = modulo(target, 12.);
        // Clamp the day to the target month's length (31 Jan + 1 month = 28/29 Feb).
        let month_length = (wall_from_fields(ty, tm + 1., 1., 0., 0., 0., 0.) - wall_from_fields(ty, tm, 1., 0., 0., 0., 0.)) / DAY_MS;
        return wall_from_fields(ty, tm, c.day.min(month_length), 0., 0., 0., 0.) + (wall_ms - days * DAY_MS);
    }
    wall_ms + unit_ms(unit) * step_f * count
}

/// The next `step × unit` bucket start after the bucket start `wall_ms`.
fn next_boundary(wall_ms: f64, unit: TickUnit, step: u64) -> f64 {
    if unit != TickUnit::Day || step == 1 {
        return add_wall(wall_ms, unit, step, 1.);
    }
    let next = wall_ms + step as f64 * DAY_MS;
    if floor_wall(next, unit, step, DEFAULT_WEEK_START) == next {
        return next;
    }
    // The month ended, or its short tail joined this period: the next period is the 1st.
    add_wall(floor_wall(wall_ms, TickUnit::Month, 1, DEFAULT_WEEK_START), TickUnit::Month, 1, 1.)
}

/// Start (UTC ms) of the local `step × unit` period containing `utc_ms`, for
/// example the local Monday 00:00 of its week or the first of its quarter.
/// A local midnight that does not exist (a DST gap) resolves forward. Day
/// steps above 1 count days of the month (see [`floor_wall`]).
///
/// Sub-day periods inside the hour repeated when clocks fall back belong to
/// the pass that contains `utc_ms`: in New York on 3 Nov 2024, 06:30Z (01:30
/// EST, the second 01:30) floors to the hour at 06:00Z (01:00 EST), not to
/// 05:00Z (01:00 EDT) an hour earlier.
pub fn floor_to_calendar(utc_ms: f64, unit: TickUnit, step: u64, zone: &TimeZone, week_start: WeekStart) -> Result<f64, String> {
    assert_step(unit, step)?;
    assert_week_start(week_start)?;
    if !utc_ms.is_finite() {
        return Ok(f64::NAN);
    }
    let floored = floor_wall(zone.to_wall(utc_ms), unit, step, week_start);
    if unit_ms(unit) < DAY_MS && zone.fixed_offset().is_none() {
        // A repeated wall time has two instants; the later one starts the period
        // when it is not after the instant (the second pass through the hour).
        let later = zone.from_wall(floored, Disambiguation::Later);
        if later <= utc_ms && zone.to_wall(later) == floored {
            return Ok(later);
        }
    }
    let utc = zone.from_wall(floored, Disambiguation::Compatible);
    // Defensive: a period start resolved forward out of a DST gap must never
    // lie after the instant it contains.
    Ok(if utc > utc_ms { zone.from_wall(floored, Disambiguation::Earlier) } else { utc })
}

/// Add `count × step × unit` of local calendar time to a UTC instant.
pub fn add_calendar(utc_ms: f64, unit: TickUnit, step: u64, count: f64, zone: &TimeZone) -> Result<f64, String> {
    assert_step(unit, step)?;
    if !utc_ms.is_finite() {
        return Ok(f64::NAN);
    }
    // Fixed-length units are exact elapsed time; calendar units keep the local clock time.
    if !matches!(unit, TickUnit::Day | TickUnit::Week | TickUnit::Month | TickUnit::Year) {
        return Ok(utc_ms + unit_ms(unit) * step as f64 * count);
    }
    Ok(zone.from_wall(add_wall(zone.to_wall(utc_ms), unit, step, count), Disambiguation::Compatible))
}

// ---------------------------------------------------------------------------
// Weights
// ---------------------------------------------------------------------------

/// Sub-day rungs, heaviest first.
fn sub_day_levels() -> impl Iterator<Item = &'static TickLevel> {
    TICK_LEVELS.iter().rev().filter(|l| unit_ms(l.unit) < DAY_MS)
}

/// Rungs of one unit, heaviest first.
fn levels_of(unit: TickUnit) -> impl Iterator<Item = &'static TickLevel> {
    TICK_LEVELS.iter().rev().filter(move |l| l.unit == unit)
}

/// Day and week rungs, heaviest first (half month, week, 2 days, day).
fn day_levels() -> impl Iterator<Item = &'static TickLevel> {
    TICK_LEVELS.iter().rev().filter(|l| l.unit == TickUnit::Day || l.unit == TickUnit::Week)
}

/// Weight of the most significant boundary between two wall times: the
/// highest level whose bucket differs, or [`NO_TICK`] for equal wall
/// times. It compares wall times only, so it cannot tell a duplicate bar from
/// the repeated hour after clocks fall back (01:00 EDT and 01:00 EST read the
/// same). [`compute_tick_weights`] tells them apart by their UTC times.
pub fn boundary_weight(prev_wall: f64, wall: f64, week_start: WeekStart) -> u8 {
    if !prev_wall.is_finite() || !wall.is_finite() || prev_wall == wall {
        return NO_TICK;
    }
    let prev_day = (prev_wall / DAY_MS).floor();
    let day = (wall / DAY_MS).floor();
    if prev_day != day {
        let a = civil_from_days(prev_day);
        let b = civil_from_days(day);
        for level in levels_of(TickUnit::Year) {
            let step = level.step as f64;
            if (a.year / step).floor() != (b.year / step).floor() {
                return level.weight;
            }
        }
        let am = a.year * 12. + a.month - 1.;
        let bm = b.year * 12. + b.month - 1.;
        for level in levels_of(TickUnit::Month) {
            let step = level.step as f64;
            if (am / step).floor() != (bm / step).floor() {
                return level.weight;
            }
        }
        // Same month from here on.
        let length = days_in_month(b.year, b.month);
        let ws = f64::from(week_start);
        for level in day_levels() {
            if level.unit == TickUnit::Week {
                if ((prev_day + 4. - ws) / 7.).floor() != ((day + 4. - ws) / 7.).floor() {
                    return level.weight;
                }
            } else if level.step == 1
                || day_of_month_floor(a.day, level.step as f64, length) != day_of_month_floor(b.day, level.step as f64, length)
            {
                return level.weight;
            }
        }
    }
    for level in sub_day_levels() {
        let size = level.nominal_ms;
        if (prev_wall / size).floor() != (wall / size).floor() {
            return level.weight;
        }
    }
    NO_TICK
}

/// Weight of the most significant boundary a wall time sits exactly on (used for the first bar).
pub fn aligned_weight(wall: f64, week_start: WeekStart) -> u8 {
    if !wall.is_finite() {
        return NO_TICK;
    }
    for level in TICK_LEVELS.iter().rev() {
        if floor_wall(wall, level.unit, level.step, week_start) == wall {
            return level.weight;
        }
    }
    NO_TICK
}

/// Anything with a time (UTC ms): a bar, a bare timestamp.
pub trait TimedPoint {
    fn time(&self) -> f64;
}

impl TimedPoint for Bar {
    fn time(&self) -> f64 {
        self.time
    }
}

impl TimedPoint for f64 {
    fn time(&self) -> f64 {
        *self
    }
}

impl<T: TimedPoint + ?Sized> TimedPoint for &T {
    fn time(&self) -> f64 {
        (**self).time()
    }
}

/// Weight of a bar at `wall` that follows a bar at `prev_wall`.
///
/// Normally this is the heaviest boundary crossed since the previous bar. When
/// the local clock went back (a later instant with an equal or earlier wall
/// time: the repeated hour after clocks fall back), the bar starts the repeated
/// stretch. It then weighs as much as the heaviest sub-day rung it sits on or
/// crosses, so the second 01:00 is labelled like the first. It never weighs a
/// day or more, because the date has not changed.
fn step_weight(prev_time: f64, prev_wall: f64, time: f64, wall: f64, week_start: WeekStart) -> u8 {
    let crossed = boundary_weight(prev_wall, wall, week_start);
    if !(time > prev_time && wall <= prev_wall) {
        return crossed;
    }
    crossed.max(aligned_weight(wall, week_start)).min(TickWeight::DAY - 1)
}

/// What [`compute_tick_weights`] takes besides the points and the zone.
#[derive(Debug, Clone, Default)]
pub struct TickWeightOptions {
    /// Default [`DEFAULT_WEEK_START`].
    pub week_start: Option<WeekStart>,
    /// Storage to reuse when it holds at least one entry per point.
    pub out: Option<Vec<u8>>,
    /// First index to (re)compute; default 0.
    pub start: usize,
}

/// Per-bar tick weights for a time-sorted series.
///
/// Each bar carries the heaviest calendar boundary crossed since the previous
/// bar. The first bar of the series weighs what a session open on its local
/// day weighs after an overnight gap (the weight of that day's midnight: at
/// least a day, a month on the 1st), so an intraday series that starts at a
/// 09:30 open is labelled with its date, and loading an earlier history page
/// does not change its weight. Bars in a repeated fall-back hour are weighted
/// like the first pass through it (see `step_weight`), and only a true
/// duplicate (an equal UTC time) weighs [`NO_TICK`].
///
/// `options.out` is reused when it is large enough (its length is kept), and
/// only indices from `options.start` are (re)computed, so appending live bars
/// costs O(appended). Fresh storage has exactly one entry per point.
pub fn compute_tick_weights<P: TimedPoint>(points: &[P], zone: &TimeZone, options: TickWeightOptions) -> Result<Vec<u8>, String> {
    let week_start = options.week_start.unwrap_or(DEFAULT_WEEK_START);
    assert_week_start(week_start)?;
    let n = points.len();
    let mut out = match options.out {
        Some(out) if out.len() >= n => out,
        _ => vec![0; n],
    };
    let start = options.start.min(n);
    let mut prev_time = if start > 0 { points[start - 1].time() } else { f64::NAN };
    let mut prev_wall = zone.to_wall(prev_time);
    for (i, point) in points.iter().enumerate().skip(start) {
        let time = point.time();
        let wall = zone.to_wall(time);
        out[i] = if i == 0 {
            aligned_weight(floor_wall(wall, TickUnit::Day, 1, week_start), week_start)
        } else {
            step_weight(prev_time, prev_wall, time, wall, week_start)
        };
        prev_time = time;
        prev_wall = wall;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct TickLabelOptions<'a> {
    /// BCP 47 locale for month names and digits; `""` is "en-US". Checked,
    /// but labels are `en-US` (see [`crate::util::intl`]).
    pub locale: &'a str,
    /// `H23` (the default, 09:30 / 17:00) or `H12` (9:30 AM / 5:00 PM).
    pub hour_cycle: Option<HourCycle>,
}

/// Labels for ticks (see [`TickLabeler::label`]).
#[derive(Debug, Clone, Copy)]
pub struct TickLabeler {
    year: DateTimeFormat,
    month: DateTimeFormat,
    day: DateTimeFormat,
    minute: DateTimeFormat,
    second: DateTimeFormat,
}

impl TickLabeler {
    /// Label for a tick of `weight` at wall time `wall_ms`: "2025", "Feb", "14",
    /// "09:30", "09:30:15", ".250". Empty for a wall time Intl cannot format
    /// (non-finite, or outside the Date range).
    pub fn label(&self, wall_ms: f64, weight: u8) -> String {
        if !(-MAX_DATE_MS..=MAX_DATE_MS).contains(&wall_ms) {
            return String::new();
        }
        let unit = tick_level(weight).map_or(TickUnit::Millisecond, |l| l.unit);
        match unit {
            TickUnit::Year => self.year.format(wall_ms),
            TickUnit::Month => self.month.format(wall_ms),
            TickUnit::Week | TickUnit::Day => self.day.format(wall_ms),
            TickUnit::Hour | TickUnit::Minute => self.minute.format(wall_ms),
            TickUnit::Second => self.second.format(wall_ms),
            TickUnit::Millisecond => format!(".{:0>3}", js_number_to_string(modulo(wall_ms, SECOND_MS))),
        }
    }
}

/// The labeler for `(locale, hour_cycle)`. The TypeScript cached one per
/// key; a labeler here is a few small values. An invalid locale is an error.
pub fn tick_labeler(options: &TickLabelOptions) -> Result<TickLabeler, String> {
    resolve_locale(options.locale)?;
    let hour_cycle = options.hour_cycle.unwrap_or(HourCycle::H23);

    // Wall milliseconds are formatted as UTC so no second zone conversion happens.
    let base = DateTimeFormatOptions { time_zone: Some(utc_zone()), ..DateTimeFormatOptions::default() };
    let clock = match hour_cycle {
        HourCycle::H12 => DateTimeFormatOptions {
            hour: Some(NumericStyle::Numeric),
            minute: Some(NumericStyle::TwoDigit),
            hour_cycle: Some(HourCycle::H12),
            ..base
        },
        HourCycle::H23 => DateTimeFormatOptions {
            hour: Some(NumericStyle::TwoDigit),
            minute: Some(NumericStyle::TwoDigit),
            hour_cycle: Some(HourCycle::H23),
            ..base
        },
    };
    Ok(TickLabeler {
        year: date_time_format(DateTimeFormatOptions { year: Some(NumericStyle::Numeric), ..base }),
        month: date_time_format(DateTimeFormatOptions { month: Some(MonthStyle::Short), ..base }),
        day: date_time_format(DateTimeFormatOptions { day: Some(NumericStyle::Numeric), ..base }),
        minute: date_time_format(clock),
        second: date_time_format(DateTimeFormatOptions { second: Some(NumericStyle::TwoDigit), ..clock }),
    })
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct CalendarTick {
    /// UTC instant of the tick (for bar ticks, the bar's own timestamp).
    pub time: f64,
    /// Offset in CSS pixels from the start of the visible range.
    pub x: f64,
    pub weight: u8,
    pub unit: TickUnit,
    pub label: String,
    /// Bar index (bar ticks only).
    pub index: Option<usize>,
}

/// What a custom tick [`TickSelectionOptions::format`] function receives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickFormatInput {
    /// UTC instant of the tick.
    pub time: f64,
    /// Local wall time of the tick (read its fields with `fields_from_wall`).
    pub wall: f64,
    pub weight: u8,
    /// Unit and step of the tick's ladder rung (a `day` step of 14 is a half month).
    pub unit: TickUnit,
    pub step: u64,
    /// Bar index (bar ticks only).
    pub index: Option<usize>,
}

/// A label width measurement, for example `ctx.measure_text(s).width`.
pub type MeasureFn<'a> = &'a dyn Fn(&str) -> f64;
/// A custom label: the tick and the default label in, the label out.
pub type TickFormatFn<'a> = &'a dyn Fn(&TickFormatInput, &str) -> String;

#[derive(Clone, Copy, Default)]
pub struct TickSelectionOptions<'a> {
    pub labels: TickLabelOptions<'a>,
    /// Minimum distance between tick positions in CSS pixels. Default [`DEFAULT_TICK_SPACING`].
    pub min_spacing: Option<f64>,
    /// Optional label width measurement. When given, two ticks must also be
    /// far enough apart for their centred labels not to overlap:
    /// `(wa + wb) / 2 + label_gap`.
    pub measure: Option<MeasureFn<'a>>,
    /// Optional custom label, for example "14 Feb" for day ticks or "Feb 2025"
    /// for month ticks. It receives the tick and the default label. Labels
    /// are formatted before they are measured, so `measure` and the collision
    /// checks see the final text.
    pub format: Option<TickFormatFn<'a>>,
    /// Extra space between measured labels. Default 8.
    pub label_gap: Option<f64>,
    /// Upper bound on the number of ticks.
    pub max_ticks: Option<usize>,
    /// Local weekday that starts a week. Default Monday (1).
    pub week_start: Option<WeekStart>,
}

#[derive(Debug, Clone)]
struct Candidate {
    time: f64,
    wall: f64,
    /// Wall time of the previous bar (or just before the boundary), to re-derive crossings.
    prev_wall: f64,
    x: f64,
    weight: u8,
    /// Bar index, or -1 for a continuous axis.
    index: i64,
    label: RefCell<Option<String>>,
    width: Cell<f64>,
}

impl Candidate {
    fn new(time: f64, wall: f64, prev_wall: f64, x: f64, weight: u8, index: i64) -> Candidate {
        Candidate { time, wall, prev_wall, x, weight, index, label: RefCell::new(None), width: Cell::new(0.) }
    }

    /// The same tick at another weight, label not yet formatted.
    fn reweighted(&self, weight: u8) -> Candidate {
        Candidate::new(self.time, self.wall, self.prev_wall, self.x, weight, self.index)
    }
}

struct Selector<'a> {
    min_spacing: f64,
    label_gap: f64,
    measure: Option<MeasureFn<'a>>,
    format: Option<TickFormatFn<'a>>,
    /// `f64::INFINITY` when unbounded.
    max_ticks: f64,
    week_start: WeekStart,
    labeler: TickLabeler,
}

/// Shared validator (also used by the financial time axis).
pub fn assert_min_spacing(min_spacing: f64) -> Result<(), String> {
    if !min_spacing.is_finite() || min_spacing <= 0. {
        return Err(format!("minSpacing must be a positive number of pixels; received {}.", js_number_to_string(min_spacing)));
    }
    Ok(())
}

fn make_selector<'a>(options: &TickSelectionOptions<'a>) -> Result<Selector<'a>, String> {
    let min_spacing = options.min_spacing.unwrap_or(DEFAULT_TICK_SPACING);
    assert_min_spacing(min_spacing)?;
    let max_ticks = options.max_ticks.map_or(f64::INFINITY, |n| n as f64);
    if max_ticks < 1. {
        return Err(format!("maxTicks must be at least 1; received {max_ticks}."));
    }
    let week_start = options.week_start.unwrap_or(DEFAULT_WEEK_START);
    assert_week_start(week_start)?;
    Ok(Selector {
        min_spacing,
        label_gap: options.label_gap.unwrap_or(8.),
        measure: options.measure,
        format: options.format,
        max_ticks,
        week_start,
        labeler: tick_labeler(&options.labels)?,
    })
}

fn label_of(s: &Selector, c: &Candidate) -> String {
    if let Some(label) = c.label.borrow().as_ref() {
        return label.clone();
    }
    let mut label = s.labeler.label(c.wall, c.weight);
    if let Some(format) = s.format {
        if let Some(level) = tick_level(c.weight) {
            let input = TickFormatInput {
                time: c.time,
                wall: c.wall,
                weight: c.weight,
                unit: level.unit,
                step: level.step,
                index: usize::try_from(c.index).ok(),
            };
            label = format(&input, &label);
        }
    }
    let width = match s.measure {
        Some(measure) => {
            let w = measure(&label);
            if w.is_nan() {
                0.
            } else {
                w.max(0.)
            }
        }
        None => 0.,
    };
    c.width.set(width);
    *c.label.borrow_mut() = Some(label.clone());
    label
}

fn required(s: &Selector, a: &Candidate, b: &Candidate) -> f64 {
    if s.measure.is_none() {
        return s.min_spacing;
    }
    label_of(s, a);
    label_of(s, b);
    s.min_spacing.max((a.width.get() + b.width.get()) / 2. + s.label_gap)
}

/// Index of the first accepted tick with `x >= x`.
fn lower_bound(cands: &[Candidate], list: &[usize], x: f64) -> usize {
    list.partition_point(|&i| cands[i].x < x)
}

fn fits(s: &Selector, cands: &[Candidate], accepted: &[usize], c: usize) -> bool {
    let at = lower_bound(cands, accepted, cands[c].x);
    if let Some(&right) = accepted.get(at) {
        if cands[right].x - cands[c].x < required(s, &cands[c], &cands[right]) {
            return false;
        }
    }
    if let Some(&left) = at.checked_sub(1).and_then(|i| accepted.get(i)) {
        if cands[c].x - cands[left].x < required(s, &cands[left], &cands[c]) {
            return false;
        }
    }
    true
}

fn merge_by_x(cands: &[Candidate], a: &[usize], b: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if j >= b.len() || (i < a.len() && cands[a[i]].x <= cands[b[j]].x) {
            out.push(a[i]);
            i += 1;
        } else {
            out.push(b[j]);
            j += 1;
        }
    }
    out
}

/// A set of weights (bit `w` for weight `w`; the ladder has 43 rungs).
type WeightSet = u64;

const fn weight_set(weights: &[u8]) -> WeightSet {
    let mut set = 0;
    let mut i = 0;
    while i < weights.len() {
        set |= 1 << weights[i];
        i += 1;
    }
    set
}

fn has(set: WeightSet, weight: u8) -> bool {
    weight < 64 && set & (1 << weight) != 0
}

use TickUnit::{Day as D, Hour as H, Millisecond as Ms, Minute as Mi, Second as S, Week as W, Year as Y};

const TWO_FAMILY: [u8; 6] = [rung(Ms, 2), rung(Ms, 20), rung(Ms, 200), rung(Y, 2), rung(Y, 20), rung(Y, 200)];
const FIVE_FAMILY: [u8; 6] = [rung(Ms, 5), rung(Ms, 50), rung(Ms, 500), rung(Y, 5), rung(Y, 50), rung(Y, 500)];
const MONTH_DAYS: [u8; 2] = [rung(D, 2), rung(D, 14)];

/// Rungs each track leaves out (see the module comment). Every track is a
/// nested chain apart from weeks in months.
const TRACKS: [WeightSet; 3] = [
    // quarter: 1/5/15/30 s and min, 1/3/6/12 h, weeks, 5-year rungs.
    weight_set(&TWO_FAMILY) | weight_set(&[rung(S, 2), rung(S, 10), rung(Mi, 2), rung(Mi, 10), rung(H, 2)]) | weight_set(&MONTH_DAYS),
    // decimal: 1/5/10/30 s and min, 1/3/6/12 h, weeks, 5-year rungs.
    weight_set(&TWO_FAMILY) | weight_set(&[rung(S, 2), rung(S, 15), rung(Mi, 2), rung(Mi, 15), rung(H, 2)]) | weight_set(&MONTH_DAYS),
    // binary: 1/2/10/30 s and min, 1/2/6/12 h, odd days, half months, 2-year rungs.
    weight_set(&FIVE_FAMILY) | weight_set(&[rung(S, 5), rung(S, 15), rung(Mi, 5), rung(Mi, 15), rung(H, 3), rung(W, 1)]),
];
const TRACK_SPECIFIC: WeightSet = TRACKS[0] | TRACKS[1] | TRACKS[2];

/// Re-derive a candidate's weight on a track: the heaviest rung of the track
/// it crosses. A bar where the local clock went back (the repeated fall-back
/// hour) also counts the rungs it sits on, as in `step_weight`.
fn on_track(c: &Candidate, excluded: WeightSet, week_start: WeekStart) -> Candidate {
    if !has(excluded, c.weight) {
        return c.clone();
    }
    let back = c.wall <= c.prev_wall;
    for w in (NO_TICK + 1..c.weight).rev() {
        if has(excluded, w) {
            continue;
        }
        let TickLevel { unit, step, .. } = TICK_LEVELS[usize::from(w) - 1];
        let floor = floor_wall(c.wall, unit, step, week_start);
        if floor_wall(c.prev_wall, unit, step, week_start) != floor || (back && floor == c.wall) {
            return c.reweighted(w);
        }
    }
    c.reweighted(NO_TICK)
}

/// Pixel extent of the visible axis, `[start, end]`.
type Extent = (f64, f64);

fn select_best(s: &Selector, candidates: &[Candidate], extent: Extent) -> Vec<Candidate> {
    let pick = |cands: &[Candidate]| -> Vec<Candidate> { select(s, cands, extent).into_iter().map(|i| cands[i].clone()).collect() };
    if !candidates.iter().any(|c| has(TRACK_SPECIFIC, c.weight)) {
        return pick(candidates);
    }
    let mut best: Option<Vec<Candidate>> = None;
    for excluded in TRACKS {
        let track: Vec<Candidate> = candidates.iter().map(|c| on_track(c, excluded, s.week_start)).collect();
        let picked = pick(&track);
        if best.as_ref().is_none_or(|b| picked.len() > b.len()) {
            best = Some(picked);
        }
    }
    best.unwrap_or_default()
}

/// Pick ticks from `cands` (sorted by x) on one track. See the module
/// comment for the level-by-level rule and the two fallbacks. Returns
/// indices into `cands`, sorted by x.
fn select(s: &Selector, cands: &[Candidate], extent: Extent) -> Vec<usize> {
    let mut groups: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
    for (i, c) in cands.iter().enumerate() {
        if c.weight == NO_TICK {
            continue;
        }
        groups.entry(c.weight).or_default().push(i);
    }
    let weights: Vec<u8> = groups.keys().rev().copied().collect();

    let mut accepted: Vec<usize> = Vec::new();
    let mut rejected_from = weights.len();
    for (w, &weight) in weights.iter().enumerate() {
        let nominal = tick_level(weight).map_or(1., |l| l.nominal_ms);
        match admit_level(s, cands, &accepted, &groups[&weight], nominal) {
            Some(survivors) if ((accepted.len() + survivors.len()) as f64) <= s.max_ticks => {
                accepted = merge_by_x(cands, &accepted, &survivors);
            }
            _ => {
                rejected_from = w;
                break;
            }
        }
    }

    if rejected_from < weights.len() && (accepted.len() as f64) < s.max_ticks {
        let refused: Vec<&[usize]> = weights[rejected_from..].iter().map(|w| groups[w].as_slice()).collect();
        // Room for two ticks means two ticks: a lone label cannot show a scale.
        let wanted = 2f64.min(((extent.1 - extent.0) / s.min_spacing).floor()).min(s.max_ticks);
        if (accepted.len() as f64) < wanted {
            accepted = fill_sparse(s, cands, &accepted, &refused, wanted);
        }
        if (accepted.len() as f64) < wanted {
            let all: Vec<&[usize]> = weights.iter().map(|w| groups[w].as_slice()).collect();
            if let Some(spread) = spread_out(s, cands, &all, wanted) {
                accepted = spread;
            }
        }
        accepted = fill_holes(s, cands, accepted, &refused, extent);
    }
    accepted
}

/// Last resort for a narrow axis where one heavy tick in the middle blocks
/// every neighbour (a 2030 label on a 65 px axis of ten years, with 2026 and
/// 2034 each 26 px away). Pool the levels heaviest first and pick ticks left
/// to right, which fits the most labels a pool allows; the first pool that
/// yields `wanted` ticks wins. Returns `None` when no pool does.
fn spread_out(s: &Selector, cands: &[Candidate], groups: &[&[usize]], wanted: f64) -> Option<Vec<usize>> {
    let mut pool: Vec<usize> = Vec::new();
    for group in groups {
        pool = merge_by_x(cands, &pool, group);
        let mut out: Vec<usize> = Vec::new();
        for &c in &pool {
            if (out.len() as f64) >= s.max_ticks {
                break;
            }
            if fits(s, cands, &out, c) {
                out.push(c);
            }
        }
        if (out.len() as f64) >= wanted {
            return Some(out);
        }
    }
    None
}

/// Admit one level's candidates next to the heavier ticks already accepted,
/// or return `None` when the level is too dense.
///
/// Two ticks that are too close in pixels and roughly one rung interval apart
/// in time (0.9-1.5x its nominal length) mean the rung itself is crowded: a
/// 28-day February at 1.4 px/day, or a trading year of 260 bars at 0.15
/// px/bar. Admitting part of such a level produces irregular labels ("Jan Feb
/// Apr"), so the whole level is refused. A conflict with a tick much nearer or
/// farther in time comes from the data or from a non-nested heavier rung (a
/// 09:30 session open beside 10:00, a Monday beside the 1st of the month, two
/// sparse bars either side of an hour-long gap); only the finer tick is dropped.
fn admit_level(s: &Selector, cands: &[Candidate], accepted: &[usize], group: &[usize], nominal_ms: f64) -> Option<Vec<usize>> {
    let crowded = |a: &Candidate, b: &Candidate| -> bool {
        let t = (b.time - a.time).abs();
        t >= 0.9 * nominal_ms && t <= 1.5 * nominal_ms
    };
    let mut kept: Vec<usize> = Vec::new();
    for &c in group {
        let at = lower_bound(cands, accepted, cands[c].x);
        let neighbours = [at.checked_sub(1).and_then(|i| accepted.get(i)).copied(), accepted.get(at).copied(), kept.last().copied()];
        let mut drop = false;
        for n in neighbours.into_iter().flatten() {
            if (cands[c].x - cands[n].x).abs() >= required(s, &cands[n], &cands[c]) {
                continue;
            }
            if crowded(&cands[n], &cands[c]) {
                return None;
            }
            drop = true;
        }
        if !drop {
            kept.push(c);
        }
    }
    Some(kept)
}

/// The regular result has fewer ticks than the axis has room for (a crowded
/// top level, or a single heavier boundary in view). Admit refused levels
/// greedily, heaviest first, until `wanted` ticks are on the axis. Greedy
/// admission of an evenly spaced level keeps every other (or every third)
/// tick, so the result is still close to regular.
fn fill_sparse(s: &Selector, cands: &[Candidate], accepted: &[usize], refused: &[&[usize]], wanted: f64) -> Vec<usize> {
    let mut out = accepted.to_vec();
    for group in refused {
        for &c in group.iter() {
            if (out.len() as f64) >= s.max_ticks {
                return out;
            }
            if fits(s, cands, &out, c) {
                let at = lower_bound(cands, &out, cands[c].x);
                out.insert(at, c);
            }
        }
        if (out.len() as f64) >= wanted {
            break;
        }
    }
    out
}

/// Regular data never produces holes: every accepted gap, and each axis end,
/// is within a small factor of the median gap. Sparse or irregular bars can,
/// and there finer labels are better than an empty stretch of axis.
fn fill_holes(s: &Selector, cands: &[Candidate], accepted: Vec<usize>, finer_groups: &[&[usize]], extent: Extent) -> Vec<usize> {
    if accepted.is_empty() || (accepted.len() as f64) >= s.max_ticks {
        return accepted;
    }
    let mut gaps: Vec<f64> = accepted.windows(2).map(|w| cands[w[1]].x - cands[w[0]].x).collect();
    gaps.sort_by(f64::total_cmp);
    let median = gaps.get(gaps.len() >> 1).copied().unwrap_or(0.);
    let threshold = (2.5 * median).max(3. * s.min_spacing);
    // The axis ends act as anchors, so a stretch without labels at either end is a hole too.
    let first = cands[accepted[0]].x;
    let last = cands[accepted[accepted.len() - 1]].x;
    let mut anchors = Vec::with_capacity(accepted.len() + 2);
    anchors.push(extent.0.min(first) - 1e-9);
    anchors.extend(accepted.iter().map(|&i| cands[i].x));
    anchors.push(extent.1.max(last) + 1e-9);
    let holes: Vec<(f64, f64)> = anchors.windows(2).filter(|w| w[1] - w[0] > threshold).map(|w| (w[0], w[1])).collect();
    if holes.is_empty() {
        return accepted;
    }

    let mut out = accepted;
    for group in finer_groups {
        for &c in group.iter() {
            if (out.len() as f64) >= s.max_ticks {
                return out;
            }
            let x = cands[c].x;
            if !holes.iter().any(|&(a, b)| x > a && x < b) {
                continue;
            }
            if fits(s, cands, &out, c) {
                let at = lower_bound(cands, &out, x);
                out.insert(at, c);
            }
        }
    }
    out
}

fn to_tick(s: &Selector, c: &Candidate, with_index: bool) -> CalendarTick {
    CalendarTick {
        time: c.time,
        x: c.x,
        weight: c.weight,
        unit: tick_level(c.weight).map_or(TickUnit::Millisecond, |l| l.unit),
        label: label_of(s, c),
        index: if with_index { usize::try_from(c.index).ok() } else { None },
    }
}

// ---------------------------------------------------------------------------
// Continuous ranges (native /chart time scales)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct CalendarTickOptions<'a> {
    /// Visible range start (UTC ms).
    pub from: f64,
    /// Visible range end (UTC ms).
    pub to: f64,
    /// Pixel width of `[from, to]`.
    pub width: f64,
    /// Display time zone; UTC when `None`.
    pub time_zone: Option<&'a TimeZone>,
    pub selection: TickSelectionOptions<'a>,
}

/// Guard against pathological inputs building millions of candidates.
const MAX_CANDIDATES: f64 = 20_000.;

/// Continuous ranges end a day inside the Date range, so local wall times stay formattable.
const MAX_TICK_RANGE_MS: f64 = MAX_DATE_MS - DAY_MS;

/// Calendar-aligned, weighted ticks for a continuous time range.
///
/// Every boundary of every rung whose nominal spacing reaches a quarter of
/// `min_spacing` is generated in local time, then selected level by level on
/// each track. The rungs below `min_spacing` only feed the fallbacks. When the
/// result is still sparse (fewer than two ticks on an axis with room for
/// two), selection runs once more with rungs down to 1/16 of `min_spacing`,
/// so a lone tick can get a neighbour on even a 100 px axis. That retry only
/// happens on narrow axes, where the extra candidates are few.
pub fn calendar_ticks(options: &CalendarTickOptions) -> Result<Vec<CalendarTick>, String> {
    let s = make_selector(&options.selection)?;
    let from = options.from;
    let to = options.to;
    let width = options.width;
    if !from.is_finite() || !to.is_finite() {
        return Err(format!(
            "calendarTicks needs a finite time range; received [{}, {}].",
            js_number_to_string(from),
            js_number_to_string(to)
        ));
    }
    if from.abs() > MAX_TICK_RANGE_MS || to.abs() > MAX_TICK_RANGE_MS {
        return Err(format!(
            "calendarTicks range [{}, {}] must lie within ±{} ms: the Date range \
             (±8.64e15 ms, about 273,790 years either side of 1970) less a day, so every local time stays representable.",
            js_number_to_string(from),
            js_number_to_string(to),
            js_number_to_string(MAX_TICK_RANGE_MS)
        ));
    }
    if !width.is_finite() || width < 0. {
        return Err(format!("calendarTicks width must be a non-negative number of pixels; received {}.", js_number_to_string(width)));
    }
    let zone = options.time_zone.unwrap_or_else(|| utc_zone());
    let lo = from.min(to);
    let hi = from.max(to);
    if width == 0. {
        return Ok(Vec::new());
    }
    if hi == lo {
        let wall = zone.to_wall(lo);
        let c = Candidate::new(lo, wall, wall - 1., 0., aligned_weight(wall, s.week_start), -1);
        return Ok(if c.weight == NO_TICK { Vec::new() } else { vec![to_tick(&s, &c, false)] });
    }
    let extent: Extent = (0., width);
    let mut ticks = select_best(&s, &range_candidates(&s, zone, lo, hi, width, 4.), extent);
    if (ticks.len() as f64) < 2f64.min((width / s.min_spacing).floor()).min(s.max_ticks) {
        let deeper = select_best(&s, &range_candidates(&s, zone, lo, hi, width, 16.), extent);
        if deeper.len() > ticks.len() {
            ticks = deeper;
        }
    }
    Ok(ticks.iter().map(|c| to_tick(&s, c, false)).collect())
}

/// Every boundary in `[lo, hi]` of the rungs whose nominal spacing is at
/// least `min_spacing / depth` pixels, sorted by x. Each boundary carries the
/// weight of the heaviest rung it sits on.
///
/// Levels are generated coarsest first and only whole: when the next finer
/// rung would push the total past `MAX_CANDIDATES` it (and every finer
/// rung) is left out. A very wide axis therefore loses its finest fallback
/// rungs, never the right-hand part of its heavier ticks.
fn range_candidates(s: &Selector, zone: &TimeZone, lo: f64, hi: f64, width: f64, depth: f64) -> Vec<Candidate> {
    let px_per_ms = width / (hi - lo);
    let first = TICK_LEVELS.iter().position(|l| l.nominal_ms * px_per_ms >= s.min_spacing / depth).unwrap_or(TICK_LEVELS.len() - 1);

    let mut seen: HashSet<u64> = HashSet::new();
    let mut out: Vec<Candidate> = Vec::new();
    // Wall times of instants in [lo, hi] lie between these bounds: a short range
    // holds at most one transition, so the endpoint offsets bracket it; a long
    // range is padded by a day, which costs few steps at its coarse rung.
    let off_lo = zone.offset(lo);
    let off_hi = zone.offset(hi);
    let pad = if hi - lo >= 2. * DAY_MS { DAY_MS } else { 0. };
    let wall_from = lo + off_lo.min(off_hi) - pad;
    let wall_to = hi + off_lo.max(off_hi) + pad;
    for level in TICK_LEVELS[first..].iter().rev() {
        // Upper bound on this rung's boundaries (twice per repeated hour at most).
        let estimate = (wall_to - wall_from) / level.nominal_ms + 3.;
        if out.len() as f64 + estimate > MAX_CANDIDATES {
            break;
        }
        let sub_day = unit_ms(level.unit) < DAY_MS;
        let mut b = floor_wall(wall_from, level.unit, level.step, s.week_start);
        while b <= wall_to {
            for utc in instants_for_wall(zone, b, sub_day) {
                // Coarser rungs were generated first, so a shared instant keeps its heavier weight.
                if !(lo..=hi).contains(&utc) || !seen.insert(utc.to_bits()) {
                    continue;
                }
                let wall = zone.to_wall(utc);
                out.push(Candidate::new(utc, wall, wall - 1., (utc - lo) * px_per_ms, level.weight, -1));
            }
            b = next_boundary(b, level.unit, level.step);
        }
    }
    out.sort_by(|a, b| a.x.total_cmp(&b.x));
    out
}

/// UTC instants whose local wall time is `wall`. Sub-day boundaries in a
/// repeated hour occur twice and boundaries in a skipped hour never; a
/// skipped local midnight still starts its day (resolved forward).
fn instants_for_wall(zone: &TimeZone, wall: f64, sub_day: bool) -> Vec<f64> {
    if let Some(fixed) = zone.fixed_offset() {
        return vec![wall - fixed];
    }
    let earlier = zone.from_wall(wall, Disambiguation::Earlier);
    let later = zone.from_wall(wall, Disambiguation::Later);
    if earlier != later {
        let earlier_exists = zone.to_wall(earlier) == wall;
        let later_exists = zone.to_wall(later) == wall;
        if earlier_exists && later_exists {
            return if sub_day { vec![earlier, later] } else { vec![earlier] };
        }
        if !earlier_exists && !later_exists {
            return if sub_day { Vec::new() } else { vec![zone.from_wall(wall, Disambiguation::Compatible)] };
        }
    }
    vec![earlier]
}

// ---------------------------------------------------------------------------
// Logical bar axes (financial widget: gapped sessions)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct BarTickOptions<'a, P: TimedPoint> {
    /// Time-sorted bars (only `time` is read).
    pub bars: &'a [P],
    /// Weights from [`compute_tick_weights`] for the same bars and zone.
    pub weights: &'a [u8],
    /// First visible logical index (fractional).
    pub from: f64,
    /// Last visible logical index (fractional).
    pub to: f64,
    /// Pixels per bar.
    pub bar_spacing: f64,
    /// Zone the weights were computed in (labels are formatted in it); UTC when `None`.
    pub time_zone: Option<&'a TimeZone>,
    pub selection: TickSelectionOptions<'a>,
}

/// Weighted ticks for a logical (bar-index) axis.
///
/// Spacing is measured in bars × `bar_spacing`, never in wall-clock span, so
/// overnight and weekend gaps do not thin the labels. The first bar of each
/// local day (a session open after an overnight gap, or the first bar of the
/// series) carries at least a day weight and is labelled with its date. The
/// repeated hour after clocks fall back is labelled twice, like the
/// continuous axis. Bars partially inside `[from, to]` are included, like the
/// legacy tick pass; the painter clips by position.
pub fn bar_ticks<P: TimedPoint>(options: &BarTickOptions<P>) -> Result<Vec<CalendarTick>, String> {
    let s = make_selector(&options.selection)?;
    let bars = options.bars;
    let weights = options.weights;
    let bar_spacing = options.bar_spacing;
    if weights.len() < bars.len() {
        return Err(format!(
            "barTicks needs a weight per bar ({} bars, {} weights). Recompute them with compute_tick_weights().",
            bars.len(),
            weights.len()
        ));
    }
    if !bar_spacing.is_finite() || bar_spacing <= 0. {
        return Err(format!("barSpacing must be a positive number of pixels per bar; received {}.", js_number_to_string(bar_spacing)));
    }
    let zone = options.time_zone.unwrap_or_else(|| utc_zone());
    if !options.from.is_finite() || !options.to.is_finite() {
        return Err(format!(
            "barTicks needs a finite logical range; received [{}, {}].",
            js_number_to_string(options.from),
            js_number_to_string(options.to)
        ));
    }
    let start = options.from.floor().max(0.);
    let end = (bars.len() as f64 - 1.).min(options.to.ceil());
    if end < start {
        return Ok(Vec::new());
    }
    let (start, end) = (start as usize, end as usize);

    // One counting pass decides which weights can matter. A level with more
    // candidates than three times the axis capacity is far too dense to label,
    // so it and everything finer is skipped (kept only if small enough to fill
    // holes). This bounds the work on a fully zoomed-out 500k-bar series.
    let mut counts = [0u32; TICK_LEVELS.len() + 1];
    for (i, &weight) in weights.iter().enumerate().take(end + 1).skip(start) {
        if usize::from(weight) > TICK_LEVELS.len() {
            return Err(format!("Invalid tick weight {weight} at bar {i}. Use the weights returned by compute_tick_weights()."));
        }
        counts[usize::from(weight)] += 1;
    }
    let capacity = ((end - start) as f64 * bar_spacing) / s.min_spacing + 1.;
    let mut floor_weight: usize = 1;
    for w in (1..=TICK_LEVELS.len()).rev() {
        let count = f64::from(counts[w]);
        if count > 3. * capacity {
            floor_weight = if count <= 16. * capacity { w } else { w + 1 };
            break;
        }
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for i in start..=end {
        let weight = weights[i];
        if usize::from(weight) < floor_weight || weight == NO_TICK {
            continue;
        }
        let time = bars[i].time();
        let wall = zone.to_wall(time);
        // The first bar weighs like a session open after an overnight gap (see compute_tick_weights).
        let prev_wall = if i > 0 { zone.to_wall(bars[i - 1].time()) } else { floor_wall(wall, TickUnit::Day, 1, DEFAULT_WEEK_START) - 1. };
        candidates.push(Candidate::new(time, wall, prev_wall, (i as f64 - options.from) * bar_spacing, weight, i as i64));
    }
    // The span the bars cover on screen: whitespace before the first bar or
    // after the last one is not a hole to fill with labels.
    let extent: Extent = (
        ((start as f64 - options.from) * bar_spacing).max(0.),
        (options.to - options.from).min(end as f64 - options.from) * bar_spacing,
    );
    Ok(select_best(&s, &candidates, extent).iter().map(|c| to_tick(&s, c, true)).collect())
}

#[cfg(test)]
mod tests {
    //! time-core.mjs and the time-core parts of time-axis.mjs. The upstream
    //! bar-axis cases go through `FinancialTimeAxis.ticks`, which computes the
    //! weights in the zone the bars are read in (the display zone for
    //! intraday kinds, UTC for daily and coarser ones) and calls `barTicks`;
    //! [`axis_ticks`] does the same. The cases about the axis' weight cache,
    //! its `major` flag and the process-`TZ` fingerprint are not ported (the
    //! first two belong to the time axis, the third cannot differ here).

    use super::*;
    use crate::util::time::zone::{fields_from_wall, get_time_zone, WallParts};

    const SEC: f64 = 1_000.;
    const MIN: f64 = 60_000.;
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const ZONES: [&str; 3] = ["America/New_York", "Australia/Sydney", "Asia/Tokyo"];

    /// `Date.UTC(y, m, d, h, min, s)` (`m` 0-based).
    fn utc(y: i32, m: i32, d: i32, h: i32, min: i32, s: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), f64::from(s), 0.)
    }

    fn day(y: i32, m: i32, d: i32) -> f64 {
        utc(y, m, d, 0, 0, 0)
    }

    fn zone(id: &str) -> &'static TimeZone {
        get_time_zone(id).unwrap()
    }

    fn weekday(t: f64) -> f64 {
        fields_from_wall(t).weekday
    }

    fn labels(ticks: &[CalendarTick]) -> Vec<String> {
        ticks.iter().map(|t| t.label.clone()).collect()
    }

    fn is_hh_mm(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 5 && b[2] == b':' && [0, 1, 3, 4].iter().all(|&i| b[i].is_ascii_digit())
    }

    /// Equity-style 1-minute sessions (09:30-16:00 local, weekdays) in `zone_id`.
    fn sessions(days: usize, zone_id: &str, start: f64) -> Vec<f64> {
        let zone = zone(zone_id);
        let mut bars = Vec::new();
        let mut d = start;
        while bars.len() < days * 390 {
            let p = fields_from_wall(d);
            d += DAY_MS;
            if p.weekday == 0. || p.weekday == 6. {
                continue;
            }
            let open = zone.from_wall(wall_from_fields(p.year, p.month, p.day, 9., 30., 0., 0.), Disambiguation::Compatible);
            for i in 0..390 {
                bars.push(open + f64::from(i) * MIN);
            }
        }
        bars
    }

    fn series(start: f64, end: f64, step: f64, skip_weekends: bool) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = start;
        while t < end {
            if !(skip_weekends && (weekday(t) == 0. || weekday(t) == 6.)) {
                out.push(t);
            }
            t += step;
        }
        out
    }

    fn monthly(from_year: i32, to_year: i32) -> Vec<f64> {
        (from_year..to_year).flat_map(|y| (0..12).map(move |m| day(y, m, 1))).collect()
    }

    fn continuous(from: f64, to: f64, width: f64, time_zone: Option<&TimeZone>) -> Vec<CalendarTick> {
        calendar_ticks(&CalendarTickOptions { from, to, width, time_zone, selection: TickSelectionOptions::default() }).unwrap()
    }

    /// `FinancialTimeAxis.ticks`: weights and labels in the zone the bars
    /// are read in (`intraday`: the display zone, else UTC).
    fn axis_ticks(bars: &[f64], display: &TimeZone, intraday: bool, from: f64, to: f64, bar_spacing: f64, selection: TickSelectionOptions) -> Vec<CalendarTick> {
        let zone = if intraday { display } else { utc_zone() };
        if bars.is_empty() {
            return Vec::new();
        }
        let weights = compute_tick_weights(bars, zone, TickWeightOptions::default()).unwrap();
        bar_ticks(&BarTickOptions { bars, weights: &weights, from, to, bar_spacing, time_zone: Some(zone), selection }).unwrap()
    }

    fn assert_calendar_ticks(ticks: &[CalendarTick], width: f64, tz: &TimeZone, name: &str, min_spacing: f64) {
        assert!(ticks.len() >= 2, "{name}: at least two ticks ({})", labels(ticks).join(" "));
        for (i, tick) in ticks.iter().enumerate() {
            assert!(tick.x >= -1e-6 && tick.x <= width + 1e-6, "{name}: tick inside the range");
            if i > 0 {
                let prev = &ticks[i - 1];
                assert!(tick.x - prev.x >= min_spacing - 1e-6, "{name}: {} -> {} keeps {min_spacing}px", prev.label, tick.label);
                assert!(tick.time > prev.time, "{name}: ticks ascend");
            }
            let level = tick_level(tick.weight).unwrap();
            assert_eq!(level.unit, tick.unit);
            // Calendar alignment: the tick is the start of its own rung's period.
            let floored = floor_to_calendar(tick.time, level.unit, level.step, tz, DEFAULT_WEEK_START).unwrap();
            assert_eq!(floored, tick.time, "{name}: {} ({}) sits on a {} {} boundary", tick.label, tick.time, level.step, level.unit);
            let wall: WallParts = tz.wall_parts(tick.time);
            match tick.unit {
                TickUnit::Year => assert_eq!(tick.label, format!("{}", wall.year), "{name}: a year boundary shows the year"),
                TickUnit::Month => assert_eq!(tick.label, MONTHS[wall.month as usize]),
                TickUnit::Day | TickUnit::Week => assert_eq!(tick.label, format!("{}", wall.day), "{name}: a day boundary shows its day number"),
                _ => {}
            }
        }
        let unique: HashSet<u64> = ticks.iter().map(|t| t.time.to_bits()).collect();
        assert_eq!(unique.len(), ticks.len(), "{name}: unique instants");
    }

    fn assert_bar_ticks(ticks: &[CalendarTick], bars: &[f64], bar_spacing: f64, name: &str, min_spacing: f64) {
        assert!(ticks.len() >= 2, "{name}: at least two ticks ({})", labels(ticks).join(" "));
        for w in ticks.windows(2) {
            let px = (w[1].index.unwrap() as f64 - w[0].index.unwrap() as f64) * bar_spacing;
            assert!(px >= min_spacing - 1e-6, "{name}: {} -> {} is {px:.1}px", w[0].label, w[1].label);
        }
        for t in ticks {
            assert_eq!(t.time, bars[t.index.unwrap()], "{name}: ticks sit on bars");
        }
    }

    /// The tests' `seed = (seed * 16807) % 2147483647` generator.
    struct Lcg(f64);

    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = (self.0 * 16807.) % 2147483647.;
            self.0 / 2147483647.
        }
    }

    // ---------------------------------------------------------------------
    // Calendar helpers (the floorToBar seam)
    // ---------------------------------------------------------------------

    #[test]
    fn calendar_helpers() {
        let u = utc_zone();
        let ny = zone("America/New_York");
        let floor = |t: f64, unit: TickUnit, step: u64, z: &TimeZone, ws: WeekStart| floor_to_calendar(t, unit, step, z, ws).unwrap();
        assert_eq!(floor(utc(2024, 0, 10, 15, 0, 0), TickUnit::Week, 1, u, 1), day(2024, 0, 8), "weeks start on Monday");
        assert_eq!(floor(utc(2024, 0, 10, 15, 0, 0), TickUnit::Week, 1, u, 0), day(2024, 0, 7), "week start is configurable");
        assert_eq!(floor(day(2024, 2, 15), TickUnit::Month, 1, u, 1), day(2024, 2, 1));
        assert_eq!(floor(day(2024, 4, 15), TickUnit::Month, 3, u, 1), day(2024, 3, 1), "quarters");
        assert_eq!(floor(day(2024, 10, 15), TickUnit::Month, 12, u, 1), day(2024, 0, 1));
        assert_eq!(floor(utc(2024, 2, 15, 3, 0, 0), TickUnit::Month, 1, ny, 1), utc(2024, 2, 1, 5, 0, 0), "local month start (EST)");
        assert_eq!(floor(utc(2024, 2, 10, 12, 0, 0), TickUnit::Day, 1, ny, 1), utc(2024, 2, 10, 5, 0, 0), "local midnight on a DST day");
        assert_eq!(floor(utc(2024, 2, 11, 12, 0, 0), TickUnit::Day, 1, ny, 1), utc(2024, 2, 11, 4, 0, 0), "local midnight after DST");
        assert_eq!(floor(utc(2024, 0, 1, 10, 47, 0), TickUnit::Minute, 15, u, 1), utc(2024, 0, 1, 10, 45, 0));
        assert_eq!(
            add_calendar(utc(2024, 2, 9, 17, 0, 0), TickUnit::Day, 1, 1., ny).unwrap(),
            utc(2024, 2, 10, 16, 0, 0),
            "adding a local day across spring-forward keeps the clock time (23 elapsed hours)"
        );
        assert_eq!(add_calendar(day(2024, 0, 31), TickUnit::Month, 1, 1., u).unwrap(), day(2024, 1, 29), "month ends clamp");
        // Day steps above 1 count days of the month; a short tail joins the previous period.
        assert_eq!(floor(utc(2024, 0, 30, 12, 0, 0), TickUnit::Day, 2, u, 1), day(2024, 0, 29), "2-day periods start on odd days");
        assert_eq!(floor(utc(2024, 0, 31, 12, 0, 0), TickUnit::Day, 2, u, 1), day(2024, 0, 31));
        assert_eq!(floor(utc(2024, 1, 2, 12, 0, 0), TickUnit::Day, 2, u, 1), day(2024, 1, 1), "every month restarts on the 1st");
        assert_eq!(floor(utc(2024, 0, 14, 12, 0, 0), TickUnit::Day, 14, u, 1), day(2024, 0, 1), "half months: the 1st…");
        assert_eq!(floor(utc(2024, 0, 31, 12, 0, 0), TickUnit::Day, 14, u, 1), day(2024, 0, 15), "…and the 15th (29-31 join it)");
        assert_eq!(floor(utc(2024, 1, 29, 12, 0, 0), TickUnit::Day, 14, u, 1), day(2024, 1, 15));
        assert_eq!(floor(utc(2024, 0, 31, 12, 0, 0), TickUnit::Day, 10, u, 1), day(2024, 0, 21), "the 31st joins the 21st period");
        assert!(floor_to_calendar(0., TickUnit::Month, 0, u, 1).unwrap_err().contains("positive integer"));
        assert!(floor_to_calendar(0., TickUnit::Week, 1, u, 7).unwrap_err().contains("weekStart"));
    }

    // time-axis.mjs: floorToCalendar inside the repeated fall-back hour floors to the pass that contains the instant.
    #[test]
    fn floor_in_the_repeated_hour() {
        let ny = zone("America/New_York");
        let sydney = zone("Australia/Sydney");
        let floor = |t: f64, unit: TickUnit, step: u64, z: &TimeZone| floor_to_calendar(t, unit, step, z, DEFAULT_WEEK_START).unwrap();
        assert_eq!(floor(utc(2024, 10, 3, 6, 30, 30), TickUnit::Hour, 1, ny), utc(2024, 10, 3, 6, 0, 0), "second 01:30 floors to 01:00 EST");
        assert_eq!(floor(utc(2024, 10, 3, 5, 30, 0), TickUnit::Hour, 1, ny), utc(2024, 10, 3, 5, 0, 0), "first 01:30 floors to 01:00 EDT");
        assert_eq!(floor(utc(2024, 10, 3, 6, 47, 0), TickUnit::Minute, 15, ny), utc(2024, 10, 3, 6, 45, 0));
        assert_eq!(floor(utc(2024, 10, 3, 6, 5, 0), TickUnit::Day, 1, ny), utc(2024, 10, 3, 4, 0, 0), "days still floor to local midnight");
        assert_eq!(floor(utc(2024, 3, 6, 16, 20, 0), TickUnit::Hour, 1, sydney), utc(2024, 3, 6, 16, 0, 0), "Sydney's second 02:20 floors to 02:00 AEST");
        // Property sweep over both fall-back days and a spring-forward day: the
        // period start is never after the instant, lies less than a period before
        // it, and reads the floored local wall time.
        for (zone, start) in [(ny, utc(2024, 10, 3, 2, 0, 0)), (sydney, utc(2024, 3, 6, 12, 0, 0)), (ny, utc(2024, 2, 10, 4, 0, 0))] {
            for (unit, step, size) in [(TickUnit::Minute, 1, MIN), (TickUnit::Minute, 5, 5. * MIN), (TickUnit::Minute, 15, 15. * MIN), (TickUnit::Minute, 30, 30. * MIN), (TickUnit::Hour, 1, HOUR_MS)] {
                let mut t = start;
                while t < start + 6. * HOUR_MS {
                    let floored = floor(t, unit, step, zone);
                    assert!(floored <= t && t - floored < size, "{} {step} {unit} at {t}: {floored} starts the period", zone.id());
                    assert_eq!(zone.to_wall(floored), floor_wall(zone.to_wall(t), unit, step, DEFAULT_WEEK_START), "{} {step} {unit}: floored wall time", zone.id());
                    t += 7. * MIN + 13_000.;
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // Continuous ranges: 1 s to 10 y, 40 px spacing, weighted calendar labels
    // ---------------------------------------------------------------------

    #[test]
    fn continuous_ranges_are_calendar_aligned() {
        let t0 = utc(2024, 0, 15, 9, 30, 0);
        let spans: [(&str, f64); 14] = [
            ("1s", SEC),
            ("10s", 10. * SEC),
            ("1m", MIN),
            ("20m", 20. * MIN),
            ("6.5h", 6.5 * HOUR_MS),
            ("1d", DAY_MS),
            ("5d", 5. * DAY_MS),
            ("1mo", 31. * DAY_MS),
            ("3mo", 92. * DAY_MS),
            ("1y", 366. * DAY_MS),
            ("2y", 731. * DAY_MS),
            ("5y", 1826. * DAY_MS),
            ("10y", 3653. * DAY_MS),
            ("40y", 14610. * DAY_MS),
        ];
        for zone_id in ["Etc/UTC", ZONES[0], ZONES[1], ZONES[2]] {
            let tz = zone(zone_id);
            for width in [400., 800., 1600.] {
                for (name, span) in spans {
                    if span < 10. * SEC && width < 800. {
                        continue;
                    }
                    let ticks = continuous(t0, t0 + span, width, Some(tz));
                    assert_calendar_ticks(&ticks, width, tz, &format!("{zone_id} {name} @{width}px"), 40.);
                }
            }
        }
    }

    #[test]
    fn weights_order_the_labels() {
        // Weights order the labels: year > month > day > hour.
        let two_years = continuous(day(2024, 0, 1), day(2026, 0, 1), 800., None);
        assert_eq!(labels(&two_years), ["2024", "Apr", "Jul", "Oct", "2025", "Apr", "Jul", "Oct", "2026"]);
        assert!(two_years[0].weight > two_years[1].weight && two_years[1].weight >= TickWeight::MONTH);

        let decade = continuous(day(2015, 0, 1), day(2025, 0, 1), 400., None);
        assert_eq!(labels(&decade), ["2016", "2018", "2020", "2022", "2024"], "2-year and 5-year rungs are never interleaved");
        assert!(labels(&continuous(day(2015, 0, 1), day(2025, 0, 1), 1200., None)).contains(&"Jul".to_string()));

        let intraday = labels(&continuous(utc(2024, 8, 9, 9, 30, 0), utc(2024, 8, 9, 16, 0, 0), 400., None));
        assert!(intraday.iter().collect::<HashSet<_>>().len() >= 4, "6.5 h shows at least four distinct HH:mm labels ({intraday:?})");
        assert!(intraday.iter().all(|l| is_hh_mm(l)));

        // 26 px/day: days are crowded, odd days (52 px) fit and beat weekly labels.
        let month = continuous(day(2024, 0, 1), day(2024, 1, 1), 800., None);
        assert_eq!(labels(&month), ["2024", "3", "5", "7", "9", "11", "13", "15", "17", "19", "21", "23", "25", "27", "29", "Feb"], "odd days between month starts");
        // 6.5 px/day: weekly labels (the quarter track) when odd days no longer fit.
        let weekly = continuous(day(2024, 0, 1), day(2024, 2, 1), 390., None);
        assert_eq!(labels(&weekly), ["2024", "8", "15", "22", "Feb", "12", "19", "Mar"], "Mondays between month starts; one 3-4 days from the 1st gives way");
        // 3.3 px/day: weeks (23 px) are crowded, half months (46 px) fit.
        let halves = continuous(day(2024, 0, 1), day(2024, 3, 1), 300., None);
        assert_eq!(labels(&halves), ["2024", "15", "Feb", "15", "Mar", "15", "Apr"], "half months when weeks are crowded");

        let across_midnight = continuous(utc(2024, 0, 14, 20, 0, 0), utc(2024, 0, 15, 4, 0, 0), 600., None);
        assert!(
            across_midnight.iter().any(|t| t.label == "15" && (t.unit == TickUnit::Day || t.unit == TickUnit::Week)),
            "a day boundary inside an intraday range shows the date"
        );

        // Local midnight in New York, not UTC midnight.
        let ny = zone("America/New_York");
        let ny_days = continuous(day(2024, 2, 1), day(2024, 2, 20), 1200., Some(ny));
        for t in ny_days.iter().filter(|x| x.unit == TickUnit::Day || x.unit == TickUnit::Week) {
            assert_eq!(ny.wall_parts(t.time).hour, 0., "{} is local midnight", t.label);
        }

        // DST: the fall-back hour is labelled twice, the spring-forward hour never.
        let fall = labels(&continuous(utc(2024, 10, 3, 3, 0, 0), utc(2024, 10, 3, 10, 0, 0), 1200., Some(ny)));
        assert_eq!(fall.iter().filter(|l| *l == "01:00").count(), 2, "repeated 01:00 ({fall:?})");
        let spring = labels(&continuous(utc(2024, 2, 10, 3, 0, 0), utc(2024, 2, 10, 10, 0, 0), 1200., Some(ny)));
        assert!(
            !spring.contains(&"02:00".to_string()) && spring.contains(&"01:00".to_string()) && spring.contains(&"03:00".to_string()),
            "no 02:00 on spring-forward ({spring:?})"
        );
        let syd = labels(&continuous(utc(2024, 3, 6, 12, 0, 0), utc(2024, 3, 6, 20, 0, 0), 1200., Some(zone("Australia/Sydney"))));
        assert_eq!(syd.iter().filter(|l| *l == "02:00").count(), 2, "Sydney repeats 02:00 when DST ends ({syd:?})");
    }

    #[test]
    fn measured_labels_budgets_and_validation() {
        // Measured labels never overlap; maxTicks is a hard budget.
        let measure = |s: &str| s.chars().count() as f64 * 7.;
        let selection = TickSelectionOptions { measure: Some(&measure), label_gap: Some(6.), ..TickSelectionOptions::default() };
        let measured = calendar_ticks(&CalendarTickOptions { from: day(2024, 0, 1), to: day(2024, 0, 3), width: 400., time_zone: None, selection }).unwrap();
        for w in measured.windows(2) {
            let need = (measure(&w[0].label) + measure(&w[1].label)) / 2. + 6.;
            assert!(w[1].x - w[0].x >= need, "measured labels do not overlap");
        }
        let budget = TickSelectionOptions { max_ticks: Some(5), ..TickSelectionOptions::default() };
        assert!(calendar_ticks(&CalendarTickOptions { from: day(2020, 0, 1), to: day(2024, 0, 1), width: 2000., time_zone: None, selection: budget }).unwrap().len() <= 5);
        assert!(continuous(day(1960, 0, 1), day(1965, 0, 1), 600., None).iter().any(|t| t.label == "1962"), "pre-1970 dates");
        assert_eq!(continuous(0., 1000., 0., None), Vec::new());
        let err = |options: CalendarTickOptions| calendar_ticks(&options).unwrap_err();
        assert!(err(CalendarTickOptions { from: f64::NAN, to: 1., width: 100., ..CalendarTickOptions::default() }).contains("finite time range"));
        assert!(err(CalendarTickOptions {
            from: 0.,
            to: 1.,
            width: 100.,
            selection: TickSelectionOptions { min_spacing: Some(0.), ..TickSelectionOptions::default() },
            ..CalendarTickOptions::default()
        })
        .contains("minSpacing"));
        assert!(get_time_zone("Bad/Zone").unwrap_err().contains("Unknown time zone"));
        assert!(err(CalendarTickOptions { from: 0., to: MAX_DATE_MS, width: 400., ..CalendarTickOptions::default() }).contains("must lie within"));
        assert!(
            continuous(MAX_DATE_MS - 20. * 366. * DAY_MS, MAX_DATE_MS - DAY_MS, 400., Some(zone("Asia/Tokyo"))).len() >= 2,
            "ticks at the end of time"
        );
        assert_eq!(TICK_LEVELS.len(), usize::from(TICK_LEVELS[TICK_LEVELS.len() - 1].weight));
        for w in TICK_LEVELS.windows(2) {
            let ratio = w[1].nominal_ms / w[0].nominal_ms;
            assert!(ratio > 1. && ratio <= 3.5, "the ladder ascends in steps of at most 3.5x ({} {} -> {} {})", w[0].step, w[0].unit, w[1].step, w[1].unit);
        }
        assert_eq!(tick_weight(TickUnit::Day, 14).unwrap(), TickWeight::WEEK + 1, "half months sit between weeks and months");
        assert!(tick_weight(TickUnit::Day, 3).unwrap_err().contains("Available day steps: 1, 2, 14"));
        assert_eq!(tick_level(NO_TICK), None);
    }

    // Density: never blank, never a cliff. Spans from 1 s to 40 y (x1.37) at the
    // widths dashboard cards and full charts use, in UTC and New York.
    #[test]
    fn density_never_blank_never_a_cliff() {
        let t0 = utc(2024, 0, 17, 13, 7, 0);
        let mut span = SEC;
        while span < 40. * 366. * DAY_MS {
            for zone_id in ["Etc/UTC", "America/New_York"] {
                let tz = zone(zone_id);
                for width in [120., 200., 300., 400., 600., 800., 1200.] {
                    let name = format!("{zone_id} {:.3}d @{width}px", span / DAY_MS);
                    let ticks = continuous(t0, t0 + span, width, Some(tz));
                    assert!(ticks.len() as f64 >= 2f64.min((width / 40.).floor()), "{name}: room for two labels shows two ({:?})", labels(&ticks));
                    for w in ticks.windows(2) {
                        assert!(w[1].x - w[0].x >= 40. - 1e-6, "{name}: {} -> {} keeps 40px", w[0].label, w[1].label);
                    }
                    let wider = continuous(t0, t0 + span, width * 1.05, Some(tz));
                    assert!(wider.len() as f64 >= ticks.len() as f64 / 2., "{name}: 5% more width never halves the labels ({:?} -> {:?})", labels(&ticks), labels(&wider));
                    assert!(
                        wider.len() as f64 <= 4.5 * (ticks.len().max(1) as f64),
                        "{name}: 5% more width never jumps past one ladder step ({:?} -> {:?})",
                        labels(&ticks),
                        labels(&wider)
                    );
                }
            }
            span *= 1.37;
        }
        // Regressions: 10 days went from 11 labels at 400 px to one at 380 px, and
        // 8.8 days at 300 px and 3.4 days at 120 px showed one label or none.
        let ten_days = |width: f64| continuous(day(2024, 0, 17), day(2024, 0, 27), width, None);
        assert_eq!(ten_days(400.).len(), 11);
        assert_eq!(labels(&ten_days(380.)), ["17", "19", "21", "23", "25", "27"], "odd days when days no longer fit");
        assert!(continuous(t0, t0 + 8.76 * DAY_MS, 300., None).len() >= 4);
        assert!(continuous(t0, t0 + 3.4 * DAY_MS, 120., None).len() >= 2);
    }

    // time-axis.mjs: calendarTicks never truncates a wide axis: every year up to the right edge.
    #[test]
    fn wide_axes_are_not_truncated() {
        for (width, min_spacing) in [(30000., 3.), (16000., 1.)] {
            let selection = TickSelectionOptions { min_spacing: Some(min_spacing), ..TickSelectionOptions::default() };
            let ticks = calendar_ticks(&CalendarTickOptions { from: day(2020, 0, 1), to: day(2024, 0, 1), width, time_zone: None, selection }).unwrap();
            let years: Vec<String> = ticks.iter().filter(|t| t.unit == TickUnit::Year).map(|t| t.label.clone()).collect();
            assert_eq!(years, ["2020", "2021", "2022", "2023", "2024"], "{width}px @{min_spacing}: every year boundary");
            assert!(ticks[ticks.len() - 1].x > width * 0.99, "{width}px @{min_spacing}: ticks reach the right edge");
            assert!(ticks.len() > 100, "{width}px @{min_spacing}: still a dense axis ({})", ticks.len());
            for w in ticks.windows(2) {
                assert!(w[1].x - w[0].x >= min_spacing - 1e-6);
            }
        }
    }

    // ---------------------------------------------------------------------
    // Logical bar axes: gapped sessions, daily/weekly/monthly, live appends
    // ---------------------------------------------------------------------

    #[test]
    fn bar_axes() {
        let ny = zone("America/New_York");
        let none = TickSelectionOptions::default();
        let eq = sessions(6, "America/New_York", day(2024, 0, 2));
        let mut counts = Vec::new();
        for width in [500., 1002., 2000.] {
            let bar_spacing = width / 500.;
            let ticks = axis_ticks(&eq, ny, true, eq.len() as f64 - 500., eq.len() as f64 - 1., bar_spacing, none);
            assert_bar_ticks(&ticks, &eq, bar_spacing, &format!("sessions @{width}px"), 40.);
            assert!(ticks.iter().any(|t| (t.unit == TickUnit::Day || t.unit == TickUnit::Week) && ny.wall_parts(t.time).hour == 9.), "a session open shows its date");
            assert!(ticks.iter().filter(|t| t.unit != TickUnit::Day && t.unit != TickUnit::Week).all(|t| is_hh_mm(&t.label)), "intraday ticks show HH:mm");
            counts.push(ticks.len());
        }
        assert!(counts[0] >= 7 && counts[0] < counts[1] && counts[1] < counts[2], "label count scales with plot width ({counts:?})");

        // Same bar count with 17.5 h overnight gaps only vs. with weekend gaps: same density.
        let weekdays_only = sessions(6, "America/New_York", day(2024, 0, 8));
        let with_weekend = sessions(6, "America/New_York", day(2024, 0, 3));
        let a = axis_ticks(&weekdays_only, ny, true, 390., 390. + 1199., 1., none);
        let b = axis_ticks(&with_weekend, ny, true, 390., 390. + 1199., 1., none);
        assert!(a.len().abs_diff(b.len()) <= 1, "gap size does not change density ({} vs {})", a.len(), b.len());

        let u = utc_zone();
        let fixtures: [(&str, bool, Vec<f64>, &[f64]); 6] = [
            ("1s", true, series(utc(2024, 0, 2, 14, 0, 0), utc(2024, 0, 2, 16, 0, 0), SEC, false), &[2., 12., 40.]),
            ("1m", true, series(day(2024, 0, 1), day(2024, 0, 8), MIN, false), &[0.5, 3., 30.]),
            ("1h", true, series(day(2023, 0, 1), day(2024, 0, 1), HOUR_MS, false), &[0.2, 2., 30.]),
            ("1D", false, series(day(2015, 0, 1), day(2025, 0, 1), DAY_MS, true), &[0.15, 0.3, 1.6, 8., 50.]),
            ("1W", false, series(day(2010, 0, 4), day(2025, 0, 1), 7. * DAY_MS, false), &[1., 5., 15., 60.]),
            ("1M", false, monthly(1990, 2025), &[1., 4., 12., 60.]),
        ];
        for (name, intraday, bars, spacings) in &fixtures {
            for &bar_spacing in spacings.iter() {
                let n = bars.len().min((1200. / bar_spacing).floor() as usize);
                let ticks = axis_ticks(bars, u, *intraday, (bars.len() - n) as f64, bars.len() as f64 - 1., bar_spacing, none);
                assert_bar_ticks(&ticks, bars, bar_spacing, &format!("{name} @{bar_spacing}px/bar"), 40.);
                let years: Vec<&String> = ticks.iter().filter(|t| t.unit == TickUnit::Year).map(|t| &t.label).collect();
                assert_eq!(years.iter().collect::<HashSet<_>>().len(), years.len(), "{name}: year labels are unique");
                for t in &ticks {
                    if t.unit == TickUnit::Year {
                        assert!(t.label.len() == 4 && t.label.bytes().all(|b| b.is_ascii_digit()), "{}", t.label);
                    }
                    if t.unit == TickUnit::Month {
                        assert!(MONTHS.contains(&t.label.as_str()), "{}", t.label);
                    }
                }
            }
        }

        let daily = &fixtures[3].2;
        let n = daily.len() as f64;
        let ten_years = axis_ticks(daily, u, false, 0., n - 1., 800. / n, none);
        assert_eq!(labels(&ten_years), ["2015", "2016", "2017", "2018", "2019", "2020", "2021", "2022", "2023", "2024"], "ten years of daily bars label every year");
        let ten_years_narrow = axis_ticks(daily, u, false, 0., n - 1., 400. / n, none);
        assert_eq!(labels(&ten_years_narrow), ["2016", "2018", "2020", "2022", "2024"], "a crowded year rung is dropped whole, not thinned irregularly");
        let two_years = labels(&axis_ticks(daily, u, false, n - 522., n - 1., 1000. / 522., none));
        assert!(two_years.contains(&"2024".to_string()) && two_years.contains(&"Jul".to_string()), "two years of dailies show years and months ({two_years:?})");

        // Crossing DST in New York on hourly bars keeps one label per local boundary.
        let hourly = series(day(2024, 10, 1), day(2024, 10, 6), HOUR_MS, false);
        let dst = axis_ticks(&hourly, ny, true, 0., hourly.len() as f64 - 1., 12., none);
        assert_bar_ticks(&dst, &hourly, 12., "hourly across fall-back", 40.);
        // The series starts at 20:00 local; its first bar carries its date like any first bar of a day.
        assert_eq!(dst[0].index, Some(0));
        assert_eq!(dst[0].unit, TickUnit::Day, "the first bar of the series is a day tick");
        for t in dst.iter().filter(|x| x.index > Some(0) && (x.unit == TickUnit::Day || x.unit == TickUnit::Week)) {
            assert_eq!(ny.wall_parts(t.time).hour, 0., "later day ticks sit at local midnight");
        }

        // Sparse, irregular bars still get labels across the whole axis.
        let mut rnd = Lcg(7.);
        let mut sparse = Vec::new();
        let mut t = day(2024, 5, 3);
        for _ in 0..600 {
            t += MIN * if rnd.next() < 0.8 { 1. } else { (rnd.next() * 120.).ceil() };
            sparse.push(t);
        }
        let sparse_ticks = axis_ticks(&sparse, u, true, 0., 599., 2., none);
        assert_bar_ticks(&sparse_ticks, &sparse, 2., "sparse bars", 40.);
        assert!(sparse_ticks.len() >= 6, "sparse data keeps a usable number of labels");

        // Appends are incremental and equal a full recompute.
        let tokyo = zone("Asia/Tokyo");
        let mut live = series(day(2024, 0, 1), day(2024, 0, 20), 15. * MIN, false);
        let first = compute_tick_weights(&live, tokyo, TickWeightOptions::default()).unwrap();
        let first_len = live.len();
        for _ in 0..500 {
            live.push(live[live.len() - 1] + 15. * MIN);
        }
        let mut storage = first.clone();
        storage.resize(live.len(), 0);
        let grown = compute_tick_weights(&live, tokyo, TickWeightOptions { out: Some(storage), start: first_len, ..TickWeightOptions::default() }).unwrap();
        assert_eq!(grown, compute_tick_weights(&live, tokyo, TickWeightOptions::default()).unwrap(), "appended weights match a full recompute");
        assert_eq!(grown[..first_len], first[..]);

        // Measured labels keep clear of each other on a bar axis too.
        let measure = |s: &str| s.chars().count() as f64 * 7.;
        let measured = axis_ticks(daily, u, false, n - 300., n - 1., 3., TickSelectionOptions { measure: Some(&measure), ..none });
        for w in measured.windows(2) {
            let need = (measure(&w[0].label) + measure(&w[1].label)) / 2. + 8.;
            assert!((w[1].index.unwrap() - w[0].index.unwrap()) as f64 * 3. >= need, "measured bar labels do not overlap");
        }

        assert_eq!(axis_ticks(&[], u, false, 0., 10., 5., none), Vec::new());
        let options = |bars: &'static [f64], weights: &'static [u8], bar_spacing: f64| BarTickOptions { bars, weights, from: 0., to: 10., bar_spacing, time_zone: None, selection: none };
        let daily_static: &'static [f64] = Box::leak(daily.clone().into_boxed_slice());
        assert!(bar_ticks(&options(daily_static, &[0, 0, 0], 5.)).unwrap_err().contains("weight per bar"));
        assert!(bar_ticks(&BarTickOptions { to: 0., ..options(&[0.], &[99], 5.) }).unwrap_err().contains("Invalid tick weight 99"));
        let daily_weights: &'static [u8] = Box::leak(compute_tick_weights(daily, u, TickWeightOptions::default()).unwrap().into_boxed_slice());
        assert!(bar_ticks(&options(daily_static, daily_weights, 0.)).unwrap_err().contains("barSpacing"));
        assert!(assert_week_start(9).unwrap_err().contains("weekStart"));
        assert!(assert_min_spacing(-1.).unwrap_err().contains("minSpacing"));
        assert!(tick_labeler(&TickLabelOptions { locale: "not a locale!", hour_cycle: None }).is_err());
    }

    // Performance guard (generous; catches accidental per-bar formatting work).
    // The timings are only asserted in optimised builds.
    #[test]
    fn performance_guard() {
        let ny = zone("America/New_York");
        let big = series(day(2020, 0, 1), day(2020, 0, 1) + 300_000. * MIN, MIN, false);
        let started = std::time::Instant::now();
        let weights = compute_tick_weights(&big, ny, TickWeightOptions::default()).unwrap();
        let weight_ms = started.elapsed().as_secs_f64() * 1000.;
        let started = std::time::Instant::now();
        let passes = 5;
        for _ in 0..passes {
            let ticks = bar_ticks(&BarTickOptions {
                bars: &big,
                weights: &weights,
                from: 0.,
                to: big.len() as f64 - 1.,
                bar_spacing: 1200. / big.len() as f64,
                time_zone: Some(ny),
                selection: TickSelectionOptions::default(),
            })
            .unwrap();
            assert!(ticks.len() >= 2);
        }
        let full_view_ms = started.elapsed().as_secs_f64() * 1000. / f64::from(passes);
        if !cfg!(debug_assertions) {
            assert!(weight_ms < 1500., "weights for 300k bars took {weight_ms:.1}ms");
            assert!(full_view_ms < 100., "a fully zoomed-out tick pass took {full_view_ms:.1}ms");
        }
    }

    // TradingView datafeed contract: daily, weekly and monthly bars are stamped
    // 00:00 UTC of their trading day. They are read in UTC whatever the display
    // zone (the axis' calendar zone), so their month and year labels sit on the
    // bars of the 1st.
    #[test]
    fn daily_bars_keep_their_dates() {
        let daily = series(day(2023, 6, 3), day(2024, 6, 1), DAY_MS, true);
        let weekly = series(day(2021, 0, 4), day(2024, 6, 1), 7. * DAY_MS, false);
        let months = monthly(2019, 2025);
        let none = TickSelectionOptions::default();
        for zone_id in ZONES {
            let display = zone(zone_id);
            for (kind, bars, bar_spacing) in [("days", &daily, 6.), ("days", &daily, 1.5), ("weeks", &weekly, 4.), ("months", &months, 30.), ("months", &months, 8.)] {
                let ticks = axis_ticks(bars, display, false, 0., bars.len() as f64 - 1., bar_spacing, none);
                assert_bar_ticks(&ticks, bars, bar_spacing, &format!("{zone_id} {kind} @{bar_spacing}px/bar"), 40.);
                assert_eq!(labels(&ticks), labels(&axis_ticks(bars, utc_zone(), false, 0., bars.len() as f64 - 1., bar_spacing, none)), "{zone_id} {kind}: labels match the UTC axis");
                for t in &ticks {
                    let date = fields_from_wall(t.time);
                    match t.unit {
                        TickUnit::Year => assert_eq!(t.label, format!("{}", date.year), "{zone_id} {kind}: {} sits on its own year", t.label),
                        TickUnit::Month => assert_eq!(t.label, MONTHS[date.month as usize], "{zone_id} {kind}: {} sits on its own month", t.label),
                        TickUnit::Day | TickUnit::Week => assert_eq!(t.label, format!("{}", date.day), "{zone_id} {kind}: {} is the bar's date", t.label),
                        _ => {}
                    }
                }
            }
            let daily_ticks = axis_ticks(&daily, display, false, 0., daily.len() as f64 - 1., 6., none);
            assert_eq!(daily_ticks.iter().find(|t| t.label == "Feb").map(|t| t.time), Some(day(2024, 1, 1)), "{zone_id}: 'Feb' sits on the 1 Feb bar");
            assert_eq!(daily_ticks.iter().find(|t| t.label == "2024").map(|t| t.time), Some(day(2024, 0, 1)), "{zone_id}: '2024' sits on the 1 Jan bar");
            let monthly_ticks = axis_ticks(&months, display, false, 0., months.len() as f64 - 1., 30., none);
            assert_eq!(monthly_ticks.iter().find(|t| t.label == "Apr").map(|t| t.time), Some(day(2019, 3, 1)), "{zone_id}: 'Apr' sits on the April bar");
            assert_eq!(monthly_ticks.iter().find(|t| t.label == "2020").map(|t| t.time), Some(day(2020, 0, 1)), "{zone_id}: '2020' sits on the January bar");
        }
    }

    // Bar-axis density across zoom: 1-minute 24x7 data and gapped sessions from
    // 0.005 to 60 px per bar never go blank, keep 40 px, and never cliff.
    #[test]
    fn bar_axis_density_across_zoom() {
        let minutes = series(day(2024, 0, 1), day(2024, 3, 1), MIN, false);
        let fixtures: [(&str, &str, Vec<f64>); 4] = [
            ("1-minute 24x7", "Etc/UTC", minutes.clone()),
            ("1-minute 24x7 in New York", "America/New_York", minutes),
            ("60 NY sessions", "America/New_York", sessions(60, "America/New_York", day(2024, 0, 2))),
            ("three NY sessions", "America/New_York", sessions(3, "America/New_York", day(2024, 0, 15))),
        ];
        for (name, zone_id, bars) in &fixtures {
            let tz = zone(zone_id);
            let weights = compute_tick_weights(bars, tz, TickWeightOptions::default()).unwrap();
            let ticks_at = |from: f64, to: f64, bar_spacing: f64| {
                bar_ticks(&BarTickOptions { bars, weights: &weights, from, to, bar_spacing, time_zone: Some(tz), selection: TickSelectionOptions::default() }).unwrap()
            };
            for width in [120., 300., 600., 1000.] {
                let mut bar_spacing: f64 = 0.005;
                while bar_spacing <= 60. {
                    let n = bars.len().min((width / bar_spacing).floor() as usize);
                    let (from, to) = ((bars.len() - n) as f64, bars.len() as f64 - 1.);
                    let label = format!("{name} @{bar_spacing:.3}px/bar in {width}px");
                    let ticks = ticks_at(from, to, bar_spacing);
                    assert!(
                        ticks.len() as f64 >= 2f64.min(((n as f64 - 1.) * bar_spacing / 40.).floor()),
                        "{label}: room for two labels shows two ({:?})",
                        labels(&ticks)
                    );
                    for w in ticks.windows(2) {
                        assert!((w[1].index.unwrap() - w[0].index.unwrap()) as f64 * bar_spacing >= 40. - 1e-6, "{label}: {} -> {} keeps 40px", w[0].label, w[1].label);
                    }
                    let wider = ticks_at(from, to, bar_spacing * 1.05);
                    assert!(wider.len() as f64 >= ticks.len() as f64 / 2., "{label}: 5% wider bars never halve the labels ({:?} -> {:?})", labels(&ticks), labels(&wider));
                    assert!(
                        wider.len() as f64 <= 4.5 * ticks.len().max(1) as f64,
                        "{label}: 5% wider bars never jump past one ladder step ({:?} -> {:?})",
                        labels(&ticks),
                        labels(&wider)
                    );
                    bar_spacing *= 1.25;
                }
            }
        }

        // Whitespace before the first bar or after the last is not a hole to fill:
        // scrolling into it never adds labels next to the data.
        let daily = series(day(2020, 0, 2), day(2024, 5, 20), DAY_MS, true);
        let u = utc_zone();
        let none = TickSelectionOptions::default();
        let last = daily.len() as f64 - 1.;
        let mut bar_spacing: f64 = 0.05;
        while bar_spacing < 40. {
            let visible = (800. / bar_spacing).floor();
            let from = (last - visible).max(0.);
            let latest = labels(&axis_ticks(&daily, u, false, from, last, bar_spacing, none));
            let future = labels(&axis_ticks(&daily, u, false, from, last + visible * 0.6, bar_spacing, none));
            assert_eq!(future, latest, "{bar_spacing:.3}px/bar: future whitespace changes no label");
            let to = last.min(visible);
            let earliest = labels(&axis_ticks(&daily, u, false, 0., to, bar_spacing, none));
            let past = labels(&axis_ticks(&daily, u, false, -visible * 0.6, to, bar_spacing, none));
            assert_eq!(past, earliest, "{bar_spacing:.3}px/bar: whitespace before the first bar changes no label");
            bar_spacing *= 1.3;
        }
    }

    // Bar axes across DST: the repeated fall-back hour is labelled twice, like on
    // a continuous axis. Two bars in it read the same wall time (01:00 EDT and
    // 01:00 EST), so only their UTC times tell them apart from a duplicate.
    #[test]
    fn bar_axes_across_dst() {
        let hourly_from = |start: f64, count: usize| -> Vec<f64> { (0..count).map(|i| start + i as f64 * HOUR_MS).collect() };
        let none = TickSelectionOptions::default();
        let request = |bars: &[f64], tz: &TimeZone| axis_ticks(bars, tz, true, 0., bars.len() as f64 - 1., 60., none);
        let repeated = |ticks: &[CalendarTick], label: &str| -> Vec<CalendarTick> { ticks.iter().filter(|t| t.label == label).cloned().collect() };

        // (a) New York, 3 Nov 2024: 05:00Z is 01:00 EDT and 06:00Z is 01:00 EST.
        let ny = zone("America/New_York");
        let ny_bars = hourly_from(day(2024, 10, 3), 13);
        let ny_ticks = request(&ny_bars, ny);
        let ny_ones = repeated(&ny_ticks, "01:00");
        assert_eq!(ny_ones.iter().map(|t| t.time).collect::<Vec<_>>(), [utc(2024, 10, 3, 5, 0, 0), utc(2024, 10, 3, 6, 0, 0)], "New York labels 01:00 twice ({:?})", labels(&ny_ticks));
        assert_eq!(ny_ones.iter().map(|t| t.unit).collect::<Vec<_>>(), [TickUnit::Hour, TickUnit::Hour], "both 01:00 ticks are hour ticks");
        assert_bar_ticks(&ny_ticks, &ny_bars, 60., "New York hourly fall-back", 40.);
        let ny_weights = compute_tick_weights(&ny_bars, ny, TickWeightOptions::default()).unwrap();
        assert!(ny_weights[6] >= TickWeight::HOUR && ny_weights[6] < TickWeight::DAY, "the second 01:00 bar weighs an hour ({})", ny_weights[6]);
        assert_eq!(ny_weights[6], ny_weights[5], "the second 01:00 weighs as much as the first");

        // (b) Sydney, 7 Apr 2024 local: 15:00Z is 02:00 AEDT and 16:00Z is 02:00 AEST.
        let sydney = zone("Australia/Sydney");
        let syd = hourly_from(utc(2024, 3, 6, 10, 0, 0), 12);
        let syd_ticks = request(&syd, sydney);
        assert_eq!(repeated(&syd_ticks, "02:00").iter().map(|t| t.time).collect::<Vec<_>>(), [utc(2024, 3, 6, 15, 0, 0), utc(2024, 3, 6, 16, 0, 0)], "Sydney labels 02:00 twice ({:?})", labels(&syd_ticks));
        // 15-minute bars where hourly labels fit: the second 02:00 survives on every track.
        let syd15: Vec<f64> = (0..48).map(|i| utc(2024, 3, 6, 10, 0, 0) + f64::from(i) * 15. * MIN).collect();
        let syd15_ticks = axis_ticks(&syd15, sydney, true, 0., syd15.len() as f64 - 1., 12., none);
        assert_eq!(repeated(&syd15_ticks, "02:00").len(), 2, "15-minute bars repeat 02:00 ({:?})", labels(&syd15_ticks));
        assert_bar_ticks(&syd15_ticks, &syd15, 12., "Sydney 15-minute fall-back", 40.);
        // 5-minute bars with 15-minute labels: the quarter track (no 2 h rung) wins,
        // and re-deriving the second 02:00 on it keeps an hour tick.
        let syd5: Vec<f64> = (0..72).map(|i| utc(2024, 3, 6, 14, 0, 0) + f64::from(i) * 5. * MIN).collect();
        let syd5_ticks = axis_ticks(&syd5, sydney, true, 0., syd5.len() as f64 - 1., 15., none);
        assert!(labels(&syd5_ticks).contains(&"01:15".to_string()), "15-minute labels ({:?})", labels(&syd5_ticks));
        assert_eq!(repeated(&syd5_ticks, "02:00").iter().map(|t| t.unit).collect::<Vec<_>>(), [TickUnit::Hour, TickUnit::Hour], "both 02:00 ticks are hour ticks on the quarter track ({:?})", labels(&syd5_ticks));

        // (c) The audit's run-tz fixture: 1h bars ending 2026-11-01T12:00Z in New York.
        let run_tz = hourly_from(utc(2026, 10, 1, 12, 0, 0) - 47. * HOUR_MS, 48);
        let run_tz_ticks = request(&run_tz, ny);
        let fall_day: Vec<f64> = repeated(&run_tz_ticks, "01:00").iter().map(|t| t.time).filter(|&t| t >= utc(2026, 10, 1, 4, 0, 0)).collect();
        assert_eq!(fall_day, [utc(2026, 10, 1, 5, 0, 0), utc(2026, 10, 1, 6, 0, 0)], "run-tz fixture shows 01:00 twice on 1 Nov ({:?})", labels(&run_tz_ticks));
        assert_eq!(run_tz_ticks.iter().find(|t| t.unit == TickUnit::Month).map(|t| t.time), Some(utc(2026, 10, 1, 4, 0, 0)), "'Nov' sits on local midnight");

        // 30-minute bars: the second 01:00 is an hour tick, not a 30-minute one.
        let half_hours: Vec<f64> = (0..12).map(|i| utc(2024, 10, 3, 3, 0, 0) + f64::from(i) * 30. * MIN).collect();
        let half_ticks = axis_ticks(&half_hours, ny, true, 0., half_hours.len() as f64 - 1., 60., none);
        assert_eq!(repeated(&half_ticks, "01:00").iter().map(|t| t.unit).collect::<Vec<_>>(), [TickUnit::Hour, TickUnit::Hour], "30-minute bars ({:?})", labels(&half_ticks));

        // Havana falls back from 01:00 to 00:00: the repeated midnight is an hour
        // tick labelled 00:00, and the date is not labelled a second time.
        let havana_zone = zone("America/Havana");
        let havana = hourly_from(utc(2024, 10, 3, 1, 0, 0), 8);
        let havana_weights = compute_tick_weights(&havana, havana_zone, TickWeightOptions::default()).unwrap();
        assert!(havana_weights[3] >= TickWeight::DAY, "the first local midnight is a day boundary");
        assert_eq!(havana_weights[4], TickWeight::DAY - 1, "the repeated midnight weighs the heaviest sub-day rung");
        let havana_ticks = request(&havana, havana_zone);
        let dates: Vec<String> = havana_ticks.iter().filter(|t| t.index > Some(0) && (t.unit == TickUnit::Day || t.unit == TickUnit::Week)).map(|t| t.label.clone()).collect();
        assert_eq!(dates, ["3"], "one date label ({:?})", labels(&havana_ticks));
        assert_eq!(havana_ticks.iter().find(|t| t.index == Some(4)).map(|t| t.label.as_str()), Some("00:00"));

        // Only a true duplicate (an equal UTC time) carries no weight.
        let dup = compute_tick_weights(&[utc(2024, 0, 2, 10, 0, 0), utc(2024, 0, 2, 11, 0, 0), utc(2024, 0, 2, 11, 0, 0)], utc_zone(), TickWeightOptions::default()).unwrap();
        assert_eq!(dup[2], 0, "a duplicate bar is not a tick");
        // Spring forward: 02:00 does not exist, 03:00 follows 01:00 with no hole.
        let spring = hourly_from(utc(2024, 2, 10, 4, 0, 0), 6);
        let spring_ticks = request(&spring, ny);
        assert_eq!(labels(&spring_ticks), ["9", "10", "01:00", "03:00", "04:00", "05:00"], "spring-forward bars");
    }

    // The first bar of a series weighs at least a day, like every first bar of a
    // local day, so an intraday series that starts at a session open shows its date.
    #[test]
    fn first_bar_weighs_a_day() {
        let ny = zone("America/New_York");
        let none = TickSelectionOptions::default();
        let eq = sessions(3, "America/New_York", day(2024, 0, 2));
        let weights = compute_tick_weights(&eq, ny, TickWeightOptions::default()).unwrap();
        assert_eq!(weights[0], TickWeight::DAY, "the 09:30 first bar on 2 Jan weighs a day ({})", weights[0]);
        let ticks = axis_ticks(&eq, ny, true, 0., 499., 1002. / 500., none);
        assert_eq!(ticks[0].index, Some(0), "the first bar is labelled ({:?})", labels(&ticks));
        assert_eq!(ticks[0].unit, TickUnit::Day);
        assert_eq!(ticks[0].label, "2", "with its date");
        // A series that opens on the 1st weighs a month, exactly like the same
        // session open does once an earlier history page is loaded before it.
        let feb = sessions(2, "America/New_York", day(2024, 1, 1));
        let feb_weights = compute_tick_weights(&feb, ny, TickWeightOptions::default()).unwrap();
        assert_eq!(feb_weights[0], tick_weight(TickUnit::Month, 1).unwrap(), "a first bar on 1 Feb carries the month boundary");
        assert_eq!(axis_ticks(&feb, ny, true, 0., 499., 2., none)[0].label, "Feb");
        let paged: Vec<f64> = sessions(1, "America/New_York", day(2024, 0, 31)).into_iter().chain(feb.iter().copied()).collect();
        assert_eq!(compute_tick_weights(&paged, ny, TickWeightOptions::default()).unwrap()[390], feb_weights[0], "loading an earlier page does not change the old first bar's weight");
        let paged_jan: Vec<f64> = sessions(1, "America/New_York", day(2024, 0, 1)).into_iter().chain(eq.iter().copied()).collect();
        assert_eq!(compute_tick_weights(&paged_jan, ny, TickWeightOptions::default()).unwrap()[390], weights[0], "nor on an ordinary day");
        // Coarser series keep their calendar weight.
        let u = utc_zone();
        assert_eq!(tick_level(compute_tick_weights(&[day(2024, 0, 1)], u, TickWeightOptions::default()).unwrap()[0]).unwrap().unit, TickUnit::Year);
        assert_eq!(compute_tick_weights(&[day(2024, 4, 1)], u, TickWeightOptions::default()).unwrap()[0], tick_weight(TickUnit::Month, 1).unwrap());
        assert_eq!(compute_tick_weights(&[f64::NAN], u, TickWeightOptions::default()).unwrap()[0], 0, "a non-finite first bar is not a tick");
    }

    // Custom labels: format() runs before measure(), so collision checks use the final text.
    #[test]
    fn custom_labels() {
        let seen = RefCell::new(Vec::<String>::new());
        let measure = |s: &str| {
            seen.borrow_mut().push(s.to_string());
            s.chars().count() as f64 * 7.
        };
        let format = |tick: &TickFormatInput, fallback: &str| {
            let f = utc_zone().wall_parts(tick.time);
            match tick.unit {
                TickUnit::Day | TickUnit::Week => format!("{} {}", f.day, MONTHS[f.month as usize]),
                TickUnit::Month => format!("{} {}", MONTHS[f.month as usize], f.year),
                _ => fallback.to_string(),
            }
        };
        let selection = TickSelectionOptions { format: Some(&format), measure: Some(&measure), label_gap: Some(6.), ..TickSelectionOptions::default() };
        let ticks = calendar_ticks(&CalendarTickOptions { from: day(2024, 0, 5), to: day(2024, 0, 25), width: 400., time_zone: None, selection }).unwrap();
        assert!(ticks.len() >= 3, "20 days show several dated labels ({:?})", labels(&ticks));
        for t in ticks.iter().filter(|t| t.unit == TickUnit::Day || t.unit == TickUnit::Week) {
            let (d, m) = t.label.split_once(' ').unwrap();
            assert!(d.parse::<u32>().is_ok() && MONTHS.contains(&m), "\"{}\" is a D Mon label", t.label);
        }
        for w in ticks.windows(2) {
            let need = (measure(&w[0].label) + measure(&w[1].label)) / 2. + 6.;
            assert!(w[1].x - w[0].x >= need, "custom labels do not overlap ({} -> {})", w[0].label, w[1].label);
        }
        assert!(!seen.borrow().is_empty() && seen.borrow().iter().all(|s| s.parse::<u32>().is_err()), "measure only ever sees the custom text");
        // Wider custom labels thin the axis instead of overlapping.
        let plain = calendar_ticks(&CalendarTickOptions {
            from: day(2024, 0, 5),
            to: day(2024, 0, 25),
            width: 400.,
            time_zone: None,
            selection: TickSelectionOptions { measure: Some(&measure), ..TickSelectionOptions::default() },
        })
        .unwrap();
        assert!(ticks.len() < plain.len(), "\"D Mon\" labels need more room than day numbers ({} vs {})", ticks.len(), plain.len());

        // Month ticks get "Mon YYYY"; the input names the rung.
        let inputs = RefCell::new(Vec::<TickFormatInput>::new());
        let month_format = |tick: &TickFormatInput, fallback: &str| {
            inputs.borrow_mut().push(*tick);
            if tick.unit == TickUnit::Month {
                format!("{fallback} {}", utc_zone().wall_parts(tick.time).year)
            } else {
                fallback.to_string()
            }
        };
        let months = calendar_ticks(&CalendarTickOptions {
            from: day(2023, 0, 1),
            to: day(2024, 11, 1),
            width: 900.,
            time_zone: None,
            selection: TickSelectionOptions { format: Some(&month_format), ..TickSelectionOptions::default() },
        })
        .unwrap();
        assert!(labels(&months).contains(&"Apr 2023".to_string()), "month ticks carry the year ({:?})", labels(&months));
        let quarter = inputs.borrow().iter().copied().find(|i| i.unit == TickUnit::Month && i.step == 3);
        assert!(
            quarter.is_some_and(|q| q.weight == tick_weight(TickUnit::Month, 3).unwrap() && q.index.is_none()),
            "the input carries the rung and no index on a continuous axis"
        );

        // Bar axes pass the bar index and label in the zone the bars are read in.
        let ny = zone("America/New_York");
        let eq = sessions(2, "America/New_York", day(2024, 0, 2));
        let bar_inputs = RefCell::new(Vec::<TickFormatInput>::new());
        let day_format = |tick: &TickFormatInput, fallback: &str| {
            bar_inputs.borrow_mut().push(*tick);
            if tick.unit == TickUnit::Day {
                format!("Day {fallback}")
            } else {
                fallback.to_string()
            }
        };
        let bar_tick_list = axis_ticks(&eq, ny, true, 0., eq.len() as f64 - 1., 2., TickSelectionOptions { format: Some(&day_format), ..TickSelectionOptions::default() });
        assert_eq!(bar_tick_list[0].label, "Day 2", "the bar-axis label is the custom one");
        assert!(bar_inputs.borrow().iter().all(|i| i.index.is_some_and(|x| eq[x] == i.time)), "bar ticks pass their index");
        let first = bar_inputs.borrow().iter().copied().find(|i| i.index == Some(0)).unwrap();
        assert_eq!(fields_from_wall(first.wall).hour, 9., "wall time is New York local time");
    }

    // time-axis.mjs: barTicks on a narrow axis with room for two labels shows
    // two (the seed 777 fuzz fixture: ten years of gapped Tokyo dailies in 65
    // px, where a lone '2030' used to block both neighbours).
    #[test]
    fn narrow_bar_axes_show_two_labels() {
        let tokyo = zone("Asia/Tokyo");
        let mut rnd = Lcg(1.);
        let mut bars = Vec::new();
        let mut t = day(2025, 0, 27);
        while t <= day(2034, 10, 2) {
            if rnd.next() < 0.4834 {
                bars.push(t);
            }
            t += DAY_MS;
        }
        let weights = compute_tick_weights(&bars, tokyo, TickWeightOptions::default()).unwrap();
        let n = (65. / 0.038f64).floor();
        let selection = TickSelectionOptions { min_spacing: Some(32.), ..TickSelectionOptions::default() };
        let ticks = bar_ticks(&BarTickOptions { bars: &bars, weights: &weights, from: bars.len() as f64 - n, to: bars.len() as f64 - 1., bar_spacing: 0.038, time_zone: Some(tokyo), selection }).unwrap();
        assert!(ticks.len() >= 2, "narrow ten-year axis shows two labels ({:?})", labels(&ticks));
        for w in ticks.windows(2) {
            assert!(w[1].x - w[0].x >= 32., "and keeps them 32 px apart");
        }

        // Fuzz: random gapped series, zones, spacings and narrow widths.
        let zones = ["Etc/UTC", "Asia/Tokyo", "America/New_York", "Australia/Sydney"];
        let mut failures = 0;
        for s0 in 1..=60u32 {
            let mut rnd = Lcg(f64::from(s0) * 7919.);
            let step = [MIN, 5. * MIN, HOUR_MS, DAY_MS, 7. * DAY_MS][(s0 % 5) as usize];
            let keep = 0.2 + rnd.next() * 0.8;
            let mut pts = Vec::new();
            let y = 2000. + (rnd.next() * 30.).floor();
            let m = (rnd.next() * 12.).floor();
            let d = 1. + (rnd.next() * 28.).floor();
            let mut t = wall_from_fields(y, m, d, 0., 0., 0., 0.);
            let count = 200 + (rnd.next() * 3000.).floor() as usize;
            while pts.len() < count {
                t += step * if rnd.next() < keep { 1. } else { 1. + (rnd.next() * 50.).floor() };
                pts.push(t);
            }
            let tz = zone(zones[(s0 % 4) as usize]);
            let w = compute_tick_weights(&pts, tz, TickWeightOptions::default()).unwrap();
            for _ in 0..20 {
                let width = 30. + rnd.next() * 150.;
                let min_spacing = 20. + rnd.next() * 60.;
                let bs = (0.005f64.ln() + rnd.next() * (40f64 / 0.005).ln()).exp();
                let span = 2usize.max(pts.len().min((width / bs).floor() as usize));
                let from = (rnd.next() * (pts.len() - span + 1) as f64).floor();
                let selection = TickSelectionOptions { min_spacing: Some(min_spacing), ..TickSelectionOptions::default() };
                let tk = bar_ticks(&BarTickOptions { bars: &pts, weights: &w, from, to: from + span as f64 - 1., bar_spacing: bs, time_zone: Some(tz), selection }).unwrap();
                if (tk.len() as f64) < 2f64.min(((span as f64 - 1.) * bs / min_spacing).floor()) {
                    failures += 1;
                }
            }
        }
        assert_eq!(failures, 0, "no narrow axis with room for two labels shows fewer");
    }

    // time-axis.mjs: barTicks rejects a non-finite logical range instead of returning nothing.
    #[test]
    fn non_finite_logical_range() {
        let bars = series(day(2024, 0, 1), day(2024, 0, 2), HOUR_MS, false);
        let weights = compute_tick_weights(&bars, utc_zone(), TickWeightOptions::default()).unwrap();
        let ticks = |from: f64, to: f64| bar_ticks(&BarTickOptions { bars: &bars, weights: &weights, from, to, bar_spacing: 10., time_zone: None, selection: TickSelectionOptions::default() });
        for (from, to) in [(f64::NAN, 5.), (0., f64::INFINITY), (f64::NEG_INFINITY, 3.)] {
            assert!(ticks(from, to).unwrap_err().contains("finite logical range"));
        }
        assert_eq!(ticks(100., 200.).unwrap(), Vec::new(), "a finite range beside the bars is simply empty");
    }

    #[test]
    fn labels_and_h12() {
        let labeler = tick_labeler(&TickLabelOptions { locale: "en-US", hour_cycle: Some(HourCycle::H12) }).unwrap();
        let wall = utc(2024, 0, 14, 17, 5, 9);
        assert_eq!(labeler.label(wall, TickWeight::MINUTE), "5:05 PM");
        assert_eq!(labeler.label(wall, TickWeight::SECOND), "5:05:09 PM");
        let h23 = tick_labeler(&TickLabelOptions::default()).unwrap();
        assert_eq!(h23.label(wall, TickWeight::HOUR), "17:05");
        assert_eq!(h23.label(wall, TickWeight::SECOND), "17:05:09");
        assert_eq!(h23.label(wall, TickWeight::DAY), "14");
        assert_eq!(h23.label(wall, TickWeight::MONTH), "Jan");
        assert_eq!(h23.label(wall, TickWeight::YEAR), "2024");
        assert_eq!(h23.label(wall + 250., TickWeight::MILLISECOND), ".250");
        assert_eq!(h23.label(wall + 5., TickWeight::MILLISECOND), ".005");
        assert_eq!(h23.label(f64::NAN, TickWeight::YEAR), "");
    }
}
