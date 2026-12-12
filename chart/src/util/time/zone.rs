//! Port of raze-charts `src/util/time/zone.ts`.
//!
//! DST-correct IANA time-zone arithmetic.
//!
//! Every conversion goes through "wall milliseconds": a UTC timestamp shifted
//! by the zone offset so that its UTC calendar fields (or [`civil_from_days`])
//! read the local calendar date and clock time. Wall time has no DST — every
//! wall day is exactly 86 400 000 ms — which makes calendar flooring and
//! boundary detection plain integer math. Converting a wall time back to an
//! instant ([`TimeZone::from_wall`]) resolves skipped and repeated local
//! times with Temporal's disambiguation rules.
//!
//! The TypeScript read offsets off a cached `Intl.DateTimeFormat#formatToParts`
//! and memoised them per UTC day, searching a day whose start and end offsets
//! differ to the exact second of its transition(s). Here the offsets come from
//! the tz database compiled into `chrono-tz`: a lookup is a binary search over
//! the zone's transitions (which tzdata gives to the second), so it returns
//! what the memo returned without the memo. The result never depends on the
//! process time zone (`TZ`).
//!
//! `chrono-tz` tabulates transitions up to 2099. Intl (ICU) keeps applying a
//! zone's final DST rule forever; so does this port: an instant from 2100 on,
//! in a zone that still changes its clocks in 2099, reads the offset of the
//! same moment in a 2072–2099 year with the same calendar (see
//! [`TimeZone::offset`]).
//!
//! Instants outside the ECMAScript Date range ([`MAX_DATE_MS`], about
//! 273,790 years either side of 1970) have no offset: `offset`, `to_wall` and
//! `from_wall` return `NaN` for them, like `new Date(9e15).getTime()`.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Offset, TimeZone as _};
use chrono_tz::{Tz, TZ_VARIANTS};

pub const SECOND_MS: f64 = 1_000.;
pub const MINUTE_MS: f64 = 60_000.;
pub const HOUR_MS: f64 = 3_600_000.;
pub const DAY_MS: f64 = 86_400_000.;

/// Largest instant a `Date` can hold, in either direction (±8.64e15 ms).
pub const MAX_DATE_MS: f64 = 8.64e15;

/// `true` for a finite instant inside the Date range.
fn in_date_range(utc_ms: f64) -> bool {
    (-MAX_DATE_MS..=MAX_DATE_MS).contains(&utc_ms)
}

/// Clamp a probe instant into the Date range (formatToParts threw outside
/// it; `NaN` stays `NaN`, as with `Math.min`/`Math.max`).
fn clamp_to_date_range(utc_ms: f64) -> f64 {
    utc_ms.clamp(-MAX_DATE_MS, MAX_DATE_MS)
}

/// Canonical id used for UTC throughout the library (TradingView spelling).
pub const UTC_ZONE_ID: &str = "Etc/UTC";

/// How [`TimeZone::from_wall`] resolves a local time that is skipped or
/// repeated by a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Disambiguation {
    /// The earlier instant of a repeated time; a skipped time moves forward
    /// by the gap (Temporal's default).
    #[default]
    Compatible,
    Earlier,
    Later,
    /// Refuse skipped and repeated times ([`TimeZone::try_from_wall`] says why).
    Reject,
}

impl Disambiguation {
    /// The name as Temporal writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Disambiguation::Compatible => "compatible",
            Disambiguation::Earlier => "earlier",
            Disambiguation::Later => "later",
            Disambiguation::Reject => "reject",
        }
    }

    pub fn parse(s: &str) -> Option<Disambiguation> {
        match s {
            "compatible" => Some(Disambiguation::Compatible),
            "earlier" => Some(Disambiguation::Earlier),
            "later" => Some(Disambiguation::Later),
            "reject" => Some(Disambiguation::Reject),
            _ => None,
        }
    }
}

/// Local calendar fields of an instant. `month` is 0-based like `Date`;
/// `weekday` is 0 = Sunday. Whole numbers kept as `f64` (the TypeScript
/// `number`), so a non-finite instant reads `NaN` fields instead of a 1970 date.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WallParts {
    pub year: f64,
    pub month: f64,
    pub day: f64,
    pub hour: f64,
    pub minute: f64,
    pub second: f64,
    pub millisecond: f64,
    pub weekday: f64,
}

