//! Port of raze-charts `src/engine/timeAxis.ts`.
//!
//! Financial time-axis adapter over the shared time core.
//!
//! The financial widget places bars on a logical index axis (see
//! `TimeIndex`), so its ticks come from per-bar boundary weights rather than
//! a wall-clock ruler. This adapter owns the per-series weight cache
//! (incremental for appended and live-updated bars), the display zone, and
//! the crosshair label format, so paint code only asks for
//! [`FinancialTimeAxis::ticks`] and [`FinancialTimeAxis::format_crosshair`].
//!
//! Every call that reads bar times takes the resolution kind
//! (`parse_resolution(resolution).kind`), because the kind decides which
//! calendar the timestamps belong to:
//!
//! - Intraday bars (seconds, minutes, hours) are instants. Ticks, weights and
//!   crosshair labels use the display zone, so a 14:30Z bar reads 09:30 in
//!   New York.
//! - Daily, weekly and monthly bars are calendar dates. The TradingView
//!   datafeed contract (and this crate's `Bar` type) stamps them 00:00 UTC of
//!   the trading day, so they are read in UTC whatever the display zone is. A
//!   1 Feb bar reads "1 Feb" and carries the month boundary in New York and
//!   Tokyo alike. Reading them in a zone west of UTC would label every bar
//!   with the previous day.
//!
//! [`FinancialTimeAxis::calendar_zone`] exposes this rule for session
//! boundaries and bar flooring.

use std::rc::Rc;

use crate::util::intl::{date_time_format, resolve_locale, DateTimeFormatOptions, HourCycle, MonthStyle, NumericStyle};
use crate::util::resolution::ResolutionKind;
use crate::util::time::calendar_ticks::{
    assert_min_spacing, assert_week_start, bar_ticks, compute_tick_weights, tick_labeler, tick_level, BarTickOptions,
    MeasureFn, TickFormatFn, TickLabelOptions, TickSelectionOptions, TickUnit, TickWeightOptions, TimedPoint,
    WeekStart, DEFAULT_TICK_SPACING, DEFAULT_WEEK_START,
};
use crate::util::time::zone::{
    fields_from_wall, get_time_zone, is_valid_time_zone, resolve_time_zone_id, utc_zone, TimeZone, MAX_DATE_MS,
    UTC_ZONE_ID,
};

/// Resolution kinds as produced by `parse_resolution().kind`.
pub type TimeAxisResolutionKind = ResolutionKind;

pub const RESOLUTION_KINDS: &[TimeAxisResolutionKind] = ResolutionKind::ALL;

/// Options of a [`FinancialTimeAxis`] (the TypeScript's `TimeAxisOptions`,
/// which extends the tick label options `locale` and `hourCycle`). `None`
/// keeps the current value ([`FinancialTimeAxis::set_options`]) or takes the
/// default (a new axis).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimeAxisOptions {
    /// Resolved IANA display zone (use
    /// `resolve_time_zone_id(options.timezone, symbol_info.timezone)` for the
    /// widget's `"exchange"` semantics). Default UTC; `""` is UTC. An unknown
    /// zone is an error naming it. Daily and coarser bars are always read in
    /// UTC (see the module comment).
    pub time_zone: Option<String>,
    /// Local weekday that starts a week. Default Monday (1).
    pub week_start: Option<WeekStart>,
    /// Minimum distance between tick positions in CSS pixels. Default 40.
    pub min_spacing: Option<f64>,
    /// BCP 47 locale for month names and digits. Default "en-US".
    pub locale: Option<String>,
    /// `H23` (default, 09:30 / 17:00) or `H12` (9:30 AM / 5:00 PM).
    pub hour_cycle: Option<HourCycle>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimeAxisTick {
    /// Bar index the tick sits on.
    pub index: usize,
    /// The bar's UTC timestamp.
    pub time: f64,
    pub weight: u8,
    pub unit: TickUnit,
    pub label: String,
    /// True when the tick is heavier than the lightest unit on screen (render it emphasised).
    pub major: bool,
}

#[derive(Clone, Copy)]
pub struct TimeAxisTickRequest<'a> {
    /// Resolution kind of the bars (`parse_resolution(resolution).kind`).
    pub kind: TimeAxisResolutionKind,
    /// First visible logical index (fractional).
    pub from: f64,
    /// Last visible logical index (fractional).
    pub to: f64,
    /// Pixels per bar.
    pub bar_spacing: f64,
    /// Optional label width measurement so labels never overlap.
    pub measure: Option<MeasureFn<'a>>,
    /// Optional custom tick label (for example TradingView's
    /// `custom_formatters.tickMarkFormatter`). The tick's `wall` time is in
    /// the zone the bars are read in. See [`TickSelectionOptions::format`].
    pub format: Option<TickFormatFn<'a>>,
    pub max_ticks: Option<usize>,
}

