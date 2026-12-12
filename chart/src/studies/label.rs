//! Port of raze-charts `src/studies/label.ts`.
//!
//! Study labels shared by the legend, the objects tree and the indicators
//! menu.
//!
//! A label is the definition's short title followed by the inputs that
//! change what the study plots, TradingView-style: "EMA 9", "BB 20 2",
//! "MACD 12 26 9", "VWAP". It is built from the definition, never from the
//! store's length fallback, so a study without a length input shows no
//! number.
//!
//! Precedence for one definition:
//!   1. `format_label(inputs)` when the definition provides it;
//!   2. the v2 input schema (`inputs`), honouring each input's `in_label`;
//!   3. a built-in's declared inputs (registry.rs), read through the same
//!      resolution compute() uses, so aliases, `in_N` ids and the `length`
//!      shorthand (MACD's slow length) label exactly what is plotted;
//!   4. the v1 shorthand: every numeric `defaults` entry, in declaration
//!      order, but only when `compute` reads its inputs argument at all.
//!
//! The TypeScript typed its arguments structurally (`StudyLabelDefinition`,
//! `StudyLabelInstance`) so a v2 `IndicatorDefinition` fit too; here they
//! are a [`StudyDefinition`] (a define_indicator() handle carries the v2
//! schema and label) and a [`StudyLabelInstance`] view. The array form of
//! `inputs` (descriptors carrying their `id`) is not ported: a Rust schema
//! is always keyed.

use crate::studies::console::warn_once_by;
use crate::studies::js;
use crate::studies::registry::{builtin_input_schema, resolve_builtin_inputs};
use crate::studies::study_store::StudyInstance;
use crate::studies::types::{StudyDefinition, StudyInput, StudyInputKind, StudyInputPrimitive, StudyInputSchema, StudyInputValues};

/// A live study instance as the label builder reads it (StudyStore's
/// StudyInstance converts with `From`).
#[derive(Debug, Clone, Copy)]
pub struct StudyLabelInstance<'a> {
    pub def: &'a StudyDefinition,
    pub length: Option<f64>,
    pub inputs: Option<&'a StudyInputValues>,
}

impl<'a> From<&'a StudyInstance> for StudyLabelInstance<'a> {
    fn from(study: &'a StudyInstance) -> StudyLabelInstance<'a> {
        StudyLabelInstance { def: &study.def, length: Some(study.length), inputs: Some(&study.inputs) }
    }
}