/// A calendar date (`month` 1-12), as [`civil_from_days`] returns it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CivilDate {
    pub year: f64,
    pub month: f64,
    pub day: f64,
}

// ---------------------------------------------------------------------------
// Proleptic Gregorian day arithmetic (Howard Hinnant's civil algorithms).
// These avoid date-library round trips in hot loops and, unlike Date.UTC,
// treat years 0-99 literally instead of mapping them to 1900-1999.
// ---------------------------------------------------------------------------

/// Days since 1970-01-01 for a proleptic Gregorian date (`month` 1-12).
pub fn days_from_civil(year: f64, month: f64, day: f64) -> f64 {
    let y = if month <= 2. { year - 1. } else { year };
    let era = (y / 400.).floor();
    let yoe = y - era * 400.;
    let mp = (month + 9.) % 12.;
    let doy = ((153. * mp + 2.) / 5.).floor() + day - 1.;
    let doe = yoe * 365. + (yoe / 4.).floor() - (yoe / 100.).floor() + doy;
    era * 146097. + doe - 719468.
}

/// Calendar date for a count of days since 1970-01-01 (`month` 1-12).
pub fn civil_from_days(days: f64) -> CivilDate {
    let z = days + 719468.;
    let era = (z / 146097.).floor();
    let doe = z - era * 146097.;
    let yoe = ((doe - (doe / 1460.).floor() + (doe / 36524.).floor() - (doe / 146096.).floor()) / 365.).floor();
    let doy = doe - (365. * yoe + (yoe / 4.).floor() - (yoe / 100.).floor());
    let mp = ((5. * doy + 2.) / 153.).floor();
    let day = doy - ((153. * mp + 2.) / 5.).floor() + 1.;
    let month = if mp < 10. { mp + 3. } else { mp - 9. };
    CivilDate {
        year: yoe + era * 400. + if month <= 2. { 1. } else { 0. },
        month,
        day,
    }
}

/// Wall milliseconds for local calendar fields (`month` 0-based, overflow
/// normalised like `Date.UTC`). The TypeScript defaults are `day = 1` and 0
/// for the clock fields.
pub fn wall_from_fields(year: f64, month: f64, day: f64, hour: f64, minute: f64, second: f64, millisecond: f64) -> f64 {
    let y = year + (month / 12.).floor();
    let m = ((month % 12.) + 12.) % 12.;
    days_from_civil(y, m + 1., 1.) * DAY_MS
        + (day - 1.) * DAY_MS
        + hour * HOUR_MS
        + minute * MINUTE_MS
        + second * SECOND_MS
        + millisecond
}

/// Split wall milliseconds into calendar fields.
pub fn fields_from_wall(wall_ms: f64) -> WallParts {
    let days = (wall_ms / DAY_MS).floor();
    let civil = civil_from_days(days);
    let mut rest = wall_ms - days * DAY_MS;
    let hour = (rest / HOUR_MS).floor();
    rest -= hour * HOUR_MS;
    let minute = (rest / MINUTE_MS).floor();
    rest -= minute * MINUTE_MS;
    let second = (rest / SECOND_MS).floor();
    WallParts {
        year: civil.year,
        month: civil.month - 1.,
        day: civil.day,
        hour,
        minute,
        second,
        millisecond: rest - second * SECOND_MS,
        // 1970-01-01 was a Thursday (4).
        weekday: (((days + 4.) % 7.) + 7.) % 7.,
    }
}

// ---------------------------------------------------------------------------
// Zones
// ---------------------------------------------------------------------------

/// UTC, UCT, Universal, Zulu, Greenwich, GMT, GMT0, GMT+0 and GMT-0, with or
/// without "Etc/", in any case (`/^(?:etc\/)?(?:utc|…|gmt(?:[+-]?0)?)$/i`).
fn is_utc_alias(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let name = lower.strip_prefix("etc/").unwrap_or(&lower);
    matches!(name, "utc" | "uct" | "universal" | "zulu" | "greenwich" | "gmt" | "gmt0" | "gmt+0" | "gmt-0")
}

/// One zone: a fixed offset, or a tz database zone.
#[derive(Debug)]
enum ZoneKind {
    Fixed(f64),
    Tz {
        tz: Tz,
        /// The zone still changes its clocks in 2099, the last year
        /// `chrono-tz` tabulates: its final rule is extrapolated past it.
        rule_after_table: bool,
    },
}