/// The date and clock halves of [`FinancialTimeAxis::format_crosshair`],
/// plus the wall time they were read from.
#[derive(Debug, Clone, PartialEq)]
pub struct CrosshairParts {
    pub date: String,
    /// Empty for daily and coarser bars.
    pub time: String,
    pub wall: f64,
}

const EN_MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Rank of a tick unit (weeks rank with days).
fn unit_rank(unit: TickUnit) -> u8 {
    match unit {
        TickUnit::Millisecond => 0,
        TickUnit::Second => 1,
        TickUnit::Minute => 2,
        TickUnit::Hour => 3,
        TickUnit::Day | TickUnit::Week => 4,
        TickUnit::Month => 5,
        TickUnit::Year => 6,
    }
}

fn pad2(n: f64) -> String {
    format!("{n:02}")
}

/// The kind named `kind`, or the TypeScript's `RangeError` listing the kinds.
/// (A [`TimeAxisResolutionKind`] value is always valid; this is for a kind
/// spelled as a string.)
pub fn assert_kind(kind: &str) -> Result<TimeAxisResolutionKind, String> {
    ResolutionKind::parse(kind).ok_or_else(|| {
        let names: Vec<String> = RESOLUTION_KINDS.iter().map(|k| format!("\"{}\"", k.as_str())).collect();
        format!("Unknown resolution kind \"{kind}\". Pass parse_resolution(resolution).kind: {}.", names.join(", "))
    })
}

/// `true` for seconds, minutes and hours: bars whose timestamps are instants rather than dates.
pub fn is_intraday_kind(kind: TimeAxisResolutionKind) -> bool {
    matches!(kind, ResolutionKind::Seconds | ResolutionKind::Minutes | ResolutionKind::Hours)
}

struct WeightCache {
    /// Address of the bars the weights belong to (the TypeScript compared
    /// the array instance).
    source: usize,
    /// Zone the weights were computed in (the display zone or UTC, by
    /// resolution kind).
    zone: &'static TimeZone,
    /// What [`FinancialTimeAxis::weights`] returned: exactly `length` entries.
    view: Rc<Vec<u8>>,
    length: usize,
    first_time: f64,
    last_time: f64,
}

/// The validated option set of an axis.
struct Resolved {
    tz: &'static TimeZone,
    week_start: WeekStart,
    min_spacing: f64,
    locale: String,
    hour_cycle: HourCycle,
}

pub struct FinancialTimeAxis {
    tz: &'static TimeZone,
    week_start: WeekStart,
    min_spacing: f64,
    locale: String,
    hour_cycle: HourCycle,
    cache: Option<WeightCache>,
}

impl std::fmt::Debug for FinancialTimeAxis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FinancialTimeAxis")
            .field("time_zone", &self.tz.id())
            .field("week_start", &self.week_start)
            .field("min_spacing", &self.min_spacing)
            .field("locale", &self.locale)
            .field("hour_cycle", &self.hour_cycle)
            .finish_non_exhaustive()
    }
}

impl Default for FinancialTimeAxis {
    /// UTC, Monday weeks, 40 px, `en-US`, `h23`.
    fn default() -> FinancialTimeAxis {
        FinancialTimeAxis {
            tz: utc_zone(),
            week_start: DEFAULT_WEEK_START,
            min_spacing: DEFAULT_TICK_SPACING,
            locale: crate::util::intl::DEFAULT_LOCALE.to_string(),
            hour_cycle: HourCycle::H23,
            cache: None,
        }
    }
}

impl FinancialTimeAxis {
    /// An axis with `options` (unset ones default). Invalid options are an
    /// error (the TypeScript constructor threw a `RangeError`).
    pub fn new(options: &TimeAxisOptions) -> Result<FinancialTimeAxis, String> {
        let r = FinancialTimeAxis::resolve(options, None)?;
        Ok(FinancialTimeAxis {
            tz: r.tz,
            week_start: r.week_start,
            min_spacing: r.min_spacing,
            locale: r.locale,
            hour_cycle: r.hour_cycle,
            cache: None,
        })
    }

