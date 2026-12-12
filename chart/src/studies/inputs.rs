//! Port of raze-charts `src/studies/inputs.ts`.
//!
//! Typed study inputs: descriptor builders (`int`, `source`, `select`, …),
//! schema validation, value resolution (defaults, coercion, clamping and
//! documented errors) and the DOM-free form model that settings dialogs
//! render.
//!
//! Resolution rules (docs/indicators.md#inputs):
//!   - missing and null values take the declared default;
//!   - numeric strings are accepted for numeric inputs, `"true"`/`"false"`
//!     for booleans, and numbers for text-like inputs (symbol, resolution,
//!     text);
//!   - `int` values round to the nearest integer, and `int`/`float`/`price`
//!     values outside `min`/`max` clamp to the bound (reported to
//!     `on_clamp`);
//!   - unknown input ids and values of the wrong type are a StudyInputError
//!     that names the study, the input and the accepted values.
//!
//! Caller values are [`StudyInputArg`]s: what the TypeScript typed `unknown`
//! (createStudy() arguments, saved layouts, form edits), so a wrongly typed
//! value is still representable and rejected with the same message.

use std::fmt;

use crate::studies::js;
use crate::studies::types::{
    InputMap, StudyInput, StudyInputKind, StudyInputPrimitive, StudyInputSchema, StudyInputType,
    StudyInputValues, StudySelectOption, StudySource, STUDY_INPUT_TYPES, STUDY_SOURCES,
};

/// Read a price source from a bar (shared with the kernels): non-numeric
/// fields and missing volume read as NaN (a gap).
pub use crate::studies::calc::source_value;

// ── Caller values ───────────────────────────────────────────────────────────

/// A value a caller passes for an input, before validation. `Json` holds an
/// array or an object, which no input accepts: it exists so the error can
/// name it.
#[derive(Debug, Clone, PartialEq)]
pub enum StudyInputArg {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Json(serde_json::Value),
}

impl From<f64> for StudyInputArg {
    fn from(value: f64) -> StudyInputArg {
        StudyInputArg::Number(value)
    }
}

impl From<i32> for StudyInputArg {
    fn from(value: i32) -> StudyInputArg {
        StudyInputArg::Number(value.into())
    }
}

impl From<bool> for StudyInputArg {
    fn from(value: bool) -> StudyInputArg {
        StudyInputArg::Bool(value)
    }
}

impl From<&str> for StudyInputArg {
    fn from(value: &str) -> StudyInputArg {
        StudyInputArg::String(value.to_string())
    }
}

impl From<String> for StudyInputArg {
    fn from(value: String) -> StudyInputArg {
        StudyInputArg::String(value)
    }
}

impl From<StudyInputPrimitive> for StudyInputArg {
    fn from(value: StudyInputPrimitive) -> StudyInputArg {
        match value {
            StudyInputPrimitive::Number(value) => StudyInputArg::Number(value),
            StudyInputPrimitive::String(value) => StudyInputArg::String(value),
            StudyInputPrimitive::Bool(value) => StudyInputArg::Bool(value),
        }
    }
}

impl From<&StudyInputPrimitive> for StudyInputArg {
    fn from(value: &StudyInputPrimitive) -> StudyInputArg {
        value.clone().into()
    }
}

impl From<serde_json::Value> for StudyInputArg {
    fn from(value: serde_json::Value) -> StudyInputArg {
        match value {
            serde_json::Value::Null => StudyInputArg::Null,
            serde_json::Value::Bool(value) => StudyInputArg::Bool(value),
            serde_json::Value::Number(value) => StudyInputArg::Number(value.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(value) => StudyInputArg::String(value),
            other => StudyInputArg::Json(other),
        }
    }
}

/// Caller values keyed by input id (or a TradingView `in_N` position).
pub type StudyInputArgs = InputMap<StudyInputArg>;

/// Primitive values as caller values.
pub fn input_args(values: &StudyInputValues) -> StudyInputArgs {
    values.iter().map(|(k, v)| (k, StudyInputArg::from(v))).collect()
}

// ── Errors ──────────────────────────────────────────────────────────────────

/// Why a study input was rejected:
/// - `invalid-schema`: a definition declares a malformed input (bad id,
///   type, default, bounds or options). Raised when the definition is
///   registered.
/// - `unknown-input`: createStudy()/load() passed an id the schema does not
///   declare.
/// - `invalid-value`: a value has the wrong type or is not one of the
///   options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyInputErrorCode {
    InvalidSchema,
    UnknownInput,
    InvalidValue,
}

impl StudyInputErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyInputErrorCode::InvalidSchema => "invalid-schema",
            StudyInputErrorCode::UnknownInput => "unknown-input",
            StudyInputErrorCode::InvalidValue => "invalid-value",
        }
    }
}

