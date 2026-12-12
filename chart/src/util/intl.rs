//! Port of raze-charts `src/util/intl.ts`.
//!
//! The TypeScript is a bounded LRU cache of `Intl.NumberFormat`,
//! `Intl.DateTimeFormat` and `Intl.PluralRules` instances keyed by
//! (kind, locale, options): building one costs about 20 µs, formatting with
//! one well under 1 µs, and axis, legend, crosshair and tooltip labels are
//! formatted many times per frame.
//!
//! Rust has no Intl. This module implements the formatting the library
//! actually asks Intl for, with fixed `en-US` rules:
//!
//! - numbers ([`NumberFormat`]): `,` grouping every three integer digits,
//!   `.` decimal, minimum/maximum fraction digits, rounding the shortest
//!   round-trip decimal of the value half away from zero (what V8's ICU
//!   does: `1.005` → `"1.01"` at two digits), `-` for negative values
//!   including `-0`;
//! - dates and clock times ([`DateTimeFormat`]): the `en-US` patterns for
//!   the field sets the time axis uses (`"2024"`, `"Jan"`, `"14"`,
//!   `"Jan 14, 2024"`, `"09:30"`, `"9:30 AM"`, `"09:30:15"`), in any zone.
//!
//! Dropped, because there is nothing to honour or nothing to cache:
//!
//! - the `locale` argument of `numberFormat`, `dateTimeFormat`,
//!   `formatNumber` and `formatDateTime`: every formatter formats `en-US`.
//!   [`resolve_locale`] still validates and canonicalises a BCP 47 tag;
//! - the caches (`INTL_CACHE_LIMIT`, `clearIntlCache`, `intlCacheSize`): a
//!   formatter here is a small value that costs nothing to build;
//! - `pluralRulesFor`: only the i18n catalogue used it, and i18n is not ported.

use super::time::zone::{fields_from_wall, get_time_zone, local_time_zone_id, utc_zone, TimeZone, MAX_DATE_MS};

/// Locale used when a caller does not pass one. Matches the historical
/// `toLocaleString("en-US")` output.
pub const DEFAULT_LOCALE: &str = "en-US";

/// Resolve a BCP 47 locale tag to its canonical form (language lower-case,
/// script title-case, region upper-case: `"EN-us"` → `"en-US"`).
///
/// An ill-formed tag is an error that names it (instead of Intl's terse
/// "Incorrect locale information provided") so configuration mistakes are
/// visible at the call site. `""` resolves to [`DEFAULT_LOCALE`] (the
/// TypeScript also took `undefined` and `null`). Only the tag's syntax is
/// checked: Intl's alias table (`"iw"` → `"he"`) is not ported.
pub fn resolve_locale(locale: &str) -> Result<String, String> {
    if locale.is_empty() {
        return Ok(DEFAULT_LOCALE.to_string());
    }
    canonical_locale(locale).ok_or_else(|| {
        format!("Invalid locale \"{locale}\". Use a BCP 47 language tag such as \"en-US\", \"de-DE\" or \"ja-JP\".")
    })
}

/// `Intl.getCanonicalLocales` for a well-formed Unicode BCP 47 locale id:
/// `language[-script][-region](-variant)*(-singleton(-ext)+)*[-x(-private)+]`.
fn canonical_locale(tag: &str) -> Option<String> {
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let digit = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let alnum = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
    let parts: Vec<&str> = tag.split('-').collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut i = 0;
    let language = parts[0];
    if !(alpha(language) && matches!(language.len(), 2 | 3 | 5..=8)) {
        return None;
    }
    out.push(language.to_ascii_lowercase());
    i += 1;
    if i < parts.len() && parts[i].len() == 4 && alpha(parts[i]) {
        let s = parts[i].to_ascii_lowercase();
        out.push(s[..1].to_ascii_uppercase() + &s[1..]);
        i += 1;
    }
    if i < parts.len() && ((parts[i].len() == 2 && alpha(parts[i])) || (parts[i].len() == 3 && digit(parts[i]))) {
        out.push(parts[i].to_ascii_uppercase());
        i += 1;
    }
    while i < parts.len() {
        let p = parts[i];
        let variant = alnum(p) && ((5..=8).contains(&p.len()) || (p.len() == 4 && p.as_bytes()[0].is_ascii_digit()));
        if !variant {
            break;
        }
        out.push(p.to_ascii_lowercase());
        i += 1;
    }
    while i < parts.len() {
        let singleton = parts[i];
        if singleton.len() != 1 || !alnum(singleton) {
            return None;
        }
        let private = singleton.eq_ignore_ascii_case("x");
        out.push(singleton.to_ascii_lowercase());
        i += 1;
        let start = i;
        while i < parts.len() {
            let p = parts[i];
            let ok = alnum(p) && if private { (1..=8).contains(&p.len()) } else { (2..=8).contains(&p.len()) };
            if !ok {
                break;
            }
            out.push(p.to_ascii_lowercase());
            i += 1;
        }
        if i == start {
            return None;
        }
        if private && i < parts.len() {
            return None;
        }
    }
    Some(out.join("-"))
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

/// The `Intl.NumberFormatOptions` the library uses. Unset digits take Intl's
/// defaults: at least 0 and at most `max(minimum, 3)` fraction digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NumberFormatOptions {
    pub minimum_fraction_digits: Option<usize>,
    pub maximum_fraction_digits: Option<usize>,
}

