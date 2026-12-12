//! Port of raze-charts `src/util/format.ts`.
//!
//! Price/number formatting. Derives decimal places from the symbol's
//! `pricescale` (decimals = log10(pricescale)) like TradingView, and switches
//! to compact K/M/B notation for large whole-number values (market-cap mode)
//! so the price axis labels stay narrow.
//!
//! The TypeScript sent every label through a cached `Intl.NumberFormat`;
//! here every label goes through [`crate::util::intl::NumberFormat`], which
//! implements the `en-US` rules those formatters applied. A formatter is a
//! small value, so the formatter caches are gone.
//!
//! Not ported: the `custom_formatters.priceFormatterFactory` and
//! `raze.format_price` hooks of `createPriceFormatter` (and `minTickOf` and
//! `wrapCustom`, which only served them), and locales other than `en-US`
//! (see [`crate::util::intl`]). Also here, for the modules that port
//! JavaScript arithmetic: [`js_round`], [`js_to_fixed`] and
//! [`js_number_to_string`].

use crate::types::LibrarySymbolInfo;
use crate::util::intl::{number_format, resolve_locale, shortest_decimal, NumberFormat, NumberFormatOptions};

pub use crate::util::intl::DEFAULT_LOCALE;

// ── JavaScript number semantics ─────────────────────────────────────────────

/// `Math.round`: round half up (towards +∞), so `-2.5` is `-2`; `-0.4` is
/// `-0`. Not `f64::round`, which rounds half away from zero.
pub fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let floor = x.floor();
    // `x - floor` is exact for every finite double.
    let out = if x - floor >= 0.5 { floor + 1. } else { floor };
    if out == 0. && x.is_sign_negative() {
        -0.
    } else {
        out
    }
}

/// `Number.prototype.toFixed(digits)`: `digits` fraction digits of the exact
/// binary value, a tie rounding to the larger magnitude (`(2.5).toFixed(0)`
/// is `"3"`, `(1.125).toFixed(2)` `"1.13"`, where `format!("{:.2}")` rounds
/// ties to even), `"-0.00"` for a small negative value, and
/// [`js_number_to_string`] from 1e21 on.
pub fn js_to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.abs() >= 1e21 || x.is_infinite() {
        return js_number_to_string(x);
    }
    // `-0` reads "0": toFixed only prints a sign for x < 0.
    let (sign, abs) = if x < 0. { ("-", -x) } else { ("", x.abs()) };
    let mut s = format!("{abs:.digits$}");
    if is_tie(abs, digits) {
        // The exact value ends in a 5 at digit `digits + 1`; Rust rounded the
        // tie to even. JavaScript takes the larger candidate.
        let longer = format!("{abs:.prec$}", prec = digits + 1);
        let mut down = longer[..longer.len() - 1].to_string();
        if down.ends_with('.') {
            down.pop();
        }
        if s == down {
            s = increment_decimal(&down);
        }
    }
    format!("{sign}{s}")
}

/// `true` when `x * 10^digits` is exactly halfway between two integers:
/// the lowest set bit of `x` is worth `2^-(digits + 1)`.
fn is_tie(x: f64, digits: usize) -> bool {
    if x == 0. || !x.is_finite() {
        return false;
    }
    let bits = x.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exp) = if exp_bits == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), exp_bits - 1075) };
    exp + i64::from(mantissa.trailing_zeros()) == -(digits as i64 + 1)
}