/// Invalid study inputs; createStudy() rejects with it.
#[derive(Debug, Clone, PartialEq)]
pub struct StudyInputError {
    pub code: StudyInputErrorCode,
    /// Study (definition) name.
    pub study: String,
    /// Offending input id, or None for schema-level problems.
    pub input: Option<String>,
    /// The full message: `[raze-charts] study "X" input "y": …`.
    pub message: String,
}

impl StudyInputError {
    pub fn new(code: StudyInputErrorCode, study: &str, input: Option<&str>, message: &str) -> StudyInputError {
        let at = input.map(|input| format!(" input \"{input}\"")).unwrap_or_default();
        StudyInputError {
            code,
            study: study.to_string(),
            input: input.map(str::to_string),
            message: format!("[raze-charts] study \"{study}\"{at}: {message}"),
        }
    }

    /// The error's `name`.
    pub fn name(&self) -> &'static str {
        "StudyInputError"
    }
}

impl fmt::Display for StudyInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StudyInputError {}

// ── Builders ────────────────────────────────────────────────────────────────

/// Presentation options shared by every builder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StudyInputOptions {
    /// Dialog label; defaults to the humanised input id.
    pub title: Option<String>,
    pub group: Option<String>,
    pub inline: Option<String>,
    pub tooltip: Option<String>,
    pub in_label: Option<bool>,
}

/// Bounds for numeric builders (and the presentation options).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StudyNumberInputOptions {
    pub title: Option<String>,
    pub group: Option<String>,
    pub inline: Option<String>,
    pub tooltip: Option<String>,
    pub in_label: Option<bool>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
}

fn describe(kind: StudyInputKind, value: StudyInputPrimitive, options: StudyInputOptions) -> StudyInput {
    StudyInput {
        title: options.title.unwrap_or_default(),
        default: value,
        group: options.group,
        inline: options.inline,
        tooltip: options.tooltip,
        in_label: options.in_label,
        kind,
    }
}

fn numeric(kind: StudyInputKind, value: f64, options: StudyNumberInputOptions) -> StudyInput {
    let presentation = StudyInputOptions {
        title: options.title,
        group: options.group,
        inline: options.inline,
        tooltip: options.tooltip,
        in_label: options.in_label,
    };
    describe(kind, StudyInputPrimitive::Number(value), presentation)
}

/// Whole-number input: `int(14., StudyNumberInputOptions { min: Some(1.), ..Default::default() })`.
pub fn int(value: f64, options: StudyNumberInputOptions) -> StudyInput {
    let kind = StudyInputKind::Int { min: options.min, max: options.max, step: options.step };
    numeric(kind, value, options)
}

/// Decimal input: `float(2., { min: 0.1, step: 0.1 })`.
pub fn float(value: f64, options: StudyNumberInputOptions) -> StudyInput {
    let kind = StudyInputKind::Float { min: options.min, max: options.max, step: options.step };
    numeric(kind, value, options)
}

/// Price level in the symbol's units.
pub fn price(value: f64, options: StudyNumberInputOptions) -> StudyInput {
    let kind = StudyInputKind::Price { min: options.min, max: options.max, step: options.step };
    numeric(kind, value, options)
}

/// Unix-seconds timestamp (anchored VWAP, anchored volume profile).
pub fn time(value: f64, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Time, StudyInputPrimitive::Number(value), options)
}

/// The TypeScript's default value is false.
pub fn bool(value: bool, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Bool, StudyInputPrimitive::Bool(value), options)
}

/// Price source: open, high, low, close, hl2, hlc3, ohlc4, hlcc4 or volume.
/// The TypeScript's default value is `close`.
pub fn source(value: StudySource, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Source, value.into(), options)
}

/// One of a fixed list: `select(vec!["sma".into(), "ema".into()], Some("ema"), …)`
/// or `{ value: "sma", title: "Simple" }` options
/// ([`StudySelectOption::titled`]). The default is the first option.
pub fn select(options: Vec<StudySelectOption>, value: Option<&str>, presentation: StudyInputOptions) -> StudyInput {
    let fallback = options.first().map(|option| option.value.clone()).unwrap_or_default();
    let default = value.map(str::to_string).unwrap_or(fallback);
    describe(StudyInputKind::Select { options }, StudyInputPrimitive::String(default), presentation)
}

pub fn color(value: &str, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Color, value.into(), options)
}

/// TradingView session string: `0930-1600`, `0930-1600:23456`, `0000-0000`
/// or `24x7` (the TypeScript's default).
pub fn session(value: &str, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Session, value.into(), options)
}

/// Symbol name (compare/spread studies). Empty means the chart symbol.
pub fn symbol(value: &str, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Symbol, value.into(), options)
}

/// Resolution string such as `60` or `1D`. Empty means the chart resolution.
pub fn resolution(value: &str, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Resolution, value.into(), options)
}

pub fn text(value: &str, options: StudyInputOptions) -> StudyInput {
    describe(StudyInputKind::Text, value.into(), options)
}