/// An `en-US` decimal number formatter (`Intl.NumberFormat("en-US", options)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NumberFormat {
    min_fraction: usize,
    max_fraction: usize,
}

/// Largest fraction-digit count accepted (Intl's own bound is 100; the
/// library never asks for more than 20).
const MAX_FRACTION_DIGITS: usize = 100;

impl NumberFormat {
    pub fn new(options: NumberFormatOptions) -> NumberFormat {
        let min = options.minimum_fraction_digits.unwrap_or(0).min(MAX_FRACTION_DIGITS);
        // Intl throws a RangeError when maximum < minimum; the formatter
        // here keeps the minimum instead (the library never asks for that).
        let max = options.maximum_fraction_digits.unwrap_or(min.max(3)).min(MAX_FRACTION_DIGITS).max(min);
        NumberFormat { min_fraction: min, max_fraction: max }
    }

    /// Byte-identical to `value.toLocaleString("en-US", options)`.
    pub fn format(&self, value: f64) -> String {
        if value.is_nan() {
            return "NaN".to_string();
        }
        let sign = if value.is_sign_negative() { "-" } else { "" };
        if value.is_infinite() {
            return format!("{sign}∞");
        }
        let (int_digits, frac_digits) = round_decimal(value.abs(), self.max_fraction);
        let mut frac = frac_digits;
        while frac.len() > self.min_fraction && frac.ends_with('0') {
            frac.pop();
        }
        let mut out = String::with_capacity(int_digits.len() + int_digits.len() / 3 + frac.len() + 2);
        out.push_str(sign);
        group_thousands(&int_digits, &mut out);
        if !frac.is_empty() {
            out.push('.');
            out.push_str(&frac);
        }
        out
    }
}

/// Significant digits and exponent of `format!("{:e}")`-style output.
fn split_exp(s: &str) -> (String, i64) {
    let (mantissa, exp) = s.split_once('e').unwrap_or((s, "0"));
    (mantissa.chars().filter(|c| c.is_ascii_digit()).collect(), exp.parse().unwrap_or(0))
}