    /// Validate a full option set (falling back to `current`) so errors
    /// surface at configuration time, not mid-paint.
    fn resolve(options: &TimeAxisOptions, current: Option<&FinancialTimeAxis>) -> Result<Resolved, String> {
        let tz = match (&options.time_zone, current) {
            (None, Some(c)) => c.tz,
            (zone, _) => get_time_zone(zone.as_deref().unwrap_or(""))?,
        };
        let week_start = options.week_start.or(current.map(|c| c.week_start)).unwrap_or(DEFAULT_WEEK_START);
        let min_spacing = options.min_spacing.or(current.map(|c| c.min_spacing)).unwrap_or(DEFAULT_TICK_SPACING);
        let locale = match (&options.locale, current) {
            (None, Some(c)) => c.locale.clone(),
            (locale, _) => resolve_locale(locale.as_deref().unwrap_or(""))?,
        };
        let hour_cycle = options.hour_cycle.or(current.map(|c| c.hour_cycle)).unwrap_or(HourCycle::H23);
        assert_week_start(week_start)?;
        assert_min_spacing(min_spacing)?;
        tick_labeler(&TickLabelOptions { locale: &locale, hour_cycle: Some(hour_cycle) })?;
        Ok(Resolved { tz, week_start, min_spacing, locale, hour_cycle })
    }