// ── Schema validation ───────────────────────────────────────────────────────

/// `/^[A-Za-z][A-Za-z0-9_]*$/`.
pub(crate) fn is_identifier(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `/^\d{4}-\d{4}(?::[1-7]+)?$/` for one session segment.
fn is_session_segment(segment: &str) -> bool {
    let (range, days) = match segment.split_once(':') {
        Some((range, days)) => (range, Some(days)),
        None => (segment, None),
    };
    let bytes = range.as_bytes();
    let range_ok = bytes.len() == 9
        && bytes[4] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..].iter().all(u8::is_ascii_digit);
    let days_ok = days.is_none_or(|days| !days.is_empty() && days.bytes().all(|b| (b'1'..=b'7').contains(&b)));
    range_ok && days_ok
}

/// `/^(?:24x7|\d{4}-\d{4}(?::[1-7]+)?(?:[,|]\d{4}-\d{4}(?::[1-7]+)?)*)$/`.
fn is_session(text: &str) -> bool {
    text == "24x7" || text.split([',', '|']).all(is_session_segment)
}

fn is_numeric_type(kind: StudyInputType) -> bool {
    matches!(kind, StudyInputType::Int | StudyInputType::Float | StudyInputType::Price | StudyInputType::Time)
}

fn is_text_type(kind: StudyInputType) -> bool {
    matches!(
        kind,
        StudyInputType::Color | StudyInputType::Session | StudyInputType::Symbol | StudyInputType::Resolution | StudyInputType::Text
    )
}