/// The shortest round-trip decimal digits of a finite `x >= 0`, and the
/// position of the decimal point (digits before it; may be ≤ 0 or past the
/// digits). `0` is `("0", 1)`.
///
/// When two shortest candidates are equally close to `x` (its exact value
/// ends in a 5 one digit further), JavaScript and ICU take the even one;
/// Rust's `{:e}` may not, so that case is settled here.
pub(crate) fn shortest_decimal(x: f64) -> (String, i64) {
    if x == 0. {
        return ("0".to_string(), 1);
    }
    // `{:e}` prints the shortest representation that round-trips: "1.005e0".
    let (digits, exp) = split_exp(&format!("{x:e}"));
    let k = digits.len();
    // A tie needs a 5 at digit k + 1 (correctly rounded there, an exact 5 stays 5).
    if !format!("{x:.k$e}").split_once('e').is_some_and(|(m, _)| m.ends_with('5')) {
        return (digits, exp + 1);
    }
    // The exact value, to enough digits to hold all of it: x = m·2^e with m
    // odd has at most 17 + 0.7·|e| significant digits when e < 0.
    let bits = x.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (m, e) = if exp_bits == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), exp_bits - 1075) };
    let e = e + i64::from(m.trailing_zeros());
    let precision = if e >= 0 { 330 } else { 20 + (0.7 * (-e) as f64).ceil() as usize };
    let (exact, exact_exp) = split_exp(&format!("{x:.precision$e}"));
    let exact = exact.trim_end_matches('0');
    if exact_exp != exp || exact.len() != k + 1 || !exact.ends_with('5') {
        return (digits, exp + 1);
    }
    // A tie between `lower` and `lower + 1` (in units of the last digit).
    let lower = &exact[..k];
    let mut upper = lower.as_bytes().to_vec();
    let mut i = upper.len();
    while i > 0 {
        i -= 1;
        if upper[i] == b'9' {
            upper[i] = b'0';
        } else {
            upper[i] += 1;
            break;
        }
    }
    if upper.iter().all(|&b| b == b'0') {
        // The upper candidate is a power of ten: keep Rust's choice.
        return (digits, exp + 1);
    }
    let upper = String::from_utf8_lossy(&upper).into_owned();
    let round_trips = |d: &str| format!("{}.{}e{exp}", &d[..1], &d[1..]).parse::<f64>().ok() == Some(x);
    let even = if (lower.as_bytes()[k - 1] - b'0').is_multiple_of(2) { lower.to_string() } else { upper.clone() };
    if even != digits && round_trips(lower) && round_trips(&upper) {
        return (even.trim_end_matches('0').to_string(), exp + 1);
    }
    (digits, exp + 1)
}

/// `x >= 0` (finite) rounded half away from zero to `fraction` digits, from
/// its shortest decimal: (integer digits, exactly `fraction` fraction digits).
fn round_decimal(x: f64, fraction: usize) -> (String, String) {
    let (digits, point) = shortest_decimal(x);
    let digits = digits.as_bytes();
    // Lay the digits out on a grid of `int_len + fraction` places.
    let int_len = point.max(1) as usize;
    let total = int_len + fraction;
    let mut grid = vec![b'0'; total];
    // Index on the grid of digit k: k + (int_len - point).
    let shift = int_len as i64 - point;
    let mut round_up = false;
    for (k, &d) in digits.iter().enumerate() {
        let at = k as i64 + shift;
        if at < 0 {
            continue;
        }
        let at = at as usize;
        if at < total {
            grid[at] = d;
        } else if at == total {
            round_up = d >= b'5';
            break;
        }
    }
    if round_up {
        let mut i = total;
        loop {
            if i == 0 {
                grid.insert(0, b'1');
                break;
            }
            i -= 1;
            if grid[i] == b'9' {
                grid[i] = b'0';
            } else {
                grid[i] += 1;
                break;
            }
        }
    }
    let split = grid.len() - fraction;
    let int_part = String::from_utf8_lossy(&grid[..split]).trim_start_matches('0').to_string();
    let int_part = if int_part.is_empty() { "0".to_string() } else { int_part };
    (int_part, String::from_utf8_lossy(&grid[split..]).into_owned())
}

/// `1234567` → `1,234,567` (en-US groups every three digits, from 1,000).
fn group_thousands(int_digits: &str, out: &mut String) {
    let n = int_digits.len();
    for (i, c) in int_digits.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
}

/// An `en-US` [`NumberFormat`] for `options` (the TypeScript's cached
/// `numberFormat(locale, options)`).
pub fn number_format(options: NumberFormatOptions) -> NumberFormat {
    NumberFormat::new(options)
}

/// Format a number the way `value.toLocaleString("en-US", options)` does.
pub fn format_number(value: f64, options: NumberFormatOptions) -> String {
    number_format(options).format(value)
}

// ---------------------------------------------------------------------------
// Dates and clock times
// ---------------------------------------------------------------------------

/// `"numeric"` or `"2-digit"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumericStyle {
    Numeric,
    TwoDigit,
}

/// How a month reads: `"numeric"` (1), `"2-digit"` (01), `"short"` (Jan),
/// `"long"` (January).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonthStyle {
    Numeric,
    TwoDigit,
    Short,
    Long,
}