    /// The display zone.
    pub fn time_zone(&self) -> &'static TimeZone {
        self.tz
    }

    /// The resolved locale.
    pub fn locale(&self) -> &str {
        &self.locale
    }

    /// Zone that bars of `kind` are read in: the display zone for intraday
    /// bars, UTC for daily, weekly and monthly bars (stamped 00:00 UTC of
    /// their trading day). Use it for session boundaries and for flooring
    /// bar times.
    pub fn calendar_zone(&self, kind: TimeAxisResolutionKind) -> &'static TimeZone {
        if is_intraday_kind(kind) {
            self.tz
        } else {
            utc_zone()
        }
    }

    /// Change options at runtime (for example `set_timezone`). The update is
    /// atomic: invalid options are an error and leave the axis unchanged.
    /// Weights are only recomputed when the zone the bars are read in, or the
    /// week start, actually changes (a new display zone leaves daily weights
    /// untouched).
    pub fn set_options(&mut self, options: &TimeAxisOptions) -> Result<(), String> {
        let next = FinancialTimeAxis::resolve(options, Some(self))?;
        if next.week_start != self.week_start {
            self.cache = None;
        }
        self.tz = next.tz;
        self.week_start = next.week_start;
        self.min_spacing = next.min_spacing;
        self.locale = next.locale;
        self.hour_cycle = next.hour_cycle;
        Ok(())
    }

    /// Drop the cached weights so the next call recomputes them. Call it when
    /// the bars are changed in place in a way other than appending bars or
    /// replacing the last one (for example a same-length reload after a
    /// symbol or resolution change that reuses the vector). Passing other
    /// bars recomputes on its own.
    pub fn invalidate(&mut self) {
        self.cache = None;
    }

    /// Per-bar boundary weights for `bars` of resolution `kind`, cached
    /// across frames. Pass the same bars every frame (the renderer's
    /// `context.bars`; derived series such as Heikin Ashi share its times).
    ///
    /// - Appending bars, or replacing the last one, only computes the new
    ///   tail (O(appended) per live update).
    /// - Other bars (setData, a history page, a symbol or resolution
    ///   change), a prepend, a change of the zone the bars are read in, or a
    ///   new week start recomputes everything.
    /// - Any other in-place change needs [`FinancialTimeAxis::invalidate`]:
    ///   the cache checks the bars' address, length and first and last
    ///   times, not every bar.
    ///
    /// The result has exactly `bars.len()` entries and is never written
    /// again: an append extends it in place only while nobody else holds it
    /// (otherwise it copies), and a recompute uses fresh storage, so a result
    /// kept across calls (a kind switch, a prepend, a new zone) keeps its
    /// values.
    pub fn weights<P: TimedPoint>(&mut self, bars: &[P], kind: TimeAxisResolutionKind) -> Rc<Vec<u8>> {
        let zone = self.calendar_zone(kind);
        let n = bars.len();
        let source = bars.as_ptr() as usize;
        let cache = self.cache.take().filter(|c| c.source == source && std::ptr::eq(c.zone, zone));
        let mut start = 0;
        if let Some(c) = &cache {
            if n >= c.length && bars[0].time() == c.first_time && bars[c.length - 1].time() == c.last_time {
                start = c.length;
            }
        }
        if let Some(c) = cache {
            if start == n && n == c.length {
                let view = c.view.clone();
                self.cache = Some(c);
                return view;
            }
            if start > 0 {
                // Appends extend the cached storage (when a caller still
                // holds the earlier result, a copy of it); anything else
                // starts from fresh storage.
                let mut storage = Rc::try_unwrap(c.view).unwrap_or_else(|shared| (*shared).clone());
                if storage.capacity() < n {
                    let grown = n.max((n as f64 * 1.5).ceil() as usize).max(64);
                    storage.reserve(grown - storage.len());
                }
                storage.resize(n, 0);
                return self.store(bars, zone, source, Some(storage), start);
            }
        }
        self.store(bars, zone, source, None, 0)
    }

    fn store<P: TimedPoint>(
        &mut self,
        bars: &[P],
        zone: &'static TimeZone,
        source: usize,
        out: Option<Vec<u8>>,
        start: usize,
    ) -> Rc<Vec<u8>> {
        let n = bars.len();
        let options = TickWeightOptions { week_start: Some(self.week_start), out, start };
        // The week start was validated when it was set.
        let weights = compute_tick_weights(bars, zone, options).unwrap_or_else(|_| vec![0; n]);
        let view = Rc::new(weights);
        self.cache = (n > 0).then(|| WeightCache {
            source,
            zone,
            view: view.clone(),
            length: n,
            first_time: bars[0].time(),
            last_time: bars[n - 1].time(),
        });
        view
    }

    /// Ticks for the visible logical range, labelled in the zone the bars
    /// are read in. An error is the time core's `RangeError` (a non-finite
    /// range, for example).
    pub fn ticks<P: TimedPoint>(
        &mut self,
        bars: &[P],
        request: &TimeAxisTickRequest<'_>,
    ) -> Result<Vec<TimeAxisTick>, String> {
        let zone = self.calendar_zone(request.kind);
        if bars.is_empty() {
            return Ok(Vec::new());
        }
        let weights = self.weights(bars, request.kind);
        let ticks = bar_ticks(&BarTickOptions {
            bars,
            weights: weights.as_slice(),
            from: request.from,
            to: request.to,
            bar_spacing: request.bar_spacing,
            time_zone: Some(zone),
            selection: TickSelectionOptions {
                labels: TickLabelOptions { locale: &self.locale, hour_cycle: Some(self.hour_cycle) },
                min_spacing: Some(self.min_spacing),
                measure: request.measure,
                format: request.format,
                label_gap: None,
                max_ticks: request.max_ticks,
                week_start: Some(self.week_start),
            },
        })?;
        let lightest = ticks.iter().map(|t| unit_rank(t.unit)).min().unwrap_or(u8::MAX);
        Ok(ticks
            .into_iter()
            .map(|t| TimeAxisTick {
                index: t.index.unwrap_or(0),
                time: t.time,
                weight: t.weight,
                unit: t.unit,
                major: unit_rank(t.unit) > lightest,
                label: t.label,
            })
            .collect())
    }

    /// Axis label for a single bar time at a given weight (for custom tick sources).
    pub fn format_tick(&self, time_ms: f64, weight: u8, kind: TimeAxisResolutionKind) -> String {
        let zone = self.calendar_zone(kind);
        if tick_level(weight).is_none() {
            return String::new();
        }
        match tick_labeler(&TickLabelOptions { locale: &self.locale, hour_cycle: Some(self.hour_cycle) }) {
            Ok(labeler) => labeler.label(zone.to_wall(time_ms), weight),
            Err(_) => String::new(),
        }
    }

    /// Crosshair / legend time label: "14 Jan '24" for daily and coarser bars
    /// (their UTC date), "14 Jan '24 17:00" intraday and "14 Jan '24 17:00:05"
    /// for seconds (in the display zone). Non-English locales use the Intl
    /// patterns.
    pub fn format_crosshair(&self, time_ms: f64, kind: TimeAxisResolutionKind) -> String {
        let parts = self.crosshair_parts(time_ms, kind);
        if parts.time.is_empty() {
            parts.date
        } else {
            format!("{} {}", parts.date, parts.time)
        }
    }

    /// The date and clock halves of [`FinancialTimeAxis::format_crosshair`],
    /// plus the wall time they were read from (so a custom date or time
    /// formatter can replace one half). `time` is empty for daily and coarser
    /// bars; both are empty for a time Intl cannot format.
    pub fn crosshair_parts(&self, time_ms: f64, kind: TimeAxisResolutionKind) -> CrosshairParts {
        let zone = self.calendar_zone(kind);
        let wall = if time_ms.is_finite() { zone.to_wall(time_ms) } else { f64::NAN };
        // Intl formats only the Date range; the local time of its very ends can fall outside.
        if wall.is_nan() || wall.abs() > MAX_DATE_MS {
            return CrosshairParts { date: String::new(), time: String::new(), wall };
        }
        let f = fields_from_wall(wall);
        // Every English locale reads "14 Jan '24 17:00" (the TradingView layout).
        let english = self.locale == "en" || self.locale.starts_with("en-");
        let utc = DateTimeFormatOptions { time_zone: Some(utc_zone()), ..DateTimeFormatOptions::default() };
        let date = if english {
            format!("{} {} '{}", f.day, EN_MONTHS[f.month as usize], pad2(((f.year % 100.) + 100.) % 100.))
        } else {
            date_time_format(DateTimeFormatOptions {
                day: Some(NumericStyle::Numeric),
                month: Some(MonthStyle::Short),
                year: Some(NumericStyle::TwoDigit),
                ..utc
            })
            .format(wall)
        };
        if !is_intraday_kind(kind) {
            return CrosshairParts { date, time: String::new(), wall };
        }
        if english && self.hour_cycle == HourCycle::H23 {
            let hm = format!("{}:{}", pad2(f.hour), pad2(f.minute));
            let time = if kind == ResolutionKind::Seconds { format!("{hm}:{}", pad2(f.second)) } else { hm };
            return CrosshairParts { date, time, wall };
        }
        let clock = match self.hour_cycle {
            HourCycle::H12 => DateTimeFormatOptions {
                hour: Some(NumericStyle::Numeric),
                minute: Some(NumericStyle::TwoDigit),
                hour_cycle: Some(HourCycle::H12),
                ..utc
            },
            HourCycle::H23 => DateTimeFormatOptions {
                hour: Some(NumericStyle::TwoDigit),
                minute: Some(NumericStyle::TwoDigit),
                hour_cycle: Some(HourCycle::H23),
                ..utc
            },
        };
        let second = (kind == ResolutionKind::Seconds).then_some(NumericStyle::TwoDigit);
        let time = date_time_format(DateTimeFormatOptions { second, ..clock }).format(wall);
        CrosshairParts { date, time, wall }
    }
}

