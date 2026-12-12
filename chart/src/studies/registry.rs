//! Port of raze-charts `src/studies/registry.ts`.
//!
//! Study registry — the pluggable indicator catalogue. Built-ins
//! (EMA/SMA/RSI) and host-registered `raze.custom_studies` share the same
//! StudyDefinition shape, so every part of the chrome (createStudy,
//! Indicators panel, legend, sub-pane renderer) treats them identically.
//!
//! Name resolution is exact: createStudy() and load() accept a definition's
//! name or one of its aliases (case-insensitively), never a keyword
//! substring, so an unsupported TradingView study ("Double Exponential
//! Moving Average") fails loudly instead of drawing a different indicator.
//! Keywords only feed search_studies() for pickers.

use std::rc::Rc;

use crate::studies::calc::{bollinger, ema, macd, offset_series, rsi, sma, source_values, vwap, VwapAnchor, VwapOptions};
use crate::studies::console::{warn, warn_once};
use crate::studies::inputs::positional_index;
use crate::studies::js;
use crate::studies::types::{
    InputMap, StudyComputeContext, StudyComputeResult, StudyDefinition, StudyInput, StudyInputKind, StudyInputPrimitive,
    StudyInputSchema, StudyInputs, StudyPane, StudyPaneLevel, StudyRange, StudySelectOption, StudySeries, StudySeriesStyle,
    StudySource, STUDY_SOURCES,
};
use crate::types::Bar;

// ── Value formatting ────────────────────────────────────────────────────────

/// Format an oscillator value in price units without a symbol formatter:
/// two decimals from 1 upwards, otherwise enough decimals for `digits`
/// significant digits (up to 12), trailing zeros trimmed back to two
/// decimals. A MACD of -0.00000318 on a sub-cent token reads `-0.00000318`,
/// not `-0.0`. The TypeScript's default `digits` is 4.
pub fn format_study_value(value: f64, digits: i32) -> String {
    if !value.is_finite() {
        return js::number_string(value);
    }
    let abs = value.abs();
    if abs == 0. {
        return "0.00".to_string();
    }
    if abs >= 1. {
        return js::to_fixed(value, 2);
    }
    let decimals = 12.min(2.max(digits - 1 - abs.log10().floor() as i32)) as usize;
    let text = js::to_fixed(value, decimals);
    let trimmed = text.trim_end_matches('0');
    let Some(dot) = trimmed.find('.') else { return trimmed.to_string() };
    if trimmed.len() - dot > 2 {
        trimmed.to_string()
    } else {
        text[..dot + 3].to_string()
    }
}

// ── Built-in input declarations ─────────────────────────────────────────────

/// Effective input values of a built-in, keyed by input id.
pub type StudyInputValueMap = InputMap<StudyInputPrimitive>;

#[derive(Debug, Clone)]
pub struct BuiltinInputs {
    /// Declaration order is TradingView's `in_N` order. Besides its id, each
    /// input accepts its title ("Fast Length", `slowLength`,
    /// `signal_smoothing`) and the common spellings in INPUT_ALIASES.
    pub schema: StudyInputSchema,
    /// The input the store's `length` shorthand sets, if any.
    pub length_input: Option<&'static str>,
}

/// Keys every definition receives from the store or chrome; never "unknown".
const RESERVED_KEYS: &[&str] = &["length", "color"];

/// Pine/TradingView spellings of built-in input ids, by `spelling()`.
const INPUT_ALIASES: &[(&str, &str)] = &[("src", "source"), ("len", "length"), ("period", "length"), ("multiplier", "mult")];

/// Compare input keys without case, spaces or punctuation.
fn spelling(key: &str) -> String {
    key.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect()
}

fn plain_input(title: &str, default: StudyInputPrimitive, kind: StudyInputKind) -> StudyInput {
    StudyInput { title: title.to_string(), default, group: None, inline: None, tooltip: None, in_label: None, kind }
}

fn length_input(title: &str, value: f64) -> StudyInput {
    plain_input(title, value.into(), StudyInputKind::Int { min: Some(1.), max: None, step: None })
}

fn source_input(value: StudySource) -> StudyInput {
    plain_input("Source", value.into(), StudyInputKind::Source)
}

fn offset_input() -> StudyInput {
    let mut input = plain_input("Offset", 0.0.into(), StudyInputKind::Int { min: Some(-500.), max: Some(500.), step: None });
    input.in_label = Some(false);
    input
}

fn warn_input(study: &str, key: &str, problem: &str) {
    warn_once(format!("[raze-charts] {study} input \"{key}\" {problem}"));
}

/// `JSON.stringify(primitive)`.
fn json(value: &StudyInputPrimitive) -> String {
    match value {
        StudyInputPrimitive::Number(value) => js::json_number(*value),
        StudyInputPrimitive::String(value) => js::json_string(value),
        StudyInputPrimitive::Bool(value) => value.to_string(),
    }
}

