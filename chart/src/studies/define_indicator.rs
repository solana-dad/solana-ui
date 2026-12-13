//! Port of raze-charts `src/studies/defineIndicator.ts`.
//!
//! `define_indicator()`: the v2 indicator contract (AD-03) as a registrable
//! StudyDefinition. The returned handle is a v1-compatible adapter (name,
//! pane, levels, defaults, a full-array `compute`) that also carries the
//! validated v2 definition on `indicator`, so the registry, the Indicators
//! menu, the legend and the painters keep working unchanged while the
//! StudyStore runs typed inputs, plot descriptors and incremental update().
//!
//! ```text
//! let momentum = define_indicator(IndicatorDefinition {
//!     name: "Momentum".into(),
//!     pane: StudyPane::Pane,
//!     inputs: [("length", int(10., …)), ("src", source(StudySource::Close, …))].into_iter().collect(),
//!     plots: vec![StudyPlotDescriptor::new("mom", "Momentum", StudyPlotStyle::Line)],
//!     compute: Some(Box::new(|bars, inputs, _| Ok(…))),
//!     ..Default::default()
//! })?;
//! registry.register(momentum);
//! ```
//!
//! Rust shapes: a handle is an `Rc<StudyDefinition>` (shared, so immutable:
//! the TypeScript froze it); the runner that `IndicatorHandle.createRunner()`
//! returned is [`create_indicator_runner`], which the store calls for a
//! definition whose `indicator` is set, and it takes the compute context per
//! call instead of keeping it.

use std::fmt;
use std::rc::Rc;

use crate::studies::console::warn;
use crate::studies::inputs::{
    humanize_input_id, input_args, is_identifier, normalize_input_schema, resolve_study_inputs, ResolveInputsOptions,
    StudyInputArgs, StudyInputError,
};
use crate::studies::js;
use crate::studies::types::{
    InputMap, IndicatorDefinition, StudyComputeContext, StudyComputeResult, StudyDefinition, StudyFillBetween,
    StudyFillDescriptor, StudyInputSchema, StudyInputValues, StudyInputs, StudyLevelDescriptor, StudyLineStyle,
    StudyOutputs, StudyPaneLevel, StudyPlotDescriptor, StudyPlotStyle, StudyPointValues, StudyPrecision, StudyRange,
    StudySeries, StudySeriesStyle, StudyState, StudyUpdateInput, StudyUpdateMode, StudyUpdateStep, StudyValues,
};
use crate::studies::types::{StudyInitFn, StudyUpdateFn};
use crate::types::Bar;

/// A registrable indicator: a v1 StudyDefinition adapter carrying its typed
/// v2 definition on `indicator` (and its normalized schema on `inputs`).
pub type IndicatorHandle = Rc<StudyDefinition>;

/// The painted series, every plot's outputs and the primary values of one
/// full run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IndicatorRun {
    pub series: Vec<StudySeries>,
    pub outputs: IndicatorOutputArrays,
    /// The first painted (non-fill) series' values, for legacy single-value
    /// readers.
    pub values: Vec<Option<f64>>,
}

/// Per-plot style overrides applied on top of the plot descriptors.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPlotOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f64>,
    /// TradingView numbering: 0 solid, 1 dotted, 2 dashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_style: Option<StudyLineStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}

/// Full-array outputs, one aligned array per plot id.
pub type IndicatorOutputArrays = InputMap<Vec<Option<f64>>>;

/// Why `define_indicator()` refused a definition: its input schema (a
/// StudyInputError, `invalid-schema`), or the rest of it (the TypeScript's
/// TypeError).
#[derive(Debug, Clone, PartialEq)]
pub enum DefineIndicatorError {
    Input(StudyInputError),
    Definition(String),
}

impl fmt::Display for DefineIndicatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DefineIndicatorError::Input(error) => error.fmt(f),
            DefineIndicatorError::Definition(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DefineIndicatorError {}

const PLOT_STYLES: &[StudyPlotStyle] = &[
    StudyPlotStyle::Line,
    StudyPlotStyle::Step,
    StudyPlotStyle::Histogram,
    StudyPlotStyle::Columns,
    StudyPlotStyle::Area,
    StudyPlotStyle::Circles,
    StudyPlotStyle::Cross,
    StudyPlotStyle::Shapes,
];

// ── Execution context ───────────────────────────────────────────────────────

/// The fields of [`create_study_context`]; unset fields get neutral defaults.
#[derive(Default)]
pub struct StudyContextFields<'a> {
    pub symbol: Option<&'a str>,
    pub symbol_info: Option<&'a crate::types::LibrarySymbolInfo>,
    pub resolution: Option<&'a str>,
    pub timezone: Option<String>,
    pub visible_range: Option<crate::core::context::IndexRange>,
    pub format_price: Option<&'a dyn Fn(f64) -> String>,
    pub now: Option<&'a dyn Fn() -> f64>,
}

fn default_format_price(value: f64) -> String {
    js::number_string(value)
}

fn default_now() -> f64 {
    crate::core::context::system_clock()
}