// ---------------------------------------------------------------------------
// Widget timezone settings (options.timezone, setTimezone, custom_timezones)
// ---------------------------------------------------------------------------

/// TradingView `custom_timezones` entry: an extra zone id that aliases an IANA zone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CustomTimezoneAlias {
    pub id: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Well-formed `custom_timezones` entries of a widget options object
/// (malformed ones are left out): the entries of `options.custom_timezones`
/// whose `id` and `alias` are strings.
pub fn custom_timezone_aliases(options: Option<&serde_json::Value>) -> Vec<CustomTimezoneAlias> {
    let Some(list) = options.and_then(|o| o.get("custom_timezones")).and_then(|l| l.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let alias = entry.get("alias")?.as_str()?;
            let title = entry.get("title").and_then(|t| t.as_str()).map(str::to_string);
            Some(CustomTimezoneAlias { id: id.to_string(), alias: alias.to_string(), title })
        })
        .collect()
}

/// An error with guidance unless `setting` is a usable timezone setting:
/// `"exchange"`, an IANA or fixed-offset zone, or the id of a
/// `custom_timezones` entry whose alias is a valid zone. (The TypeScript
/// threw a `TypeError` for a missing or blank name and a `RangeError` for an
/// unknown zone; both are the `Err` message here.)
pub fn assert_timezone_setting(setting: Option<&str>, custom: &[CustomTimezoneAlias]) -> Result<(), String> {
    let Some(setting) = setting.filter(|s| !s.trim().is_empty()) else {
        let received = match setting {
            Some(s) => format!("\"{s}\""),
            None => "null".to_string(),
        };
        return Err(format!(
            "[raze-charts] setTimezone() needs a time zone name such as \"America/New_York\" or \"exchange\"; received {received}."
        ));
    };
    if setting == "exchange" {
        return Ok(());
    }
    let entry = custom.iter().find(|zone| zone.id == setting);
    if let Some(entry) = entry {
        if !is_valid_time_zone(&entry.alias) {
            return Err(format!(
                "[raze-charts] custom_timezones entry \"{}\" aliases \"{}\", which is not a known IANA time zone.",
                entry.id, entry.alias
            ));
        }
        return Ok(());
    }
    // An error naming the zone, with examples and "exchange".
    get_time_zone(setting).map(|_| ())
}

/// What [`resolve_display_time_zone`] resolved.
#[derive(Debug, Clone)]
pub struct DisplayTimeZone {
    /// The zone id shown (UTC for an unknown zone).
    pub id: String,
    pub zone: &'static TimeZone,
    /// The name that was asked for (kept for messages when it is rejected).
    pub requested: String,
    pub valid: bool,
    pub custom: Option<CustomTimezoneAlias>,
}

