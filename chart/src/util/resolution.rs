//! Port of raze-charts `src/util/resolution.ts`.
//!
//! Resolution parsing. TradingView resolution strings:
//!
//! ```text
//!   "30"  → 30 minutes      "1S" → 1 second       "240" → 4 hours
//!   "1D"  → 1 day           "1W" → 1 week         "1M"  → 1 calendar month
//!   "D", "W", "M" are shorthand for "1D", "1W" and "1M".
//! ```
//!
//! A bare number is minutes. Suffix S=seconds, D=day, W=week, M=month.
//!
//! Parsing is strict: anything else is an error that names the value and
//! lists the accepted forms, so a typo such as "4h" can never silently
//! become a one-minute chart. ([`parse_resolution`] and
//! [`normalize_resolution`] return it. [`resolution_to_ms`],
//! [`resolution_label`] and [`floor_to_bar`], which the painters call on the
//! chart's already-normalised resolution, do not fail: see each for what an
//! invalid resolution gives. The TypeScript threw from all of them.)

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::types::ResolutionString;
use crate::util::time::calendar_ticks::{floor_to_calendar, TickUnit, WeekStart, DEFAULT_WEEK_START};
use crate::util::time::zone::{get_time_zone, utc_zone, Disambiguation};

/// What a resolution counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolutionKind {
    Seconds,
    Minutes,
    Hours,
    Days,
    Weeks,
    Months,
}

impl ResolutionKind {
    pub const ALL: &'static [ResolutionKind] = &[
        ResolutionKind::Seconds,
        ResolutionKind::Minutes,
        ResolutionKind::Hours,
        ResolutionKind::Days,
        ResolutionKind::Weeks,
        ResolutionKind::Months,
    ];

    /// The name as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            ResolutionKind::Seconds => "seconds",
            ResolutionKind::Minutes => "minutes",
            ResolutionKind::Hours => "hours",
            ResolutionKind::Days => "days",
            ResolutionKind::Weeks => "weeks",
            ResolutionKind::Months => "months",
        }
    }

    pub fn parse(s: &str) -> Option<ResolutionKind> {
        ResolutionKind::ALL.iter().copied().find(|k| k.as_str() == s)
    }
}

impl std::fmt::Display for ResolutionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParsedResolution {
    /// Normalised milliseconds-per-bar (months use a 30-day approximation).
    pub ms: f64,
    pub kind: ResolutionKind,
    /// Numeric multiplier (the "5" in "5S" or "5").
    pub amount: f64,
}

const MIN: f64 = 60_000.;
const HOUR: f64 = 60. * MIN;
const DAY: f64 = 24. * HOUR;

/// Human-readable list of every accepted resolution form, used in errors.
pub const RESOLUTION_FORMS: &str = "\"<n>S\" seconds (e.g. \"1S\", \"30S\"), \"<n>\" minutes (e.g. \"1\", \"15\", \"240\" for 4 hours), \
     \"<n>D\" or \"D\" days, \"<n>W\" or \"W\" weeks, \"<n>M\" or \"M\" months (e.g. \"3M\", \"12M\")";

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    parsed: ParsedResolution,
    canonical: String,
}

const CACHE_LIMIT: usize = 64;

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `JSON.stringify` of a string.
fn show(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}

fn invalid(value: &str, hint: Option<&str>) -> String {
    let hint = hint.map(|h| format!(" {h}")).unwrap_or_default();
    format!("[raze-charts] invalid resolution {}.{hint} Accepted forms: {RESOLUTION_FORMS}.", show(value))
}

/// `^(\d*)(<unit>)$`, `<unit>` one ASCII character of `units` (or none when
/// `optional`): the digits and the unit.
fn split_unit<'a>(text: &'a str, units: &str, optional: bool) -> Option<(&'a str, Option<char>)> {
    let digits_end = text.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(text.len());
    let (digits, rest) = text.split_at(digits_end);
    let mut chars = rest.chars();
    match (chars.next(), chars.next()) {
        (None, _) if optional => Some((digits, None)),
        (Some(c), None) if units.contains(c) => Some((digits, Some(c))),
        _ => None,
    }
}