/// `"h23"` (09:30, 17:00) or `"h12"` (9:30 AM, 5:00 PM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HourCycle {
    #[default]
    H23,
    H12,
}

impl HourCycle {
    pub fn as_str(self) -> &'static str {
        match self {
            HourCycle::H23 => "h23",
            HourCycle::H12 => "h12",
        }
    }

    pub fn parse(s: &str) -> Option<HourCycle> {
        match s {
            "h23" => Some(HourCycle::H23),
            "h12" => Some(HourCycle::H12),
            _ => None,
        }
    }
}

/// The `Intl.DateTimeFormatOptions` the library uses.
#[derive(Debug, Clone, Copy, Default)]
pub struct DateTimeFormatOptions {
    /// The zone the instant is read in; `None` is the machine's zone, as in
    /// Intl. Resolve an id with [`get_time_zone`], which reports an unknown
    /// zone the way `dateTimeFormat` did.
    pub time_zone: Option<&'static TimeZone>,
    pub year: Option<NumericStyle>,
    pub month: Option<MonthStyle>,
    pub day: Option<NumericStyle>,
    pub hour: Option<NumericStyle>,
    pub minute: Option<NumericStyle>,
    pub second: Option<NumericStyle>,
    /// `None` is the `en-US` default, `"h12"` (`hour12: true` is `Some(H12)`).
    pub hour_cycle: Option<HourCycle>,
}

/// An `en-US` date/time formatter (`Intl.DateTimeFormat("en-US", options)`).
#[derive(Debug, Clone, Copy)]
pub struct DateTimeFormat {
    zone: &'static TimeZone,
    options: DateTimeFormatOptions,
}

const EN_MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const EN_MONTHS_LONG: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

fn num(value: f64, style: NumericStyle) -> String {
    match style {
        NumericStyle::Numeric => format!("{value}"),
        NumericStyle::TwoDigit => format!("{:02}", value.rem_euclid(100.)),
    }
}

impl DateTimeFormat {
    pub fn new(options: DateTimeFormatOptions) -> DateTimeFormat {
        let zone = options
            .time_zone
            .unwrap_or_else(|| get_time_zone(&local_time_zone_id()).unwrap_or_else(|_| utc_zone()));
        DateTimeFormat { zone, options }
    }

    /// The instant (epoch milliseconds) in the `en-US` pattern for the
    /// requested fields; with no field, the date as `1/14/2024` (Intl's
    /// default). Empty for an instant Intl cannot format (non-finite, or
    /// outside the Date range), where `format` threw.
    pub fn format(&self, epoch_ms: f64) -> String {
        if !(-MAX_DATE_MS..=MAX_DATE_MS).contains(&epoch_ms) {
            return String::new();
        }
        let o = &self.options;
        let p = fields_from_wall(self.zone.to_wall(epoch_ms));
        let none = o.year.is_none() && o.month.is_none() && o.day.is_none() && o.hour.is_none() && o.minute.is_none() && o.second.is_none();
        let (year, month, day) = if none {
            (Some(NumericStyle::Numeric), Some(MonthStyle::Numeric), Some(NumericStyle::Numeric))
        } else {
            (o.year, o.month, o.day)
        };
        // en-US shows the era year (1 BC is year 0) without an era.
        let era_year = if p.year <= 0. { 1. - p.year } else { p.year };
        let y = year.map(|s| num(era_year, s));
        let d = day.map(|s| num(p.day, s));
        let date = match month {
            Some(MonthStyle::Short) | Some(MonthStyle::Long) => {
                let name = if month == Some(MonthStyle::Short) { EN_MONTHS_SHORT } else { EN_MONTHS_LONG }[p.month as usize];
                match (d, y) {
                    (Some(d), Some(y)) => format!("{name} {d}, {y}"),
                    (Some(d), None) => format!("{name} {d}"),
                    (None, Some(y)) => format!("{name} {y}"),
                    (None, None) => name.to_string(),
                }
            }
            Some(style) => {
                let m = num(p.month + 1., if style == MonthStyle::TwoDigit { NumericStyle::TwoDigit } else { NumericStyle::Numeric });
                [Some(m), d, y].into_iter().flatten().collect::<Vec<_>>().join("/")
            }
            None => [d, y].into_iter().flatten().collect::<Vec<_>>().join(" "),
        };
        let time = self.clock(p.hour, p.minute, p.second);
        match (date.is_empty(), time.is_empty()) {
            (false, false) => format!("{date}, {time}"),
            (true, _) => time,
            (false, true) => date,
        }
    }

