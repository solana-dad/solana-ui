//! Port of raze-charts `src/data/validateBars.ts`.
//!
//! Bar validation for datafeed input (history pages and live ticks).
//!
//! Datafeed mistakes otherwise render silently wrong charts: seconds instead of
//! milliseconds put every bar in 1970, numeric strings from JSON leave the
//! legend blank, NaN OHLC poisons autoscale and study math, and an inverted
//! high/low draws a full-height wick. [`validate_bars`] drops what cannot be
//! drawn, keeps what can, and summarises each problem class so the caller can
//! warn once with the offending field and the first bad index (the
//! TypeScript's data manager printed [`describe_bar_issue`] on the console;
//! here the caller decides what to do with it). With `coerce`, the
//! unambiguous mistakes are repaired instead.
//!
//! The TypeScript took `unknown[]`; [`validate_bars`] takes JSON values (the
//! datafeed's own shape, where strings, nulls and missing fields happen), and
//! [`validate_typed_bars`] runs the same rules on [`Bar`]s, where only
//! non-finite numbers, second-based times and inverted ranges can.

use std::collections::HashMap;

use serde_json::Value;

use crate::types::Bar;
use crate::util::format::js_number_to_string;

/// A class of datafeed mistake. Each class is reported at most once per request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarProblem {
    /// Not an object: dropped.
    Shape,
    /// Missing or non-finite `time`: dropped.
    Time,
    /// A numeric string where a number belongs: dropped unless coerced.
    String,
    /// Missing, non-numeric or non-finite open/high/low/close: dropped.
    Ohlc,
    /// `time` below 1e11, which reads as seconds: kept unless coerced to ms.
    Seconds,
    /// `low` above `high`: kept unless coerced (swapped).
    Range,
    /// Non-finite `volume`: the bar is kept without its volume.
    Volume,
}

impl BarProblem {
    /// The name as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            BarProblem::Shape => "shape",
            BarProblem::Time => "time",
            BarProblem::String => "string",
            BarProblem::Ohlc => "ohlc",
            BarProblem::Seconds => "seconds",
            BarProblem::Range => "range",
            BarProblem::Volume => "volume",
        }
    }
}