/// Build a read-only compute context for running a definition outside a
/// widget (tests, servers, screeners). Unset fields get neutral defaults.
pub fn create_study_context(fields: StudyContextFields<'_>) -> StudyComputeContext<'_> {
    StudyComputeContext::new(
        fields.symbol.unwrap_or(""),
        fields.symbol_info,
        fields.resolution.unwrap_or(""),
        fields.timezone.unwrap_or_else(|| "Etc/UTC".to_string()),
        fields.visible_range,
        fields.format_price.unwrap_or(&default_format_price),
        fields.now.unwrap_or(&default_now),
    )
}

/// init() and update() for a typed state `S`: the erasure into
/// [`StudyState`] (`Rc<dyn Any>`) the definition stores. update() receives
/// the state shared and returns the next one.
pub fn incremental<S: 'static>(
    init: impl Fn(&StudyInputValues, &StudyComputeContext<'_>) -> S + 'static,
    update: impl Fn(&StudyUpdateInput<'_>, &S, &StudyInputValues, &StudyComputeContext<'_>) -> (S, StudyPointValues) + 'static,
) -> (StudyInitFn, StudyUpdateFn) {
    let init: StudyInitFn = Box::new(move |inputs, ctx| Ok(Rc::new(init(inputs, ctx)) as StudyState));
    let update: StudyUpdateFn = Box::new(move |input, state, inputs, ctx| {
        let state = state.downcast_ref::<S>().ok_or_else(|| "update() received a state of another type".to_string())?;
        let (state, values) = update(input, state, inputs, ctx);
        Ok(StudyUpdateStep { state: Rc::new(state), values })
    });
    (init, update)
}

// ── Definition ──────────────────────────────────────────────────────────────

/// Validate a v2 indicator definition and return a registrable handle. An
/// error names the problem and the fix, so a malformed plugin fails at
/// registration instead of drawing nothing.
///
/// Checks the TypeScript makes that Rust types make unrepresentable: a
/// definition that is not an object, an unknown pane, plot style, line style
/// or dependency, and non-string aliases or keywords.
pub fn define_indicator(definition: IndicatorDefinition) -> Result<IndicatorHandle, DefineIndicatorError> {
    let name = js::trim(&definition.name).to_string();
    if name.is_empty() {
        return Err(DefineIndicatorError::Definition("[raze-charts] defineIndicator() needs a non-empty name".to_string()));
    }
    let fail = |message: &str| Err(DefineIndicatorError::Definition(format!("[raze-charts] defineIndicator(\"{name}\"): {message}")));

    let inputs = normalize_input_schema(&definition.inputs, &name).map_err(DefineIndicatorError::Input)?;

    let incremental = definition.update.is_some();
    if incremental && definition.init.is_none() {
        return fail("update() needs an init(inputs, ctx) that returns the initial state");
    }
    if !incremental && definition.init.is_some() {
        return fail("init() is only used together with update(); add update() or remove init()");
    }
    if !incremental && definition.compute.is_none() {
        return fail("provide compute(bars, inputs, ctx) for full-array studies, or init() + update() for incremental ones");
    }

    let plots = match normalize_plots(&definition.plots) {
        Ok(plots) => plots,
        Err(message) => return fail(&message),
    };
    let plot_ids: Vec<&str> = plots.iter().map(|plot| plot.id.as_str()).collect();
    let fills = match normalize_fills(&definition.fills, &plot_ids) {
        Ok(fills) => fills,
        Err(message) => return fail(&message),
    };
    if definition.levels.iter().any(|level| !level.value.is_finite()) {
        return fail("every level needs a finite value");
    }
    if let Some(StudyRange { min, max }) = definition.range {
        if !min.is_finite() || !max.is_finite() || min >= max {
            return fail("range needs finite min < max");
        }
    }
    if let Some(StudyPrecision::Decimals(precision)) = definition.precision {
        if precision > 16 {
            return fail("precision must be an integer from 0 to 16 or \"price\"");
        }
    }

    if fills.len() > 1 {
        warn(format!(
            "[raze-charts] defineIndicator(\"{name}\"): only the first fill (\"{}\") is painted today; the others are kept on the definition for the plot painter (see docs/capabilities.md).",
            fills[0].id
        ));
    }

    let first_color = plots.first().and_then(|plot| plot.color.clone()).filter(|color| !color.is_empty());
    let levels = definition.levels.clone();
    let indicator = Rc::new(IndicatorDefinition { name: name.clone(), inputs: inputs.clone(), plots, fills, ..definition });

    let mut defaults: StudyInputs = inputs.iter().map(|(id, input)| (id, input.default.clone())).collect();
    if let Some(color) = &first_color {
        defaults.insert("color", color.as_str().into());
    }

    let compute_indicator = indicator.clone();
    let compute_inputs = inputs.clone();
    let compute_color = first_color.unwrap_or_default();
    let mut handle = StudyDefinition::new(name.clone(), indicator.pane, move |bars: &[Bar], values: &StudyInputs, ctx: &StudyComputeContext<'_>| {
        let outputs = run_indicator(&compute_indicator, bars, Some(&strip_length(&compute_inputs, values)), ctx)?;
        let style = IndicatorSeriesStyle { color: compute_color.clone(), ..IndicatorSeriesStyle::default() };
        Ok(StudyComputeResult::Series(indicator_series(&compute_indicator, &outputs, bars.len(), &style).series))
    });
    handle.aliases.clone_from(&indicator.aliases);
    handle.keywords.clone_from(&indicator.keywords);
    handle.defaults = defaults;
    handle.inputs = Some(inputs.clone());
    if let Some(short_title) = indicator.short_title.clone().filter(|title| !title.is_empty()) {
        handle.short_title = Some(short_title.clone());
        handle.label = Some(short_title);
    }
    handle.depends_on.clone_from(&indicator.depends_on);
    handle.range = indicator.range;
    handle.levels = levels.iter().map(to_pane_level).collect();
    if let Some(StudyPrecision::Decimals(precision)) = indicator.precision {
        handle.format_value = Some(Box::new(move |value| js::to_fixed(value, precision as usize)));
    }
    if indicator.format_label.is_some() {
        let label_indicator = indicator.clone();
        let label_inputs = inputs;
        let label_name = name;
        handle.format_label = Some(Box::new(move |values| {
            let resolved = resolve_study_inputs(
                &label_inputs,
                Some(&strip_length(&label_inputs, values)),
                &label_name,
                ResolveInputsOptions::default(),
            )
            .map_err(|error| error.message)?;
            Ok(label_indicator.format_label.as_ref().map(|format| format(&resolved)).unwrap_or_default())
        }));
    }
    handle.indicator = Some(indicator);
    Ok(Rc::new(handle))
}

