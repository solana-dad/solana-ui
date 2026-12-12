//! Port of raze-charts `src/studies/index.ts`: the module tree, and its re-exports.

pub mod calc;
pub mod define_indicator;
pub mod inputs;
pub mod label;
pub mod registry;
pub mod study_store;
pub mod types;

// Public entry point for @razedotbot/charts/studies.
//
// The indicator kernels are pure, dependency-free functions over arrays of
// closes or OHLCV bars, so they run without the financial widget. Values
// align 1:1 with the input; warm-up samples are `None`.
//
// The registry pieces are the same catalogue the widget uses: a
// `StudyDefinition` written against this entry can be registered unchanged
// on the chart's `StudyRegistry`. A `StudyRegistry` constructed on its own is
// a standalone catalogue (for example a server-side screener); it does not
// register anything on a mounted chart.

// ── Kernels ─────────────────────────────────────────────────────────────────
pub use calc::{bollinger, closes_from_bars, ema, macd, rsi, sma, source_values, stdev, vwap};
pub use calc::{VwapAnchor, VwapOptions};

// ── Registry ────────────────────────────────────────────────────────────────
// `BUILTIN_STUDIES` is `builtin_studies()`: the definitions are `Rc`s.
pub use registry::{builtin_studies, search_studies, StudyRegistry};

// ── Contract types ──────────────────────────────────────────────────────────
pub use crate::types::Bar;
pub use types::{StudyComputeResult, StudyDefinition, StudyInputs, StudyPaneLevel, StudySeries, StudySeriesStyle};

// ── Indicator contract v2 (define_indicator) ────────────────────────────────
// Typed input schemas, plot/fill/level descriptors, a read-only compute
// context and incremental init()/update(). A handle from define_indicator()
// is a StudyDefinition: register it on a StudyRegistry.
pub use define_indicator::{create_study_context, define_indicator, run_indicator};
pub use define_indicator::{IndicatorHandle, StudyPlotOverride};
pub use inputs::{
    bool, color, float, humanize_input_id, int, normalize_input_schema, positional_study_inputs, price, resolution,
    resolve_study_inputs, select, session, source, source_value, study_input_fields, symbol, text, time, StudyInputError,
};
pub use inputs::{
    ResolveInputsOptions, StudyInputClamp, StudyInputControl, StudyInputErrorCode, StudyInputField, StudyInputOptions,
    StudyNumberInputOptions,
};
pub use types::{STUDY_INPUT_TYPES, STUDY_SOURCES};
pub use types::{
    IndicatorDefinition, StudyChange, StudyChangeKind, StudyComputeContext, StudyDependency, StudyFillDescriptor,
    StudyInput, StudyInputPrimitive, StudyInputSchema, StudyInputType, StudyInputValues, StudyLevelDescriptor,
    StudyOutputs, StudyPlotDescriptor, StudyPlotStyle, StudyPointValues, StudySource, StudyUpdateFn, StudyUpdateInput,
    StudyUpdateMode, StudyValues,
};

/// The TypeScript's `console.warn` for the study modules: a warning goes to
/// stderr, or into the buffer of a test that captures it. The "warn once"
/// sets are per thread (the chart lives on one thread; tests run each on
/// their own, so they do not see each other's warnings as already given).
pub(crate) mod console {
    use std::cell::RefCell;
    use std::collections::HashSet;

    thread_local! {
        static CAPTURED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
        static WARNED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    }

    /// `console.warn(message)`.
    pub(crate) fn warn(message: impl Into<String>) {
        let message = message.into();
        let captured = CAPTURED.with(|captured| match captured.borrow_mut().as_mut() {
            Some(buffer) => {
                buffer.push(message.clone());
                true
            }
            None => false,
        });
        if !captured {
            eprintln!("{message}");
        }
    }

    /// Warn once per distinct `key`; returns whether it warned.
    pub(crate) fn warn_once_by(key: &str, message: impl Into<String>) -> bool {
        let first = WARNED.with(|warned| warned.borrow_mut().insert(key.to_string()));
        if first {
            warn(message);
        }
        first
    }

    /// Warn once per distinct message.
    pub(crate) fn warn_once(message: impl Into<String>) -> bool {
        let message = message.into();
        let key = format!("message:{message}");
        warn_once_by(&key, message)
    }

    /// Run `body` and return what it warned (the tests' `captureWarnings`).
    #[cfg(test)]
    pub(crate) fn capture<R>(body: impl FnOnce() -> R) -> (R, Vec<String>) {
        let previous = CAPTURED.with(|captured| captured.borrow_mut().replace(Vec::new()));
        let result = body();
        let warnings = CAPTURED.with(|captured| std::mem::replace(&mut *captured.borrow_mut(), previous));
        (result, warnings.unwrap_or_default())
    }
}