/// The offending value of an issue's first bar.
#[derive(Debug, Clone, PartialEq)]
pub enum IssueValue {
    /// A missing field (`undefined`).
    Undefined,
    /// A JSON value: a string, `null`, a boolean, a number, an array or an object.
    Json(Value),
    /// A number JSON cannot hold (`NaN`, `±Infinity`), or a time.
    Number(f64),
    /// An inverted range.
    Range { low: f64, high: f64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarIssue {
    pub problem: BarProblem,
    /// Bars affected in this batch.
    pub count: usize,
    /// Index (in the batch as delivered) of the first affected bar.
    pub index: usize,
    /// Field of the first affected bar (for example "high").
    pub field: &'static str,
    /// Offending value of the first affected bar.
    pub value: IssueValue,
    /// True when `coerce` repaired the bars instead of dropping or keeping them.
    pub repaired: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ValidatedBars {
    /// Bars that can be drawn, in delivery order.
    pub bars: Vec<Bar>,
    /// One entry per problem class found, in first-seen order.
    pub issues: Vec<BarIssue>,
}

/// Times below this many milliseconds (1973-03-03) are assumed to be seconds.
pub const SECONDS_THRESHOLD: f64 = 1e11;

const NUMERIC_FIELDS: [&str; 5] = ["time", "open", "high", "low", "close"];

/// One field of a raw bar.
enum Raw<'a> {
    Absent,
    Number(f64),
    Str(&'a str),
    /// `null`, a boolean, an array or an object.
    Other(&'a Value),
}

impl Raw<'_> {
    fn finite(&self) -> Option<f64> {
        match *self {
            Raw::Number(n) if n.is_finite() => Some(n),
            _ => None,
        }
    }

    fn nullish(&self) -> bool {
        matches!(self, Raw::Absent | Raw::Other(Value::Null))
    }

    /// A numeric string: its number.
    fn numeric_string(&self) -> Option<f64> {
        match *self {
            Raw::Str(s) if !js_trim(s).is_empty() => Some(js_string_to_number(s)).filter(|n| n.is_finite()),
            _ => None,
        }
    }

    fn issue_value(&self) -> IssueValue {
        match *self {
            Raw::Absent => IssueValue::Undefined,
            Raw::Number(n) => IssueValue::Number(n),
            Raw::Str(s) => IssueValue::Json(Value::String(s.to_string())),
            Raw::Other(v) => IssueValue::Json(v.clone()),
        }
    }
}

/// A bar as delivered.
trait RawBar {
    /// `typeof raw === "object" && raw !== null`.
    fn is_object(&self) -> bool;
    fn field(&self, name: &str) -> Raw<'_>;
    /// The bar itself, for a "shape" issue.
    fn whole(&self) -> IssueValue;
}

impl RawBar for Value {
    fn is_object(&self) -> bool {
        matches!(self, Value::Object(_) | Value::Array(_))
    }

    fn field(&self, name: &str) -> Raw<'_> {
        match self.as_object().and_then(|o| o.get(name)) {
            None => Raw::Absent,
            Some(Value::Number(n)) => Raw::Number(n.as_f64().unwrap_or(f64::NAN)),
            Some(Value::String(s)) => Raw::Str(s),
            Some(other) => Raw::Other(other),
        }
    }

    fn whole(&self) -> IssueValue {
        IssueValue::Json(self.clone())
    }
}

impl RawBar for Bar {
    fn is_object(&self) -> bool {
        true
    }

    fn field(&self, name: &str) -> Raw<'_> {
        match name {
            "time" => Raw::Number(self.time),
            "open" => Raw::Number(self.open),
            "high" => Raw::Number(self.high),
            "low" => Raw::Number(self.low),
            "close" => Raw::Number(self.close),
            "volume" => self.volume.map_or(Raw::Absent, Raw::Number),
            _ => Raw::Absent,
        }
    }

    fn whole(&self) -> IssueValue {
        IssueValue::Undefined
    }
}

/// `String#trim`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `Number(string)`: decimal literals (with exponent, `.5`, `5.`, a sign,
/// `Infinity`), `0x`/`0o`/`0b` integers, `""` → 0, anything else `NaN`.
fn js_string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.;
    }
    let radix = |prefix: &str, radix: u32| -> Option<f64> {
        let digits = t.get(..2).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &t[2..])?;
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return Some(f64::NAN);
        }
        Some(digits.chars().fold(0., |acc, c| acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))))
    };
    if let Some(n) = radix("0x", 16).or_else(|| radix("0o", 8)).or_else(|| radix("0b", 2)) {
        return n;
    }
    let unsigned = t.strip_prefix(['+', '-']).unwrap_or(t);
    if unsigned == "Infinity" {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    // StrDecimalLiteral: digits, one point, an exponent; never "inf" or "nan".
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let mantissa_ok = mantissa.chars().filter(|&c| c == '.').count() <= 1
        && mantissa.chars().all(|c| c.is_ascii_digit() || c == '.')
        && mantissa.chars().any(|c| c.is_ascii_digit());
    let exponent_ok = exponent.is_none_or(|e| {
        let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
        !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
    });
    if !mantissa_ok || !exponent_ok {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

#[derive(Default)]
struct IssueLog {
    list: Vec<BarIssue>,
    by_problem: HashMap<BarProblem, usize>,
    /// Last bar index counted per problem, so several bad fields count one bar.
    last_index: HashMap<BarProblem, usize>,
}

impl IssueLog {
    fn add(&mut self, problem: BarProblem, index: usize, field: &'static str, value: IssueValue, repaired: bool) {
        if let Some(&at) = self.by_problem.get(&problem) {
            if self.last_index.get(&problem) != Some(&index) {
                self.list[at].count += 1;
            }
            self.last_index.insert(problem, index);
            return;
        }
        self.last_index.insert(problem, index);
        self.by_problem.insert(problem, self.list.len());
        self.list.push(BarIssue { problem, count: 1, index, field, value, repaired });
    }
}

/// True for a bar that needs no validation work: finite millisecond `time`,
/// finite OHLC with `low <= high`, and a finite or absent `volume`. Checking
/// a live tick with this first allocates nothing.
pub fn is_well_formed_bar(raw: &Value) -> bool {
    well_formed(raw).is_some()
}

/// [`is_well_formed_bar`] for a typed bar.
pub fn is_well_formed(bar: &Bar) -> bool {
    well_formed(bar).is_some()
}

/// The bar, when it is well formed.
fn well_formed<R: RawBar>(raw: &R) -> Option<Bar> {
    if !raw.is_object() {
        return None;
    }
    let time = raw.field("time").finite()?;
    let open = raw.field("open").finite()?;
    let high = raw.field("high").finite()?;
    let low = raw.field("low").finite()?;
    let close = raw.field("close").finite()?;
    let volume = raw.field("volume");
    let volume = if volume.nullish() { None } else { Some(volume.finite()?) };
    if (0. ..SECONDS_THRESHOLD).contains(&time) || low > high {
        return None;
    }
    Some(Bar { time, open, high, low, close, volume })
}

/// Validate a batch of bars as delivered (JSON). Drops bars that cannot be
/// drawn and reports every problem class once with its count, field and
/// first index.
pub fn validate_bars(batch: &[Value], coerce: bool) -> ValidatedBars {
    validate(batch, coerce)
}

/// [`validate_bars`] for typed bars: non-finite numbers, second-based times
/// and inverted ranges.
pub fn validate_typed_bars(batch: &[Bar], coerce: bool) -> ValidatedBars {
    validate(batch, coerce)
}

fn validate<R: RawBar>(batch: &[R], coerce: bool) -> ValidatedBars {
    let mut out: Vec<Bar> = Vec::with_capacity(batch.len());
    let mut log: Option<IssueLog> = None;
    for (i, raw) in batch.iter().enumerate() {
        if let Some(bar) = well_formed(raw) {
            out.push(bar);
            continue;
        }
        if let Some(bar) = repair_bar(raw, i, coerce, log.get_or_insert_with(IssueLog::default)) {
            out.push(bar);
        }
    }
    ValidatedBars { bars: out, issues: log.map(|l| l.list).unwrap_or_default() }
}

/// Slow path for a bar that failed `well_formed`.
fn repair_bar<R: RawBar>(raw: &R, index: usize, coerce: bool, log: &mut IssueLog) -> Option<Bar> {
    if !raw.is_object() {
        log.add(BarProblem::Shape, index, "bar", raw.whole(), false);
        return None;
    }
    let mut values = [0f64; 5];

    for (k, &field) in NUMERIC_FIELDS.iter().enumerate() {
        let value = raw.field(field);
        if let Some(v) = value.finite() {
            values[k] = v;
            continue;
        }
        if let Some(v) = value.numeric_string() {
            if !coerce {
                log.add(BarProblem::String, index, field, value.issue_value(), false);
                return None;
            }
            values[k] = v;
            log.add(BarProblem::String, index, field, value.issue_value(), true);
            continue;
        }
        log.add(if field == "time" { BarProblem::Time } else { BarProblem::Ohlc }, index, field, value.issue_value(), false);
        return None;
    }
    let [mut time, open, mut high, mut low, close] = values;

    let raw_volume = raw.field("volume");
    let mut volume = raw_volume.finite();
    if !raw_volume.nullish() && volume.is_none() {
        if let Some(v) = raw_volume.numeric_string() {
            if !coerce {
                log.add(BarProblem::String, index, "volume", raw_volume.issue_value(), false);
                return None;
            }
            volume = Some(v);
            log.add(BarProblem::String, index, "volume", raw_volume.issue_value(), true);
        } else {
            // The bar is kept without its volume.
            log.add(BarProblem::Volume, index, "volume", raw_volume.issue_value(), false);
        }
    }

    if (0. ..SECONDS_THRESHOLD).contains(&time) {
        log.add(BarProblem::Seconds, index, "time", IssueValue::Number(time), coerce);
        if coerce {
            time *= 1000.;
        }
    }

    if low > high {
        log.add(BarProblem::Range, index, "low", IssueValue::Range { low, high }, coerce);
        if coerce {
            std::mem::swap(&mut low, &mut high);
        }
    }

    Some(Bar { time, open, high, low, close, volume })
}

fn show(value: &IssueValue) -> String {
    match value {
        IssueValue::Undefined => "undefined".to_string(),
        IssueValue::Number(n) => js_number_to_string(*n),
        IssueValue::Range { low, high } => format!("{{\"low\":{},\"high\":{}}}", js_number_to_string(*low), js_number_to_string(*high)),
        IssueValue::Json(Value::Number(n)) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        IssueValue::Json(Value::Bool(b)) => b.to_string(),
        IssueValue::Json(Value::Null) => "null".to_string(),
        IssueValue::Json(v) => serde_json::to_string(v).unwrap_or_else(|_| "object".to_string()),
    }
}

/// One actionable sentence for an issue. `origin` names the datafeed call,
/// for example "getBars" or "subscribeBars".
pub fn describe_bar_issue(issue: &BarIssue, origin: &str) -> String {
    let field = issue.field;
    let repaired = issue.repaired;
    let value = show(&issue.value);
    let n = format!("{} bar{}", issue.count, if issue.count == 1 { "" } else { "s" });
    let coerce = if repaired { " (raze.coerce_bars)" } else { "; or set raze.coerce_bars: true" };
    let (fact, outcome) = match issue.problem {
        BarProblem::Shape => ("not a Bar object".to_string(), format!("dropped {n}")),
        BarProblem::Time | BarProblem::Ohlc | BarProblem::Volume => (
            format!("Bar.{field} {value} is not a finite number"),
            if field == "volume" { format!("removed from {n}") } else { format!("dropped {n}") },
        ),
        BarProblem::String => (
            format!("Bar.{field} is the string {value}"),
            if repaired { format!("converted {n}{coerce}") } else { format!("dropped {n}. Use Number(){coerce}") },
        ),
        BarProblem::Seconds => (
            format!("Bar.time looks like seconds; expected milliseconds ({value})"),
            if repaired { format!("multiplied {n} by 1000{coerce}") } else { format!("kept {n}. Multiply by 1000{coerce}") },
        ),
        BarProblem::Range => {
            let (low, high) = match issue.value {
                IssueValue::Range { low, high } => (low, high),
                _ => (f64::NAN, f64::NAN),
            };
            (
                format!("Bar.low {} is above Bar.high {}", js_number_to_string(low), js_number_to_string(high)),
                if repaired { format!("swapped {n}{coerce}") } else { format!("kept {n}. Swap them{coerce}") },
            )
        }
    };
    format!("[raze-charts] {origin} bar {}: {fact}; {outcome}.", issue.index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BASE: f64 = 1_717_200_000_000.;

    fn bar(i: usize) -> Bar {
        let p = 100. + i as f64;
        Bar { time: BASE + i as f64 * 60_000., open: p, high: p + 1., low: p - 1., close: p, volume: Some(10.) }
    }

    fn series(count: usize) -> Vec<Bar> {
        (0..count).map(bar).collect()
    }

    fn json_series(count: usize) -> Vec<Value> {
        series(count).iter().map(|b| serde_json::to_value(b).unwrap()).collect()
    }

    /// The warnings the data manager printed: issues that were not repaired.
    fn warnings(result: &ValidatedBars) -> Vec<String> {
        result.issues.iter().filter(|i| !i.repaired).map(|i| describe_bar_issue(i, "getBars")).collect()
    }

    // datafeed-contract.mjs: history bars with NaN or missing OHLC are dropped.
    #[test]
    fn non_finite_and_missing_ohlc() {
        let good = series(4);
        let fixture = [good[0], Bar { high: f64::NAN, ..good[1] }, Bar { close: f64::NAN, ..good[2] }, good[3]];
        let result = validate_typed_bars(&fixture, false);
        assert_eq!(result.bars.len(), 2, "history bars with NaN OHLC are dropped");
        let w = warnings(&result);
        assert!(w.len() == 1 && w[0].contains("bar 1") && w[0].contains("Bar.high") && w[0].contains("dropped 2 bars"), "{w:?}");
        assert!(w[0].contains("Bar.high NaN is not a finite number"));

        let mut json = json_series(4);
        json[1]["high"] = Value::Null;
        json[2].as_object_mut().unwrap().remove("close");
        let result = validate_bars(&json, false);
        assert_eq!(result.bars.len(), 2, "missing OHLC is dropped");
        let w = warnings(&result);
        assert!(w.len() == 1 && w[0].contains("bar 1") && w[0].contains("Bar.high null") && w[0].contains("dropped 2 bars"), "{w:?}");
    }

    // datafeed-contract.mjs: second-based times are reported once as seconds.
    #[test]
    fn seconds() {
        let seconds: Vec<Value> = series(5).iter().map(|b| serde_json::to_value(Bar { time: b.time / 1000., ..*b }).unwrap()).collect();
        let result = validate_bars(&seconds, false);
        let w = warnings(&result);
        assert!(w.len() == 1 && w[0].contains("Bar.time looks like seconds; expected milliseconds") && w[0].contains("bar 0"), "{w:?}");
        assert_eq!(result.bars.len(), 5, "second-based bars are reported, not silently changed");
        let coerced = validate_bars(&seconds, true);
        assert!(warnings(&coerced).is_empty() && coerced.bars[0].time == series(5)[0].time, "coerce converts seconds to milliseconds");
        assert!(describe_bar_issue(&coerced.issues[0], "getBars").contains("multiplied 5 bars by 1000 (raze.coerce_bars)"));
    }

    // datafeed-contract.mjs: numeric strings.
    #[test]
    fn numeric_strings() {
        let strings: Vec<Value> = series(3)
            .iter()
            .map(|b| {
                json!({
                    "time": b.time,
                    "open": b.open.to_string(),
                    "high": b.high.to_string(),
                    "low": b.low.to_string(),
                    "close": b.close.to_string(),
                    "volume": b.volume.unwrap().to_string(),
                })
            })
            .collect();
        let result = validate_bars(&strings, false);
        let w = warnings(&result);
        assert!(w.len() == 1 && w[0].contains("Bar.open") && w[0].contains("bar 0") && w[0].contains("coerce_bars"), "{w:?}");
        assert!(w[0].contains("Bar.open is the string \"100\""));
        assert!(result.bars.is_empty(), "string OHLC is not drawn as empty values");
        let coerced = validate_bars(&strings, true);
        let notes: Vec<String> = coerced.issues.iter().filter(|i| i.repaired).map(|i| describe_bar_issue(i, "getBars")).collect();
        assert!(notes.len() == 1 && notes[0].contains("converted 3 bars"), "a repair is noted once with the bar count ({notes:?})");
        let first = coerced.bars[0];
        assert!(
            warnings(&coerced).is_empty() && coerced.bars.len() == 3 && first.open == 100. && first.high == 101. && first.low == 99. && first.close == 100. && first.volume == Some(10.),
            "coerce turns numeric strings into numbers"
        );
    }

    // datafeed-contract.mjs: an inverted high/low.
    #[test]
    fn inverted_range() {
        let inverted: Vec<Bar> = series(3).into_iter().enumerate().map(|(i, b)| if i == 1 { Bar { high: b.low, low: b.high, ..b } } else { b }).collect();
        let result = validate_typed_bars(&inverted, false);
        let w = warnings(&result);
        assert!(w.len() == 1 && w[0].contains("bar 1") && w[0].contains("Bar.low 102 is above Bar.high 100"), "{w:?}");
        assert!(result.bars[1].low > result.bars[1].high, "without coercion the inverted bar is kept as delivered");
        let coerced = validate_typed_bars(&inverted, true);
        assert!(coerced.bars[1].high == 102. && coerced.bars[1].low == 100., "coerce swaps an inverted high/low");
        assert_eq!(inverted[1].high, 100., "coercion never mutates the datafeed's bars");
    }

    #[test]
    fn shapes_volumes_and_numbers() {
        let batch = [json!(42), json!(null), json!("bar"), json!([1, 2]), serde_json::to_value(bar(0)).unwrap()];
        let result = validate_bars(&batch, false);
        assert_eq!(result.bars.len(), 1);
        assert_eq!(result.issues[0].problem, BarProblem::Shape);
        assert_eq!(result.issues[0].count, 3, "numbers, null and strings are not objects");
        assert_eq!(describe_bar_issue(&result.issues[0], "getBars"), "[raze-charts] getBars bar 0: not a Bar object; dropped 3 bars.");
        assert_eq!(result.issues[1].problem, BarProblem::Time, "an array is an object without a time");
        assert_eq!(describe_bar_issue(&result.issues[1], "getBars"), "[raze-charts] getBars bar 3: Bar.time undefined is not a finite number; dropped 1 bar.");

        let mut v = serde_json::to_value(bar(0)).unwrap();
        v["volume"] = json!(true);
        let result = validate_bars(&[v], false);
        assert_eq!(result.bars[0].volume, None, "a bad volume is removed and the bar kept");
        assert_eq!(describe_bar_issue(&result.issues[0], "subscribeBars"), "[raze-charts] subscribeBars bar 0: Bar.volume true is not a finite number; removed from 1 bar.");
        assert!(is_well_formed(&bar(0)) && !is_well_formed(&Bar { volume: Some(f64::INFINITY), ..bar(0) }));
        assert!(is_well_formed_bar(&json!({ "time": BASE, "open": 1, "high": 2, "low": 0, "close": 1, "volume": null })));
        assert_eq!(js_string_to_number(" 0x1A "), 26.);
        assert_eq!(js_string_to_number("1e3"), 1000.);
        assert_eq!(js_string_to_number(".5"), 0.5);
        assert!(js_string_to_number("inf").is_nan() && js_string_to_number("1,000").is_nan());
        assert_eq!(js_string_to_number("-Infinity"), f64::NEG_INFINITY);
    }
}