fn normalize_plots(plots: &[StudyPlotDescriptor]) -> Result<Vec<StudyPlotDescriptor>, String> {
    if plots.is_empty() {
        return Err("plots must list at least one { id, title, style } descriptor".to_string());
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::with_capacity(plots.len());
    for plot in plots {
        if !is_identifier(&plot.id) {
            return Err(format!("plot id \"{}\" must match [A-Za-z][A-Za-z0-9_]*", plot.id));
        }
        if seen.contains(&plot.id.as_str()) {
            return Err(format!("plot id \"{}\" is declared twice", plot.id));
        }
        seen.push(&plot.id);
        debug_assert!(PLOT_STYLES.contains(&plot.style));
        if plot.color.as_deref() == Some("") {
            return Err(format!("plot \"{}\" color must be a CSS colour string", plot.id));
        }
        if plot.line_width.is_some_and(|width| !(width.is_finite() && width > 0.)) {
            return Err(format!("plot \"{}\" lineWidth must be positive", plot.id));
        }
        if plot.base.is_some_and(|base| !base.is_finite()) {
            return Err(format!("plot \"{}\" base must be finite", plot.id));
        }
        let mut plot = plot.clone();
        if plot.title.is_empty() {
            plot.title = humanize_input_id(&plot.id);
        }
        out.push(plot);
    }
    Ok(out)
}

fn normalize_fills(fills: &[StudyFillDescriptor], plot_ids: &[&str]) -> Result<Vec<StudyFillDescriptor>, String> {
    let mut seen: Vec<&str> = Vec::new();
    for fill in fills {
        if fill.id.is_empty() {
            return Err("every fill needs a string id".to_string());
        }
        if seen.contains(&fill.id.as_str()) {
            return Err(format!("fill id \"{}\" is declared twice", fill.id));
        }
        seen.push(&fill.id);
        if fill.color.is_empty() {
            return Err(format!("fill \"{}\" needs a CSS colour", fill.id));
        }
        match &fill.between {
            StudyFillBetween::Plots(a, b) => {
                if !plot_ids.contains(&a.as_str()) || !plot_ids.contains(&b.as_str()) || a == b {
                    return Err(format!(
                        "fill \"{}\" must name two different plots (declared: {})",
                        fill.id,
                        plot_ids.join(", ")
                    ));
                }
            }
            StudyFillBetween::Levels(a, b) => {
                if !a.is_finite() || !b.is_finite() {
                    return Err(format!(
                        "fill \"{}\" needs between: [plotA, plotB] or between: {{ levels: [a, b] }}",
                        fill.id
                    ));
                }
            }
        }
    }
    Ok(fills.to_vec())
}

fn to_pane_level(level: &StudyLevelDescriptor) -> StudyPaneLevel {
    StudyPaneLevel { value: level.value, dashed: level.dashed == Some(true), axis_label: level.axis_label == Some(true) }
}

/// v1 callers always pass `length`; drop it unless the schema declares it.
fn strip_length(schema: &StudyInputSchema, values: &StudyInputs) -> StudyInputArgs {
    let mut out = input_args(values);
    if !schema.contains_key("length") {
        out.remove("length");
    }
    out
}

// ── Running ─────────────────────────────────────────────────────────────────

fn to_nullable(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite())
}

/// Check a compute() result and convert every plot to an aligned
/// `Vec<Option<f64>>`.
pub fn normalize_outputs(definition: &IndicatorDefinition, mut raw: StudyOutputs, length: usize) -> Result<IndicatorOutputArrays, String> {
    let mut out = IndicatorOutputArrays::new();
    for plot in &definition.plots {
        let Some(values) = raw.remove(&plot.id) else {
            return Err(format!(
                "[raze-charts] study \"{}\" compute() returned no values for plot \"{}\"",
                definition.name, plot.id
            ));
        };
        if values.len() != length {
            return Err(format!(
                "[raze-charts] study \"{}\" plot \"{}\" has {} values for {length} bars; outputs must align 1:1 with bars",
                definition.name,
                plot.id,
                values.len()
            ));
        }
        let values = match values {
            StudyValues::Nullable(values) => values,
            StudyValues::Float(values) => values.into_iter().map(|value| to_nullable(Some(value))).collect(),
        };
        out.insert(plot.id.clone(), values);
    }
    Ok(out)
}