/// The zone a widget displays: `setting` (`"exchange"` or unset follow the
/// symbol's `timezone`, then UTC), with `custom_timezones` ids replaced by
/// their alias. When the result is not a known zone, `valid` is false and
/// `id` / `zone` are UTC; `requested` keeps the rejected name for messages.
pub fn resolve_display_time_zone(
    setting: Option<&str>,
    exchange_time_zone: Option<&str>,
    custom: &[CustomTimezoneAlias],
) -> DisplayTimeZone {
    let resolved = resolve_time_zone_id(setting, exchange_time_zone);
    let custom = custom.iter().find(|entry| entry.id == resolved).cloned();
    let requested = match &custom {
        Some(entry) => entry.alias.clone(),
        None => resolved,
    };
    let valid = is_valid_time_zone(&requested);
    let zone = get_time_zone(if valid { &requested } else { UTC_ZONE_ID }).unwrap_or_else(|_| utc_zone());
    DisplayTimeZone {
        id: if valid { requested.clone() } else { UTC_ZONE_ID.to_string() },
        zone,
        requested,
        valid,
        custom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::time::zone::{wall_from_fields, DAY_MS, HOUR_MS};

    const MIN: f64 = 60_000.;

    /// `Date.UTC(y, m, d, h, min)` (`m` 0-based).
    fn utc(y: i32, m: i32, d: i32, h: i32, min: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), 0., 0.)
    }

    fn series(start: f64, end: f64, step: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = start;
        while t < end {
            out.push(t);
            t += step;
        }
        out
    }

    fn axis(zone: &str) -> FinancialTimeAxis {
        FinancialTimeAxis::new(&TimeAxisOptions { time_zone: Some(zone.into()), ..Default::default() }).unwrap()
    }

    // time-axis.mjs: "FinancialTimeAxis.weights() returns an exact-length
    // view that later calls never overwrite".
    #[test]
    fn weights_are_exact_length_and_never_overwritten() {
        let mut a = axis("America/New_York");
        let mut bars = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 5, 0, 0), 15. * MIN);
        let first = a.weights(&bars, ResolutionKind::Minutes);
        assert_eq!(first.len(), bars.len(), "exactly one weight per bar");
        assert!(
            Rc::ptr_eq(&a.weights(&bars, ResolutionKind::Minutes), &first),
            "an unchanged series returns the same view"
        );
        let snapshot = (*first).clone();
        a.weights(&bars, ResolutionKind::Days);
        a.set_options(&TimeAxisOptions { time_zone: Some("Asia/Tokyo".into()), ..Default::default() }).unwrap();
        a.weights(&bars, ResolutionKind::Minutes);
        bars.insert(0, bars[0] - 15. * MIN);
        a.weights(&bars, ResolutionKind::Minutes);
        assert_eq!(*first, snapshot, "a kept result survives a kind switch, a new zone and a prepend");
        let before = a.weights(&bars, ResolutionKind::Minutes);
        let kept = (*before).clone();
        for _ in 0..300 {
            let last = *bars.last().unwrap();
            bars.push(last + 15. * MIN);
        }
        let after = a.weights(&bars, ResolutionKind::Minutes);
        assert_eq!(after.len(), bars.len());
        assert_eq!(*before, kept, "appends never write into an earlier view");
        let full =
            compute_tick_weights(&bars, get_time_zone("Asia/Tokyo").unwrap(), TickWeightOptions::default()).unwrap();
        assert_eq!(*after, full, "and match a full recompute");
    }

    #[test]
    fn appends_extend_the_cache_in_place() {
        let mut a = axis("Etc/UTC");
        let mut bars = Vec::with_capacity(1000);
        bars.extend(series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 2, 0, 0), HOUR_MS));
        let first = (*a.weights(&bars, ResolutionKind::Hours)).clone();
        for _ in 0..100 {
            let last = *bars.last().unwrap();
            bars.push(last + HOUR_MS);
        }
        // The bars did not move (capacity), so this is the incremental path.
        let w = a.weights(&bars, ResolutionKind::Hours);
        let full = compute_tick_weights(&bars, utc_zone(), TickWeightOptions::default()).unwrap();
        assert_eq!(*w, full);
        assert_eq!(&w[..first.len()], &first[..]);
        // A live update of the last bar (same time) reuses the weights.
        assert!(Rc::ptr_eq(&a.weights(&bars, ResolutionKind::Hours), &w));
        a.invalidate();
        assert!(!Rc::ptr_eq(&a.weights(&bars, ResolutionKind::Hours), &w), "invalidate() recomputes");
    }

    #[test]
    fn calendar_zone_follows_the_kind() {
        let a = axis("America/New_York");
        assert_eq!(a.calendar_zone(ResolutionKind::Minutes).id(), "America/New_York");
        assert_eq!(a.calendar_zone(ResolutionKind::Days).id(), UTC_ZONE_ID);
        assert!(is_intraday_kind(ResolutionKind::Seconds) && !is_intraday_kind(ResolutionKind::Months));
        assert!(assert_kind("weeks").is_ok());
        let err = assert_kind("fortnights").unwrap_err();
        assert!(err.contains("Unknown resolution kind \"fortnights\"") && err.contains("\"seconds\""));
    }

    #[test]
    fn crosshair_labels() {
        let ny = axis("America/New_York");
        // The audits' fixtures: 12:00Z reads 07:00 in New York; 22:00Z on 14 Jan reads 17:00.
        assert_eq!(ny.format_crosshair(utc(2024, 0, 15, 12, 0), ResolutionKind::Hours), "15 Jan '24 07:00");
        assert_eq!(ny.format_crosshair(utc(2024, 0, 14, 22, 0), ResolutionKind::Minutes), "14 Jan '24 17:00");
        assert_eq!(
            ny.format_crosshair(utc(2024, 0, 14, 22, 0) + 5000., ResolutionKind::Seconds),
            "14 Jan '24 17:00:05"
        );
        // Daily bars are trading dates (00:00 UTC stamps): their labels do not move with the display zone.
        assert_eq!(ny.format_crosshair(utc(2024, 1, 1, 0, 0), ResolutionKind::Days), "1 Feb '24");
        assert_eq!(ny.format_crosshair(f64::NAN, ResolutionKind::Days), "");
        let parts = ny.crosshair_parts(utc(2024, 0, 15, 12, 0), ResolutionKind::Hours);
        assert_eq!((parts.date.as_str(), parts.time.as_str()), ("15 Jan '24", "07:00"));
        assert_eq!(parts.wall, utc(2024, 0, 15, 7, 0));
        // h12 and other locales use the Intl patterns.
        let h12 = FinancialTimeAxis::new(&TimeAxisOptions {
            time_zone: Some("America/New_York".into()),
            hour_cycle: Some(HourCycle::H12),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(h12.format_crosshair(utc(2024, 0, 15, 17, 5), ResolutionKind::Minutes), "15 Jan '24 12:05 PM");
        let de =
            FinancialTimeAxis::new(&TimeAxisOptions { locale: Some("de-DE".into()), ..Default::default() }).unwrap();
        assert_eq!(de.format_crosshair(utc(2024, 0, 15, 17, 5), ResolutionKind::Minutes), "Jan 15, 24 17:05");
        // run-tz: 1h bars ending 2026-11-01T12:00Z.
        for (zone, label) in
            [("America/New_York", "1 Nov '26 07:00"), ("Asia/Tokyo", "1 Nov '26 21:00"), ("Etc/UTC", "1 Nov '26 12:00")]
        {
            assert_eq!(
                axis(zone).format_crosshair(utc(2026, 10, 1, 12, 0), ResolutionKind::Hours),
                label,
                "{zone} crosshair"
            );
        }
    }

    #[test]
    fn ticks_follow_the_zone_and_the_calendar() {
        // A 14:30Z bar reads 09:30 in New York in winter and 10:30 in summer.
        for (date, local) in [(utc(2024, 0, 16, 0, 0), "09:30"), (utc(2024, 6, 16, 0, 0), "10:30")] {
            let bars = series(date + 12. * HOUR_MS, date + 20. * HOUR_MS, 30. * MIN);
            let mut a = axis("America/New_York");
            let request = TimeAxisTickRequest {
                kind: ResolutionKind::Minutes,
                from: 0.,
                to: bars.len() as f64,
                bar_spacing: 90.,
                measure: None,
                format: None,
                max_ticks: None,
            };
            let ticks = a.ticks(&bars, &request).unwrap();
            let at = ticks.iter().find(|t| t.time == date + 14.5 * HOUR_MS).map(|t| t.label.as_str());
            assert_eq!(at, Some(local));
        }
        // Daily bars label in UTC whatever the display zone.
        let daily: Vec<f64> = series(utc(2023, 6, 3, 0, 0), utc(2024, 6, 1, 0, 0), DAY_MS);
        let labels = |zone: &str| {
            let request = TimeAxisTickRequest {
                kind: ResolutionKind::Days,
                from: 0.,
                to: daily.len() as f64,
                bar_spacing: 3.,
                measure: None,
                format: None,
                max_ticks: None,
            };
            axis(zone).ticks(&daily, &request).unwrap().into_iter().map(|t| t.label).collect::<Vec<_>>()
        };
        assert_eq!(labels("America/New_York"), labels("Etc/UTC"));
        assert_eq!(labels("Asia/Tokyo"), labels("Etc/UTC"));
        // A non-finite range is an error, not an empty axis.
        let mut a = axis("Etc/UTC");
        let bad = TimeAxisTickRequest {
            kind: ResolutionKind::Days,
            from: f64::NAN,
            to: 5.,
            bar_spacing: 3.,
            measure: None,
            format: None,
            max_ticks: None,
        };
        assert!(a.ticks(&daily, &bad).unwrap_err().contains("finite logical range"));
        assert_eq!(a.format_tick(utc(2024, 0, 15, 12, 0), 0, ResolutionKind::Hours), "");
    }

    #[test]
    fn invalid_options_are_refused_atomically() {
        let mut a = axis("Asia/Tokyo");
        assert!(FinancialTimeAxis::new(&TimeAxisOptions {
            time_zone: Some("Mars/Olympus_Mons".into()),
            ..Default::default()
        })
        .unwrap_err()
        .contains("Mars/Olympus_Mons"));
        assert!(a.set_options(&TimeAxisOptions { min_spacing: Some(0.), ..Default::default() }).is_err());
        assert!(a.set_options(&TimeAxisOptions { week_start: Some(7), ..Default::default() }).is_err());
        assert!(a
            .set_options(&TimeAxisOptions { locale: Some("not a locale!".into()), ..Default::default() })
            .is_err());
        assert_eq!(a.time_zone().id(), "Asia/Tokyo", "a refused update leaves the axis unchanged");
        a.set_options(&TimeAxisOptions { locale: Some("en-gb".into()), ..Default::default() }).unwrap();
        assert_eq!((a.time_zone().id(), a.locale()), ("Asia/Tokyo", "en-GB"), "unset options keep their values");
    }

    // time-axis.mjs: the Chart API's setTimezone() validation.
    #[test]
    fn timezone_settings() {
        let custom = custom_timezone_aliases(Some(&serde_json::json!({
            "custom_timezones": [
                { "id": "desk", "alias": "Europe/Berlin", "title": "Trading desk" },
                { "id": "bad", "alias": "Nowhere/City" },
                { "id": 42, "alias": "Europe/Rome" },
                "nonsense"
            ]
        })));
        assert_eq!(custom.len(), 2, "malformed entries are left out");
        assert_eq!(custom[0].title.as_deref(), Some("Trading desk"));
        assert!(assert_timezone_setting(Some("exchange"), &custom).is_ok());
        assert!(assert_timezone_setting(Some("desk"), &custom).is_ok(), "custom_timezones ids are accepted");
        assert!(assert_timezone_setting(Some("+05:30"), &custom).is_ok(), "fixed offsets are accepted");
        let unknown = assert_timezone_setting(Some("Mars/Olympus_Mons"), &custom).unwrap_err();
        assert!(unknown.contains("Unknown time zone \"Mars/Olympus_Mons\"") && unknown.contains("America/New_York"));
        let bad = assert_timezone_setting(Some("bad"), &custom).unwrap_err();
        assert!(bad.contains("custom_timezones entry \"bad\" aliases \"Nowhere/City\""));
        assert!(assert_timezone_setting(Some(""), &custom).unwrap_err().contains("time zone name"));
        assert!(assert_timezone_setting(None, &custom).unwrap_err().contains("time zone name"));

        // "exchange" (and an unset timezone) follow the symbol's zone; custom ids display as their alias.
        assert_eq!(resolve_display_time_zone(Some("exchange"), Some("Asia/Tokyo"), &custom).id, "Asia/Tokyo");
        assert_eq!(resolve_display_time_zone(None, Some("Asia/Tokyo"), &custom).id, "Asia/Tokyo");
        let desk = resolve_display_time_zone(Some("desk"), None, &custom);
        assert_eq!((desk.id.as_str(), desk.zone.id()), ("Europe/Berlin", "Europe/Berlin"));
        assert_eq!(desk.custom.map(|c| c.id), Some("desk".to_string()));
        let rejected = resolve_display_time_zone(Some("Mars/Olympus_Mons"), None, &custom);
        assert!(!rejected.valid && rejected.id == UTC_ZONE_ID && rejected.requested == "Mars/Olympus_Mons");
        let bad_alias = resolve_display_time_zone(Some("bad"), None, &custom);
        assert!(!bad_alias.valid && bad_alias.requested == "Nowhere/City" && bad_alias.custom.is_some());
    }
}