/// A built-in's lenient coercion: invalid values warn and keep the default
/// (None), out-of-range numbers warn and clamp.
fn coerce(study: &str, key: &str, input: &StudyInput, raw: &StudyInputPrimitive) -> Option<StudyInputPrimitive> {
    let reject = |expected: &str| {
        warn_input(study, key, &format!("expects {expected}; got {}. Using {}.", json(raw), json(&input.default)));
        None
    };
    match &input.kind {
        StudyInputKind::Int { min, max, .. } | StudyInputKind::Float { min, max, .. } => {
            let value = match raw {
                StudyInputPrimitive::String(text) if !js::trim(text).is_empty() => js::parse_number(text),
                StudyInputPrimitive::Number(value) => *value,
                _ => f64::NAN,
            };
            if !value.is_finite() {
                return reject("a finite number");
            }
            let numeric = if matches!(input.kind, StudyInputKind::Int { .. }) { value.trunc() } else { value };
            let min = min.unwrap_or(f64::NEG_INFINITY);
            let max = max.unwrap_or(f64::INFINITY);
            if numeric < min || numeric > max {
                let clamped = max.min(min.max(numeric));
                let range = if max == f64::INFINITY {
                    format!("at least {}", js::number_string(min))
                } else {
                    format!("between {} and {}", js::number_string(min), js::number_string(max))
                };
                warn_input(
                    study,
                    key,
                    &format!("must be {range}; {} is clamped to {}.", js::number_string(value), js::number_string(clamped)),
                );
                return Some(clamped.into());
            }
            Some(numeric.into())
        }
        StudyInputKind::Source => {
            let value = match raw {
                StudyInputPrimitive::String(text) => js::trim(text).to_lowercase(),
                _ => String::new(),
            };
            match StudySource::parse(&value) {
                Some(source) => Some(source.into()),
                None => {
                    let names: Vec<&str> = STUDY_SOURCES.iter().map(|source| source.as_str()).collect();
                    reject(&format!("one of {}", names.join(", ")))
                }
            }
        }
        StudyInputKind::Select { options } => {
            let value = match raw {
                StudyInputPrimitive::String(text) => js::trim(text).to_lowercase(),
                _ => String::new(),
            };
            match options.iter().find(|option| option.value.to_lowercase() == value) {
                Some(option) => Some(StudyInputPrimitive::String(option.value.clone())),
                None => {
                    let names: Vec<&str> = options.iter().map(|option| option.value.as_str()).collect();
                    reject(&format!("one of {}", names.join(", ")))
                }
            }
        }
        _ => match raw {
            StudyInputPrimitive::String(_) => Some(raw.clone()),
            _ => reject("a string"),
        },
    }
}

/// Read a built-in's effective inputs from what createStudy()/the store
/// passed. Accepted keys: the input id, its title (`fastLength`, `Fast
/// Length`), the INPUT_ALIASES spellings (`src`, `multiplier`) and
/// TradingView's positional `in_0`…`in_N`. Precedence, lowest first:
/// defaults, the store's `length` shorthand, named keys, `in_N` keys.
/// Unknown keys and invalid values warn (once) instead of being ignored.
fn read_inputs(study: &str, inputs: &BuiltinInputs, raw: &StudyInputs) -> StudyInputValueMap {
    let schema = &inputs.schema;
    let ids: Vec<&str> = schema.keys().collect();
    let mut values = StudyInputValueMap::new();
    let mut names: InputMap<String> = InputMap::new();
    for (alias, id) in INPUT_ALIASES {
        if schema.contains_key(id) {
            names.insert(*alias, id.to_string());
        }
    }
    for (id, input) in schema.iter() {
        values.insert(id, input.default.clone());
        names.insert(spelling(&input.title), id.to_string());
        names.insert(spelling(id), id.to_string());
    }
    let apply = |values: &mut StudyInputValueMap, id: &str, key: &str, value: &StudyInputPrimitive| {
        if let Some(input) = schema.get(id) {
            if let Some(next) = coerce(study, key, input, value) {
                values.insert(id, next);
            }
        }
    };

    if let (Some(length_input), Some(length)) = (inputs.length_input, raw.get("length")) {
        apply(&mut values, length_input, "length", length);
    }
    let mut positional: Vec<(String, &str, &StudyInputPrimitive)> = Vec::new();
    for (key, value) in raw.iter() {
        if RESERVED_KEYS.contains(&key) {
            continue;
        }
        let position = positional_index(key);
        let id = match position {
            Some(index) => ids.get(index).map(|id| id.to_string()),
            None => names.get(&spelling(key)).cloned(),
        };
        let Some(id) = id else {
            let supported: Vec<String> = ids.iter().enumerate().map(|(index, name)| format!("{name} (in_{index})")).collect();
            warn_input(study, key, &format!("is not supported and is ignored. Supported inputs: {}.", supported.join(", ")));
            continue;
        };
        if position.is_some() {
            positional.push((id, key, value));
        } else {
            apply(&mut values, &id, key, value);
        }
    }
    for (id, key, value) in positional {
        apply(&mut values, &id, key, value);
    }
    values
}