/// Compact, locale-independent input token: 20, 2, 0.5, 1.25.
pub fn format_label_token(value: &StudyInputPrimitive) -> Option<String> {
    match value {
        StudyInputPrimitive::Number(value) => {
            if !value.is_finite() {
                return None;
            }
            Some(if value.fract() == 0. {
                js::number_string(*value)
            } else {
                js::number_string(js::to_precision_number(*value, 6))
            })
        }
        StudyInputPrimitive::String(value) => {
            let trimmed = js::trim(value);
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        StudyInputPrimitive::Bool(value) => Some(if *value { "on" } else { "off" }.to_string()),
    }
}

/// The title a label starts with: `short_title`, else the canonical name.
pub fn study_short_title(def: &StudyDefinition) -> String {
    let short = def.short_title.as_deref().map(js::trim).unwrap_or("");
    if short.is_empty() {
        def.name.clone()
    } else {
        short.to_string()
    }
}

fn option_title(input: &StudyInput, value: &StudyInputPrimitive) -> StudyInputPrimitive {
    if let (StudyInputKind::Select { options }, StudyInputPrimitive::String(value)) = (&input.kind, value) {
        for option in options {
            if let Some(title) = option.title.as_ref().filter(|_| option.value == *value) {
                return StudyInputPrimitive::String(title.clone());
            }
        }
    }
    value.clone()
}

/// Whether an input appears in the label when `in_label` is not set.
fn in_label_by_default(input: &StudyInput, value: &StudyInputPrimitive) -> bool {
    match input.kind {
        StudyInputKind::Int { .. } | StudyInputKind::Float { .. } | StudyInputKind::Price { .. } => true,
        // A source is noise while it is the default ("EMA 9"); a changed one
        // matters ("EMA 9 hl2").
        StudyInputKind::Source => *value != input.default,
        _ => false,
    }
}

fn schema_tokens(inputs: &StudyInputSchema, values: &StudyInputValues) -> Vec<String> {
    let mut tokens = Vec::new();
    for (id, input) in inputs.iter() {
        let value = values.get(id).unwrap_or(&input.default);
        let shown = input.in_label.unwrap_or_else(|| in_label_by_default(input, value));
        if !shown {
            continue;
        }
        let shown_value = if matches!(input.kind, StudyInputKind::Select { .. }) { option_title(input, value) } else { value.clone() };
        if let Some(token) = format_label_token(&shown_value) {
            tokens.push(token);
        }
    }
    tokens
}

fn v1_tokens(def: &StudyDefinition, values: &StudyInputValues) -> Vec<String> {
    // `compute(bars)` cannot read any input, so none of them describe the
    // plot (the example HL2 study declares length 1 but ignores it).
    if def.ignores_inputs {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    for (key, fallback) in def.defaults.iter() {
        if key == "color" || !matches!(fallback, StudyInputPrimitive::Number(_)) {
            continue;
        }
        let value = match values.get(key) {
            Some(value @ (StudyInputPrimitive::Number(_) | StudyInputPrimitive::String(_))) => value,
            _ => fallback,
        };
        if let Some(token) = format_label_token(value) {
            tokens.push(token);
        }
    }
    tokens
}

/// Input tokens shown after the short title. `values` are the instance's
/// input values; anything missing falls back to the definition's defaults.
pub fn study_label_tokens(def: &StudyDefinition, values: &StudyInputValues) -> Vec<String> {
    if let Some(inputs) = &def.inputs {
        return schema_tokens(inputs, values);
    }
    if let Some(schema) = builtin_input_schema(def) {
        let effective = resolve_builtin_inputs(def, values).unwrap_or_else(|| values.clone());
        return schema_tokens(&schema, &effective);
    }
    v1_tokens(def, values)
}

/// Label for a definition with the given input values ("EMA 9", "BB 20 2",
/// "MACD 12 26 9", "VWAP"). `show_inputs: false` returns the short title
/// only (the TypeScript's default is true).
pub fn format_study_label(def: &StudyDefinition, values: &StudyInputValues, show_inputs: bool) -> String {
    let title = study_short_title(def);
    if !show_inputs {
        return title;
    }
    if let Some(format_label) = &def.format_label {
        let mut merged = definition_defaults(def);
        merged.extend(values.iter().map(|(k, v)| (k, v.clone())));
        let failure = match format_label(&merged) {
            Ok(custom) if !js::trim(&custom).is_empty() => return js::trim(&custom).to_string(),
            Ok(custom) => format!("TypeError: formatLabel returned {}, expected a non-empty string", js::json_string(&custom)),
            Err(error) => error,
        };
        warn_once_by(
            &format!("label:{:p}", def),
            format!("[raze-charts] study \"{}\" formatLabel failed; using the default label. {failure}", def.name),
        );
    }
    let mut parts = vec![title];
    parts.extend(study_label_tokens(def, values));
    parts.join(" ")
}

fn definition_defaults(def: &StudyDefinition) -> StudyInputValues {
    let mut out = StudyInputValues::new();
    for (key, value) in def.defaults.iter() {
        if key != "color" {
            out.insert(key, value.clone());
        }
    }
    if let Some(inputs) = &def.inputs {
        for (id, input) in inputs.iter() {
            out.insert(id, input.default.clone());
        }
    }
    out
}

/// Input values of a live instance: its stored inputs plus its length, but
/// the length only when the definition declares one (the store falls back
/// to 14 for every study, which must not leak into "VWAP").
pub fn study_instance_values(study: StudyLabelInstance<'_>) -> StudyInputValues {
    let mut values = study.inputs.cloned().unwrap_or_default();
    let declares_length = matches!(study.def.defaults.get("length"), Some(StudyInputPrimitive::Number(_)))
        || study.def.inputs.as_ref().is_some_and(|inputs| inputs.contains_key("length"));
    if let (true, Some(length), false) = (declares_length, study.length, values.contains_key("length")) {
        values.insert("length", length.into());
    }
    values
}

/// Label for a live study instance (legend rows, objects tree, removal
/// announcements).
pub fn study_instance_label(study: StudyLabelInstance<'_>, show_inputs: bool) -> String {
    format_study_label(study.def, &study_instance_values(study), show_inputs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studies::console::capture;
    use crate::studies::inputs::{bool, color, float, int, select, source, StudyInputOptions};
    use crate::studies::registry::builtin_studies;
    use crate::studies::types::{StudyComputeResult, StudyPane, StudySelectOption, StudySource};
    use std::rc::Rc;

    fn by_name(name: &str) -> Rc<StudyDefinition> {
        builtin_studies().into_iter().find(|def| def.name == name).unwrap()
    }

    fn values(entries: &[(&str, StudyInputPrimitive)]) -> StudyInputValues {
        entries.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    fn label(def: &StudyDefinition, entries: &[(&str, StudyInputPrimitive)]) -> String {
        format_study_label(def, &values(entries), true)
    }

    fn mom() -> StudyDefinition {
        let mut def = StudyDefinition::new("MOM", StudyPane::Pane, |bars, inputs, _| {
            let length = inputs.get("length").and_then(StudyInputPrimitive::as_f64);
            Ok(StudyComputeResult::Values(bars.iter().map(|_| length).collect()))
        });
        def.defaults = values(&[("length", 10.0.into()), ("color", "#fff".into()), ("smooth", 3.0.into())]);
        def
    }

    fn v2(mult_in_label: Option<bool>) -> StudyDefinition {
        let mut mult = float(1.5, Default::default());
        mult.title = "Multiplier".into();
        mult.in_label = mult_in_label;
        let mut mode = select(vec![StudySelectOption::titled("ema", "Exponential")], Some("ema"), StudyInputOptions::default());
        mode.in_label = Some(true);
        let mut def = StudyDefinition::new("Channel", StudyPane::Overlay, |_, _, _| Ok(StudyComputeResult::Values(Vec::new())));
        def.short_title = Some("CH".into());
        def.inputs = Some(
            [
                ("length", int(20., Default::default())),
                ("source", source(StudySource::Close, Default::default())),
                ("mult", mult),
                ("extend", bool(true, Default::default())),
                ("mode", mode),
                ("color", color("#fff", Default::default())),
            ]
            .into_iter()
            .collect(),
        );
        def
    }

    // tests/legend.mjs, "Labels".
    #[test]
    fn labels() {
        let n = |value: f64| StudyInputPrimitive::Number(value);
        let s = |value: &str| StudyInputPrimitive::from(value);
        assert_eq!(label(&by_name("EMA"), &[("length", n(9.))]), "EMA 9", "EMA label separates name and length");
        assert_eq!(label(&by_name("EMA"), &[]), "EMA 9", "EMA label falls back to its default length");
        assert_eq!(label(&by_name("RSI"), &[("length", n(14.))]), "RSI 14", "RSI label");
        assert_eq!(label(&by_name("VWAP"), &[("length", n(14.))]), "VWAP", "VWAP has no length input, so none is shown");
        assert_eq!(label(&by_name("Bollinger Bands"), &[("length", n(20.))]), "BB 20 2", "Bollinger uses its short title, length and multiplier");
        assert_eq!(label(&by_name("Bollinger Bands"), &[("length", n(30.)), ("mult", n(2.5))]), "BB 30 2.5", "Bollinger label follows a multiplier input");
        assert_eq!(label(&by_name("MACD"), &[("length", n(26.))]), "MACD 12 26 9", "MACD shows fast, slow and signal, not the unused length");
        assert_eq!(label(&by_name("MACD"), &[("fast", n(5.)), ("slow", n(35.)), ("signal", n(5.))]), "MACD 5 35 5", "MACD label follows named inputs");
        assert_eq!(label(&by_name("MACD"), &[("in_0", n(14.)), ("in_1", n(30.)), ("in_2", n(9.))]), "MACD 14 30 9", "MACD label accepts TradingView in_N ids");
        // Built-in labels read the same input resolution compute() uses.
        assert_eq!(label(&by_name("MACD"), &[("length", n(30.))]), "MACD 12 30 9", "the MACD length shorthand sets (and labels) the slow length");
        assert_eq!(label(&by_name("MACD"), &[("Fast Length", n(8.))]), "MACD 8 26 9", "MACD label follows TradingView input titles");
        assert_eq!(label(&by_name("EMA"), &[("length", n(9.)), ("src", s("hl2"))]), "EMA 9 hl2", "a changed source (by its src alias) joins the label");
        assert_eq!(label(&by_name("EMA"), &[("length", n(9.)), ("offset", n(3.))]), "EMA 9", "the offset input stays out of the label");
        assert_eq!(
            format_study_label(&by_name("Bollinger Bands"), &values(&[("length", n(20.))]), false),
            "BB",
            "showInputs: false keeps the short title"
        );

        let mut hl2 = StudyDefinition::new("HL2", StudyPane::Overlay, |bars, _, _| {
            Ok(StudyComputeResult::Values(bars.iter().map(|b| Some((b.high + b.low) / 2.)).collect()))
        });
        hl2.defaults = values(&[("length", n(1.)), ("color", s("#8ecae6"))]);
        hl2.ignores_inputs = true;
        assert_eq!(label(&hl2, &[("length", n(1.))]), "HL2", "a v1 study whose compute ignores inputs shows no input tokens");
        assert_eq!(label(&mom(), &[]), "MOM 10 3", "a v1 study lists its numeric defaults in declaration order");
        assert_eq!(label(&mom(), &[("length", n(14.))]), "MOM 14 3", "instance values override v1 defaults");
        let mut short = mom();
        short.short_title = Some("Mo".into());
        assert_eq!(label(&short, &[("length", n(5.))]), "Mo 5 3", "shortTitle replaces the name");
        let mut custom = mom();
        custom.format_label = Some(Box::new(|inputs| {
            let get = |key: &str| inputs.get(key).and_then(StudyInputPrimitive::as_f64).map(crate::studies::js::number_string).unwrap_or_default();
            Ok(format!("Momentum({}/{})", get("length"), get("smooth")))
        }));
        assert_eq!(label(&custom, &[("length", n(7.))]), "Momentum(7/3)", "formatLabel receives defaults merged with the instance inputs");

        let mut broken = mom();
        broken.format_label = Some(Box::new(|_| Err("Error: boom".to_string())));
        let (first, warnings) = capture(|| {
            let first = label(&broken, &[]);
            label(&broken, &[]);
            first
        });
        assert_eq!(first, "MOM 10 3", "a throwing formatLabel falls back to the default label");
        assert_eq!(warnings.len(), 1, "a failing formatLabel warns once per definition");
        assert!(warnings[0].contains("formatLabel"), "the warning names formatLabel");

        assert_eq!(label(&v2(None), &[]), "CH 20 1.5 Exponential", "v2 schema: numeric inputs by default, a default source hidden, select titles with inLabel");
        assert_eq!(
            label(&v2(None), &[("source", s("hl2")), ("length", n(50.))]),
            "CH 50 hl2 1.5 Exponential",
            "v2 schema: a non-default source appears in order"
        );
        assert_eq!(label(&v2(Some(false)), &[]), "CH 20 Exponential", "v2 schema: inLabel: false hides an input");
        assert_eq!(format_label_token(&n(0.1 + 0.2)).as_deref(), Some("0.3"), "float tokens are trimmed to six significant digits");

        let empty = StudyInputValues::new();
        let vwap = by_name("VWAP");
        let ema = by_name("EMA");
        assert_eq!(
            study_instance_label(StudyLabelInstance { def: &vwap, length: Some(14.), inputs: Some(&empty) }, true),
            "VWAP",
            "the store's length fallback never leaks into a label"
        );
        assert_eq!(
            study_instance_label(StudyLabelInstance { def: &ema, length: Some(21.), inputs: Some(&empty) }, true),
            "EMA 21",
            "instance label uses the stored length"
        );
    }
}