/// State and outputs after replaying init()/update() over every bar.
pub struct IndicatorReplay {
    pub outputs: IndicatorOutputArrays,
    /// State after every bar except the last (the forming bar's base).
    pub committed: StudyState,
    /// State after the last bar.
    pub forming: StudyState,
}

/// Run an incremental definition over `bars` from init().
pub fn replay_indicator(
    definition: &IndicatorDefinition,
    bars: &[Bar],
    inputs: &StudyInputValues,
    ctx: &StudyComputeContext<'_>,
) -> Result<IndicatorReplay, String> {
    let (Some(init), Some(update)) = (&definition.init, &definition.update) else {
        return Err(format!("[raze-charts] study \"{}\" has no init() and update()", definition.name));
    };
    let n = bars.len();
    let mut outputs = IndicatorOutputArrays::new();
    for plot in &definition.plots {
        outputs.insert(plot.id.clone(), vec![None; n]);
    }
    let mut state = init(inputs, ctx)?;
    let mut committed = state.clone();
    for (index, bar) in bars.iter().enumerate() {
        if index == n - 1 {
            committed = state.clone();
        }
        let step = update(&StudyUpdateInput { bar, index, bars, mode: StudyUpdateMode::Append }, &state, inputs, ctx)?;
        state = step.state;
        for plot in &definition.plots {
            if let Some(values) = outputs.get_mut(&plot.id) {
                values[index] = to_nullable(step.values.get(&plot.id).copied().flatten());
            }
        }
    }
    Ok(IndicatorReplay { outputs, committed, forming: state })
}

/// Run a definition over `bars` and return one aligned array per plot.
/// Inputs are resolved against the schema (defaults, clamping, documented
/// errors). Incremental definitions without compute() replay update() from
/// init(). For a define_indicator() handle pass `handle.indicator`.
pub fn run_indicator(
    definition: &IndicatorDefinition,
    bars: &[Bar],
    inputs: Option<&StudyInputArgs>,
    ctx: &StudyComputeContext<'_>,
) -> Result<IndicatorOutputArrays, String> {
    let schema = normalize_input_schema(&definition.inputs, &definition.name).map_err(|error| error.message)?;
    let values = resolve_study_inputs(&schema, inputs, &definition.name, ResolveInputsOptions::default()).map_err(|error| error.message)?;
    match &definition.compute {
        Some(compute) => normalize_outputs(definition, compute(bars, &values, ctx)?, bars.len()),
        None => Ok(replay_indicator(definition, bars, &values, ctx)?.outputs),
    }
}

/// Where a painted series reads its values: a plot's outputs, or a level
/// fill's constant (the TypeScript's `ConstantSeries`). The TypeScript
/// shared one array between a plot, its series and its fill edge; here each
/// series owns a copy that the runner updates from its source.
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesSource {
    Plot(String),
    Constant(f64),
}

/// Executes one study instance: full recomputes and single-bar incremental
/// steps. Incremental definitions keep two states: `committed` (every bar
/// before the forming one) and `forming` (after the last bar). A replaced
/// forming bar re-runs update() from `committed`; an appended bar promotes
/// `forming` to `committed` first.
pub struct IndicatorRunner {
    definition: Rc<IndicatorDefinition>,
    inputs: StudyInputValues,
    style: IndicatorSeriesStyle,
    sources: Vec<SeriesSource>,
    values_source: Option<SeriesSource>,
    committed: Option<StudyState>,
    forming: Option<StudyState>,
    /// Bars the outputs and states describe; None while they are stale.
    length: Option<usize>,
}

impl fmt::Debug for IndicatorRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndicatorRunner")
            .field("definition", &self.definition.name)
            .field("inputs", &self.inputs)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

/// The runner behind `IndicatorHandle.createRunner()`.
pub fn create_indicator_runner(
    definition: Rc<IndicatorDefinition>,
    inputs: StudyInputValues,
    style: IndicatorSeriesStyle,
) -> IndicatorRunner {
    IndicatorRunner {
        definition,
        inputs,
        style,
        sources: Vec::new(),
        values_source: None,
        committed: None,
        forming: None,
        length: None,
    }
}

fn source_value_at(outputs: &IndicatorOutputArrays, source: &SeriesSource, index: usize) -> Option<f64> {
    match source {
        SeriesSource::Plot(id) => outputs.get(id).and_then(|values| values.get(index).copied().flatten()),
        SeriesSource::Constant(value) => Some(*value),
    }
}