/// A time zone: UTC, a fixed offset (`"+05:30"`, `Etc/GMT+5`) or an IANA
/// zone. Shared per id: [`get_time_zone`] hands out `&'static` references,
/// so `std::ptr::eq` tells two zones apart like `===` in the TypeScript.
#[derive(Debug)]
pub struct TimeZone {
    id: String,
    kind: ZoneKind,
}

/// The first instant (UTC) past `chrono-tz`'s tables: 2100-01-01T00:00Z.
const TABLE_END_MS: f64 = 4_102_444_800_000.;
/// Years with every calendar (leap or not × the weekday of 1 January) under
/// the rules in force at the tables' end: 28 consecutive years inside
/// 2001-2099 hold all fourteen.
const RULE_YEARS: std::ops::RangeInclusive<i32> = 2072..=2099;

/// chrono's own range (years ±262 143), in whole seconds, a little inside it.
const CHRONO_MIN_S: i64 = -8_300_000_000_000;
const CHRONO_MAX_S: i64 = 8_200_000_000_000;

fn is_leap(year: f64) -> bool {
    let m = |n: f64| ((year % n) + n) % n;
    (m(4.) == 0. && m(100.) != 0.) || m(400.) == 0.
}

/// Offset (ms) of a tz database zone at a whole UTC second, from the
/// compiled tables. Instants before chrono's range read the zone's first
/// (local mean time) offset, after it the last one, as Intl does.
fn tz_offset_at_second(tz: Tz, utc_s: i64) -> f64 {
    let s = utc_s.clamp(CHRONO_MIN_S, CHRONO_MAX_S);
    let Some(dt) = DateTime::from_timestamp(s, 0) else { return f64::NAN };
    f64::from(tz.offset_from_utc_datetime(&dt.naive_utc()).fix().local_minus_utc()) * SECOND_MS
}

impl TimeZone {
    fn fixed(id: &str, offset: f64) -> TimeZone {
        TimeZone { id: id.to_string(), kind: ZoneKind::Fixed(offset) }
    }

    fn tz(tz: Tz) -> TimeZone {
        let jan = wall_from_fields(2099., 0., 15., 0., 0., 0., 0.);
        let jul = wall_from_fields(2099., 6., 15., 0., 0., 0., 0.);
        let rule_after_table = tz_offset_at_second(tz, (jan / SECOND_MS) as i64) != tz_offset_at_second(tz, (jul / SECOND_MS) as i64);
        TimeZone { id: tz.name().to_string(), kind: ZoneKind::Tz { tz, rule_after_table } }
    }