/// Explain the most common mistakes before listing the accepted forms.
fn hint_for(text: &str) -> Option<String> {
    let Some((digits, Some(unit))) = split_unit(text, "hHmtTyY", false) else {
        // `/^0+[SDWMsdw]?$/`
        return match split_unit(text, "SDWMsdw", true) {
            Some((digits, _)) if !digits.is_empty() && digits.bytes().all(|b| b == b'0') => {
                Some("The multiplier must be a positive integer.".to_string())
            }
            _ => None,
        };
    };
    let n = if digits.is_empty() { 1. } else { digits.parse::<f64>().unwrap_or(1.) }.max(1.);
    Some(match unit {
        'm' => format!("Lower-case \"m\" is ambiguous: use \"{n}\" (minutes) or \"{n}M\" (months)."),
        't' | 'T' => "Tick resolutions are not supported.".to_string(),
        'y' | 'Y' => format!("Years are months: use \"{}M\".", n * 12.),
        _ => format!("Hours are minutes: use \"{}\".", n * 60.),
    })
}

/// `String#trim`: the ECMAScript whitespace and line terminators.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn parse(res: &str) -> Result<Entry, String> {
    {
        let cache = cache().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = cache.get(res) {
            return Ok(hit.clone());
        }
    }

    let text = js_trim(res);
    let (digits, unit) = match split_unit(text, "SDWMsdw", true) {
        Some((digits, unit)) if !(digits.is_empty() && unit.is_none()) => (digits, unit),
        _ => return Err(invalid(res, hint_for(text).as_deref())),
    };
    let unit = unit.map(|c| c.to_ascii_uppercase());
    // Bare "S" has no TradingView meaning; every other bare unit means 1.
    if digits.is_empty() && unit == Some('S') {
        return Err(invalid(res, Some("Use \"1S\" for one second.")));
    }
    let amount: f64 = if digits.is_empty() { 1. } else { digits.parse().unwrap_or(f64::NAN) };
    // `Number.isSafeInteger(amount) && amount >= 1`
    if !(1. ..=9_007_199_254_740_991.).contains(&amount) {
        return Err(invalid(res, hint_for(text).as_deref()));
    }

    let parsed = match unit {
        Some('S') => ParsedResolution { ms: amount * 1000., kind: ResolutionKind::Seconds, amount },
        Some('D') => ParsedResolution { ms: amount * DAY, kind: ResolutionKind::Days, amount },
        Some('W') => ParsedResolution { ms: amount * 7. * DAY, kind: ResolutionKind::Weeks, amount },
        Some('M') => ParsedResolution { ms: amount * 30. * DAY, kind: ResolutionKind::Months, amount },
        // Minutes, promoted to the "hours" kind at whole hours for axis labels.
        _ => ParsedResolution {
            ms: amount * MIN,
            kind: if amount >= 60. && amount % 60. == 0. { ResolutionKind::Hours } else { ResolutionKind::Minutes },
            amount,
        },
    };
    let entry = Entry { parsed, canonical: format!("{amount}{}", unit.map(String::from).unwrap_or_default()) };
    let mut cache = cache().lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(res.to_string(), entry.clone());
    Ok(entry)
}

/// Parse a TradingView resolution string. An error naming the value and
/// listing [`RESOLUTION_FORMS`] for anything else (for example "1H", "4h",
/// "1T" or "").
pub fn parse_resolution(res: &str) -> Result<ParsedResolution, String> {
    parse(res).map(|e| e.parsed)
}

/// What [`resolution_to_ms`], [`resolution_label`] and the painters read an
/// unparsable resolution as: one minute.
const FALLBACK: ParsedResolution = ParsedResolution { ms: MIN, kind: ResolutionKind::Minutes, amount: 1. };