/// `fastLength` -> `Fast length`, `in_0` -> `In 0`.
pub fn humanize_input_id(id: &str) -> String {
    let spaced = id.replace('_', " ");
    let chars: Vec<char> = spaced.chars().collect();
    let mut split = String::with_capacity(spaced.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        split.push(c);
        // `([a-z0-9])([A-Z])` -> `$1 $2`
        if (c.is_ascii_lowercase() || c.is_ascii_digit()) && chars.get(i + 1).is_some_and(char::is_ascii_uppercase) {
            split.push(' ');
        }
    }
    let words = js::trim(&split).to_lowercase();
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Option values of a select input, in declaration order.
pub fn select_option_values(input: &StudyInput) -> Vec<String> {
    input.options().map(|options| options.iter().map(|option| option.value.clone()).collect()).unwrap_or_default()
}

/// Validate a schema and return a copy with every title filled in. A
/// malformed input is a StudyInputError (`invalid-schema`) naming the input
/// and the fix. (The TypeScript caches the result per schema object; a Rust
/// schema is a value, so this validates each call.)
///
/// Checks the TypeScript makes that Rust types make unrepresentable: a
/// descriptor that is not an object, an unknown `type`, a non-string title
/// and non-string select options.
pub fn normalize_input_schema(schema: &StudyInputSchema, study: &str) -> Result<StudyInputSchema, StudyInputError> {
    let mut out = StudyInputSchema::new();
    for (id, input) in schema.iter() {
        let fail = |message: String| Err(StudyInputError::new(StudyInputErrorCode::InvalidSchema, study, Some(id), &message));
        if !is_identifier(id) {
            return fail("ids must match [A-Za-z][A-Za-z0-9_]* because they are stored in saved layouts".to_string());
        }
        debug_assert!(STUDY_INPUT_TYPES.contains(&input.input_type()));
        if let Some((min, max, step)) = input.bounds() {
            if min.is_some_and(|min| !min.is_finite()) {
                return fail("min must be a finite number".to_string());
            }
            if max.is_some_and(|max| !max.is_finite()) {
                return fail("max must be a finite number".to_string());
            }
            if let (Some(min), Some(max)) = (min, max) {
                if min > max {
                    return fail(format!(
                        "min ({}) is greater than max ({})",
                        js::number_string(min),
                        js::number_string(max)
                    ));
                }
            }
            if step.is_some_and(|step| !(step.is_finite() && step > 0.)) {
                return fail("step must be a positive number".to_string());
            }
        }
        if let StudyInputKind::Select { options } = &input.kind {
            if options.is_empty() {
                return fail("select inputs need a non-empty options list of strings or { value, title } objects".to_string());
            }
            let values = select_option_values(input);
            let unique: std::collections::HashSet<&String> = values.iter().collect();
            if unique.len() != values.len() {
                return fail("select option values must be unique".to_string());
            }
        }
        let mut descriptor = input.clone();
        if descriptor.title.is_empty() {
            descriptor.title = humanize_input_id(id);
        }
        let checked = checked_default(&descriptor, study, id)?;
        if let (StudyInputPrimitive::Number(checked), Some((min, max, _))) = (&checked, input.bounds()) {
            if min.is_some_and(|min| *checked < min) || max.is_some_and(|max| *checked > max) {
                return fail(format!(
                    "default {} is outside [{}, {}]",
                    js::number_string(*checked),
                    min.map_or("-∞".to_string(), js::number_string),
                    max.map_or("∞".to_string(), js::number_string)
                ));
            }
        }
        out.insert(id, descriptor);
    }
    Ok(out)
}

// ── Value resolution ────────────────────────────────────────────────────────

/// `JSON.stringify(primitive)`.
fn json_primitive(value: &StudyInputPrimitive) -> String {
    match value {
        StudyInputPrimitive::Number(value) => js::json_number(*value),
        StudyInputPrimitive::String(value) => js::json_string(value),
        StudyInputPrimitive::Bool(value) => value.to_string(),
    }
}

/// A descriptor's default, which must already be a valid value of its type
/// (never coerced or clamped).
fn checked_default(input: &StudyInput, study: &str, id: &str) -> Result<StudyInputPrimitive, StudyInputError> {
    let value = coerce(input, &StudyInputArg::from(&input.default), study, id).ok();
    match value {
        Some(value) if value == input.default => Ok(value),
        _ => Err(StudyInputError::new(
            StudyInputErrorCode::InvalidSchema,
            study,
            Some(id),
            &format!("default {} is not a valid {} value", json_primitive(&input.default), input.input_type()),
        )),
    }
}

/// A short rendering of a caller value for error messages.
pub fn describe_input_value(value: &StudyInputArg) -> String {
    let json = match value {
        StudyInputArg::Null => "null".to_string(),
        StudyInputArg::Bool(value) => value.to_string(),
        StudyInputArg::Number(value) => js::json_number(*value),
        StudyInputArg::String(value) => js::json_string(value),
        StudyInputArg::Json(value) => serde_json::to_string(value).unwrap_or_else(|_| "an object".to_string()),
    };
    if json.chars().count() > 60 {
        format!("{}...", json.chars().take(57).collect::<String>())
    } else {
        json
    }
}

/// Coerce one value to the input's type without clamping; `invalid-value`.
fn coerce(input: &StudyInput, value: &StudyInputArg, study: &str, id: &str) -> Result<StudyInputPrimitive, StudyInputError> {
    let reject = |expected: &str| {
        Err(StudyInputError::new(
            StudyInputErrorCode::InvalidValue,
            study,
            Some(id),
            &format!("expected {expected}, got {}", describe_input_value(value)),
        ))
    };
    let kind = input.input_type();
    if is_numeric_type(kind) {
        let number = match value {
            StudyInputArg::Number(value) => *value,
            StudyInputArg::String(text) if !js::trim(text).is_empty() => js::parse_number(text),
            _ => f64::NAN,
        };
        if !number.is_finite() {
            return reject(if kind == StudyInputType::Time { "Unix seconds" } else { "a finite number" });
        }
        return Ok(StudyInputPrimitive::Number(if kind == StudyInputType::Int { js::round(number) } else { number }));
    }
    match &input.kind {
        StudyInputKind::Bool => match value {
            StudyInputArg::Bool(value) => Ok(StudyInputPrimitive::Bool(*value)),
            StudyInputArg::String(text) if text == "true" || text == "false" => Ok(StudyInputPrimitive::Bool(text == "true")),
            _ => reject("true or false"),
        },
        StudyInputKind::Source => {
            let key = match value {
                StudyInputArg::String(text) => js::trim(text).to_lowercase(),
                _ => String::new(),
            };
            match StudySource::parse(&key) {
                Some(source) => Ok(source.into()),
                None => {
                    let names: Vec<&str> = STUDY_SOURCES.iter().map(|source| source.as_str()).collect();
                    reject(&format!("one of {}", names.join(", ")))
                }
            }
        }
        StudyInputKind::Select { .. } => {
            let options = select_option_values(input);
            match value {
                StudyInputArg::String(text) if options.contains(text) => Ok(StudyInputPrimitive::String(text.clone())),
                _ => reject(&format!("one of {}", options.join(", "))),
            }
        }
        _ => {
            if !is_text_type(kind) {
                return reject("a supported input type");
            }
            let text_value = match value {
                StudyInputArg::Number(number) if number.is_finite() && kind != StudyInputType::Color => js::number_string(*number),
                StudyInputArg::String(text) => text.clone(),
                _ => return reject("a string"),
            };
            if kind == StudyInputType::Color && js::trim(&text_value).is_empty() {
                return reject("a CSS colour");
            }
            if kind == StudyInputType::Session && !is_session(js::trim(&text_value)) {
                return reject("a session such as 0930-1600, 0930-1600:23456 or 24x7");
            }
            Ok(StudyInputPrimitive::String(if kind == StudyInputType::Session {
                js::trim(&text_value).to_string()
            } else {
                text_value
            }))
        }
    }
}

/// A value that was clamped into range while resolving inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct StudyInputClamp {
    pub id: String,
    pub value: f64,
    pub clamped: f64,
}