    /// Canonical IANA id (for example "America/New_York" or "Etc/UTC").
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Offset in milliseconds when the zone never changes offset (UTC,
    /// Etc/GMT±N, ±HH:MM), else `None`.
    pub fn fixed_offset(&self) -> Option<f64> {
        match self.kind {
            ZoneKind::Fixed(offset) => Some(offset),
            ZoneKind::Tz { .. } => None,
        }
    }

    /// Milliseconds to add to a UTC instant to obtain its local wall time.
    /// `NaN` outside the Date range.
    pub fn offset(&self, utc_ms: f64) -> f64 {
        if !in_date_range(utc_ms) {
            return f64::NAN;
        }
        match self.kind {
            ZoneKind::Fixed(offset) => offset,
            ZoneKind::Tz { tz, rule_after_table } => self.raw_offset(tz, rule_after_table, utc_ms),
        }
    }

    /// Offset at an instant, straight from the tz tables (the TypeScript's
    /// `rawOffset`, which read it off Intl at the whole second).
    fn raw_offset(&self, tz: Tz, rule_after_table: bool, utc_ms: f64) -> f64 {
        let mut ms = utc_ms;
        if rule_after_table && ms >= TABLE_END_MS {
            // Past the tables: the same moment of a year with the same
            // calendar, where the final rule's transitions are tabulated.
            let days = (ms / DAY_MS).floor();
            let year = civil_from_days(days).year;
            let jan1 = days_from_civil(year, 1., 1.);
            let weekday = (((jan1 + 4.) % 7.) + 7.) % 7.;
            for candidate in RULE_YEARS {
                let y = f64::from(candidate);
                let start = days_from_civil(y, 1., 1.);
                if is_leap(y) == is_leap(year) && (((start + 4.) % 7.) + 7.) % 7. == weekday {
                    ms -= (jan1 - start) * DAY_MS;
                    break;
                }
            }
        }
        tz_offset_at_second(tz, (ms / SECOND_MS).floor() as i64)
    }

    /// UTC instant → wall milliseconds (read the fields with
    /// [`fields_from_wall`] or [`civil_from_days`]).
    pub fn to_wall(&self, utc_ms: f64) -> f64 {
        utc_ms + self.offset(utc_ms)
    }

    /// Wall milliseconds → UTC instant, resolving DST gaps and overlaps with
    /// `disambiguation` ([`Disambiguation::Compatible`] is the TypeScript
    /// default). `NaN` when the instant would lie outside the Date range.
    ///
    /// The TypeScript throws a `RangeError` for a skipped or repeated time
    /// under [`Disambiguation::Reject`]; this returns `NaN` for it, and
    /// [`TimeZone::try_from_wall`] returns the message.
    pub fn from_wall(&self, wall_ms: f64, disambiguation: Disambiguation) -> f64 {
        self.try_from_wall(wall_ms, disambiguation).unwrap_or(f64::NAN)
    }

    /// [`TimeZone::from_wall`], with the TypeScript's `RangeError` for a time
    /// that [`Disambiguation::Reject`] refuses.
    pub fn try_from_wall(&self, wall_ms: f64, disambiguation: Disambiguation) -> Result<f64, String> {
        match self.kind {
            ZoneKind::Fixed(offset) => {
                let utc = wall_ms - offset;
                Ok(if in_date_range(utc) { utc } else { f64::NAN })
            }
            ZoneKind::Tz { .. } => {
                // Real-world offsets are far below a day, so a wall time more
                // than a day outside the Date range cannot map into it.
                if !(-(MAX_DATE_MS + DAY_MS)..=MAX_DATE_MS + DAY_MS).contains(&wall_ms) {
                    return Ok(f64::NAN);
                }
                let utc = self.resolve_wall(wall_ms, disambiguation)?;
                Ok(if in_date_range(utc) { utc } else { f64::NAN })
            }
        }
    }

    fn resolve_wall(&self, wall_ms: f64, disambiguation: Disambiguation) -> Result<f64, String> {
        // The offsets in force a day either side bracket any transition near
        // this wall time (real-world offsets never move by more than a day).
        // Probes are clamped so wall times at the ends of the Date range
        // still resolve.
        let before = self.offset(clamp_to_date_range(wall_ms - DAY_MS));
        let after = self.offset(clamp_to_date_range(wall_ms + DAY_MS));
        let mut candidates: Vec<f64> = Vec::with_capacity(2);
        let consider = |candidates: &mut Vec<f64>, offset: f64| {
            let utc = wall_ms - offset;
            if self.offset(utc) == offset && !candidates.contains(&utc) {
                candidates.push(utc);
            }
        };
        consider(&mut candidates, before);
        if after != before {
            consider(&mut candidates, after);
        }
        if candidates.is_empty() {
            // Two transitions within two days: fall back to the offset at the first guess.
            consider(&mut candidates, self.offset(clamp_to_date_range(wall_ms - before)));
        }
        candidates.sort_by(f64::total_cmp);

        if candidates.len() == 1 {
            return Ok(candidates[0]);
        }
        if candidates.len() > 1 {
            // Repeated local time (fall-back overlap).
            if disambiguation == Disambiguation::Reject {
                return Err(format!(
                    "{} occurs twice in {} (clocks fall back). Pass disambiguation \"earlier\" or \"later\" to choose one.",
                    describe_wall(wall_ms),
                    self.id
                ));
            }
            return Ok(if disambiguation == Disambiguation::Later { candidates[candidates.len() - 1] } else { candidates[0] });
        }
        // Skipped local time (spring-forward gap).
        if disambiguation == Disambiguation::Reject {
            return Err(format!(
                "{} does not exist in {} (clocks spring forward). Pass disambiguation \"compatible\", \"earlier\" or \"later\" to shift it.",
                describe_wall(wall_ms),
                self.id
            ));
        }
        // "compatible"/"later" move forward by the gap; "earlier" moves back.
        Ok(if disambiguation == Disambiguation::Earlier { wall_ms - after } else { wall_ms - before })
    }

    /// Local calendar fields of a UTC instant.
    pub fn wall_parts(&self, utc_ms: f64) -> WallParts {
        fields_from_wall(self.to_wall(utc_ms))
    }
}

/// "2024-03-10 02:30:00" for error messages (wall times read as UTC; the
/// TypeScript's `toISOString().slice(0, 19)`, extended years included).
fn describe_wall(wall_ms: f64) -> String {
    let p = fields_from_wall(wall_ms);
    let year = if (0. ..=9999.).contains(&p.year) {
        format!("{:04}", p.year)
    } else {
        format!("{}{:06}", if p.year < 0. { '-' } else { '+' }, p.year.abs())
    };
    let iso = format!("{year}-{:02}-{:02}T{:02}:{:02}:{:02}", p.month + 1., p.day, p.hour, p.minute, p.second);
    iso.chars().take(19).collect::<String>().replacen('T', " ", 1)
}

/// Digits of an id, ASCII only (`\d` in a JavaScript regex).
fn ascii_number(s: &str) -> Option<f64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<f64>().ok()
}