/// Add one unit in the last place of a plain decimal string ("1.12" → "1.13", "9.99" → "10.00").
fn increment_decimal(s: &str) -> String {
    let mut bytes = s.as_bytes().to_vec();
    let mut i = bytes.len();
    loop {
        if i == 0 {
            bytes.insert(0, b'1');
            break;
        }
        i -= 1;
        match bytes[i] {
            b'.' => continue,
            b'9' => bytes[i] = b'0',
            d => {
                bytes[i] = d + 1;
                break;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `String(x)` for a number: the shortest round-trip digits, in exponent
/// form from 1e21 and below 1e-6 (`"1e+21"`, `"1.5e-7"`), `"NaN"`,
/// `"Infinity"`, and `"0"` for `-0`.
pub fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0. { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == 0. {
        return "0".to_string();
    }
    let sign = if x < 0. { "-" } else { "" };
    let (digits, n) = shortest_decimal(x.abs());
    let k = digits.len() as i64;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let exp = if e >= 0 { format!("+{e}") } else { format!("{e}") };
        if k == 1 {
            format!("{digits}e{exp}")
        } else {
            format!("{}.{}e{exp}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

// ── Prices ──────────────────────────────────────────────────────────────────

/// Largest fraction-digit count every supported Intl implementation accepts.
pub const MAX_PRICE_DECIMALS: usize = 20;

pub fn decimals_from_pricescale(pricescale: f64) -> usize {
    // `!pricescale`: 0 and NaN.
    if pricescale == 0. || pricescale.is_nan() || pricescale <= 1. {
        return 0;
    }
    let d = js_round(pricescale.log10()).max(0.);
    if d >= MAX_PRICE_DECIMALS as f64 {
        MAX_PRICE_DECIMALS
    } else {
        d as usize
    }
}

/// The formatter whole prices use (Intl's defaults: up to three fraction
/// digits, which a rounded value never has).
fn integer_format() -> NumberFormat {
    number_format(NumberFormatOptions::default())
}

/// Collapse `-0` (and values that round to zero) so no label reads "-0.00".
fn rounds_to_zero(value: f64, decimals: usize) -> bool {
    value.abs() < 0.5 * 10f64.powi(-(decimals as i32))
}

/// [`format_price`] in a locale: `en-US` only (see the module comment), so
/// the locale is not read.
fn format_price_in(_locale: &str, value: f64, pricescale: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let decimals = decimals_from_pricescale(pricescale);
    let value = if rounds_to_zero(value, decimals) { 0. } else { value };

    // Match TradingView: full numbers with thousands separators (e.g. 89,909 /
    // 140,000), decimals taken from the symbol's pricescale. (Compact K/M/B is
    // reserved for volume only — see format_volume.)
    if decimals == 0 {
        let rounded = js_round(value);
        // `Math.round(value) || 0`: no "-0".
        return integer_format().format(if rounded == 0. { 0. } else { rounded });
    }
    // Fractional prices: show up to `decimals` places, trimming trailing zeros
    // past the second so sub-penny tokens still read cleanly.
    let min_frac = decimals.min(2);
    number_format(NumberFormatOptions { minimum_fraction_digits: Some(min_frac), maximum_fraction_digits: Some(decimals) }).format(value)
}

/// Built-in price formatter: up to `log10(pricescale)` decimals (at least two
/// when the symbol has any), `en-US` grouping. Byte-identical to the
/// historical `toLocaleString("en-US", …)` output, except that a value which
/// rounds to zero reads `0.00` instead of `-0.00`.
pub fn format_price(value: f64, pricescale: f64) -> String {
    format_price_in(DEFAULT_LOCALE, value, pricescale)
}

/// Format `value` with exactly `decimals` fraction digits (trailing zeros
/// kept). Used by the price axis so every label in one column shares one
/// precision. `locale` is accepted for the axis' sake and not read: labels
/// are `en-US` (see [`crate::util::intl`]).
pub fn format_price_fixed(value: f64, decimals: usize, _locale: &str) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let d = decimals.min(MAX_PRICE_DECIMALS);
    let value = if rounds_to_zero(value, d) { 0. } else { value };
    number_format(NumberFormatOptions { minimum_fraction_digits: Some(d), maximum_fraction_digits: Some(d) }).format(value)
}

// ── Built-in formatter registry ─────────────────────────────────────────────
// The price axis needs to know whether the active formatter is the built-in
// one (then it may apply one fixed precision to the whole column) or a user
// formatter (then the user owns the digits). Built-in formatters carry their
// locale; user formatters are not ported, so every formatter is built in.

/// The price formatter the axis, legend, crosshair and last-price tag call
/// (the TypeScript `(value, pricescale) => string`): a built-in formatter in
/// its locale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceFormatFn {
    locale: String,
    /// The symbol's `format` is `"volume"`: prices from 1,000 on read 6K / 1.5M.
    compact: bool,
}

impl PriceFormatFn {
    /// The built-in formatter for `locale` (the TypeScript's `builtinFormatter`).
    fn builtin(locale: &str) -> PriceFormatFn {
        PriceFormatFn { locale: locale.to_string(), compact: false }
    }

    /// Format a price at the symbol's `pricescale`.
    pub fn format(&self, value: f64, pricescale: f64) -> String {
        if self.compact {
            if let Some(s) = format_compact_price(value, 0.) {
                return s;
            }
        }
        format_price_in(&self.locale, value, pricescale)
    }

    /// `true` when prices from 1,000 on print in K/M/B/T.
    pub fn compact(&self) -> bool {
        self.compact
    }

    /// Locale of a built-in price formatter, or `None` for a custom formatter
    /// (always `Some`: custom formatters are not ported).
    pub fn builtin_locale(&self) -> Option<&str> {
        Some(&self.locale)
    }
}

impl Default for PriceFormatFn {
    fn default() -> PriceFormatFn {
        PriceFormatFn::builtin(DEFAULT_LOCALE)
    }
}

/// Locale of a built-in price formatter, or `None` when `f` is a custom
/// formatter (`priceFormatterFactory`, `raze.format_price`, or any other
/// function). See [`PriceFormatFn::builtin_locale`].
pub fn builtin_price_format_locale(f: &PriceFormatFn) -> Option<&str> {
    f.builtin_locale()
}

/// Resolve a widget `locale` option to an Intl tag. Accepts BCP 47 tags and
/// TradingView's underscore form (`"zh_TW"`, `"pt_BR"`). An invalid tag falls
/// back to `en-US` instead of breaking every label (the TypeScript also
/// warned once on the console; the warning is dropped).
pub fn resolve_number_locale(locale: &str) -> String {
    if locale.is_empty() {
        return DEFAULT_LOCALE.to_string();
    }
    resolve_locale(&locale.replace('_', "-")).unwrap_or_else(|_| DEFAULT_LOCALE.to_string())
}

/// Resolve the price formatter used on the Y axis, last-price tag, OHLC
/// legend, crosshair, and shape price labels.
///
/// The TypeScript tried `custom_formatters.priceFormatterFactory`, then
/// `raze.format_price`, then the built-in [`format_price`] in
/// `options.locale`. Neither hook nor the widget options are ported: this is
/// the built-in formatter with `en-US` grouping, compact when the symbol's
/// `format` is `"volume"` (as TradingView formats such a symbol's prices).
pub fn create_price_formatter(symbol_info: Option<&LibrarySymbolInfo>) -> PriceFormatFn {
    let mut f = PriceFormatFn::builtin(DEFAULT_LOCALE);
    f.compact = symbol_info.is_some_and(|i| i.format.as_deref() == Some("volume"));
    f
}

/// A price from 1,000 on in K/M/B/T (`None` below 1,000): two fraction digits
/// under 10 units, one under 100, none above, trailing zeros trimmed, and
/// never fewer than it takes to tell apart prices `step` apart (an axis'
/// tick step; 0 for none), so a 5-step axis reads 3.800K / 3.805K.
pub fn format_compact_price(value: f64, step: f64) -> Option<String> {
    const UNITS: [(f64, &str); 4] = [(1e3, "K"), (1e6, "M"), (1e9, "B"), (1e12, "T")];
    let abs = value.abs();
    if !abs.is_finite() || abs < 1e3 {
        return None;
    }
    let sign = if value < 0. { "-" } else { "" };
    let mut unit = UNITS.iter().rposition(|(div, _)| abs >= *div)?;
    loop {
        let (div, suffix) = UNITS[unit];
        let n = abs / div;
        let base = if n >= 100. {
            0
        } else if n >= 10. {
            1
        } else {
            2
        };
        let need = if step > 0. && step.is_finite() { fraction_digits(step / div, 6) } else { 0 };
        let s = js_to_fixed(n, base.max(need));
        // 999,999 rounds to "1000K": that is 1M.
        if unit + 1 < UNITS.len() && s.parse::<f64>().is_ok_and(|x| x >= 1e3) {
            unit += 1;
            continue;
        }
        return Some(format!("{sign}{}{suffix}", trim_zeros_to(&s, need)));
    }
}

/// Fraction digits it takes to print `x` exactly, at most `max`.
fn fraction_digits(x: f64, max: usize) -> usize {
    (0..max)
        .find(|&d| {
            let scaled = x.abs() * 10f64.powi(d as i32);
            (scaled - scaled.round()).abs() <= 1e-9 * scaled.max(1.)
        })
        .unwrap_or(max)
}

/// Trim the trailing zeros of a decimal string, keeping `keep` fraction digits.
fn trim_zeros_to(s: &str, keep: usize) -> String {
    let Some(dot) = s.find('.') else { return s.to_string() };
    let mut end = s.len();
    while end > dot + 1 + keep && s.as_bytes()[end - 1] == b'0' {
        end -= 1;
    }
    if end == dot + 1 {
        end = dot;
    }
    s[..end].to_string()
}

pub fn format_compact(value: f64) -> String {
    let abs = value.abs();
    let sign = if value < 0. { "-" } else { "" };
    let units: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")];
    for (div, suffix) in units {
        if abs >= div {
            // Scale the magnitude: `sign` carries the minus, so -1500 reads "-1.5K".
            let n = abs / div;
            let s = if n >= 100. {
                js_to_fixed(n, 0)
            } else if n >= 10. {
                js_to_fixed(n, 1)
            } else {
                js_to_fixed(n, 2)
            };
            return format!("{sign}{}{suffix}", trim_zeros(&s));
        }
    }
    integer_format().format(value)
}

/// `s.replace(/\.?0+$/, "")` for a string with a decimal point.
fn trim_zeros(s: &str) -> String {
    if !s.contains('.') {
        return s.to_string();
    }
    let t = s.trim_end_matches('0');
    t.strip_suffix('.').unwrap_or(t).to_string()
}

pub fn format_volume(value: f64) -> String {
    if !value.is_finite() || value == 0. {
        return "0".to_string();
    }
    format_compact(value)
}

// The fixtures are the upstream test's literal values (3.14159265358979 is not
// meant as π), and the tie cases are written as their exact binary values.
#[cfg(test)]
#[allow(clippy::approx_constant, clippy::excessive_precision)]
mod tests {
    use super::*;

    #[test]
    fn javascript_arithmetic() {
        assert_eq!(js_round(2.5), 3.);
        assert_eq!(js_round(-2.5), -2.);
        assert_eq!(js_round(0.49999999999999994), 0.);
        assert!(js_round(-0.4) == 0. && js_round(-0.4).is_sign_negative());
        assert_eq!(js_round(4503599627370497.), 4503599627370497.);
        // node 24: (2.5).toFixed(0), (1.125).toFixed(2), (0.5).toFixed(0), (1.005).toFixed(2), (-1.125).toFixed(2), (1e21).toFixed(2), (123.456).toFixed(1)
        assert_eq!(js_to_fixed(2.5, 0), "3");
        assert_eq!(js_to_fixed(1.125, 2), "1.13");
        assert_eq!(js_to_fixed(0.5, 0), "1");
        assert_eq!(js_to_fixed(1.005, 2), "1.00");
        assert_eq!(js_to_fixed(-1.125, 2), "-1.13");
        assert_eq!(js_to_fixed(1e21, 2), "1e+21");
        assert_eq!(js_to_fixed(123.456, 1), "123.5");
        assert_eq!(js_to_fixed(9.995, 2), "9.99", "9.995 is below the tie in binary");
        assert_eq!(js_to_fixed(9.5, 0), "10");
        assert_eq!(js_to_fixed(-0., 2), "0.00");
        assert_eq!(js_to_fixed(-0.001, 2), "-0.00");
        // String(x)
        assert_eq!(js_number_to_string(1e21), "1e+21");
        assert_eq!(js_number_to_string(1e-7), "1e-7");
        assert_eq!(js_number_to_string(123e-20), "1.23e-18");
        assert_eq!(js_number_to_string(-0.), "0");
        assert_eq!(js_number_to_string(1.5e300), "1.5e+300");
        assert_eq!(js_number_to_string(0.000001), "0.000001");
        assert_eq!(js_number_to_string(1_700_000_000.), "1700000000");
        assert_eq!(js_number_to_string(-12.5), "-12.5");
        assert_eq!(js_number_to_string(0.1 + 0.2), "0.30000000000000004");
        // Exactly halfway between two shortest candidates: the even one, as in V8.
        assert_eq!(js_number_to_string(1_295_435_415_252_779.25), "1295435415252779.2");
        assert_eq!(js_number_to_string(-85_358_894_423_283.125), "-85358894423283.12");
        assert_eq!(format_price(1_295_435_415_252_779.25, 100.), "1,295,435,415,252,779.20");
    }

    /// The upstream test's `legacyFormatPrice`, through `toLocaleString`.
    fn legacy_format_price(value: f64, pricescale: f64) -> String {
        if !value.is_finite() {
            return String::new();
        }
        let decimals = if pricescale == 0. || pricescale <= 1. { 0 } else { js_round(pricescale.log10()).max(0.) as usize };
        if decimals == 0 {
            return crate::util::intl::format_number(js_round(value), NumberFormatOptions::default());
        }
        let min_frac = decimals.min(2);
        crate::util::intl::format_number(value, NumberFormatOptions { minimum_fraction_digits: Some(min_frac), maximum_fraction_digits: Some(decimals) })
    }

    // price-axis.mjs: "formatPrice is byte-identical to the toLocaleString formatter for pricescale 1, 100 and 1e8".
    #[test]
    fn format_price_matches_to_locale_string() {
        let mut values = vec![
            0., 1., 7., 0.5, 1.005, 12.345, 99.999, 999.995, 1234.5, 89_909., 140_000., 95_499.26, 1e6 + 0.123456789, 0.0000182, 0.00001738,
            0.000157, 0.123456789, 3.14159265358979, -1., -12.5, -95_499.26, -0.0000182, 123_456_789.987654321, 9007199254740991., 1e-9, 2.5,
            3.5, -2.5,
        ];
        for i in 0..400 {
            values.push((f64::from(i) * 12.9898).sin() * 10f64.powi((i % 13) - 6));
        }
        for pricescale in [1., 100., 1e8] {
            for &value in &values {
                let legacy = legacy_format_price(value, pricescale);
                // The one deliberate change: a value that rounds to zero no longer prints "-0".
                if legacy.starts_with("-0") && legacy.trim_start_matches("-0").trim_start_matches('.').chars().all(|c| c == '0') {
                    continue;
                }
                assert_eq!(format_price(value, pricescale), legacy, "format_price({value}, {pricescale})");
            }
        }
        assert_eq!(format_price(f64::NAN, 100.), "");
        assert_eq!(format_price(f64::INFINITY, 100.), "");
    }

    // Spot values from node 24's `toLocaleString("en-US", …)`, so the legacy
    // comparison above is not checking the formatter against itself.
    #[test]
    fn format_price_spot_values() {
        assert_eq!(format_price(89_909., 1.), "89,909");
        assert_eq!(format_price(140_000., 100.), "140,000.00");
        assert_eq!(format_price(95_499.26, 100.), "95,499.26");
        assert_eq!(format_price(1.005, 100.), "1.01");
        assert_eq!(format_price(999.995, 100.), "1,000.00");
        assert_eq!(format_price(0.0000182, 1e8), "0.0000182");
        assert_eq!(format_price(0.00001738, 100.), "0.00");
        assert_eq!(format_price(123_456_789.987654321, 1e8), "123,456,789.98765433");
        assert_eq!(format_price(2.5, 1.), "3");
        assert_eq!(format_price(-2.5, 1.), "-2");
        assert_eq!(format_price(9007199254740991., 1.), "9,007,199,254,740,991");
        assert_eq!(format_price(3.14159265358979, 1e8), "3.14159265");
    }

    // price-axis.mjs: "a value that rounds to zero never prints a minus sign".
    #[test]
    fn rounds_to_zero_without_minus() {
        assert_eq!(format_price(-0.001, 100.), "0.00");
        assert_eq!(format_price(-0.3, 1.), "0");
        assert_eq!(format_price(-0., 1e8), "0.00");
        assert_eq!(format_price_fixed(-0.001, 2, DEFAULT_LOCALE), "0.00");
        assert_eq!(format_price_fixed(0.0000182, 8, DEFAULT_LOCALE), "0.00001820");
        assert_eq!(format_price_fixed(4500.25, 2, DEFAULT_LOCALE), "4,500.25");
    }

    // price-axis.mjs: "formatCompact keeps a single minus sign for negative values";
    // render-loop.mjs: "formatCompact keeps the toLocaleString defaults below 1,000".
    #[test]
    fn compact() {
        assert_eq!(format_compact(-1500.), "-1.5K");
        assert_eq!(format_compact(-2_500_000.), "-2.5M");
        assert_eq!(format_compact(1500.), "1.5K");
        assert_eq!(format_compact(-12.), "-12");
        assert_eq!(format_volume(-1_234_567.), "-1.23M");
        assert_eq!(format_compact(0.5), "0.5");
        assert_eq!(format_compact(12.3456), "12.346");
        assert_eq!(format_compact(-999.), "-999");
        assert_eq!(format_compact(1125.), "1.13K", "toFixed rounds the tie up");
        assert_eq!(format_compact(2e12), "2T");
        assert_eq!(format_compact(150_000.), "150K");
        assert_eq!(format_volume(f64::NAN), "0");
        assert_eq!(format_volume(0.), "0");
    }

    #[test]
    fn compact_prices() {
        assert_eq!(format_compact_price(999.99, 0.), None);
        assert_eq!(format_compact_price(6000., 0.).as_deref(), Some("6K"));
        assert_eq!(format_compact_price(1_000_000., 0.).as_deref(), Some("1M"));
        assert_eq!(format_compact_price(3818.70124944520, 0.).as_deref(), Some("3.82K"));
        assert_eq!(format_compact_price(-82_500., 0.).as_deref(), Some("-82.5K"));
        assert_eq!(format_compact_price(999_999., 0.).as_deref(), Some("1M"));
        assert_eq!(format_compact_price(80_000., 20_000.).as_deref(), Some("80K"));
        assert_eq!(format_compact_price(3800., 5.).as_deref(), Some("3.800K"));
        assert_eq!(format_compact_price(3805., 5.).as_deref(), Some("3.805K"));

        let info = LibrarySymbolInfo { format: Some("volume".into()), ..LibrarySymbolInfo::default() };
        let f = create_price_formatter(Some(&info));
        assert!(f.compact());
        assert_eq!(f.format(6000., 100.), "6K");
        assert_eq!(f.format(12.345, 100.), "12.35");
        assert!(!create_price_formatter(None).compact());
    }

    #[test]
    fn formatter_and_locales() {
        let f = create_price_formatter(None);
        assert_eq!(f.format(1234.5, 100.), "1,234.50");
        assert_eq!(f.builtin_locale(), Some(DEFAULT_LOCALE));
        assert_eq!(builtin_price_format_locale(&f), Some("en-US"));
        assert_eq!(f, PriceFormatFn::default());
        assert_eq!(resolve_number_locale("pt_BR"), "pt-BR");
        assert_eq!(resolve_number_locale(""), "en-US");
        assert_eq!(resolve_number_locale("not a locale!"), "en-US", "an invalid locale falls back to en-US");
        assert_eq!(decimals_from_pricescale(1e8), 8);
        assert_eq!(decimals_from_pricescale(100.), 2);
        assert_eq!(decimals_from_pricescale(1.), 0);
        assert_eq!(decimals_from_pricescale(f64::NAN), 0);
        assert_eq!(decimals_from_pricescale(1e30), MAX_PRICE_DECIMALS);
    }
}