/// Canonical spelling of a resolution: "D" → "1D", "w" → "1W", " 15 " → "15".
/// Minute resolutions stay in minutes ("60" is not rewritten to "1H", which
/// TradingView does not accept). An error like [`parse_resolution`].
pub fn normalize_resolution(res: &str) -> Result<ResolutionString, String> {
    parse(res).map(|e| e.canonical)
}

/// What [`canonical_resolutions`] returns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CanonicalResolutions {
    pub valid: Vec<ResolutionString>,
    /// The rejected entries, quoted.
    pub invalid: Vec<String>,
}

/// Canonicalise a resolution list with [`normalize_resolution`], dropping
/// duplicates. Invalid entries come back quoted in `invalid` so the caller
/// can report them in one warning.
pub fn canonical_resolutions<S: AsRef<str>>(list: &[S]) -> CanonicalResolutions {
    let mut out = CanonicalResolutions::default();
    for item in list {
        match normalize_resolution(item.as_ref()) {
            Ok(canonical) => {
                if !out.valid.contains(&canonical) {
                    out.valid.push(canonical);
                }
            }
            Err(_) => out.invalid.push(show(item.as_ref())),
        }
    }
    out
}

/// True when [`parse_resolution`] accepts `res`.
pub fn is_valid_resolution(res: &str) -> bool {
    parse(res).is_ok()
}