/// `^([+-])(\d{2}):?(\d{2})$`: sign, hours, minutes.
fn fixed_offset_id(id: &str) -> Option<(f64, f64, f64)> {
    let sign = match id.as_bytes().first()? {
        b'+' => 1.,
        b'-' => -1.,
        _ => return None,
    };
    let rest = &id[1..];
    let (hh, mm) = match rest.len() {
        4 => (&rest[..2], &rest[2..]),
        5 if rest.as_bytes()[2] == b':' => (&rest[..2], &rest[3..]),
        _ => return None,
    };
    Some((sign, ascii_number(hh)?, ascii_number(mm)?))
}

/// `^Etc\/GMT([+-])(\d{1,2})$` (case-insensitive): `'+'` or `'-'`, hours.
fn etc_gmt_id(id: &str) -> Option<(char, f64)> {
    if id.len() < 9 || !id.is_char_boundary(7) || !id[..7].eq_ignore_ascii_case("etc/gmt") {
        return None;
    }
    let rest = &id[7..];
    let sign = match rest.as_bytes()[0] {
        b'+' => '+',
        b'-' => '-',
        _ => return None,
    };
    let digits = &rest[1..];
    if digits.len() > 2 {
        return None;
    }
    Some((sign, ascii_number(digits)?))
}

fn fixed_offset_of(id: &str) -> Option<f64> {
    if is_utc_alias(id) {
        return Some(0.);
    }
    if let Some((sign, hours, minutes)) = fixed_offset_id(id) {
        if hours <= 23. && minutes <= 59. {
            return Some(sign * (hours * HOUR_MS + minutes * MINUTE_MS));
        }
    }
    // POSIX-style: Etc/GMT+5 is five hours *behind* UTC. tzdb spans GMT-14..GMT+12.
    if let Some((sign, hours)) = etc_gmt_id(id) {
        if hours <= if sign == '+' { 12. } else { 14. } {
            return Some(if sign == '+' { -1. } else { 1. } * hours * HOUR_MS);
        }
    }
    None
}

/// The tz database zone an id names: exactly, else ignoring ASCII case (as
/// Intl does). Links keep their own name (Intl would canonicalise
/// "US/Eastern" to "America/New_York"); they read the same offsets.
fn tz_of(id: &str) -> Option<Tz> {
    Tz::from_str(id).ok().or_else(|| TZ_VARIANTS.iter().copied().find(|tz| tz.name().eq_ignore_ascii_case(id)))
}

fn zones() -> &'static Mutex<HashMap<String, &'static TimeZone>> {
    static ZONES: OnceLock<Mutex<HashMap<String, &'static TimeZone>>> = OnceLock::new();
    ZONES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The UTC zone ([`get_time_zone`] of `""`).
pub fn utc_zone() -> &'static TimeZone {
    static UTC_ZONE: OnceLock<TimeZone> = OnceLock::new();
    UTC_ZONE.get_or_init(|| TimeZone::fixed(UTC_ZONE_ID, 0.))
}

fn unknown_zone(id: &str) -> String {
    format!(
        "Unknown time zone \"{id}\". Use an IANA zone name such as \"America/New_York\", \"Asia/Tokyo\" or \"Etc/UTC\", \
         or \"exchange\" to follow the symbol's timezone."
    )
}