impl IndicatorRunner {
    /// Recompute every bar. An error when compute()/update() fails or the
    /// outputs are misaligned.
    pub fn full(&mut self, bars: &[Bar], ctx: &StudyComputeContext<'_>) -> Result<IndicatorRun, String> {
        self.length = None;
        let definition = &self.definition;
        let outputs = if definition.update.is_some() {
            let replay = replay_indicator(definition, bars, &self.inputs, ctx)?;
            self.committed = Some(replay.committed);
            self.forming = Some(replay.forming);
            replay.outputs
        } else {
            let Some(compute) = &definition.compute else {
                return Err(format!("[raze-charts] study \"{}\" has no compute()", definition.name));
            };
            normalize_outputs(definition, compute(bars, &self.inputs, ctx)?, bars.len())?
        };
        self.length = Some(bars.len());
        let built = indicator_series(definition, &outputs, bars.len(), &self.style);
        self.sources = built.sources;
        self.values_source = built
            .series
            .iter()
            .zip(&self.sources)
            .find(|(item, _)| item.style != Some(StudySeriesStyle::Band))
            .map(|(_, source)| source.clone())
            .or_else(|| definition.plots.first().map(|plot| SeriesSource::Plot(plot.id.clone())));
        let values = match &self.values_source {
            Some(SeriesSource::Plot(id)) => outputs.get(id).cloned().unwrap_or_default(),
            Some(SeriesSource::Constant(value)) => vec![Some(*value); bars.len()],
            None => Vec::new(),
        };
        Ok(IndicatorRun { series: built.series, outputs, values })
    }

    /// Advance by exactly one update() call for an appended bar or a
    /// replaced forming bar, updating the arrays [`full`](IndicatorRunner::full)
    /// returned (held by the caller) in place. Ok(false) when only a full
    /// recompute can bring the outputs up to date.
    pub fn tick(
        &mut self,
        bars: &[Bar],
        mode: StudyUpdateMode,
        ctx: &StudyComputeContext<'_>,
        series: &mut [StudySeries],
        outputs: &mut IndicatorOutputArrays,
        values: &mut Vec<Option<f64>>,
    ) -> Result<bool, String> {
        let n = bars.len();
        let Some(update) = &self.definition.update else { return Ok(false) };
        let expected = if mode == StudyUpdateMode::Append { n.checked_sub(1) } else { Some(n) };
        if n == 0 || self.length.is_none() || self.length != expected {
            return Ok(false);
        }
        // After an append the old forming bar is final: its state becomes the base.
        let base = if mode == StudyUpdateMode::Append { self.forming.clone() } else { self.committed.clone() };
        let Some(base) = base else { return Ok(false) };
        let index = n - 1;
        let step = match update(&StudyUpdateInput { bar: &bars[index], index, bars, mode }, &base, &self.inputs, ctx) {
            Ok(step) => step,
            Err(error) => {
                self.length = None;
                return Err(error);
            }
        };
        if mode == StudyUpdateMode::Append {
            self.committed = Some(base);
        }
        self.forming = Some(step.state);
        for plot in &self.definition.plots {
            let Some(plot_values) = outputs.get_mut(&plot.id) else { continue };
            plot_values.resize(n, None);
            plot_values[index] = to_nullable(step.values.get(&plot.id).copied().flatten());
        }
        for (item, source) in series.iter_mut().zip(&self.sources) {
            item.values.resize(n, None);
            item.values[index] = source_value_at(outputs, source, index);
        }
        if let Some(source) = &self.values_source {
            values.resize(n, None);
            values[index] = source_value_at(outputs, source, index);
        }
        self.length = Some(n);
        Ok(true)
    }

    /// Mark the outputs stale (the next tick asks for a full recompute).
    pub fn invalidate(&mut self) {
        self.length = None;
    }
}

// ── Series ──────────────────────────────────────────────────────────────────

/// Style inputs for indicator_series().
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IndicatorSeriesStyle {
    /// Colour of the first plot (the study colour); other plots use their own
    /// or the palette.
    pub color: String,
    pub palette: Vec<String>,
    /// Palette index of the first plot.
    pub palette_offset: usize,
    pub overrides: Option<InputMap<StudyPlotOverride>>,
}