    /// `HH:mm[:ss]` (h23) or `h:mm[:ss] AM` (h12), for the fields asked.
    fn clock(&self, hour: f64, minute: f64, second: f64) -> String {
        let o = &self.options;
        let mut fields: Vec<String> = Vec::with_capacity(3);
        let h12 = o.hour_cycle.unwrap_or(HourCycle::H12) == HourCycle::H12;
        if let Some(style) = o.hour {
            fields.push(if h12 {
                let h = if hour % 12. == 0. { 12. } else { hour % 12. };
                if style == NumericStyle::TwoDigit { format!("{h:02}") } else { format!("{h}") }
            } else {
                format!("{hour:02}")
            });
        }
        if o.minute.is_some() {
            // Next to an hour, minutes always take two digits.
            fields.push(if o.hour.is_some() || o.minute == Some(NumericStyle::TwoDigit) { format!("{minute:02}") } else { format!("{minute}") });
        }
        if o.second.is_some() {
            fields.push(if o.minute.is_some() || o.second == Some(NumericStyle::TwoDigit) { format!("{second:02}") } else { format!("{second}") });
        }
        let mut out = fields.join(":");
        if h12 && o.hour.is_some() {
            out.push_str(if hour < 12. { " AM" } else { " PM" });
        }
        out
    }
}

/// An `en-US` [`DateTimeFormat`] for `options` (the TypeScript's cached
/// `dateTimeFormat(locale, options)`).
pub fn date_time_format(options: DateTimeFormatOptions) -> DateTimeFormat {
    DateTimeFormat::new(options)
}