#[derive(Default)]
pub struct ResolveInputsOptions<'a> {
    /// Called for each out-of-range number that was clamped.
    pub on_clamp: Option<&'a mut dyn FnMut(StudyInputClamp)>,
    /// Lenient resolution, for restoring saved state whose schema may have
    /// evolved. When set, an unknown id is skipped and an invalid value keeps
    /// the input's default; each `unknown-input`/`invalid-value` error is
    /// passed here instead of being returned. Malformed schemas still fail.
    pub on_invalid: Option<&'a mut dyn FnMut(StudyInputError)>,
}

/// `/^in_(\d+)$/`: the position of a TradingView positional id.
pub(crate) fn positional_index(key: &str) -> Option<usize> {
    let digits = key.strip_prefix("in_")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits.parse().unwrap_or(usize::MAX))
}

/// Resolve caller values against a (normalized) schema: defaults for missing
/// inputs, coercion, rounding and clamping. TradingView positional ids
/// (`in_0`, `in_1`, …) map onto the schema's inputs in declaration order
/// when the schema does not declare them itself.
pub fn resolve_study_inputs(
    schema: &StudyInputSchema,
    values: Option<&StudyInputArgs>,
    study: &str,
    mut options: ResolveInputsOptions<'_>,
) -> Result<StudyInputValues, StudyInputError> {
    let ids: Vec<&str> = schema.keys().collect();
    let mut out = StudyInputValues::new();
    // Defaults are checked here too, so a hand-written v1 schema is validated
    // the first time it is used even though it never went through
    // define_indicator().
    for (id, input) in schema.iter() {
        out.insert(id, checked_default(input, study, id)?);
    }
    let mut resolve_one = |key: &str, value: &StudyInputArg, out: &mut StudyInputValues| -> Result<(), StudyInputError> {
        let mut id = key;
        if !schema.contains_key(id) {
            let mapped = positional_index(key).and_then(|index| ids.get(index).copied());
            let Some(mapped) = mapped else {
                let message = if ids.is_empty() {
                    "this study declares no inputs".to_string()
                } else {
                    format!("unknown input. Supported inputs: {}", ids.join(", "))
                };
                return Err(StudyInputError::new(StudyInputErrorCode::UnknownInput, study, Some(key), &message));
            };
            id = mapped;
        }
        let Some(input) = schema.get(id) else { return Ok(()) };
        let mut next = coerce(input, value, study, id)?;
        if let (StudyInputPrimitive::Number(number), Some((min, max, _))) = (&next, input.bounds()) {
            let number = *number;
            let clamped = max.unwrap_or(f64::INFINITY).min(min.unwrap_or(f64::NEG_INFINITY).max(number));
            if clamped != number {
                if let Some(on_clamp) = options.on_clamp.as_mut() {
                    on_clamp(StudyInputClamp { id: id.to_string(), value: number, clamped });
                }
                next = StudyInputPrimitive::Number(clamped);
            }
        }
        out.insert(id, next);
        Ok(())
    };
    if let Some(values) = values {
        for (key, value) in values.iter() {
            if *value == StudyInputArg::Null {
                continue;
            }
            match resolve_one(key, value, &mut out) {
                Ok(()) => {}
                Err(error) if error.code != StudyInputErrorCode::InvalidSchema && options.on_invalid.is_some() => {
                    if let Some(on_invalid) = options.on_invalid.as_mut() {
                        on_invalid(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(out)
}

/// Map TradingView's legacy positional array (`createStudy("EMA", false,
/// false, [30])`) onto the schema's input ids in declaration order.
/// `unknown-input` when the array is longer than the schema.
pub fn positional_study_inputs(schema: &StudyInputSchema, values: &[StudyInputArg], study: &str) -> Result<StudyInputArgs, StudyInputError> {
    let ids: Vec<&str> = schema.keys().collect();
    if values.len() > ids.len() {
        let declared = if ids.is_empty() { String::new() } else { format!(" ({})", ids.join(", ")) };
        return Err(StudyInputError::new(
            StudyInputErrorCode::UnknownInput,
            study,
            None,
            &format!("received {} positional inputs but the study declares {}{declared}", values.len(), ids.len()),
        ));
    }
    Ok(ids.into_iter().zip(values.iter().cloned()).collect())
}

// ── Form model ──────────────────────────────────────────────────────────────

/// Which control renders an input in a settings form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyInputControl {
    Number,
    Checkbox,
    Select,
    Color,
    Text,
    Datetime,
}

impl StudyInputControl {
    pub fn as_str(self) -> &'static str {
        match self {
            StudyInputControl::Number => "number",
            StudyInputControl::Checkbox => "checkbox",
            StudyInputControl::Select => "select",
            StudyInputControl::Color => "color",
            StudyInputControl::Text => "text",
            StudyInputControl::Datetime => "datetime",
        }
    }
}

/// One option of a select or source field.
#[derive(Debug, Clone, PartialEq)]
pub struct StudyInputFieldOption {
    pub value: String,
    pub title: String,
}

/// One settings-form row, derived from the schema and current values.
#[derive(Debug, Clone, PartialEq)]
pub struct StudyInputField {
    pub id: String,
    pub input_type: StudyInputType,
    pub control: StudyInputControl,
    pub title: String,
    pub value: StudyInputPrimitive,
    pub default: StudyInputPrimitive,
    pub group: Option<String>,
    pub inline: Option<String>,
    pub tooltip: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// Decimal places to show: 0 for int, derived from `step` otherwise.
    pub precision: Option<u32>,
    /// Select/source options.
    pub options: Option<Vec<StudyInputFieldOption>>,
}

/// `CONTROL_BY_TYPE`.
pub fn control_by_type(kind: StudyInputType) -> StudyInputControl {
    match kind {
        StudyInputType::Int | StudyInputType::Float | StudyInputType::Price => StudyInputControl::Number,
        StudyInputType::Time => StudyInputControl::Datetime,
        StudyInputType::Bool => StudyInputControl::Checkbox,
        StudyInputType::Source | StudyInputType::Select => StudyInputControl::Select,
        StudyInputType::Color => StudyInputControl::Color,
        StudyInputType::Session | StudyInputType::Symbol | StudyInputType::Resolution | StudyInputType::Text => StudyInputControl::Text,
    }
}

/// Decimals a step shows: `/(?:\.(\d+))?(?:e-(\d+))?$/` on `String(step)`,
/// the fraction's length or the negative exponent, whichever is larger.
fn decimals(step: Option<f64>) -> u32 {
    let Some(step) = step else { return 2 };
    let text = js::number_string(step);
    let (mantissa, exponent) = match text.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (text.as_str(), None),
    };
    match exponent {
        // `e+21` cannot follow the fraction: only the empty match at the end.
        Some(exponent) if !exponent.starts_with('-') => 0,
        _ => {
            let fraction = mantissa.split_once('.').map_or(0, |(_, fraction)| fraction.len() as u32);
            let negative = exponent.and_then(|exponent| exponent[1..].parse::<u32>().ok()).unwrap_or(0);
            fraction.max(negative)
        }
    }
}

/// The settings-form model for a schema: one field per input in declaration
/// order, with its control, bounds, options and the current value. Values
/// not given fall back to the defaults.
pub fn study_input_fields(schema: &StudyInputSchema, values: Option<&StudyInputArgs>, study: &str) -> Result<Vec<StudyInputField>, StudyInputError> {
    let normalized = normalize_input_schema(schema, study)?;
    let resolved = resolve_study_inputs(&normalized, values, study, ResolveInputsOptions::default())?;
    Ok(normalized
        .iter()
        .map(|(id, input)| {
            let kind = input.input_type();
            let mut field = StudyInputField {
                id: id.to_string(),
                input_type: kind,
                control: control_by_type(kind),
                title: input.title.clone(),
                value: resolved.get(id).cloned().unwrap_or_else(|| input.default.clone()),
                default: input.default.clone(),
                group: input.group.clone(),
                inline: input.inline.clone(),
                tooltip: input.tooltip.clone(),
                min: None,
                max: None,
                step: None,
                precision: None,
                options: None,
            };
            if let Some((min, max, step)) = input.bounds() {
                field.min = min;
                field.max = max;
                field.step = step.or((kind == StudyInputType::Int).then_some(1.));
                field.precision = Some(if kind == StudyInputType::Int { 0 } else { decimals(step) });
            }
            if kind == StudyInputType::Source {
                field.options = Some(
                    STUDY_SOURCES
                        .iter()
                        .map(|source| StudyInputFieldOption { value: source.as_str().to_string(), title: source.as_str().to_string() })
                        .collect(),
                );
            }
            if let Some(options) = input.options() {
                field.options = Some(
                    options
                        .iter()
                        .map(|option| StudyInputFieldOption {
                            value: option.value.clone(),
                            title: option.title.clone().unwrap_or_else(|| option.value.clone()),
                        })
                        .collect(),
                );
            }
            field
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(min: Option<f64>, max: Option<f64>, step: Option<f64>) -> StudyNumberInputOptions {
        StudyNumberInputOptions { min, max, step, ..Default::default() }
    }

    fn args(entries: &[(&str, StudyInputArg)]) -> StudyInputArgs {
        entries.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    /// The tests/study-inputs-form.mjs schema: every input type.
    fn form_schema() -> StudyInputSchema {
        let grouped = |group: &str, inline: Option<&str>| StudyNumberInputOptions {
            group: Some(group.into()),
            inline: inline.map(str::to_string),
            ..Default::default()
        };
        let mut length_options = numbers(Some(1.), Some(200.), None);
        length_options.tooltip = Some("Bars in the window".into());
        let mut mult_options = grouped("Bands", Some("bands"));
        mult_options.min = Some(0.5);
        mult_options.max = Some(5.);
        mult_options.step = Some(0.1);
        [
            ("length", int(14., length_options)),
            ("mult", float(2., mult_options)),
            ("offset", price(0., grouped("Bands", Some("bands")))),
            ("src", source(StudySource::Close, StudyInputOptions { group: Some("Bands".into()), ..Default::default() })),
            ("showSignal", bool(true, StudyInputOptions { title: Some("Show signal line".into()), ..Default::default() })),
            (
                "mode",
                select(vec![StudySelectOption::titled("sma", "Simple"), StudySelectOption::titled("ema", "Exponential")], Some("ema"), Default::default()),
            ),
            ("lineColor", color("#2962ff", Default::default())),
            ("namedColor", color("tomato", Default::default())),
            ("hours", session("0930-1600", Default::default())),
            ("anchor", time(1_700_000_000., Default::default())),
            ("compareTo", symbol("SPY", Default::default())),
            ("timeframe", resolution("1D", Default::default())),
            ("note", text("", Default::default())),
        ]
        .into_iter()
        .collect()
    }

    // tests/study-inputs-form.mjs: the input resolution and validation the
    // form runs (the DOM checks are the host's).
    #[test]
    fn form_model_resolves_through_the_store_rules() {
        let schema = form_schema();
        let types: Vec<StudyInputType> = schema.values().map(StudyInput::input_type).collect();
        assert!(STUDY_INPUT_TYPES.iter().all(|kind| types.contains(kind)), "the fixture covers every input type");

        let values = args(&[("length", 20.into()), ("mode", "sma".into())]);
        let fields = study_input_fields(&schema, Some(&values), "Form probe").unwrap();
        let field = |id: &str| fields.iter().find(|field| field.id == id).unwrap().clone();
        let length = field("length");
        assert!(length.control == StudyInputControl::Number && length.min == Some(1.) && length.max == Some(200.), "int inputs are bounded");
        assert_eq!((length.value.clone(), length.step, length.precision), (StudyInputPrimitive::Number(20.), Some(1.), Some(0)), "current values are shown");
        assert_eq!(field("mult").precision, Some(1), "float precision follows the step (2 shows as 2.0)");
        let show = field("showSignal");
        assert!(show.control == StudyInputControl::Checkbox && show.title == "Show signal line", "bool inputs are checkboxes with their title");
        assert_eq!(field("src").options.unwrap().len(), 9, "source inputs list every source");
        let mode = field("mode");
        assert_eq!(mode.value, StudyInputPrimitive::String("sma".into()));
        assert_eq!(mode.options.unwrap().iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["Simple", "Exponential"], "select inputs use option titles");
        assert_eq!(field("namedColor").value, StudyInputPrimitive::String("tomato".into()), "named colours stay editable as text");
        assert_eq!(field("anchor").control, StudyInputControl::Datetime, "time inputs edit Unix seconds");
        assert_eq!(field("note").control, StudyInputControl::Text, "text-like inputs use text fields");
        assert_eq!(length.title, "Length", "titles default to the humanised id");
        assert_eq!(length.tooltip.as_deref(), Some("Bars in the window"));
        let mult = field("mult");
        assert!(mult.group.as_deref() == Some("Bands") && mult.inline.as_deref() == Some("bands"), "groups and inline rows travel on the field");
        assert_eq!(field("offset").precision, Some(2), "a price without a step shows two decimals");

        // Edits resolve through the store rules.
        let normalized = normalize_input_schema(&schema, "Form probe").unwrap();
        let mut clamps = Vec::new();
        let mut on_clamp = |clamp: StudyInputClamp| clamps.push(clamp);
        let edited = resolve_study_inputs(
            &normalized,
            Some(&args(&[("length", "500".into())])),
            "Form probe",
            ResolveInputsOptions { on_clamp: Some(&mut on_clamp), on_invalid: None },
        )
        .unwrap();
        assert_eq!(edited.get("length"), Some(&StudyInputPrimitive::Number(200.)), "out-of-range numbers clamp to max");
        assert_eq!(clamps, [StudyInputClamp { id: "length".into(), value: 500., clamped: 200. }]);
        let resolve = |entries: &[(&str, StudyInputArg)]| resolve_study_inputs(&normalized, Some(&args(entries)), "Form probe", ResolveInputsOptions::default());
        assert_eq!(resolve(&[("showSignal", false.into())]).unwrap().get("showSignal"), Some(&StudyInputPrimitive::Bool(false)), "checkboxes commit booleans");
        assert_eq!(resolve(&[("anchor", 1_704_164_640.into())]).unwrap().get("anchor"), Some(&StudyInputPrimitive::Number(1_704_164_640.)), "date-times commit as Unix seconds");
        let error = resolve(&[("hours", "9:30 to 4".into())]).unwrap_err();
        assert!(error.message.contains("input \"hours\"") && error.message.contains("0930-1600"), "the error explains the accepted format: {}", error.message);
        let error = resolve(&[("namedColor", "   ".into())]).unwrap_err();
        assert!(error.message.contains("input \"namedColor\""), "{}", error.message);
        assert_eq!(resolve(&[("hours", "0800-1700:23456".into())]).unwrap().get("hours"), Some(&StudyInputPrimitive::String("0800-1700:23456".into())));
        // reset(): the defaults.
        let defaults = resolve(&[]).unwrap();
        assert_eq!(defaults.get("length"), Some(&StudyInputPrimitive::Number(14.)));
        assert_eq!(defaults.get("showSignal"), Some(&StudyInputPrimitive::Bool(true)));

        let broken: StudyInputSchema = [("n", int(0., numbers(Some(1.), None, None)))].into_iter().collect();
        assert_eq!(study_input_fields(&broken, None, "Broken").unwrap_err().code, StudyInputErrorCode::InvalidSchema, "invalid schemas are rejected before rendering");
    }

    #[test]
    fn coercion_rules() {
        let schema: StudyInputSchema = [
            ("n", int(3., Default::default())),
            ("t", time(1_700_000_000., Default::default())),
            ("r", resolution("1D", Default::default())),
            ("c", color("#fff", Default::default())),
            ("s", session("24x7", Default::default())),
        ]
        .into_iter()
        .collect();
        let resolve = |entries: &[(&str, StudyInputArg)]| resolve_study_inputs(&schema, Some(&args(entries)), "Probe", ResolveInputsOptions::default());
        let resolved = resolve(&[("n", "21.5".into()), ("t", "1700000100".into()), ("r", 60.into()), ("s", " 24x7 ".into()), ("c", StudyInputArg::Null)]).unwrap();
        assert_eq!(resolved.get("n"), Some(&StudyInputPrimitive::Number(22.)), "int values round half up");
        assert_eq!(resolved.get("t"), Some(&StudyInputPrimitive::Number(1_700_000_100.)), "time accepts numeric strings");
        assert_eq!(resolved.get("r"), Some(&StudyInputPrimitive::String("60".into())), "text-like inputs accept numbers");
        assert_eq!(resolved.get("s"), Some(&StudyInputPrimitive::String("24x7".into())), "sessions trim");
        assert_eq!(resolved.get("c"), Some(&StudyInputPrimitive::String("#fff".into())), "null takes the default");
        let error = resolve(&[("c", 0xff0000.into())]).unwrap_err();
        assert!(error.code == StudyInputErrorCode::InvalidValue && error.message.contains("expected a string, got 16711680"), "{}", error.message);
        let error = resolve(&[("t", f64::NAN.into())]).unwrap_err();
        assert!(error.message.ends_with("expected Unix seconds, got null"), "{}", error.message);
        let error = resolve(&[("n", StudyInputArg::Json(serde_json::json!([1])))]).unwrap_err();
        assert!(error.message.ends_with("expected a finite number, got [1]"), "{}", error.message);
        let long = "x".repeat(80);
        assert_eq!(describe_input_value(&StudyInputArg::String(long)).chars().count(), 60, "long values are cut to 57 characters and an ellipsis");

        // in_N ids and the lenient mode.
        assert_eq!(resolve(&[("in_1", 5.into())]).unwrap().get("t"), Some(&StudyInputPrimitive::Number(5.)));
        let mut errors = Vec::new();
        let mut on_invalid = |error: StudyInputError| errors.push(error);
        let lenient = resolve_study_inputs(
            &schema,
            Some(&args(&[("bogus", 1.into()), ("n", "x".into())])),
            "Probe",
            ResolveInputsOptions { on_clamp: None, on_invalid: Some(&mut on_invalid) },
        )
        .unwrap();
        assert_eq!(lenient.get("n"), Some(&StudyInputPrimitive::Number(3.)), "an invalid value keeps the default");
        assert_eq!(errors.iter().map(|e| e.code).collect::<Vec<_>>(), [StudyInputErrorCode::UnknownInput, StudyInputErrorCode::InvalidValue]);

        // Positional arrays.
        let positional = positional_study_inputs(&schema, &[20.into(), "1".into()], "Probe").unwrap();
        assert_eq!(positional.keys().collect::<Vec<_>>(), ["n", "t"], "positional values map in declaration order");
        let error = positional_study_inputs(&schema, &vec![StudyInputArg::Null; 6], "Probe").unwrap_err();
        assert!(error.message.contains("received 6 positional inputs but the study declares 5 (n, t, r, c, s)"), "{}", error.message);
        assert_eq!(humanize_input_id("fastLength"), "Fast length");
        assert_eq!(humanize_input_id("in_0"), "In 0");
        assert_eq!(humanize_input_id("showSignal"), "Show signal");
    }
}