/// What indicator_series() builds: the painted series and, aligned with
/// them, where each reads its values.
#[derive(Debug, Clone, PartialEq)]
pub struct IndicatorSeries {
    pub series: Vec<StudySeries>,
    pub sources: Vec<SeriesSource>,
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

/// Map plot outputs onto painter series. Hidden plots stay in the outputs
/// but are not painted; `histogram`/`columns` paint as bars and every other
/// style as a line (the requested style travels on `plot_style`). The first
/// fill becomes a `band` pair copying the plot arrays, which the painter
/// fills.
pub fn indicator_series(
    definition: &IndicatorDefinition,
    outputs: &IndicatorOutputArrays,
    length: usize,
    style: &IndicatorSeriesStyle,
) -> IndicatorSeries {
    let palette = &style.palette;
    let mut series = Vec::new();
    let mut sources = Vec::new();
    for (index, plot) in definition.plots.iter().enumerate() {
        let override_ = style.overrides.as_ref().and_then(|overrides| overrides.get(&plot.id));
        if override_.and_then(|o| o.visible).or(plot.visible) == Some(false) {
            continue;
        }
        let palette_color = (!palette.is_empty()).then(|| palette[(style.palette_offset + index) % palette.len()].as_str());
        let color = non_empty(override_.and_then(|o| o.color.as_deref()))
            .or_else(|| if index == 0 { non_empty(Some(&style.color)) } else { None })
            .or_else(|| non_empty(plot.color.as_deref()))
            .or_else(|| non_empty(palette_color))
            .unwrap_or(&style.color)
            .to_string();
        let histogram = matches!(plot.style, StudyPlotStyle::Histogram | StudyPlotStyle::Columns);
        series.push(StudySeries {
            id: Some(plot.id.clone()),
            name: Some(plot.title.clone()),
            values: outputs.get(&plot.id).cloned().unwrap_or_default(),
            style: Some(if histogram { StudySeriesStyle::Histogram } else { StudySeriesStyle::Line }),
            plot_style: Some(plot.style),
            color: Some(color),
            line_width: override_.and_then(|o| o.line_width).or(plot.line_width),
            line_style: override_.and_then(|o| o.line_style).or(plot.line_style),
            base: plot.base,
            in_legend: (plot.in_legend == Some(false)).then_some(false),
            ..StudySeries::default()
        });
        sources.push(SeriesSource::Plot(plot.id.clone()));
    }

    if let Some(fill) = definition.fills.first() {
        let edge = |values: Vec<Option<f64>>| StudySeries {
            values,
            style: Some(StudySeriesStyle::Band),
            color: Some(fill.color.clone()),
            in_legend: Some(false),
            fill: Some(fill.id.clone()),
            name: fill.title.clone().filter(|title| !title.is_empty()),
            ..StudySeries::default()
        };
        match &fill.between {
            StudyFillBetween::Plots(a, b) => {
                for id in [a, b] {
                    series.push(edge(outputs.get(id).cloned().unwrap_or_default()));
                    sources.push(SeriesSource::Plot(id.clone()));
                }
            }
            StudyFillBetween::Levels(a, b) => {
                for value in [*a, *b] {
                    series.push(edge(vec![Some(value); length]));
                    sources.push(SeriesSource::Constant(value));
                }
            }
        }
    }
    IndicatorSeries { series, sources }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studies::console::capture;
    use crate::studies::inputs::{
        bool, color, float, int, price, resolution, select, session, source, symbol, text, time, StudyInputErrorCode,
        StudyNumberInputOptions,
    };
    use crate::studies::types::{StudyInput, StudyInputKind, StudyInputPrimitive, StudyPane, StudySelectOption, StudySource};

    fn plot(id: &str) -> StudyPlotDescriptor {
        StudyPlotDescriptor::new(id, "V", StudyPlotStyle::Line)
    }

    fn nulls_compute() -> Option<crate::studies::types::IndicatorComputeFn> {
        Some(Box::new(|bars, _, _| Ok([("v", StudyValues::Nullable(vec![None; bars.len()]))].into_iter().collect())))
    }

    fn base(inputs: StudyInputSchema) -> IndicatorDefinition {
        IndicatorDefinition {
            name: "Bad".into(),
            pane: StudyPane::Pane,
            inputs,
            plots: vec![plot("v")],
            compute: nulls_compute(),
            ..Default::default()
        }
    }

    fn bar(i: f64, close: f64) -> Bar {
        Bar { time: 1_700_000_000_000. + i * 60_000., open: close - 0.5, high: close + 1., low: close - 1., close, volume: Some(100. + i) }
    }

    fn series(n: usize) -> Vec<Bar> {
        (0..n).map(|i| bar(i as f64, 100. + (i as f64 / 3.).sin() * 5. + i as f64 * 0.1)).collect()
    }

    // tests/study-contract.mjs, "Schema validation at registration". An
    // unknown input type, pane, plot style or dependency (`"integer"`,
    // `"top"`, `"spline"`, `"bars"`) is not representable in Rust.
    #[test]
    fn schema_validation_at_registration() {
        let bad = |inputs: Vec<(&str, StudyInput)>, fragment: &str| {
            let error = define_indicator(base(inputs.into_iter().collect())).unwrap_err();
            match error {
                DefineIndicatorError::Input(error) => {
                    assert!(error.code == StudyInputErrorCode::InvalidSchema && error.message.contains(fragment), "{}", error.message)
                }
                other => panic!("expected a StudyInputError, got {other}"),
            }
        };
        let min = |min: f64, max: Option<f64>| StudyNumberInputOptions { min: Some(min), max, ..Default::default() };
        bad(vec![("9lives", int(1., Default::default()))], "ids must match");
        bad(vec![("n", int(0., min(1., None)))], "outside [1");
        bad(vec![("n", int(1., min(5., Some(2.))))], "min (5) is greater than max (2)");
        bad(vec![("n", select(Vec::new(), Some("a"), Default::default()))], "non-empty options");
        let mut typical = source(StudySource::Close, Default::default());
        typical.default = "typical".into();
        bad(vec![("n", typical)], "not a valid source value");
        bad(vec![("n", session("9:30-16:00", Default::default()))], "not a valid session value");
        let fraction = StudyInput { default: StudyInputPrimitive::Number(1.5), ..int(1., Default::default()) };
        bad(vec![("n", fraction)], "default 1.5 is not a valid int value");
        let doubled = select(vec!["a".into(), "a".into()], None, Default::default());
        bad(vec![("n", doubled)], "select option values must be unique");

        let fails_with = |definition: IndicatorDefinition, fragment: &str| {
            let error = define_indicator(definition).unwrap_err();
            assert!(matches!(&error, DefineIndicatorError::Definition(message) if message.contains(fragment)), "{error}");
        };
        let valid = || base(StudyInputSchema::new());
        fails_with(IndicatorDefinition { name: String::new(), ..valid() }, "non-empty name");
        fails_with(IndicatorDefinition { plots: Vec::new(), ..valid() }, "plots must list at least one");
        fails_with(IndicatorDefinition { plots: vec![plot("v"), plot("v")], ..valid() }, "plot id \"v\" is declared twice");
        fails_with(IndicatorDefinition { compute: None, ..valid() }, "provide compute(bars, inputs, ctx)");
        let (_, update) = incremental(|_, _| 0, |_, state: &i32, _, _| (*state, StudyPointValues::new()));
        fails_with(IndicatorDefinition { compute: None, update: Some(update), ..valid() }, "update() needs an init");
        let (init, _) = incremental(|_, _| 0, |_, state: &i32, _, _| (*state, StudyPointValues::new()));
        fails_with(IndicatorDefinition { init: Some(init), ..valid() }, "init() is only used together with update()");
        let fill = StudyFillDescriptor { id: "f".into(), title: None, between: StudyFillBetween::Plots("v".into(), "w".into()), color: "#000".into() };
        fails_with(IndicatorDefinition { fills: vec![fill], ..valid() }, "must name two different plots");
        fails_with(IndicatorDefinition { plots: vec![StudyPlotDescriptor { color: Some(String::new()), ..plot("v") }], ..valid() }, "color must be a CSS colour string");
        fails_with(IndicatorDefinition { plots: vec![StudyPlotDescriptor { line_width: Some(0.), ..plot("v") }], ..valid() }, "lineWidth must be positive");
        fails_with(IndicatorDefinition { plots: vec![plot("9v")], ..valid() }, "must match [A-Za-z][A-Za-z0-9_]*");
        fails_with(IndicatorDefinition { range: Some(StudyRange { min: 1., max: 1. }), ..valid() }, "range needs finite min < max");
        fails_with(IndicatorDefinition { precision: Some(StudyPrecision::Decimals(17)), ..valid() }, "precision must be an integer from 0 to 16");
        fails_with(
            IndicatorDefinition { levels: vec![StudyLevelDescriptor { value: f64::NAN, ..Default::default() }], ..valid() },
            "every level needs a finite value",
        );
    }

    // "Every input type resolves" (the registration half; the store half is
    // in study_store).
    #[test]
    fn every_input_type_normalizes() {
        let schema: StudyInputSchema = [
            ("n", int(3., Default::default())),
            ("f", float(1.5, Default::default())),
            ("b", bool(true, Default::default())),
            ("s", source(StudySource::Hlc3, Default::default())),
            ("o", select(vec![StudySelectOption::titled("a", "Alpha"), StudySelectOption::titled("b", "Beta")], None, Default::default())),
            ("c", color("#ff0000", Default::default())),
            ("sess", session("0930-1600:23456", Default::default())),
            ("t", time(1_700_000_000., Default::default())),
            ("p", price(101.25, Default::default())),
            ("sym", symbol("MSFT", Default::default())),
            ("r", resolution("1D", Default::default())),
            ("x", text("note", Default::default())),
        ]
        .into_iter()
        .collect();
        let probe = define_indicator(IndicatorDefinition {
            name: "Every input".into(),
            pane: StudyPane::Pane,
            inputs: schema,
            plots: vec![StudyPlotDescriptor::new("v", "", StudyPlotStyle::Line)],
            compute: Some(Box::new(|bars, _, _| Ok([("v", StudyValues::Nullable(vec![Some(0.); bars.len()]))].into_iter().collect()))),
            ..Default::default()
        })
        .unwrap();
        let inputs = probe.inputs.as_ref().unwrap();
        assert!(inputs.len() == 12 && inputs.get("sess").unwrap().title == "Sess", "all 12 input types normalize, with titles from ids");
        assert_eq!(probe.indicator.as_ref().unwrap().plots[0].title, "V", "empty plot titles are filled from the id");
        assert_eq!(probe.defaults.get("o"), Some(&StudyInputPrimitive::String("a".into())), "select defaults to its first option");
        assert!(matches!(inputs.get("o").unwrap().kind, StudyInputKind::Select { .. }));
    }

    fn channel() -> IndicatorHandle {
        define_indicator(IndicatorDefinition {
            name: "Channel".into(),
            pane: StudyPane::Overlay,
            inputs: [("width", float(2., StudyNumberInputOptions { min: Some(0.), ..Default::default() }))].into_iter().collect(),
            plots: vec![
                StudyPlotDescriptor { color: Some("#26a69a".into()), line_width: Some(2.), ..StudyPlotDescriptor::new("upper", "Upper", StudyPlotStyle::Line) },
                StudyPlotDescriptor {
                    color: Some("#ef5350".into()),
                    line_style: Some(StudyLineStyle::Dashed),
                    ..StudyPlotDescriptor::new("lower", "Lower", StudyPlotStyle::Line)
                },
            ],
            fills: vec![StudyFillDescriptor {
                id: "band".into(),
                title: Some("Channel".into()),
                between: StudyFillBetween::Plots("upper".into(), "lower".into()),
                color: "#2962ff".into(),
            }],
            compute: Some(Box::new(|bars, inputs, _| {
                let width = inputs.get("width").and_then(StudyInputPrimitive::as_f64).unwrap_or(0.);
                let upper: Vec<f64> = bars.iter().map(|bar| bar.close + width).collect();
                let lower: Vec<Option<f64>> = bars.iter().enumerate().map(|(i, bar)| (i > 0).then_some(bar.close - width)).collect();
                Ok([("upper", StudyValues::Float(upper)), ("lower", StudyValues::Nullable(lower))].into_iter().collect())
            })),
            ..Default::default()
        })
        .unwrap()
    }

    // "compute-only v2 and fill-between series": the parts on the handle.
    #[test]
    fn handles_map_onto_the_v1_definition() {
        // Handles also work as plain v1 definitions (screeners, other hosts).
        let handle = channel();
        let bars = series(3);
        let ctx = create_study_context(StudyContextFields::default());
        let inputs: StudyInputs = [("length", 0.0.into()), ("width", 1.0.into())].into_iter().collect();
        let StudyComputeResult::Series(direct) = handle.compute(&bars, &inputs, &ctx).unwrap() else { panic!("series") };
        assert!(direct.len() == 4 && direct[0].values[0] == Some(bars[0].close + 1.), "handle.compute() is a working full-array fallback");
        assert_eq!(direct[2].fill.as_deref(), Some("band"));
        assert_eq!(handle.defaults.get("color"), Some(&StudyInputPrimitive::String("#26a69a".into())), "the first plot colour is the study colour");

        let (init, update) = incremental(|_, _| 0usize, |input, _: &usize, _, _| (input.index, [("v", Some(input.index as f64))].into_iter().collect()));
        let zone = define_indicator(IndicatorDefinition {
            name: "Zone".into(),
            pane: StudyPane::Pane,
            range: Some(StudyRange { min: 0., max: 100. }),
            levels: vec![
                StudyLevelDescriptor { value: 30., axis_label: Some(true), ..Default::default() },
                StudyLevelDescriptor { value: 70., dashed: Some(true), ..Default::default() },
            ],
            precision: Some(StudyPrecision::Decimals(1)),
            plots: vec![plot("v")],
            fills: vec![StudyFillDescriptor { id: "zone".into(), title: None, between: StudyFillBetween::Levels(30., 70.), color: "#7e57c2".into() }],
            init: Some(init),
            update: Some(update),
            ..Default::default()
        })
        .unwrap();
        assert!(
            zone.range.unwrap().max == 100. && zone.levels.len() == 2 && zone.levels[0].axis_label && zone.levels[1].dashed,
            "range and levels map onto the v1 definition"
        );
        assert_eq!(zone.format_value.as_ref().unwrap()(12.345), "12.3", "precision maps onto formatValue");

        let (_, warnings) = capture(|| {
            define_indicator(IndicatorDefinition {
                name: "Two fills".into(),
                pane: StudyPane::Pane,
                plots: vec![plot("a"), plot("b")],
                fills: vec![
                    StudyFillDescriptor { id: "f1".into(), title: None, between: StudyFillBetween::Plots("a".into(), "b".into()), color: "#000".into() },
                    StudyFillDescriptor { id: "f2".into(), title: None, between: StudyFillBetween::Levels(0., 1.), color: "#111".into() },
                ],
                compute: Some(Box::new(|bars, _, _| {
                    Ok([("a", StudyValues::Float(vec![0.; bars.len()])), ("b", StudyValues::Float(vec![1.; bars.len()]))].into_iter().collect())
                })),
                ..Default::default()
            })
            .unwrap()
        });
        assert!(warnings.len() == 1 && warnings[0].contains("only the first fill"), "additional fills warn instead of being dropped silently");
    }

    #[test]
    fn run_indicator_replays_and_checks_alignment() {
        let (init, update) = incremental(
            |_, _| 0.,
            |input, sum: &f64, _, _| {
                let next = sum + input.bar.close;
                (next, [("v", Some(next))].into_iter().collect())
            },
        );
        let running = IndicatorDefinition { name: "Sum".into(), plots: vec![plot("v")], init: Some(init), update: Some(update), ..Default::default() };
        let bars = series(4);
        let ctx = create_study_context(StudyContextFields::default());
        let outputs = run_indicator(&running, &bars, None, &ctx).unwrap();
        let mut sum = 0.;
        let expected: Vec<Option<f64>> = bars.iter().map(|bar| {
            sum += bar.close;
            Some(sum)
        }).collect();
        assert_eq!(outputs.get("v"), Some(&expected), "incremental definitions without compute() replay update() from init()");

        let misaligned = IndicatorDefinition {
            name: "Misaligned".into(),
            plots: vec![plot("v")],
            compute: Some(Box::new(|_, _, _| Ok([("v", StudyValues::Nullable(vec![Some(1.)]))].into_iter().collect()))),
            ..Default::default()
        };
        assert!(run_indicator(&misaligned, &bars, None, &ctx).unwrap_err().contains("has 1 values for 4 bars"));
        let missing = IndicatorDefinition { name: "Missing".into(), plots: vec![plot("w")], compute: nulls_compute(), ..Default::default() };
        assert!(run_indicator(&missing, &bars, None, &ctx).unwrap_err().contains("returned no values for plot \"w\""));
    }
}