/// Leak a zone: zones live for the whole process, one per canonical id
/// (and one per fixed-offset spelling), like the TypeScript's module map.
fn leak(zone: TimeZone) -> &'static TimeZone {
    Box::leak(Box::new(zone))
}

/// The shared [`TimeZone`] for an IANA id (cached per id).
///
/// `""` returns UTC (the TypeScript also took `undefined` and `null`).
/// Offset spellings "+05:30" / "-0800" and `Etc/GMT±N` are supported as
/// fixed zones. An unknown id is an error with guidance instead of silently
/// falling back to UTC.
pub fn get_time_zone(id: &str) -> Result<&'static TimeZone, String> {
    if id.is_empty() {
        return Ok(utc_zone());
    }
    let mut zones = zones().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cached) = zones.get(id) {
        return Ok(cached);
    }

    let zone = match fixed_offset_of(id) {
        Some(0.) => utc_zone(),
        Some(fixed) => leak(TimeZone::fixed(id, fixed)),
        None => {
            let tz = tz_of(id).ok_or_else(|| unknown_zone(id))?;
            let canonical = tz.name();
            let zone = match zones.get(canonical) {
                Some(existing) => *existing,
                None => match fixed_offset_of(canonical) {
                    Some(0.) => utc_zone(),
                    Some(fixed) => leak(TimeZone::fixed(canonical, fixed)),
                    None => leak(TimeZone::tz(tz)),
                },
            };
            zones.insert(canonical.to_string(), zone);
            zone
        }
    };
    zones.insert(id.to_string(), zone);
    Ok(zone)
}

/// `true` when [`get_time_zone`] accepts `id`.
pub fn is_valid_time_zone(id: &str) -> bool {
    !id.is_empty() && get_time_zone(id).is_ok()
}

/// Resolve a widget `timezone` option to a concrete IANA id.
///
/// `"exchange"` follows the symbol's `timezone` (UTC when unknown); an empty
/// option also follows the symbol, then UTC. This is the one place both the
/// axis labels and the timezone caption resolve the display zone.
pub fn resolve_time_zone_id(option: Option<&str>, exchange_time_zone: Option<&str>) -> String {
    let exchange = exchange_time_zone.filter(|s| !s.is_empty());
    if option == Some("exchange") {
        return exchange.unwrap_or(UTC_ZONE_ID).to_string();
    }
    option.filter(|s| !s.is_empty()).or(exchange).unwrap_or(UTC_ZONE_ID).to_string()
}