/// Milliseconds per bar. An invalid resolution reads as one minute (the
/// TypeScript threw like [`parse_resolution`]).
pub fn resolution_to_ms(res: &str) -> f64 {
    parse(res).map_or(FALLBACK.ms, |e| e.parsed.ms)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FloorToBarOptions {
    /// IANA zone the bar boundaries are aligned in (for example the symbol's
    /// `timezone`). Defaults to UTC. Daily, weekly and monthly bars start at
    /// local midnight in this zone, across DST changes.
    pub timezone: Option<String>,
    /// First day of a weekly bar: 0 = Sunday … 6 = Saturday. Defaults to 1 (Monday, ISO).
    pub week_start: Option<WeekStart>,
}

/// Floor a unix-ms timestamp to the start of the bar that contains it.
///
/// Seconds, minutes and hours align to the epoch in wall time. `1D` floors to
/// midnight, `nD` to epoch-aligned n-day buckets, `1W` to Monday 00:00 (see
/// `week_start`), and `1M`, `3M` and `12M` to calendar months, quarters and
/// years. Every boundary is computed in `options.timezone` (UTC by default).
/// Where DST repeats a wall hour, day, week and month bars start at its first
/// occurrence and a sub-day bar starting in it gets one bar per occurrence.
///
/// `NaN` for an invalid resolution, zone or week start (the TypeScript
/// threw); [`try_floor_to_bar`] says which.
pub fn floor_to_bar(time_ms: f64, res: &str, options: &FloorToBarOptions) -> f64 {
    try_floor_to_bar(time_ms, res, options).unwrap_or(f64::NAN)
}

/// [`floor_to_bar`], with the error for an invalid resolution, zone or week start.
pub fn try_floor_to_bar(time_ms: f64, res: &str, options: &FloorToBarOptions) -> Result<f64, String> {
    let parsed = parse(res)?.parsed;
    let zone_id = options.timezone.as_deref();
    let tz = match zone_id {
        Some(id) => get_time_zone(id)?,
        None => utc_zone(),
    };
    let (unit, step) = calendar_step(&parsed);
    let start = floor_to_calendar(time_ms, unit, step, tz, options.week_start.unwrap_or(DEFAULT_WEEK_START))?;
    // Day, week and month bars start at their first local midnight, even where
    // midnight itself repeats (Atlantic/Azores falls back 01:00 -> 00:00).
    let sub_day = matches!(parsed.kind, ResolutionKind::Seconds | ResolutionKind::Minutes | ResolutionKind::Hours);
    if zone_id.is_none() || !start.is_finite() {
        return Ok(start);
    }
    // floor_to_calendar resolves a repeated wall time to the occurrence that
    // contains `time_ms`. Multi-day bars (stepped in wall hours) must still start
    // at the first occurrence of their local midnight.
    if !sub_day {
        return Ok(tz.from_wall(tz.to_wall(start), Disambiguation::Earlier));
    }
    // A sub-day bar that opened at the second occurrence of a repeated wall hour
    // starts one offset change later and still contains `time_ms`.
    let later = tz.from_wall(tz.to_wall(start), Disambiguation::Later);
    Ok(if later > start && later <= time_ms { later } else { start })
}

fn calendar_step(parsed: &ParsedResolution) -> (TickUnit, u64) {
    let amount = parsed.amount as u64;
    match parsed.kind {
        ResolutionKind::Seconds => (TickUnit::Second, amount),
        ResolutionKind::Minutes | ResolutionKind::Hours => (TickUnit::Minute, amount),
        // floor_to_calendar's multi-day steps count days of the month (a tick
        // rule); n-day bars are plain epoch-aligned day buckets, which a 24n-hour
        // wall-time step gives exactly.
        ResolutionKind::Days => {
            if amount == 1 {
                (TickUnit::Day, 1)
            } else {
                (TickUnit::Hour, amount.saturating_mul(24))
            }
        }
        ResolutionKind::Weeks => (TickUnit::Week, amount),
        ResolutionKind::Months => (TickUnit::Month, amount),
    }
}

/// Human label for the resolution, e.g. "1m", "1h", "1D". An invalid
/// resolution labels as itself (the TypeScript threw like [`parse_resolution`]).
pub fn resolution_label(res: &str) -> String {
    let Ok(entry) = parse(res) else { return res.to_string() };
    let p = entry.parsed;
    match p.kind {
        ResolutionKind::Seconds => format!("{}s", p.amount),
        ResolutionKind::Minutes => format!("{}m", p.amount),
        ResolutionKind::Hours => format!("{}h", p.amount / 60.),
        ResolutionKind::Days => format!("{}D", p.amount),
        ResolutionKind::Weeks => format!("{}W", p.amount),
        ResolutionKind::Months => format!("{}M", p.amount),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::time::zone::wall_from_fields;

    const MIN_MS: f64 = 60_000.;

    fn utc(y: i32, m: i32, d: i32, h: i32, min: i32, s: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), f64::from(s), 0.)
    }

    // datafeed-contract.mjs: "Strict resolutions".
    #[test]
    fn strict_resolutions() {
        let forms: [(&str, &str, f64, ResolutionKind); 17] = [
            ("1S", "1S", 1_000., ResolutionKind::Seconds),
            ("30S", "30S", 30_000., ResolutionKind::Seconds),
            ("1", "1", MIN_MS, ResolutionKind::Minutes),
            ("15", "15", 15. * MIN_MS, ResolutionKind::Minutes),
            ("60", "60", 60. * MIN_MS, ResolutionKind::Hours),
            ("240", "240", 240. * MIN_MS, ResolutionKind::Hours),
            ("D", "1D", 86_400_000., ResolutionKind::Days),
            ("1D", "1D", 86_400_000., ResolutionKind::Days),
            ("2D", "2D", 2. * 86_400_000., ResolutionKind::Days),
            ("W", "1W", 7. * 86_400_000., ResolutionKind::Weeks),
            ("1W", "1W", 7. * 86_400_000., ResolutionKind::Weeks),
            ("M", "1M", 30. * 86_400_000., ResolutionKind::Months),
            ("1M", "1M", 30. * 86_400_000., ResolutionKind::Months),
            ("3M", "3M", 90. * 86_400_000., ResolutionKind::Months),
            ("12M", "12M", 360. * 86_400_000., ResolutionKind::Months),
            ("1d", "1D", 86_400_000., ResolutionKind::Days),
            (" 5 ", "5", 5. * MIN_MS, ResolutionKind::Minutes),
        ];
        for (input, canonical, ms, kind) in forms {
            let parsed = parse_resolution(input).unwrap();
            assert_eq!(normalize_resolution(input).unwrap(), canonical, "{input:?}");
            assert_eq!((parsed.ms, parsed.kind), (ms, kind), "{input:?}");
        }
        assert!(resolution_label("W") == "1W" && resolution_label("D") == "1D" && resolution_label("M") == "1M", "bare D/W/M label as 1D/1W/1M");
        assert_eq!(resolution_to_ms("D"), 86_400_000., "bare D is one day, not one minute");

        for input in ["4h", "1H", "1T", "100T", "", "abc", "0", "1m", "S", "1.5", "-1", "1Y", "5 m"] {
            let error = parse_resolution(input).unwrap_err();
            assert!(error.contains(&show(input)) && error.contains("Accepted forms"), "expected an error naming {input:?} and the accepted forms, got {error}");
            assert!(!is_valid_resolution(input), "is_valid_resolution accepted {input:?}");
        }
        let hint = parse_resolution("4h").unwrap_err();
        assert!(hint.contains("\"240\"") && hint.contains("\"<n>D\" or \"D\""), "\"4h\" suggests \"240\" and lists every form");
        assert!(parse_resolution("1m").unwrap_err().contains("ambiguous"), "lower-case \"1m\" is rejected as ambiguous");
        assert!(parse_resolution("100T").unwrap_err().contains("Tick resolutions are not supported"), "tick resolutions are rejected explicitly");
        assert!(parse_resolution("0").unwrap_err().contains("positive integer"));
        assert!(parse_resolution("1Y").unwrap_err().contains("use \"12M\""));
        assert!(parse_resolution("S").unwrap_err().contains("Use \"1S\""));

        assert_eq!(resolution_label("60"), "1h");
        assert_eq!(resolution_label("15"), "15m");
        assert_eq!(resolution_label("30S"), "30s");
        assert_eq!(resolution_to_ms("nope"), 60_000.);
        assert_eq!(resolution_label("nope"), "nope");
        let list = canonical_resolutions(&["D", "1D", "15", "4h", "w"]);
        assert_eq!(list.valid, vec!["1D", "15", "1W"]);
        assert_eq!(list.invalid, vec!["\"4h\""]);
    }

    // datafeed-contract.mjs: "Calendar floorToBar".
    #[test]
    fn calendar_floor_to_bar() {
        let none = FloorToBarOptions::default();
        let monday = floor_to_bar(utc(2024, 0, 10, 15, 30, 0), "1W", &none);
        assert_eq!(monday, utc(2024, 0, 8, 0, 0, 0), "floor_to_bar(1W) gives Monday 00:00");
        let sunday = FloorToBarOptions { week_start: Some(0), ..FloorToBarOptions::default() };
        assert_eq!(floor_to_bar(utc(2024, 0, 10, 15, 0, 0), "W", &sunday), utc(2024, 0, 7, 0, 0, 0), "the week start is configurable");
        assert_eq!(floor_to_bar(utc(2024, 2, 15, 9, 0, 0), "1M", &none), utc(2024, 2, 1, 0, 0, 0), "floor_to_bar(1M) gives the calendar month start");
        assert_eq!(floor_to_bar(utc(2024, 4, 20, 0, 0, 0), "3M", &none), utc(2024, 3, 1, 0, 0, 0), "floor_to_bar(3M) gives the quarter start");
        assert_eq!(floor_to_bar(utc(2024, 10, 20, 0, 0, 0), "12M", &none), utc(2024, 0, 1, 0, 0, 0), "floor_to_bar(12M) gives the year start");
        assert_eq!(floor_to_bar(utc(2024, 0, 10, 15, 30, 0), "D", &none), utc(2024, 0, 10, 0, 0, 0), "floor_to_bar(D) gives midnight");
        let t = utc(2024, 0, 10, 15, 47, 13);
        assert_eq!(floor_to_bar(t, "15", &none), (t / (15. * MIN_MS)).floor() * 15. * MIN_MS, "intraday floors stay epoch-aligned in UTC");

        let ny = FloorToBarOptions { timezone: Some("America/New_York".into()), ..FloorToBarOptions::default() };
        // Spring forward: 2024-03-10 02:00 EST -> 03:00 EDT.
        assert_eq!(floor_to_bar(utc(2024, 2, 10, 15, 0, 0), "1D", &ny), utc(2024, 2, 10, 5, 0, 0), "1D floors to EST midnight on the DST-start day");
        assert_eq!(floor_to_bar(utc(2024, 2, 11, 15, 0, 0), "1D", &ny), utc(2024, 2, 11, 4, 0, 0), "1D floors to EDT midnight after DST starts");
        assert_eq!(floor_to_bar(utc(2024, 2, 13, 15, 0, 0), "1W", &ny), utc(2024, 2, 11, 4, 0, 0), "1W floors to local Monday across DST");
        assert_eq!(floor_to_bar(utc(2024, 2, 10, 7, 30, 0), "240", &ny), utc(2024, 2, 10, 5, 0, 0), "a 4h bar spanning the DST gap starts at local midnight");
        assert_eq!(floor_to_bar(utc(2024, 10, 15, 12, 0, 0), "1M", &ny), utc(2024, 10, 1, 4, 0, 0), "1M floors to the local month start");
        // Fall back: 01:00-02:00 local happens twice on 2024-11-03.
        assert_eq!(floor_to_bar(utc(2024, 10, 3, 5, 30, 0), "60", &ny), utc(2024, 10, 3, 5, 0, 0), "the first 01:00 hour (EDT) floors to its own start");
        assert_eq!(floor_to_bar(utc(2024, 10, 3, 6, 30, 0), "60", &ny), utc(2024, 10, 3, 6, 0, 0), "the repeated 01:00 hour (EST) floors to its own start");
        let london = FloorToBarOptions { timezone: Some("Europe/London".into()), ..FloorToBarOptions::default() };
        assert_eq!(floor_to_bar(utc(2024, 9, 27, 12, 0, 0), "1D", &london), utc(2024, 9, 26, 23, 0, 0), "1D floors to BST midnight on the day London falls back");
        // Atlantic/Azores falls back at midnight on 2024-10-27 (01:00 UTC+0 -> 00:00 UTC-1),
        // so local 00:00-01:00 happens twice. Calendar bars start at the first one.
        let azores = FloorToBarOptions { timezone: Some("Atlantic/Azores".into()), ..FloorToBarOptions::default() };
        let azores_sunday = FloorToBarOptions { week_start: Some(0), ..azores.clone() };
        let azores_day = utc(2024, 9, 27, 0, 0, 0);
        for hour in [0.5, 1.5, 3.] {
            let t = azores_day + hour * 3_600_000.;
            assert_eq!(floor_to_bar(t, "1D", &azores), azores_day, "Azores {t} 1D");
            assert_eq!(floor_to_bar(t, "1W", &azores_sunday), azores_day, "Azores {t} 1W");
        }
        // 2023-10-29 (epoch day 19659 = 3 x 6553) starts a 3D bar and repeats its midnight too.
        let azores2023 = utc(2023, 9, 29, 0, 0, 0);
        assert!(
            floor_to_bar(azores2023 + 0.5 * 3_600_000., "3D", &azores) == azores2023 && floor_to_bar(azores2023 + 1.5 * 3_600_000., "3D", &azores) == azores2023,
            "multi-day bars do not split at a repeated midnight"
        );
        assert!(
            floor_to_bar(azores_day + 0.5 * 3_600_000., "60", &azores) == azores_day
                && floor_to_bar(azores_day + 1.5 * 3_600_000., "60", &azores) == azores_day + 3_600_000.,
            "hourly bars still give the repeated midnight hour its own bar"
        );
        assert!(floor_to_bar(0., "4h", &none).is_nan());
        let bad_zone = FloorToBarOptions { timezone: Some("Nope/Nope".into()), ..FloorToBarOptions::default() };
        assert!(try_floor_to_bar(0., "1D", &bad_zone).unwrap_err().contains("Unknown time zone"));
    }
}
