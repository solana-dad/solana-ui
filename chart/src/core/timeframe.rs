//! Port of raze-charts `src/core/timeframe.ts`.
//!
//! Parse a TradingView-shaped `timeframe` into a unix-second window.
//!
//! Accepted shapes (every TradingView spelling plus the legacy Raze one):
//!
//! - a period string: `"3M"`, `"12M"`, `"5D"`, `"1W"`, `"1Y"`, `"YTD"`, `"ALL"`;
//! - a range string: `"1700000000,1700086400"` (unix seconds or dates);
//! - `{ from, to }`, TradingView's `VisibleTimeRange`;
//! - `{ type: "time-range", from, to }`;
//! - `{ type: "period-back", value: "3M" }`;
//! - `{ type: "time-range", value: "from,to" }` (legacy Raze shape).
//!
//! Malformed input never fails: the resolver returns `None`, and
//! [`describe_timeframe_problem`] says why so the widget can warn once.
//!
//! The TypeScript resolver took `unknown` input; so does
//! [`resolve_timeframe_value`], on JSON. [`WidgetTimeframe`] is the typed
//! option (`types/tv/options.d.ts`), resolved by [`resolve_timeframe`].

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};

use crate::util::time::zone::{days_from_civil, fields_from_wall, get_time_zone, local_time_zone_id, utc_zone, Disambiguation, DAY_MS};

/// A time in a range: unix seconds, or a numeric or date string.
#[derive(Debug, Clone, PartialEq)]
pub enum TimeValue {
    Seconds(f64),
    Text(String),
}

impl TimeValue {
    fn to_value(&self) -> Value {
        match self {
            TimeValue::Seconds(s) => json!(s),
            TimeValue::Text(t) => Value::String(t.clone()),
        }
    }
}

/// Initial visible range: a period string (`"3M"`), a comma-separated range
/// (`"1700000000,1700086400"`), `{ from, to }` in unix seconds (TradingView's
/// `VisibleTimeRange`) or a `TimeFrameValue`. An unusable value is ignored;
/// it never fails the initial load.
#[derive(Debug, Clone, PartialEq)]
pub enum WidgetTimeframe {
    /// A period (`"3M"`, `"YTD"`, `"ALL"`) or a range (`"from,to"`).
    Text(String),
    /// `{ from, to }`.
    Range { from: TimeValue, to: TimeValue },
    /// `{ type: "time-range", from, to }` (TradingView's `TimeFrameTimeRange`).
    TimeRange { from: TimeValue, to: TimeValue },
    /// `{ type: "period-back", value }` (TradingView's `TimeFramePeriodBack`):
    /// a window ending now, such as `"12M"`, `"5D"`, `"YTD"` or `"ALL"`.
    PeriodBack { value: String },
    /// The earlier Raze range shape, `{ type: "time-range", value: "from,to" }`.
    /// Deprecated: use `Range` or `TimeRange`.
    LegacyRange { value: String },
}

impl WidgetTimeframe {
    /// The option as the TypeScript wrote it.
    pub fn to_value(&self) -> Value {
        match self {
            WidgetTimeframe::Text(s) => Value::String(s.clone()),
            WidgetTimeframe::Range { from, to } => json!({ "from": from.to_value(), "to": to.to_value() }),
            WidgetTimeframe::TimeRange { from, to } => json!({ "type": "time-range", "from": from.to_value(), "to": to.to_value() }),
            WidgetTimeframe::PeriodBack { value } => json!({ "type": "period-back", "value": value }),
            WidgetTimeframe::LegacyRange { value } => json!({ "type": "time-range", "value": value }),
        }
    }