/// The machine's own IANA zone id (what a browser's
/// `Intl.DateTimeFormat().resolvedOptions().timeZone` reads), or
/// [`UTC_ZONE_ID`] when the system does not say or names a zone
/// [`get_time_zone`] does not know. Not in the TypeScript: the widget's
/// host passed it in.
pub fn local_time_zone_id() -> String {
    match iana_time_zone::get_timezone() {
        Ok(id) if is_valid_time_zone(&id) => id,
        _ => UTC_ZONE_ID.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Date.UTC(y, m, d, h, min, s)` (`m` 0-based).
    pub(crate) fn utc(y: i32, m: i32, d: i32, h: i32, min: i32, s: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), f64::from(s), 0.)
    }

    fn zone(id: &str) -> &'static TimeZone {
        get_time_zone(id).unwrap()
    }

    const MIN: f64 = 60_000.;

    // time-core.mjs: "Zones: DST-correct offsets, disambiguation, validation".
    #[test]
    fn dst_correct_offsets() {
        let h = |zone: &TimeZone, t: f64| zone.offset(t) / HOUR_MS;
        let ny = zone("America/New_York");
        assert_eq!(h(ny, utc(2024, 0, 15, 0, 0, 0)), -5.);
        assert_eq!(h(ny, utc(2024, 6, 15, 0, 0, 0)), -4.);
        // Spring forward at 2024-03-10 07:00Z, fall back at 2024-11-03 06:00Z, to the second.
        assert_eq!(h(ny, utc(2024, 2, 10, 6, 59, 59)), -5.);
        assert_eq!(h(ny, utc(2024, 2, 10, 7, 0, 0)), -4.);
        assert_eq!(h(ny, utc(2024, 10, 3, 5, 59, 59)), -4.);
        assert_eq!(h(ny, utc(2024, 10, 3, 6, 0, 0)), -5.);

        let sydney = zone("Australia/Sydney");
        // DST ends 2024-04-07 03:00 AEDT (06 Apr 16:00Z) and starts 2024-10-06 02:00 AEST (05 Oct 16:00Z).
        assert_eq!(h(sydney, utc(2024, 3, 6, 15, 59, 59)), 11.);
        assert_eq!(h(sydney, utc(2024, 3, 6, 16, 0, 0)), 10.);
        assert_eq!(h(sydney, utc(2024, 9, 5, 15, 59, 59)), 10.);
        assert_eq!(h(sydney, utc(2024, 9, 5, 16, 0, 0)), 11.);

        let tokyo = zone("Asia/Tokyo");
        let mut t = utc(2024, 0, 1, 0, 0, 0);
        while t < utc(2025, 0, 1, 0, 0, 0) {
            assert_eq!(h(tokyo, t), 9., "Tokyo has no DST");
            t += 3. * DAY_MS + 5. * HOUR_MS;
        }
        assert_eq!(h(zone("Australia/Lord_Howe"), utc(2024, 6, 1, 0, 0, 0)), 10.5, "half-hour zones are exact");
        assert_eq!(h(zone("Australia/Lord_Howe"), utc(2024, 0, 1, 0, 0, 0)), 11.);
    }

    #[test]
    fn wall_to_instant_skipped_and_repeated() {
        let ny = zone("America/New_York");
        let sydney = zone("Australia/Sydney");
        let tokyo = zone("Asia/Tokyo");
        let gap = wall_from_fields(2024., 2., 10., 2., 30., 0., 0.);
        assert_eq!(ny.from_wall(gap, Disambiguation::Compatible), utc(2024, 2, 10, 7, 30, 0), "a skipped time moves forward (03:30 EDT)");
        assert_eq!(ny.from_wall(gap, Disambiguation::Earlier), utc(2024, 2, 10, 6, 30, 0));
        assert!(ny.try_from_wall(gap, Disambiguation::Reject).unwrap_err().contains("does not exist in America/New_York"));
        let overlap = wall_from_fields(2024., 10., 3., 1., 30., 0., 0.);
        assert_eq!(ny.from_wall(overlap, Disambiguation::Compatible), utc(2024, 10, 3, 5, 30, 0), "a repeated time resolves to the earlier instant");
        assert_eq!(ny.from_wall(overlap, Disambiguation::Later), utc(2024, 10, 3, 6, 30, 0));
        assert!(ny.try_from_wall(overlap, Disambiguation::Reject).unwrap_err().contains("occurs twice in America/New_York"));
        assert!(ny.from_wall(overlap, Disambiguation::Reject).is_nan(), "a refused time is NaN without the message");
        let mut t = utc(2024, 0, 1, 0, 0, 0);
        while t < utc(2025, 0, 1, 0, 0, 0) {
            for zone in [ny, sydney, tokyo] {
                let d = if zone.offset(t) == zone.offset(t - HOUR_MS * 2.) { Disambiguation::Earlier } else { Disambiguation::Later };
                assert_eq!(zone.from_wall(zone.to_wall(t), d), t, "{} round-trips {t}", zone.id());
            }
            t += 7. * HOUR_MS + 13. * MIN;
        }
        let parts = ny.wall_parts(utc(2024, 10, 3, 6, 30, 0));
        assert_eq!(
            [parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.weekday],
            [2024., 10., 3., 1., 30., 0.],
            "the repeated hour reads 01:30 on Sunday"
        );
    }

    #[test]
    fn ids_aliases_and_validation() {
        let ny = zone("America/New_York");
        assert_eq!(get_time_zone("").unwrap().id(), "Etc/UTC");
        assert!(std::ptr::eq(zone("UTC"), zone("Etc/UTC")), "UTC aliases share one zone");
        assert!(std::ptr::eq(zone("america/new_york"), ny), "ids are case-insensitive and canonicalised");
        assert_eq!(zone("+05:30").offset(0.), 5.5 * HOUR_MS);
        assert_eq!(zone("Etc/GMT+5").offset(0.), -5. * HOUR_MS, "POSIX Etc/GMT signs are inverted");
        for alias in ["UTC", "etc/uct", "Etc/Universal", "Zulu", "GMT", "GMT0", "Etc/GMT+0", "GMT-0", "Etc/Greenwich"] {
            assert!(std::ptr::eq(zone(alias), zone("Etc/UTC")), "{alias} is UTC");
        }
        assert!(get_time_zone("GMT+").unwrap_err().contains("Unknown time zone \"GMT+\""), "a truncated offset is not a UTC alias");
        assert!(ny
            .try_from_wall(wall_from_fields(2024., 2., 10., 2., 30., 0., 0.), Disambiguation::Reject)
            .unwrap_err()
            .starts_with("2024-03-10 02:30:00 does not exist"));
        let err = get_time_zone("Mars/Olympus_Mons").unwrap_err();
        assert!(err.contains("Unknown time zone \"Mars/Olympus_Mons\"") && err.contains("IANA"));
        assert!(is_valid_time_zone("Europe/Rome"));
        assert!(!is_valid_time_zone("Europe/Atlantis"));
        assert!(!is_valid_time_zone(""));
        assert_eq!(resolve_time_zone_id(Some("exchange"), Some("America/Chicago")), "America/Chicago");
        assert_eq!(resolve_time_zone_id(Some("exchange"), None), "Etc/UTC");
        assert_eq!(resolve_time_zone_id(Some("Asia/Tokyo"), Some("America/Chicago")), "Asia/Tokyo");
        assert_eq!(resolve_time_zone_id(None, Some("America/Chicago")), "America/Chicago");
        assert_eq!(resolve_time_zone_id(None, None), "Etc/UTC");
        assert!(ny.offset(f64::NAN).is_nan(), "non-finite input propagates as NaN");
        assert!(is_valid_time_zone(&local_time_zone_id()), "the machine's zone resolves");
    }

    // The ends of the Date range resolve, and beyond them is NaN.
    #[test]
    fn date_range_ends() {
        for zone in [zone("America/New_York"), zone("Australia/Sydney"), zone("Asia/Tokyo"), zone("+05:30")] {
            for edge in [MAX_DATE_MS, -MAX_DATE_MS] {
                assert!(zone.offset(edge).is_finite(), "{} has an offset at {edge}", zone.id());
                assert_eq!(zone.from_wall(zone.to_wall(edge), Disambiguation::Compatible), edge, "{} round-trips {edge}", zone.id());
                assert!(zone.offset(edge + edge.signum()).is_nan(), "{} has no offset past {edge}", zone.id());
                assert!(zone.from_wall(edge + edge.signum() * 2. * DAY_MS, Disambiguation::Compatible).is_nan(), "{} maps no wall time past {edge}", zone.id());
            }
        }
    }

    // Past chrono-tz's tables (2099) the final DST rule keeps applying, as in Intl.
    #[test]
    fn dst_rule_after_the_tables() {
        let h = |zone: &TimeZone, t: f64| zone.offset(t) / HOUR_MS;
        let ny = zone("America/New_York");
        assert_eq!(h(ny, utc(2150, 0, 15, 0, 0, 0)), -5.);
        assert_eq!(h(ny, utc(2150, 6, 15, 0, 0, 0)), -4.);
        // 2150: second Sunday of March is the 8th, first Sunday of November the 1st.
        assert_eq!(h(ny, utc(2150, 2, 8, 6, 59, 59)), -5.);
        assert_eq!(h(ny, utc(2150, 2, 8, 7, 0, 0)), -4.);
        assert_eq!(h(ny, utc(2150, 10, 1, 5, 59, 59)), -4.);
        assert_eq!(h(ny, utc(2150, 10, 1, 6, 0, 0)), -5.);
        assert_eq!(h(zone("Australia/Sydney"), utc(3000, 0, 15, 0, 0, 0)), 11.);
        assert_eq!(h(zone("Asia/Tokyo"), utc(3000, 6, 15, 0, 0, 0)), 9.);
    }

    // Civil day arithmetic, including years before 1970 and before 100.
    #[test]
    fn civil_round_trip() {
        for (y, m, d) in [(1970., 1., 1.), (1969., 12., 31.), (2000., 2., 29.), (1600., 3., 1.), (50., 6., 15.), (-44., 3., 15.), (9999., 12., 31.)] {
            let days = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(days), CivilDate { year: y, month: m, day: d }, "civil round trip {y}-{m}-{d}");
        }
        // Date.UTC(1960, 0, 1)
        assert_eq!(days_from_civil(1960., 1., 1.) * DAY_MS, -315_619_200_000.);
    }
}