/// Format an instant (epoch milliseconds) the way
/// `new Intl.DateTimeFormat("en-US", options).format(value)` does.
pub fn format_date_time(value: f64, options: DateTimeFormatOptions) -> String {
    date_time_format(options).format(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(min: Option<usize>, max: Option<usize>) -> NumberFormatOptions {
        NumberFormatOptions { minimum_fraction_digits: min, maximum_fraction_digits: max }
    }

    // time-core.mjs: "Intl formatter cache" (the parts that are not about the cache).
    #[test]
    fn byte_identical_to_to_locale_string() {
        // Expected strings are node 24's `value.toLocaleString("en-US", options)`.
        assert_eq!(format_number(89909., opts(None, None)), "89,909");
        assert_eq!(format_number(140000.5, opts(None, Some(0))), "140,001");
        assert_eq!(format_number(0.000123456, opts(Some(2), Some(8))), "0.00012346");
        assert_eq!(format_number(-1234.5, opts(Some(2), Some(2))), "-1,234.50");
        assert_eq!(format_number(1e21, opts(None, None)), "1,000,000,000,000,000,000,000");
        assert_eq!(format_number(1.005, opts(None, Some(2))), "1.01", "the shortest decimal rounds, not the binary value");
        assert_eq!(format_number(999.995, opts(Some(2), Some(2))), "1,000.00");
        assert_eq!(format_number(12.345, opts(Some(2), Some(2))), "12.35");
        assert_eq!(format_number(0.125, opts(None, Some(2))), "0.13");
        assert_eq!(format_number(12.3456, opts(None, None)), "12.346");
        assert_eq!(format_number(-999., opts(None, None)), "-999");
        assert_eq!(format_number(1.0000000000000002, opts(None, Some(20))), "1.0000000000000002");
        assert_eq!(format_number(5e-324, opts(None, Some(20))), "0");
        assert_eq!(format_number(123456789.98765433, opts(None, Some(8))), "123,456,789.98765433");
        assert_eq!(format_number(-0., opts(None, None)), "-0");
        assert_eq!(format_number(-0., opts(Some(2), None)), "-0.00");
        assert_eq!(format_number(f64::NAN, opts(None, None)), "NaN");
        assert_eq!(number_format(opts(Some(2), Some(4))), number_format(opts(Some(2), Some(4))));
    }

    #[test]
    fn locales() {
        assert_eq!(resolve_locale("EN-us").unwrap(), "en-US", "locale tags are canonicalised");
        assert_eq!(resolve_locale("").unwrap(), "en-US");
        assert_eq!(resolve_locale("en-latn-us").unwrap(), "en-Latn-US");
        assert_eq!(resolve_locale("zh-tw").unwrap(), "zh-TW");
        assert_eq!(resolve_locale("pt-BR").unwrap(), "pt-BR");
        let err = resolve_locale("not a locale!").unwrap_err();
        assert!(err.contains("Invalid locale \"not a locale!\"") && err.contains("BCP 47"));
        assert!(resolve_locale("en_US").is_err(), "underscores are not BCP 47");
        assert!(get_time_zone("Nowhere/Land").unwrap_err().contains("Unknown time zone \"Nowhere/Land\""));
    }

    #[test]
    fn date_time_patterns() {
        let utc = utc_zone();
        let f = |o: DateTimeFormatOptions, t: f64| format_date_time(t, DateTimeFormatOptions { time_zone: Some(utc), ..o });
        let t = 1_705_251_909_000.; // 2024-01-14T17:05:09Z
        let o = DateTimeFormatOptions::default();
        assert_eq!(f(DateTimeFormatOptions { year: Some(NumericStyle::Numeric), ..o }, t), "2024");
        assert_eq!(f(DateTimeFormatOptions { month: Some(MonthStyle::Short), ..o }, t), "Jan");
        assert_eq!(f(DateTimeFormatOptions { day: Some(NumericStyle::Numeric), ..o }, t), "14");
        let h23 = DateTimeFormatOptions { hour: Some(NumericStyle::TwoDigit), minute: Some(NumericStyle::TwoDigit), hour_cycle: Some(HourCycle::H23), ..o };
        assert_eq!(f(h23, t), "17:05");
        assert_eq!(f(DateTimeFormatOptions { second: Some(NumericStyle::TwoDigit), ..h23 }, t), "17:05:09");
        let h12 = DateTimeFormatOptions { hour: Some(NumericStyle::Numeric), minute: Some(NumericStyle::TwoDigit), hour_cycle: Some(HourCycle::H12), ..o };
        assert_eq!(f(h12, t), "5:05 PM");
        assert_eq!(f(DateTimeFormatOptions { second: Some(NumericStyle::TwoDigit), ..h12 }, t), "5:05:09 PM");
        assert_eq!(f(h12, 1_704_067_620_000.), "12:07 AM");
        assert_eq!(f(h23, 1_704_067_620_000.), "00:07");
        assert_eq!(f(DateTimeFormatOptions { day: Some(NumericStyle::Numeric), month: Some(MonthStyle::Short), ..o }, t), "Jan 14");
        assert_eq!(f(DateTimeFormatOptions { year: Some(NumericStyle::Numeric), month: Some(MonthStyle::Short), ..o }, t), "Jan 2024");
        assert_eq!(f(DateTimeFormatOptions { month: Some(MonthStyle::Numeric), day: Some(NumericStyle::Numeric), ..o }, t), "1/14");
        assert_eq!(f(o, t), "1/14/2024");
        assert_eq!(f(DateTimeFormatOptions { month: Some(MonthStyle::Long), ..o }, t), "January");
        assert_eq!(
            f(DateTimeFormatOptions { year: Some(NumericStyle::Numeric), month: Some(MonthStyle::Short), day: Some(NumericStyle::Numeric), ..h23 }, t),
            "Jan 14, 2024, 17:05"
        );
        // Era years: 44 BC (year -43), 1 BC (year 0).
        let year = |y: f64, style| f(DateTimeFormatOptions { year: Some(style), ..o }, super::super::time::zone::wall_from_fields(y, 0., 1., 0., 0., 0., 0.));
        assert_eq!(year(-43., NumericStyle::Numeric), "44");
        assert_eq!(year(0., NumericStyle::Numeric), "1");
        assert_eq!(year(0., NumericStyle::TwoDigit), "01");
        assert_eq!(year(999., NumericStyle::TwoDigit), "99");
        assert_eq!(year(275759., NumericStyle::Numeric), "275759");
        assert_eq!(f(o, f64::NAN), "");
    }
}