type BuiltinCompute = Box<dyn Fn(&[Bar], &StudyInputValueMap, &StudyComputeContext<'_>) -> StudyComputeResult>;

/// Declare a built-in: attach its input table and wrap compute so it
/// receives the effective, validated inputs.
fn builtin(mut definition: StudyDefinition, inputs: BuiltinInputs, compute: BuiltinCompute) -> (StudyDefinition, BuiltinInputs) {
    let name = definition.name.clone();
    let table = inputs.clone();
    definition.compute = Box::new(move |bars, raw, ctx| Ok(compute(bars, &read_inputs(&name, &table, raw), ctx)));
    (definition, inputs)
}

thread_local! {
    /// The catalogue and each built-in's input table (the TypeScript's
    /// `BUILTIN_INPUTS` WeakMap). Definitions are `Rc`s, so the catalogue is
    /// per thread; every registry built on one thread shares the same
    /// definitions, which keeps them identical to themselves.
    static BUILTINS: Vec<(Rc<StudyDefinition>, BuiltinInputs)> = builtin_catalogue();
}

/// The built-in catalogue (the TypeScript's `BUILTIN_STUDIES`): EMA, SMA,
/// RSI, VWAP, Bollinger Bands, MACD.
pub fn builtin_studies() -> Vec<Rc<StudyDefinition>> {
    BUILTINS.with(|builtins| builtins.iter().map(|(def, _)| def.clone()).collect())
}

/// The declared input schema of a built-in definition (TradingView `in_N`
/// order), or None for a custom definition. Legend labels, settings dialogs
/// and positional createStudy() inputs read it.
pub fn builtin_input_schema(def: &StudyDefinition) -> Option<StudyInputSchema> {
    builtin_inputs(def).map(|inputs| inputs.schema)
}

/// The input table of a built-in definition.
pub fn builtin_inputs(def: &StudyDefinition) -> Option<BuiltinInputs> {
    BUILTINS.with(|builtins| {
        builtins.iter().find(|(candidate, _)| std::ptr::eq(&**candidate, def)).map(|(_, inputs)| inputs.clone())
    })
}

/// The inputs a built-in actually computes with, after defaults, aliases,
/// `in_N` ids and validation are applied; None for a custom definition.
pub fn resolve_builtin_inputs(def: &StudyDefinition, raw: &StudyInputs) -> Option<StudyInputValueMap> {
    builtin_inputs(def).map(|inputs| read_inputs(&def.name, &inputs, raw))
}

fn num(values: &StudyInputValueMap, id: &str) -> f64 {
    values.get(id).and_then(StudyInputPrimitive::as_f64).unwrap_or(f64::NAN)
}

fn src(values: &StudyInputValueMap, id: &str) -> StudySource {
    values.get(id).and_then(StudyInputPrimitive::as_source).unwrap_or_default()
}

fn defaults(entries: &[(&str, StudyInputPrimitive)]) -> StudyInputs {
    entries.iter().map(|(k, v)| (*k, v.clone())).collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn series(values: Vec<Option<f64>>, style: StudySeriesStyle, name: &str, color: Option<&str>) -> StudySeries {
    StudySeries {
        values,
        style: Some(style),
        name: Some(name.to_string()),
        color: color.map(str::to_string),
        ..StudySeries::default()
    }
}

// ── Built-in catalogue ──────────────────────────────────────────────────────

fn builtin_catalogue() -> Vec<(Rc<StudyDefinition>, BuiltinInputs)> {
    let pending = |_: &[Bar], _: &StudyInputs, _: &StudyComputeContext<'_>| Ok(StudyComputeResult::Values(Vec::new()));
    let schema = |entries: Vec<(&str, StudyInput)>| -> StudyInputSchema { entries.into_iter().collect() };
    let mut out = Vec::new();

    let mut ema_def = StudyDefinition::new("EMA", StudyPane::Overlay, pending);
    ema_def.aliases = strings(&["moving average exponential", "exponential moving average"]);
    ema_def.keywords = strings(&["exponential"]);
    ema_def.defaults = defaults(&[("length", 9.0.into()), ("color", "#f5a623".into())]);
    out.push(builtin(
        ema_def,
        BuiltinInputs {
            schema: schema(vec![("length", length_input("Length", 9.)), ("source", source_input(StudySource::Close)), ("offset", offset_input())]),
            length_input: Some("length"),
        },
        Box::new(|bars, v, _| {
            StudyComputeResult::Values(offset_series(ema(&source_values(bars, src(v, "source")), num(v, "length")), num(v, "offset")))
        }),
    ));

    let mut sma_def = StudyDefinition::new("SMA", StudyPane::Overlay, pending);
    sma_def.aliases = strings(&["ma", "moving average", "simple moving average"]);
    sma_def.keywords = strings(&["simple"]);
    sma_def.defaults = defaults(&[("length", 20.0.into()), ("color", "#2962ff".into())]);
    out.push(builtin(
        sma_def,
        BuiltinInputs {
            schema: schema(vec![("length", length_input("Length", 20.)), ("source", source_input(StudySource::Close)), ("offset", offset_input())]),
            length_input: Some("length"),
        },
        Box::new(|bars, v, _| {
            StudyComputeResult::Values(offset_series(sma(&source_values(bars, src(v, "source")), num(v, "length")), num(v, "offset")))
        }),
    ));

    let mut rsi_def = StudyDefinition::new("RSI", StudyPane::Pane, pending);
    rsi_def.aliases = strings(&["relative strength index"]);
    rsi_def.keywords = strings(&["oscillator", "momentum"]);
    rsi_def.defaults = defaults(&[("length", 14.0.into()), ("color", "#7E57C2".into())]);
    rsi_def.range = Some(StudyRange { min: 0., max: 100. });
    rsi_def.levels = vec![
        StudyPaneLevel { value: 30., dashed: false, axis_label: true },
        StudyPaneLevel { value: 50., dashed: true, axis_label: false },
        StudyPaneLevel { value: 70., dashed: false, axis_label: true },
    ];
    rsi_def.format_value = Some(Box::new(|v| js::to_fixed(v, 1)));
    out.push(builtin(
        rsi_def,
        BuiltinInputs {
            schema: schema(vec![("length", length_input("Length", 14.)), ("source", source_input(StudySource::Close))]),
            length_input: Some("length"),
        },
        Box::new(|bars, v, _| StudyComputeResult::Values(rsi(&source_values(bars, src(v, "source")), num(v, "length")))),
    ));

    let mut vwap_def = StudyDefinition::new("VWAP", StudyPane::Overlay, pending);
    vwap_def.aliases = strings(&["volume weighted average price"]);
    vwap_def.keywords = strings(&["volume"]);
    vwap_def.defaults = defaults(&[("color", "#e040fb".into())]);
    let anchors: Vec<StudySelectOption> = ["session", "week", "month", "quarter", "year"].into_iter().map(StudySelectOption::from).collect();
    out.push(builtin(
        vwap_def,
        BuiltinInputs {
            schema: schema(vec![
                ("anchor", plain_input("Anchor period", "session".into(), StudyInputKind::Select { options: anchors })),
                ("source", source_input(StudySource::Hlc3)),
                ("offset", offset_input()),
            ]),
            length_input: None,
        },
        Box::new(|bars, v, ctx| {
            if !bars.is_empty() && !bars.iter().any(|bar| bar.volume.unwrap_or(0.) > 0.) {
                warn_once("[raze-charts] VWAP needs bar volume; the datafeed supplies none, so VWAP has no values.");
            }
            let info = ctx.symbol_info;
            let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_string());
            let timezone = info.and_then(|info| non_empty(&info.timezone)).or_else(|| non_empty(&ctx.timezone));
            let options = VwapOptions {
                anchor: v.get("anchor").and_then(StudyInputPrimitive::as_str).and_then(VwapAnchor::parse),
                source: Some(src(v, "source")),
                timezone,
                session: info.and_then(|info| non_empty(&info.session)),
            };
            let values = match vwap(bars, &options) {
                Ok(values) => values,
                Err(error) => {
                    // An unknown zone or session string must not blank the study.
                    warn_once(format!("{error}. VWAP falls back to UTC days."));
                    vwap(bars, &VwapOptions { anchor: options.anchor, source: options.source, ..VwapOptions::default() })
                        .unwrap_or_default()
                }
            };
            StudyComputeResult::Values(offset_series(values, num(v, "offset")))
        }),
    ));

    let mut bb_def = StudyDefinition::new("Bollinger Bands", StudyPane::Overlay, pending);
    bb_def.short_title = Some("BB".to_string());
    bb_def.aliases = strings(&["bb", "bollinger"]);
    bb_def.keywords = strings(&["volatility"]);
    bb_def.defaults = defaults(&[("length", 20.0.into()), ("color", "#2962ff".into())]);
    out.push(builtin(
        bb_def,
        BuiltinInputs {
            schema: schema(vec![
                ("length", length_input("Length", 20.)),
                ("mult", plain_input("StdDev", 2.0.into(), StudyInputKind::Float { min: Some(0.001), max: Some(50.), step: Some(0.5) })),
                ("source", source_input(StudySource::Close)),
                ("offset", offset_input()),
            ]),
            length_input: Some("length"),
        },
        Box::new(|bars, v, _| {
            let bands = bollinger(&source_values(bars, src(v, "source")), num(v, "length"), num(v, "mult"));
            let shift = num(v, "offset");
            StudyComputeResult::Series(vec![
                series(offset_series(bands.mid, shift), StudySeriesStyle::Line, "BB mid", None),
                series(offset_series(bands.upper, shift), StudySeriesStyle::Band, "BB upper", Some("#2962ff66")),
                series(offset_series(bands.lower, shift), StudySeriesStyle::Band, "BB lower", Some("#2962ff66")),
            ])
        }),
    ));

    let mut macd_def = StudyDefinition::new("MACD", StudyPane::Pane, pending);
    macd_def.aliases = strings(&["moving average convergence divergence"]);
    macd_def.keywords = strings(&["momentum"]);
    // `length` is the slow EMA length (the store's length shorthand).
    macd_def.defaults = defaults(&[("length", 26.0.into()), ("color", "#2962ff".into())]);
    macd_def.format_value = Some(Box::new(|v| format_study_value(v, 4)));
    out.push(builtin(
        macd_def,
        BuiltinInputs {
            // TradingView's MACD numbers its inputs fast, slow, signal, source:
            // createStudy('MACD', false, false, { in_0: 14, in_1: 30, in_3: 'close', in_2: 9 }).
            schema: schema(vec![
                ("fast", length_input("Fast length", 12.)),
                ("slow", length_input("Slow length", 26.)),
                ("signal", length_input("Signal smoothing", 9.)),
                ("source", source_input(StudySource::Close)),
            ]),
            length_input: Some("slow"),
        },
        Box::new(|bars, v, _| {
            let fast = num(v, "fast");
            let slow = num(v, "slow");
            if fast >= slow {
                warn_input(
                    "MACD",
                    "fast",
                    &format!(
                        "is {} but slow is {} (the length shorthand sets slow), so the MACD line is inverted or flat. Pass a fast length below slow.",
                        js::number_string(fast),
                        js::number_string(slow)
                    ),
                );
            }
            let result = macd(&source_values(bars, src(v, "source")), fast, slow, num(v, "signal"));
            StudyComputeResult::Series(vec![
                series(result.macd, StudySeriesStyle::Line, "MACD", Some("#2962ff")),
                series(result.signal, StudySeriesStyle::Line, "Signal", Some("#f5a623")),
                series(result.hist, StudySeriesStyle::Histogram, "Hist", Some("#66d89e")),
            ])
        }),
    ));

    out.into_iter().map(|(def, inputs)| (Rc::new(def), inputs)).collect()
}

// ── Registry ────────────────────────────────────────────────────────────────

/// Lower-case, collapse whitespace, and drop a TradingView
/// `@tv-basicstudies` id suffix.
fn normalise_name(name: &str) -> String {
    let lower = name.to_lowercase();
    let collapsed = js::trim(&lower).split(js::is_space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    // ` ?@tv-basicstudies(-\d+)?$`
    if let Some(at) = collapsed.rfind("@tv-basicstudies") {
        let rest = &collapsed[at + "@tv-basicstudies".len()..];
        let suffix_ok = rest.is_empty()
            || rest.strip_prefix('-').is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
        if suffix_ok {
            let head = &collapsed[..at];
            return head.strip_suffix(' ').unwrap_or(head).to_string();
        }
    }
    collapsed
}

/// Loose search for pickers such as an Indicators dialog: exact matches
/// first, then name/alias prefixes, name/alias substrings and keywords, each
/// in catalogue order. An empty query lists every definition. Pass
/// `registry.list()`.
pub fn search_studies(defs: &[Rc<StudyDefinition>], query: &str) -> Vec<Rc<StudyDefinition>> {
    let q = normalise_name(query);
    if q.is_empty() {
        return defs.to_vec();
    }
    let mut ranked: Vec<(usize, usize, &Rc<StudyDefinition>)> = Vec::new();
    for (order, def) in defs.iter().enumerate() {
        let names: Vec<String> = std::iter::once(&def.name).chain(&def.aliases).map(|name| normalise_name(name)).collect();
        let keywords: Vec<String> = def.keywords.iter().map(|keyword| normalise_name(keyword)).filter(|keyword| !keyword.is_empty()).collect();
        let rank = if names.contains(&q) {
            Some(0)
        } else if names.iter().any(|n| n.starts_with(&q)) {
            Some(1)
        } else if names.iter().any(|n| n.contains(&q)) {
            Some(2)
        } else if keywords.iter().any(|k| k.contains(&q) || q.contains(k.as_str())) {
            Some(3)
        } else {
            None
        };
        if let Some(rank) = rank {
            ranked.push((rank, order, def));
        }
    }
    ranked.sort_by_key(|&(rank, order, _)| (rank, order));
    ranked.into_iter().map(|(_, _, def)| def.clone()).collect()
}

#[derive(Debug)]
pub struct StudyRegistry {
    defs: Vec<Rc<StudyDefinition>>,
}

impl Default for StudyRegistry {
    /// The built-in catalogue.
    fn default() -> StudyRegistry {
        StudyRegistry::new(builtin_studies())
    }
}

impl StudyRegistry {
    /// The TypeScript's default is the built-in catalogue
    /// ([`StudyRegistry::default`]).
    pub fn new(defs: Vec<Rc<StudyDefinition>>) -> StudyRegistry {
        let mut registry = StudyRegistry { defs: Vec::new() };
        for d in defs {
            registry.register(d);
        }
        registry
    }

    /// Add or replace (by case-insensitive name) a study definition.
    pub fn register(&mut self, def: Rc<StudyDefinition>) {
        if js::trim(&def.name).is_empty() {
            warn(format!("[raze-charts] ignoring invalid study definition {def:?}"));
            return;
        }
        let key = def.name.to_lowercase();
        self.defs.retain(|d| d.name.to_lowercase() != key);
        self.defs.push(def);
    }

    pub fn list(&self) -> Vec<Rc<StudyDefinition>> {
        self.defs.clone()
    }

    /// Exact, case-insensitive lookup by name or alias (a TradingView
    /// `@tv-basicstudies` suffix is ignored). Keywords never resolve: a name
    /// the catalogue lacks returns None rather than a similar-sounding
    /// built-in.
    pub fn resolve(&self, name: &str) -> Option<Rc<StudyDefinition>> {
        let q = normalise_name(name);
        if q.is_empty() {
            return None;
        }
        self.defs
            .iter()
            .find(|d| normalise_name(&d.name) == q)
            .or_else(|| self.defs.iter().find(|d| d.aliases.iter().any(|a| normalise_name(a) == q)))
            .cloned()
    }

    /// The error message for a name resolve() does not know, listing what is
    /// available.
    pub fn unknown_study_message(&self, name: &str) -> String {
        let names: Vec<&str> = self.defs.iter().map(|d| d.name.as_str()).collect();
        let available = if names.is_empty() { "none".to_string() } else { names.join(", ") };
        format!(
            "[raze-charts] unknown study: {name}. Available studies: {available}. Names match a study's name or alias exactly; add others through raze.custom_studies."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studies::calc::fixtures::*;
    use crate::studies::calc::macd;
    use crate::studies::console::capture;
    use crate::studies::define_indicator::{create_study_context, StudyContextFields};
    use crate::types::LibrarySymbolInfo;

    fn definition(name: &str) -> Rc<StudyDefinition> {
        builtin_studies().into_iter().find(|def| def.name == name).unwrap_or_else(|| panic!("{name} is a built-in"))
    }

    fn inputs(entries: &[(&str, StudyInputPrimitive)]) -> StudyInputs {
        entries.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    fn compute_with(name: &str, bars: &[Bar], entries: &[(&str, StudyInputPrimitive)], info: Option<&LibrarySymbolInfo>) -> StudyComputeResult {
        let ctx = create_study_context(StudyContextFields { symbol_info: info, ..Default::default() });
        definition(name).compute(bars, &inputs(entries), &ctx).unwrap()
    }

    fn compute(name: &str, bars: &[Bar], entries: &[(&str, StudyInputPrimitive)]) -> StudyComputeResult {
        compute_with(name, bars, entries, None)
    }

    fn values(result: &StudyComputeResult, index: usize) -> Vec<Option<f64>> {
        result.series_values(index).unwrap().to_vec()
    }

    fn n(value: f64) -> StudyInputPrimitive {
        value.into()
    }

    fn s(value: &str) -> StudyInputPrimitive {
        value.into()
    }

    fn info(timezone: &str, session: &str) -> LibrarySymbolInfo {
        LibrarySymbolInfo { timezone: timezone.into(), session: session.into(), ..LibrarySymbolInfo::default() }
    }

    // tests/study-reference.mjs: "every built-in matches its reference on
    // walk, flat, negative, short and gap fixtures".
    #[test]
    fn every_builtin_matches_its_reference() {
        for (name, closes) in fixtures() {
            let bars = bars(&closes);
            let label = |study: &str| format!("{study} {name}");
            assert_series(&values(&compute("SMA", &bars, &[("length", n(20.))]), 0), &ref_sma(&closes, 20), &label("SMA"), 1e-9);
            assert_series(&values(&compute("EMA", &bars, &[("length", n(9.))]), 0), &ref_ema(&closes, 9), &label("EMA"), 1e-9);
            assert_series(&values(&compute("RSI", &bars, &[("length", n(14.))]), 0), &ref_rsi(&closes, 14), &label("RSI"), 1e-9);
            let bb = compute("Bollinger Bands", &bars, &[("length", n(20.))]);
            let bb_ref = ref_bollinger(&closes, 20, 2.);
            assert_series(&values(&bb, 0), &bb_ref.mid, &label("BB mid"), 1e-9);
            assert_series(&values(&bb, 1), &bb_ref.upper, &label("BB upper"), 1e-9);
            assert_series(&values(&bb, 2), &bb_ref.lower, &label("BB lower"), 1e-9);
            let macd = compute("MACD", &bars, &[("length", n(26.))]);
            let macd_ref = ref_macd(&closes, 12, 26, 9);
            assert_series(&values(&macd, 0), &macd_ref.macd, &label("MACD"), 1e-9);
            assert_series(&values(&macd, 1), &macd_ref.signal, &label("MACD signal"), 1e-9);
            assert_series(&values(&macd, 2), &macd_ref.hist, &label("MACD hist"), 1e-9);
            let vwap = values(&compute("VWAP", &bars, &[("length", n(14.))]), 0);
            let finite: Vec<Bar> = bars.iter().filter(|bar| bar.close.is_finite()).copied().collect();
            let kept: Vec<Option<f64>> = vwap.iter().zip(&closes).filter(|(_, close)| close.is_finite()).map(|(v, _)| *v).collect();
            assert_series(&kept, &ref_vwap(&finite, "UTC", 0.), &label("VWAP"), 1e-9);
        }
    }

    // "a NaN bar is a gap: each study is finite again at k + length (k + 1
    // for VWAP)".
    #[test]
    fn a_nan_bar_is_a_gap() {
        let k = 250;
        let mut bars = bars(&with_gap());
        bars[k] = Bar { time: bars[k].time, open: f64::NAN, high: f64::NAN, low: f64::NAN, close: f64::NAN, volume: Some(f64::NAN) };
        let cases: [(&str, f64, usize, usize); 9] = [
            ("SMA", 20., 20, 0),
            ("EMA", 20., 20, 0),
            ("RSI", 14., 14, 0),
            ("Bollinger Bands", 20., 20, 0),
            ("Bollinger Bands", 20., 20, 1),
            ("MACD", 26., 26, 0),
            ("MACD", 26., 26, 1),
            ("MACD", 26., 26, 2),
            ("VWAP", 14., 1, 0),
        ];
        for (name, length, recovery, index) in cases {
            let values = values(&compute(name, &bars, &[("length", n(length))]), index);
            assert_eq!(values[k], None, "{name}#{index} emits null on the NaN bar");
            for (i, value) in values.iter().enumerate().skip(k + recovery) {
                assert!(is_num(*value), "{name}#{index} is finite at {i} (got {value:?})");
            }
            for (i, value) in values.iter().enumerate().take(k).skip(40) {
                assert!(is_num(*value), "{name}#{index} before the gap at {i}");
            }
        }
    }

    // "MACD, Bollinger and moving averages honour their inputs (names,
    // aliases and in_N)".
    #[test]
    fn builtins_honour_their_inputs() {
        let closes = walk();
        let bars = bars(&closes);
        let named = compute("MACD", &bars, &[("length", n(26.)), ("fast", n(5.)), ("slow", n(35.)), ("signal", n(5.))]);
        let reference = macd(&closes, 5., 35., 5.);
        assert_eq!(values(&named, 0), reference.macd, "{{fast:5, slow:35, signal:5}} equals macd(closes, 5, 35, 5)");
        assert_eq!(values(&named, 1), reference.signal);
        assert_eq!(values(&named, 2), reference.hist);
        let tv = compute("MACD", &bars, &[("length", n(26.)), ("in_0", n(14.)), ("in_1", n(30.)), ("in_3", s("close")), ("in_2", n(9.))]);
        assert_eq!(values(&tv, 0), macd(&closes, 14., 30., 9.).macd, "TradingView's documented in_N example");
        assert_eq!(values(&tv, 1), macd(&closes, 14., 30., 9.).signal);
        let spelled = compute("MACD", &bars, &[("length", n(26.)), ("Fast Length", n(8.)), ("slowLength", n(21.)), ("signal_smoothing", n(5.))]);
        assert_eq!(values(&spelled, 0), macd(&closes, 8., 21., 5.).macd, "TradingView input titles resolve");
        assert_eq!(values(&compute("MACD", &bars, &[("length", n(30.))]), 0), macd(&closes, 12., 30., 9.).macd, "length is the slow length");
        let hl2 = source_values(&bars, StudySource::Hl2);
        assert_eq!(values(&compute("MACD", &bars, &[("length", n(26.)), ("source", s("hl2"))]), 0), macd(&hl2, 12., 26., 9.).macd);

        let wide = compute("Bollinger Bands", &bars, &[("length", n(20.)), ("mult", n(3.))]);
        assert_eq!(values(&wide, 1), bollinger(&closes, 20., 3.).upper, "Bollinger multiplier input");
        assert_eq!(values(&compute("Bollinger Bands", &bars, &[("length", n(20.)), ("in_1", n(1.5))]), 2), bollinger(&closes, 20., 1.5).lower);
        assert_eq!(
            values(&compute("Bollinger Bands", &bars, &[("length", n(20.)), ("StdDev", n(2.5))]), 1),
            bollinger(&closes, 20., 2.5).upper,
            "TradingView's StdDev title"
        );
        assert_eq!(
            values(&compute("Bollinger Bands", &bars, &[("length", n(20.)), ("multiplier", n(1.5))]), 1),
            bollinger(&closes, 20., 1.5).upper,
            "multiplier alias"
        );
        assert_eq!(values(&compute("SMA", &bars, &[("length", n(9.)), ("period", n(30.))]), 0), sma(&closes, 30.), "period alias");
        let titled = values(&compute("EMA", &bars, &[("length", n(9.)), ("Length", n(12.)), ("len", n(14.))]), 0);
        assert_eq!(titled[titled.len() - 3..], ema(&closes, 14.)[closes.len() - 3..], "title and len alias");
        assert_eq!(
            values(&compute("VWAP", &bars, &[("Anchor Period", s("week"))]), 0),
            vwap(&bars, &VwapOptions { anchor: Some(VwapAnchor::Week), ..Default::default() }).unwrap(),
            "VWAP anchor by its title"
        );
        let shifted = values(&compute("Bollinger Bands", &bars, &[("length", n(20.)), ("offset", n(3.))]), 0);
        assert_eq!(shifted[3..], sma(&closes, 20.)[..closes.len() - 3], "offset shifts the plot right");
        assert_eq!(shifted[..3], [None, None, None]);

        for name in ["EMA", "SMA"] {
            let kernel = |values: &[f64], length: f64| if name == "EMA" { ema(values, length) } else { sma(values, length) };
            assert_eq!(values(&compute(name, &bars, &[("length", n(9.)), ("in_0", n(30.))]), 0), kernel(&closes, 30.), "{name} in_0 is the length");
            assert_eq!(
                values(&compute(name, &bars, &[("length", n(9.)), ("source", s("ohlc4"))]), 0),
                kernel(&source_values(&bars, StudySource::Ohlc4), 9.),
                "{name} source"
            );
            assert_eq!(
                values(&compute(name, &bars, &[("length", n(9.)), ("in_1", s("high"))]), 0),
                kernel(&source_values(&bars, StudySource::High), 9.),
                "{name} in_1 is the source"
            );
            let shifted = values(&compute(name, &bars, &[("length", n(9.)), ("offset", n(-2.))]), 0);
            assert_eq!(shifted[..closes.len() - 2], kernel(&closes, 9.)[2..], "{name} negative offset");
        }
        assert_eq!(
            values(&compute("RSI", &bars, &[("length", n(14.)), ("src", s("low"))]), 0),
            rsi(&source_values(&bars, StudySource::Low), 14.),
            "RSI source alias"
        );
        assert_eq!(
            values(&compute("VWAP", &bars, &[("length", n(14.)), ("source", s("high"))]), 0),
            vwap(&bars, &VwapOptions { source: Some(StudySource::High), ..Default::default() }).unwrap(),
            "VWAP source"
        );

    }

    // "unknown or invalid built-in inputs warn with guidance instead of being
    // ignored".
    #[test]
    fn invalid_builtin_inputs_warn() {
        let bars = bars(&walk()[..60]);
        let ((), warnings) = capture(|| {
            compute("MACD", &bars, &[("length", n(26.)), ("fastperiodz", n(3.))]);
            compute("MACD", &bars, &[("length", n(26.)), ("fastperiodz", n(3.))]);
            compute("EMA", &bars, &[("length", n(9.)), ("source", s("median"))]);
            compute("SMA", &bars, &[("length", n(9.)), ("in_7", n(4.))]);
            compute("Bollinger Bands", &bars, &[("length", n(20.)), ("mult", n(-1.))]);
        });
        let joined = warnings.join("\n");
        assert_eq!(warnings.iter().filter(|w| w.contains("\"fastperiodz\"")).count(), 1, "each unknown key warns once");
        assert!(
            warnings.iter().any(|w| w.contains("fastperiodz") && w.contains("Supported inputs: fast (in_0), slow (in_1), signal (in_2), source (in_3)")),
            "{joined}"
        );
        assert!(warnings.iter().any(|w| w.contains("EMA input \"source\" expects one of open, high, low, close")), "{joined}");
        assert!(warnings.iter().any(|w| w.contains("SMA input \"in_7\" is not supported")), "{joined}");
        assert!(warnings.iter().any(|w| w.contains("Bollinger Bands input \"mult\" must be between")), "{joined}");
        let ((), silent) = capture(|| {
            compute("EMA", &bars, &[("length", n(9.)), ("color", s("#fff"))]);
            compute("VWAP", &bars, &[("length", n(14.))]);
            compute("MACD", &bars, &[("length", n(26.)), ("fast", n(5.)), ("slow", n(35.))]);
        });
        assert!(silent.is_empty(), "the store's length/colour shorthand never warns: {silent:?}");

        // A fast length that is not below slow draws an inverted or flat
        // MACD: say so with the effective values.
        let (_, inverted) = capture(|| compute("MACD", &bars, &[("length", n(10.))]));
        assert!(
            inverted.iter().any(|w| w.contains("MACD input \"fast\" is 12 but slow is 10 (the length shorthand sets slow)")
                && w.contains("Pass a fast length below slow")),
            "{inverted:?}"
        );
        let (_, flat) = capture(|| compute("MACD", &bars, &[("length", n(26.)), ("in_0", n(9.)), ("in_1", n(9.))]));
        assert!(flat.iter().any(|w| w.contains("MACD input \"fast\" is 9 but slow is 9")), "{flat:?}");
    }

    // "createStudy name resolution is exact: unsupported TradingView names
    // reject" (the registry part; the store part is in study_store).
    #[test]
    fn name_resolution_is_exact() {
        let registry = StudyRegistry::default();
        let unsupported = [
            "Double Exponential Moving Average",
            "Triple Exponential Moving Average",
            "Zero Lag Exponential Moving Average",
            "Bollinger Bands %B",
            "Bollinger Bands Width",
            "Anchored VWAP",
            "MACD 4C",
            "Relative Strength Comparison",
            "Relative Strength Index Stochastic",
            "Simple Moving Average Ribbon",
        ];
        for name in unsupported {
            assert!(registry.resolve(name).is_none(), "{name} does not resolve");
        }
        let supported = [
            ("Moving Average Exponential", "EMA"),
            ("moving average exponential", "EMA"),
            ("Relative Strength Index", "RSI"),
            ("Moving Average", "SMA"),
            ("Volume Weighted Average Price", "VWAP"),
            ("Bollinger Bands", "Bollinger Bands"),
            ("BB", "Bollinger Bands"),
            ("Bollinger", "Bollinger Bands"),
            ("Moving Average Convergence Divergence", "MACD"),
            ("MACD@tv-basicstudies", "MACD"),
            ("  rsi  ", "RSI"),
        ];
        for (name, expected) in supported {
            assert_eq!(registry.resolve(name).map(|def| def.name.clone()).as_deref(), Some(expected), "{name}");
        }
        let message = registry.unknown_study_message("Anchored VWAP");
        assert!(
            message.starts_with("[raze-charts] unknown study: Anchored VWAP. Available studies: EMA, SMA, RSI, VWAP, Bollinger Bands, MACD."),
            "{message}"
        );

        // Keyword matching still powers pickers, through search_studies() only.
        let search = |query: &str| -> Vec<String> { search_studies(&registry.list(), query).iter().map(|def| def.name.clone()).collect() };
        assert_eq!(search("exponential"), ["EMA"]);
        assert_eq!(search("mov")[..3], ["EMA", "SMA", "MACD"]);
        assert_eq!(search("band")[0], "Bollinger Bands");
        assert_eq!(search("momentum"), ["RSI", "MACD"]);
        assert_eq!(search("").len(), registry.list().len());
        assert_eq!(normalise_name("MACD@tv-basicstudies-1"), "macd");
    }

    // "VWAP anchors to the symbol session and time zone (Sydney, New York,
    // Chicago, UTC)".
    #[test]
    fn vwap_anchors_to_the_symbol_session() {
        let at = |iso: &str, typical: f64, volume: f64| Bar {
            time: parse_time(iso),
            open: typical,
            high: typical,
            low: typical,
            close: typical,
            volume: Some(volume),
        };
        // ASX 10:00-16:00 AEDT opens at 23:00 UTC: the session crosses UTC
        // midnight.
        let asx = [
            at("2024-01-14T23:00:00Z", 100., 1.),
            at("2024-01-15T00:00:00Z", 102., 1.),
            at("2024-01-15T01:00:00Z", 104., 1.),
            at("2024-01-15T02:00:00Z", 106., 1.),
            at("2024-01-15T03:00:00Z", 108., 1.),
            at("2024-01-15T04:00:00Z", 110., 1.),
            at("2024-01-15T23:00:00Z", 200., 1.),
            at("2024-01-16T00:00:00Z", 202., 1.),
        ];
        let sydney = info("Australia/Sydney", "1000-1600");
        let asx_values = values(&compute_with("VWAP", &asx, &[("length", n(14.))], Some(&sydney)), 0);
        let expected: Vec<Option<f64>> = [100., 101., 102., 103., 104., 105., 200., 201.].into_iter().map(Some).collect();
        assert_eq!(asx_values, expected);
        assert_series(&asx_values, &ref_vwap(&asx, "Australia/Sydney", 600.), "ASX VWAP", 1e-9);

        // NYSE 09:30-16:00 America/New_York, across the March 2024 DST change.
        let mut nyse = Vec::new();
        for date in ["2024-03-07", "2024-03-08", "2024-03-11", "2024-03-12"] {
            let offset = if date < "2024-03-10" { "-05:00" } else { "-04:00" };
            let mut minutes = 9 * 60 + 30;
            while minutes <= 16 * 60 {
                let iso = format!("{date}T{:02}:{:02}:00{offset}", minutes / 60, minutes % 60);
                let count = nyse.len();
                nyse.push(at(&iso, 50. + count as f64, 1. + (count % 5) as f64));
                minutes += 30;
            }
        }
        let new_york = info("America/New_York", "0930-1600:23456");
        let ny_values = values(&compute_with("VWAP", &nyse, &[("length", n(14.))], Some(&new_york)), 0);
        assert_series(&ny_values, &ref_vwap(&nyse, "America/New_York", 570.), "NYSE VWAP", 1e-9);
        let per_day = nyse.len() / 4;
        for day in 0..4 {
            assert_eq!(ny_values[day * per_day], Some(nyse[day * per_day].close), "VWAP resets at 09:30 ET on day {day}");
        }

        // CME Globex 17:00-16:00 America/Chicago: one session spans two
        // calendar days.
        let open = parse_time("2024-06-09T17:00:00-05:00"); // Sunday open
        let mut globex = Vec::new();
        for i in 0..48 {
            let time = open + f64::from(i) * HOUR;
            let local = local_clock(time, "America/Chicago").1;
            if (16. * 60. ..17. * 60.).contains(&local) {
                continue; // daily maintenance break
            }
            let price = 10. + f64::from(i);
            globex.push(Bar { time, open: price, high: price, low: price, close: price, volume: Some(2.) });
        }
        let chicago = info("America/Chicago", "1700-1600");
        let cme = values(&compute_with("VWAP", &globex, &[("length", n(14.))], Some(&chicago)), 0);
        assert_series(&cme, &ref_vwap(&globex, "America/Chicago", 1020.), "CME VWAP", 1e-9);
        let monday_open = globex.iter().position(|bar| bar.time == parse_time("2024-06-10T17:00:00-05:00")).unwrap();
        assert!(monday_open > 20, "fixture has the Monday 17:00 re-open");
        assert_eq!(cme[monday_open], Some(globex[monday_open].close), "resets at the next 17:00 CT open");
        assert!(cme[monday_open - 1].unwrap() < globex[monday_open - 1].close, "continuous across local and UTC midnight");
        // Weekly anchor: Sunday evening already belongs to Monday's trading week.
        let weekly = values(&compute_with("VWAP", &globex, &[("length", n(14.)), ("anchor", s("Week"))], Some(&chicago)), 0);
        assert_eq!(weekly[0], Some(globex[0].close));
        assert!(weekly[1..].iter().zip(&globex[1..]).all(|(value, bar)| value.unwrap() < bar.close), "one weekly accumulation");

        // 24x7 UTC crypto is unchanged: UTC-day resets.
        let crypto = bars_from(&walk()[..200], parse_time("2024-01-01T20:00:00Z"), 15. * MINUTE);
        let utc = info("Etc/UTC", "24x7");
        assert_series(&values(&compute_with("VWAP", &crypto, &[("length", n(14.))], Some(&utc)), 0), &ref_vwap(&crypto, "UTC", 0.), "24x7 VWAP", 1e-9);
        assert_series(&values(&compute("VWAP", &crypto, &[("length", n(14.))]), 0), &ref_vwap(&crypto, "UTC", 0.), "VWAP without context", 1e-9);
    }

    // "VWAP carries through zero-volume bars and warns on unusable sessions"
    // (the built-in part; the kernel part is in calc).
    #[test]
    fn vwap_falls_back_on_unusable_zones() {
        let flat = |time: f64, price: f64, volume: f64| Bar { time, open: price, high: price, low: price, close: price, volume: Some(volume) };
        let bars = [flat(0., 10., 5.), flat(MINUTE, 30., 0.), flat(2. * MINUTE, 40., 5.)];
        let mars = info("Mars/Olympus", "24x7");
        let (result, warnings) = capture(|| compute_with("VWAP", &bars, &[("length", n(14.))], Some(&mars)));
        assert_eq!(values(&result, 0), vec![Some(10.), Some(10.), Some(25.)], "a bad zone falls back to UTC days instead of blanking the study");
        assert!(warnings.iter().any(|w| w.contains("Mars/Olympus") && w.contains("falls back to UTC")), "{warnings:?}");
        let no_volume: Vec<Bar> = bars.iter().map(|bar| Bar { volume: None, ..*bar }).collect();
        let (_, warnings) = capture(|| compute("VWAP", &no_volume, &[("length", n(14.))]));
        assert!(warnings.iter().any(|w| w.contains("VWAP needs bar volume")), "{warnings:?}");
    }

    // "pane values keep significant digits on sub-cent symbols; RSI keeps
    // one decimal".
    #[test]
    fn pane_values_keep_significant_digits() {
        let macd_def = definition("MACD");
        let format = macd_def.format_value.as_ref().unwrap();
        for (value, text) in [
            (-0.00000318, "-0.00000318"),
            (0.000123456, "0.0001235"),
            (-34.8, "-34.80"),
            (0.5, "0.50"),
            (0., "0.00"),
            (1234.5678, "1234.57"),
        ] {
            assert_eq!(format(value), text, "MACD formats {value}");
        }
        // A MACD computed on 0.00012 prices is legible (at least two
        // significant digits).
        let tiny = seeded_walk(120, 0.00012, 0.000002, 5.);
        let last = macd(&tiny, 12., 26., 9.).macd.last().copied().flatten().unwrap();
        let text = format(last);
        let digits: String = text.trim_start_matches('-').trim_start_matches(['0', '.']).chars().filter(char::is_ascii_digit).collect();
        assert!(digits.len() >= 2 && digits.chars().any(|c| c != '0'), "{text} shows significant digits");
        assert_eq!(definition("RSI").format_value.as_ref().unwrap()(48.44), "48.4");
    }
}