/// JavaScript number semantics the study modules print and parse with.
pub(crate) mod js {
    pub(crate) use crate::util::format::{js_round as round, js_to_fixed as to_fixed};

    /// `String(value)` for a number (ECMAScript Number::toString): `14`,
    /// `1.5`, `1e+21`, `1.5e-7`, `NaN`, `Infinity`.
    pub(crate) fn number_string(value: f64) -> String {
        crate::util::format::js_number_to_string(value)
    }

    /// `Number(value.toPrecision(digits))`, printed: `value` rounded to
    /// `digits` significant digits (a tie rounds to the larger magnitude).
    pub(crate) fn to_precision_number(value: f64, digits: usize) -> f64 {
        if value == 0. || !value.is_finite() {
            return value;
        }
        let exponent = value.abs().log10().floor() as i32;
        let decimals = digits as i32 - 1 - exponent;
        if decimals >= 0 {
            parse_number(&to_fixed(value, decimals as usize))
        } else {
            let scale = 10f64.powi(-decimals);
            round(value / scale) * scale
        }
    }

    /// `JSON.stringify(value)` for a number: `null` when not finite.
    pub(crate) fn json_number(value: f64) -> String {
        if value.is_finite() {
            number_string(value)
        } else {
            "null".to_string()
        }
    }

    /// `JSON.stringify(text)`.
    pub(crate) fn json_string(text: &str) -> String {
        serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
    }

    /// JavaScript's whitespace (`String.prototype.trim`).
    pub(crate) fn is_space(c: char) -> bool {
        c.is_whitespace() || c == '\u{feff}'
    }

    /// `text.trim()`.
    pub(crate) fn trim(text: &str) -> &str {
        text.trim_matches(is_space)
    }

    /// `Number(text)`: decimal literals with an optional sign and exponent,
    /// `0x`/`0o`/`0b` integers, `Infinity`; blank is 0, anything else NaN.
    pub(crate) fn parse_number(text: &str) -> f64 {
        let text = trim(text);
        if text.is_empty() {
            return 0.;
        }
        match text {
            "Infinity" | "+Infinity" => return f64::INFINITY,
            "-Infinity" => return f64::NEG_INFINITY,
            _ => {}
        }
        let radix = match text.get(..2) {
            Some("0x" | "0X") => 16,
            Some("0o" | "0O") => 8,
            Some("0b" | "0B") => 2,
            _ => 10,
        };
        if radix != 10 {
            let digits = &text[2..];
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0., |acc, c| acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)));
        }
        // StrDecimalLiteral: [+-] (digits [. digits] | . digits) [(e|E) [+-] digits]
        let bytes = text.as_bytes();
        let mut i = 0;
        if matches!(bytes.first(), Some(b'+' | b'-')) {
            i += 1;
        }
        let int_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let mut digits = i - int_start;
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            let frac_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            digits += i - frac_start;
        }
        if digits == 0 {
            return f64::NAN;
        }
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            i += 1;
            if matches!(bytes.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let exp_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == exp_start {
                return f64::NAN;
            }
        }
        if i != bytes.len() {
            return f64::NAN;
        }
        text.parse::<f64>().unwrap_or(f64::NAN)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn number_string_matches_javascript() {
            for (value, text) in [
                (14., "14"),
                (1.5, "1.5"),
                (-0.00000318, "-0.00000318"),
                (1e21, "1e+21"),
                (1e-7, "1e-7"),
                (1.5e-7, "1.5e-7"),
                (123456789012345680000., "123456789012345680000"),
                (0.1, "0.1"),
                (100., "100"),
                (-2.5, "-2.5"),
                (f64::NAN, "NaN"),
            ] {
                assert_eq!(number_string(value), text);
            }
        }

        #[test]
        fn parse_number_matches_javascript() {
            assert_eq!(parse_number("21.4"), 21.4);
            assert_eq!(parse_number(" 1e3 "), 1000.);
            assert_eq!(parse_number("0x1A"), 26.);
            assert_eq!(parse_number(".5"), 0.5);
            assert_eq!(parse_number("5."), 5.);
            assert_eq!(parse_number(""), 0.);
            assert!(parse_number("long").is_nan());
            assert!(parse_number("inf").is_nan());
            assert!(parse_number("1_000").is_nan());
            assert_eq!(parse_number("-Infinity"), f64::NEG_INFINITY);
        }
    }
}