    /// The typed option for one of its JSON shapes, or `None` for anything else.
    pub fn from_value(value: &Value) -> Option<WidgetTimeframe> {
        let time = |v: Option<&Value>| match v? {
            Value::Number(n) => n.as_f64().map(TimeValue::Seconds),
            Value::String(s) => Some(TimeValue::Text(s.clone())),
            _ => None,
        };
        match value {
            Value::String(s) => Some(WidgetTimeframe::Text(s.clone())),
            Value::Object(o) => {
                let kind = o.get("type").and_then(Value::as_str);
                let text = o.get("value").and_then(Value::as_str).map(str::to_string);
                match (kind, text) {
                    (Some("period-back"), Some(value)) => Some(WidgetTimeframe::PeriodBack { value }),
                    (Some("time-range"), _) if o.contains_key("from") || o.contains_key("to") => {
                        Some(WidgetTimeframe::TimeRange { from: time(o.get("from"))?, to: time(o.get("to"))? })
                    }
                    (Some("time-range"), Some(value)) => Some(WidgetTimeframe::LegacyRange { value }),
                    (None, _) => Some(WidgetTimeframe::Range { from: time(o.get("from"))?, to: time(o.get("to"))? }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

impl Serialize for WidgetTimeframe {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WidgetTimeframe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<WidgetTimeframe, D::Error> {
        let value = Value::deserialize(deserializer)?;
        WidgetTimeframe::from_value(&value).ok_or_else(|| serde::de::Error::custom("not a TradingView timeframe"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTimeframe {
    pub from: f64,
    pub to: f64,
    /// `"ALL"`: the whole series (the TypeScript's optional `all: true`).
    pub all: bool,
}

const DAY: f64 = 86_400.;

enum Period {
    Seconds(f64),
    Ytd,
    All,
}

fn period_seconds(token: &str) -> Option<Period> {
    let raw = token.trim().to_uppercase();
    if raw.is_empty() {
        return None;
    }
    if raw == "ALL" || raw == "MAX" {
        return Some(Period::All);
    }
    if raw == "YTD" {
        return Some(Period::Ytd);
    }
    // `/^(\d+)([SMHDWY])$/`
    let unit = raw.chars().last()?;
    let digits = &raw[..raw.len() - unit.len_utf8()];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || !"SMHDWY".contains(unit) {
        return None;
    }
    let n: f64 = digits.parse().ok()?;
    if n.is_nan() || n <= 0. {
        return None;
    }
    Some(Period::Seconds(match unit {
        'S' => n,
        'H' => n * 3600.,
        'D' => n * DAY,
        'W' => n * 7. * DAY,
        'M' => n * 30. * DAY,
        _ => n * 365. * DAY, // "Y"
    }))
}

/// `/^-?\d+(\.\d+)?$/`
fn is_decimal(token: &str) -> bool {
    let body = token.strip_prefix('-').unwrap_or(token);
    let (int, frac) = match body.split_once('.') {
        Some((int, frac)) => (int, Some(frac)),
        None => (body, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(int) && frac.is_none_or(digits)
}

/// Unix seconds from a number or a numeric/date string; `None` when unusable.
fn to_seconds(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => {
            let token = s.trim();
            if token.is_empty() {
                return None;
            }
            if is_decimal(token) {
                return token.parse().ok();
            }
            let ms = date_parse(token);
            if ms.is_finite() {
                Some((ms / 1000.).floor())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `Date.parse` for the ECMAScript date time string format: `YYYY`,
/// `YYYY-MM`, `YYYY-MM-DD` (UTC), optionally followed by `THH:mm`,
/// `THH:mm:ss` or `THH:mm:ss.sss` (local time unless `Z`, `±HH:mm` or
/// `±HHmm` follows); `±YYYYYY` extended years; a space for the `T`; days up
/// to the 31st rolling over into the next month, as V8 has them. V8's
/// fallback parser for other spellings ("Jan 1, 2024", "2024-1-1") is not
/// ported: those are `NaN`.
pub fn date_parse(text: &str) -> f64 {
    parse_iso(text).unwrap_or(f64::NAN)
}

fn parse_iso(text: &str) -> Option<f64> {
    let s = text.as_bytes();
    let mut i = 0;
    let num = |i: &mut usize, len: usize| -> Option<f64> {
        let part = text.get(*i..*i + len)?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *i += len;
        part.parse().ok()
    };
    let year = match s.first()? {
        b'+' | b'-' => {
            let negative = s[0] == b'-';
            i = 1;
            let y = num(&mut i, 6)?;
            if negative && y == 0. {
                return None;
            }
            if negative {
                -y
            } else {
                y
            }
        }
        _ => num(&mut i, 4)?,
    };
    let (mut month, mut day) = (1., 1.);
    if s.get(i) == Some(&b'-') {
        i += 1;
        month = num(&mut i, 2)?;
        if s.get(i) == Some(&b'-') {
            i += 1;
            day = num(&mut i, 2)?;
        }
    }
    let (mut hour, mut minute, mut second, mut ms) = (0., 0., 0., 0.);
    let mut has_time = false;
    let mut offset_ms: Option<f64> = None;
    if matches!(s.get(i), Some(b'T') | Some(b't') | Some(b' ')) {
        i += 1;
        has_time = true;
        hour = num(&mut i, 2)?;
        if s.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        minute = num(&mut i, 2)?;
        if s.get(i) == Some(&b':') {
            i += 1;
            second = num(&mut i, 2)?;
            if s.get(i) == Some(&b'.') {
                i += 1;
                let start = i;
                while s.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let frac = text.get(start..i)?;
                if frac.is_empty() {
                    return None;
                }
                // Milliseconds: the first three digits.
                ms = format!("{frac:0<3}")[..3].parse().ok()?;
            }
        }
        match s.get(i) {
            Some(b'Z') | Some(b'z') => {
                offset_ms = Some(0.);
                i += 1;
            }
            Some(&c) if c == b'+' || c == b'-' => {
                i += 1;
                let oh = num(&mut i, 2)?;
                // V8 takes `+01:00` and `+0100`.
                if s.get(i) == Some(&b':') {
                    i += 1;
                }
                let om = num(&mut i, 2)?;
                if oh > 23. || om > 59. {
                    return None;
                }
                let sign = if c == b'-' { -1. } else { 1. };
                offset_ms = Some(sign * (oh * 3_600_000. + om * 60_000.));
            }
            _ => {}
        }
    }
    if i != s.len() {
        return None;
    }
    // Like V8, any day up to the 31st is taken and rolls over ("2024-02-30" is 1 March).
    let valid = (1. ..=12.).contains(&month)
        && (1. ..=31.).contains(&day)
        && (hour <= 23. || (hour == 24. && minute == 0. && second == 0. && ms == 0.))
        && minute <= 59.
        && second <= 59.;
    if !valid {
        return None;
    }
    let wall = days_from_civil(year, month, day) * DAY_MS + hour * 3_600_000. + minute * 60_000. + second * 1000. + ms;
    let utc = match offset_ms {
        Some(offset) => wall - offset,
        // A date-time without an offset is local time; a date alone is UTC.
        None if has_time => {
            let zone = get_time_zone(&local_time_zone_id()).unwrap_or_else(|_| utc_zone());
            zone.from_wall(wall, Disambiguation::Compatible)
        }
        None => wall,
    };
    (utc.abs() <= 8.64e15).then_some(utc)
}

fn ordered_range(from: Option<f64>, to: Option<f64>) -> Option<ResolvedTimeframe> {
    let (from, to) = (from?, to?);
    Some(if from <= to { ResolvedTimeframe { from, to, all: false } } else { ResolvedTimeframe { from: to, to: from, all: false } })
}

fn parse_pair(value: &str) -> Option<ResolvedTimeframe> {
    let parts: Vec<&str> = value.split(',').collect();
    if parts.len() != 2 {
        return None;
    }
    ordered_range(to_seconds(Some(&Value::String(parts[0].to_string()))), to_seconds(Some(&Value::String(parts[1].to_string()))))
}

fn resolve_period(value: &str, now_sec: f64) -> Option<ResolvedTimeframe> {
    match period_seconds(value)? {
        Period::All => Some(ResolvedTimeframe { from: 0., to: now_sec, all: true }),
        Period::Ytd => {
            let year = fields_from_wall(now_sec * 1000.).year;
            let from = (days_from_civil(year, 1., 1.) * DAY_MS / 1000.).floor();
            Some(ResolvedTimeframe { from: from.min(now_sec), to: now_sec, all: false })
        }
        Period::Seconds(period) => Some(ResolvedTimeframe { from: now_sec - period, to: now_sec, all: false }),
    }
}

fn resolve_string(value: &str, now_sec: f64) -> Option<ResolvedTimeframe> {
    if value.contains(',') {
        parse_pair(value)
    } else {
        resolve_period(value, now_sec).or_else(|| parse_pair(value))
    }
}

/// `Math.floor(Date.now() / 1000)`.
fn now_seconds() -> f64 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0., |d| d.as_millis() as f64);
    (ms / 1000.).floor()
}

/// Resolve the typed option. `now_sec` defaults to the current unix second.
pub fn resolve_timeframe(timeframe: Option<&WidgetTimeframe>, now_sec: Option<f64>) -> Option<ResolvedTimeframe> {
    resolve_timeframe_value(&timeframe?.to_value(), now_sec)
}

/// Resolve a `timeframe` option as delivered (any JSON; `null` is no
/// option). `now_sec` defaults to the current unix second, as does a
/// non-finite one.
pub fn resolve_timeframe_value(timeframe: &Value, now_sec: Option<f64>) -> Option<ResolvedTimeframe> {
    if timeframe.is_null() {
        return None;
    }
    let now = now_sec.filter(|n| n.is_finite()).unwrap_or_else(now_seconds);
    let input: &Map<String, Value> = match timeframe {
        Value::String(s) => return resolve_string(s, now),
        Value::Object(o) => o,
        _ => return None,
    };

    let kind = input.get("type");
    let kind_str = kind.and_then(Value::as_str);
    if kind.is_some() && kind_str != Some("period-back") && kind_str != Some("time-range") {
        return None;
    }
    // `{ from, to }` (TradingView VisibleTimeRange / TimeFrameTimeRange).
    if kind_str != Some("period-back") && (input.contains_key("from") || input.contains_key("to")) {
        return ordered_range(to_seconds(input.get("from")), to_seconds(input.get("to")));
    }
    let value = input.get("value").and_then(Value::as_str)?;
    match kind_str {
        Some("time-range") => parse_pair(value),
        Some("period-back") => resolve_period(value, now),
        _ => resolve_string(value, now),
    }
}

/// Why `timeframe` cannot be applied, or `None` when it resolves. Used to
/// warn about an option that would otherwise be ignored silently.
pub fn describe_timeframe_problem(timeframe: &Value) -> Option<String> {
    if timeframe.is_null() || resolve_timeframe_value(timeframe, None).is_some() {
        return None;
    }
    let shown = serde_json::to_string(timeframe).unwrap_or_else(|_| timeframe.to_string());
    Some(format!(
        "timeframe {shown} is not supported; the default range is used. \
         Use a period (\"3M\", \"YTD\", \"ALL\"), {{ from, to }} in unix seconds, or a TimeFrameValue."
    ))
}

pub const TIMEFRAME_PRESETS: [&str; 6] = ["1D", "1W", "1M", "3M", "YTD", "ALL"];

/// One of [`TIMEFRAME_PRESETS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeframePreset {
    OneDay,
    OneWeek,
    OneMonth,
    ThreeMonths,
    Ytd,
    All,
}

impl TimeframePreset {
    pub const ALL: &'static [TimeframePreset] = &[
        TimeframePreset::OneDay,
        TimeframePreset::OneWeek,
        TimeframePreset::OneMonth,
        TimeframePreset::ThreeMonths,
        TimeframePreset::Ytd,
        TimeframePreset::All,
    ];

    /// The preset as the TypeScript writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            TimeframePreset::OneDay => "1D",
            TimeframePreset::OneWeek => "1W",
            TimeframePreset::OneMonth => "1M",
            TimeframePreset::ThreeMonths => "3M",
            TimeframePreset::Ytd => "YTD",
            TimeframePreset::All => "ALL",
        }
    }

    pub fn parse(s: &str) -> Option<TimeframePreset> {
        TimeframePreset::ALL.iter().copied().find(|p| p.as_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // widget-chrome.mjs: "resolveTimeframe: every TradingView shape, never throws".
    #[test]
    fn every_trading_view_shape() {
        let from = 1_700_000_000.;
        let to = 1_700_086_400.;
        let same = |value: Value, label: &str| {
            let result = resolve_timeframe_value(&value, Some(to));
            assert!(result.is_some_and(|r| r.from == from && r.to == to && !r.all), "{label}");
        };
        same(json!({ "from": from, "to": to }), "accepts TradingView's { from, to }");
        same(json!({ "type": "time-range", "from": from, "to": to }), "accepts { type: 'time-range', from, to }");
        same(json!({ "type": "time-range", "value": format!("{from},{to}") }), "keeps the legacy { type, value: 'from,to' } shape");
        same(json!(format!("{from},{to}")), "accepts a comma-separated range string");
        same(json!({ "from": to, "to": from }), "an inverted { from, to } is reordered");
        let back = resolve_timeframe_value(&json!({ "type": "period-back", "value": "3M" }), Some(to)).unwrap();
        assert!(back.to == to && back.to - back.from == 90. * 86_400., "{{ type: 'period-back', value: '3M' }} counts back 90 days");
        assert!(resolve_timeframe_value(&json!("ALL"), Some(to)).unwrap().all, "ALL resolves to the whole series");
        let malformed = [
            json!({ "type": "period-back" }),
            json!({ "type": "time-range" }),
            json!({ "type": "time-range", "from": "soon", "to": to }),
            json!({ "from": null, "to": to }),
            json!({ "type": "bogus", "value": "3M" }),
            json!({}),
            json!([]),
            json!(42),
            json!(true),
            json!(""),
            json!("0D"),
            json!("banana"),
            json!("1,2,3"),
        ];
        for value in &malformed {
            assert_eq!(resolve_timeframe_value(value, Some(to)), None, "{value} resolves to None");
            assert!(describe_timeframe_problem(value).unwrap().contains("is not supported"));
        }
        assert_eq!(describe_timeframe_problem(&Value::Null), None);
        assert_eq!(describe_timeframe_problem(&json!("3M")), None);
    }

    // financial-runtime.mjs: period-back 1M and YTD.
    #[test]
    fn periods() {
        let parsed = resolve_timeframe(Some(&WidgetTimeframe::PeriodBack { value: "1M".into() }), Some(1_800_000_000.)).unwrap();
        assert_eq!(parsed.to - parsed.from, 30. * 86_400., "period-back 1M is thirty days");
        // Date.UTC(2026, 5, 15) / 1000
        let ytd = resolve_timeframe(Some(&WidgetTimeframe::Text("YTD".into())), Some(1_781_481_600.)).unwrap();
        assert_eq!(fields_from_wall(ytd.from * 1000.).month, 0., "YTD starts at January 1");
        assert_eq!(ytd.from, 1_767_225_600., "2026-01-01T00:00Z");
        assert_eq!(resolve_timeframe(None, None), None);
        assert_eq!(resolve_timeframe(Some(&WidgetTimeframe::Text(" 5d ".into())), Some(1000.)).unwrap().from, 1000. - 5. * 86_400.);
        assert!(resolve_timeframe(Some(&WidgetTimeframe::Text("max".into())), Some(1000.)).unwrap().all);
    }

    #[test]
    fn dates_and_typed_shapes() {
        assert_eq!(date_parse("2024-01-01"), 1_704_067_200_000.);
        assert_eq!(date_parse("2024-01-01T10:00Z"), 1_704_103_200_000.);
        assert_eq!(date_parse("2024-01-01T10:00:00.5+01:00"), 1_704_099_600_500.);
        assert_eq!(date_parse("2024"), 1_704_067_200_000.);
        // node 24's Date.parse for the ISO edge cases.
        assert_eq!(date_parse("2024-02-30"), 1_709_251_200_000.);
        assert_eq!(date_parse("2024-04-31"), 1_714_521_600_000.);
        assert!(date_parse("2024-02-32").is_nan() && date_parse("2024-13-01").is_nan());
        assert_eq!(date_parse("2024-01-01T24:00Z"), 1_704_153_600_000.);
        assert!(date_parse("2024-01-01T24:01Z").is_nan() && date_parse("2024-01-01T23:60Z").is_nan() && date_parse("2024-01-01T10Z").is_nan());
        assert_eq!(date_parse("+002024-01-01"), 1_704_067_200_000.);
        assert_eq!(date_parse("2024-01-01 10:00Z"), 1_704_103_200_000.);
        assert_eq!(date_parse("2024-01-01t10:00z"), 1_704_103_200_000.);
        assert_eq!(date_parse("2024-01-01T10:00:00.123456Z"), 1_704_103_200_123.);
        assert_eq!(date_parse("2024-01-01T10:00+0100"), 1_704_099_600_000.);
        assert!(date_parse("20240101").is_nan() && date_parse("2024-01-01T10:00:00Z ").is_nan());
        assert!(date_parse("Jan 1, 2024").is_nan());
        let range = resolve_timeframe_value(&json!("2024-01-01,2024-01-02"), Some(0.)).unwrap();
        assert_eq!((range.from, range.to), (1_704_067_200., 1_704_153_600.));
        let typed = WidgetTimeframe::TimeRange { from: TimeValue::Seconds(1.), to: TimeValue::Text("2".into()) };
        let json = serde_json::to_value(&typed).unwrap();
        assert_eq!(json, json!({ "type": "time-range", "from": 1.0, "to": "2" }));
        assert_eq!(serde_json::from_value::<WidgetTimeframe>(json).unwrap(), typed);
        assert_eq!(resolve_timeframe(Some(&typed), Some(10.)).map(|r| (r.from, r.to)), Some((1., 2.)));
        assert_eq!(WidgetTimeframe::from_value(&json!({ "type": "time-range", "value": "1,2" })), Some(WidgetTimeframe::LegacyRange { value: "1,2".into() }));
        assert!(serde_json::from_value::<WidgetTimeframe>(json!(42)).is_err());
        assert_eq!(TimeframePreset::parse("YTD"), Some(TimeframePreset::Ytd));
        assert_eq!(TimeframePreset::ALL.iter().map(|p| p.as_str()).collect::<Vec<_>>(), TIMEFRAME_PRESETS);
    }
}
