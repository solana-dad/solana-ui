//! Port of raze-charts `src/studies/StudyStore.ts`.
//!
//! Active studies on a chart. Recomputes when bars change; overlay studies
//! share the price pane, pane studies render in per-definition sub-panes.
//! Which studies exist at all is the StudyRegistry's business — this store
//! only tracks live instances.
//!
//! Two contracts run here (docs/indicators.md):
//!   - v1 StudyDefinition: full-array compute(bars, inputs, ctx), with an
//!     optional typed `inputs` schema. EMA/SMA/RSI keep an O(1) tick path.
//!   - v2 IndicatorDefinition (define_indicator): typed inputs and plot
//!     descriptors; incremental definitions advance with one update() call
//!     per appended bar or forming-bar replacement and never recompute on
//!     ticks.
//!
//! Undo history stores specs (id, name, length, colour, flags, inputs), never
//! computed arrays: restoring a study recomputes it.
//!
//! Rust shapes. The store does not hold the chart context: a method that
//! reads the bars, requests a paint or allocates an id takes `ctx`. The
//! context subscriptions are methods the chart calls from its event pump
//! ([`StudyStore::on_data_changed`], [`StudyStore::on_range_changed`],
//! [`StudyStore::on_viewport_changed`], [`StudyStore::on_timezone_changed`]).
//! The `changed` delegate is a queue of [`StudyChange`]s the owner drains
//! with [`StudyStore::take_changes`]. The throttle timer is a deadline:
//! [`StudyStore::next_recompute_at`] says when, and
//! [`StudyStore::poll_recompute`] runs the throttled recompute once it is
//! due. Undo steps go to a `history` argument (the chart's
//! `CommandStack<Chart>`, through [`StudyHistory`]); they reach the store
//! back through [`StudyHost`].

use std::collections::HashMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::core::command_stack::{Command, CommandStack};
use crate::core::context::{ChartContext, ViewportChange};
use crate::core::ids::{id_slug, IdNamespace, NextIdOptions};
use crate::studies::calc::{rsi_state, source_value};
use crate::studies::console::warn;
use crate::studies::define_indicator::{
    create_indicator_runner, IndicatorOutputArrays, IndicatorRunner, IndicatorSeriesStyle, StudyPlotOverride,
};
use crate::studies::inputs::{
    describe_input_value, input_args, resolve_study_inputs, ResolveInputsOptions, StudyInputArg, StudyInputArgs,
    StudyInputClamp, StudyInputError, StudyInputErrorCode,
};
use crate::studies::registry::{builtin_studies, StudyRegistry};
use crate::studies::types::{
    InputMap, StudyChange, StudyChangeKind, StudyComputeContext, StudyComputeResult, StudyDefinition, StudyDependency,
    StudyInputPrimitive, StudyInputValues, StudyPane, StudyPlotStyles, StudySeries, StudySeriesStyle, StudySource,
    StudyUpdateMode,
};
use crate::types::Bar;

/// Studies are registry-driven; any registered name is valid.
#[deprecated = "studies are registry-driven; any registered name is valid"]
pub type StudyKind = String;

/// What to do with inputs that do not validate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InvalidInputs {
    /// Fail with a StudyInputError and add nothing.
    #[default]
    Throw,
    /// Drop unknown ids and use the declared default for invalid values, log
    /// one warning per study and record it on `StudyInstance::input_warning`.
    /// load() uses this, as do restore() and undo/redo, so a plugin whose
    /// input schema evolved cannot break a saved layout.
    Default,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StudySpec {
    /// Internal snapshot restore id; regular callers should let the store
    /// allocate it.
    pub id: Option<String>,
    /// Study name resolved against the registry (built-ins + custom).
    pub name: String,
    /// 0 / absent → the definition's default length.
    pub length: Option<f64>,
    /// "" / absent → the definition's default color.
    pub color: Option<String>,
    pub lock: Option<bool>,
    pub force_overlay: Option<bool>,
    /// Input values, validated by the store. Definitions with an input
    /// schema coerce them and clamp numbers to min/max; unknown ids and
    /// wrongly typed values are invalid. Definitions without a schema
    /// receive numbers, strings and booleans on top of their defaults; other
    /// values are invalid. `invalid_inputs` decides what happens to invalid
    /// inputs.
    pub inputs: Option<StudyInputArgs>,
    /// What to do with inputs that do not validate (default `Throw`).
    pub invalid_inputs: Option<InvalidInputs>,
    /// Per-plot style overrides for v2 indicators, keyed by plot id.
    pub plots: Option<InputMap<StudyPlotOverride>>,
    /// Per-plot colour / width / visibility overrides from createStudy
    /// `overrides` or `studies_overrides`, keyed by plot reference (see
    /// StudyPlotStyles). Applied onto the computed series of any study.
    pub plot_styles: Option<StudyPlotStyles>,
    /// Add without an undo step (TradingView `options.disableUndo`).
    pub disable_undo: bool,
}

impl StudySpec {
    /// `{ name }`.
    pub fn named(name: &str) -> StudySpec {
        StudySpec { name: name.to_string(), ..StudySpec::default() }
    }
}

/// What undo history and snapshots keep for a study: its spec, never its
/// values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudySnapshot {
    pub id: String,
    pub name: String,
    pub length: f64,
    pub color: String,
    pub lock: bool,
    pub force_overlay: bool,
    pub inputs: StudyInputValues,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plots: Option<InputMap<StudyPlotOverride>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plot_styles: Option<StudyPlotStyles>,
}

/// Editable study properties for update().
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StudyPatch {
    /// Merged over the current inputs and validated like createStudy() inputs.
    pub inputs: Option<StudyInputValues>,
    pub length: Option<f64>,
    pub color: Option<String>,
    pub plots: Option<InputMap<StudyPlotOverride>>,
}

#[derive(Debug)]
pub struct StudyInstance {
    pub id: String,
    pub def: Rc<StudyDefinition>,
    /// Canonical definition name (legend label prefix).
    pub name: String,
    /// Length shorthand: a schema's `length` input when it declares one;
    /// otherwise the requested or default length (14 for v1 definitions
    /// without a default, 0 for schema definitions without one).
    pub length: f64,
    pub color: String,
    /// Values aligned with context.bars; None during warm-up.
    pub values: Vec<Option<f64>>,
    pub series: Vec<StudySeries>,
    pub lock: bool,
    pub force_overlay: bool,
    /// Effective inputs: definition defaults merged with the caller's values
    /// (what save() persists).
    pub inputs: StudyInputValues,
    /// Per-plot overrides (v2 indicators).
    pub plots: Option<InputMap<StudyPlotOverride>>,
    /// Per-plot styles by plot reference, applied onto `series` after every
    /// compute.
    pub plot_styles: Option<StudyPlotStyles>,
    /// Every plot's values by plot id, including hidden plots (v2 indicators).
    pub outputs: Option<IndicatorOutputArrays>,
    /// Why the last compute/update failed, or None.
    pub error: Option<String>,
    /// Set when restored inputs no longer validated and were replaced by
    /// their defaults (`InvalidInputs::Default`): which inputs, and why.
    pub input_warning: Option<String>,
}

const FALLBACK_COLORS: &[&str] = &["#f5a623", "#26a69a", "#2962ff", "#e040fb", "#7E57C2"];
/// Minimum spacing between context-driven recomputes (pan, zoom,
/// requestRecompute).
pub const STUDY_RECOMPUTE_THROTTLE_MS: f64 = 100.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinKind {
    Ema,
    Sma,
    Rsi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarsMutation {
    None,
    Append,
    ReplaceLast,
    Full,
}

/// The TypeScript also kept the array itself (`ref`) and took any new array
/// for a full change; a Rust `Vec` has no identity that survives a push, so
/// a wholesale replacement is told by the fingerprints, or announced with
/// [`StudyStore::on_bars_replaced`].
#[derive(Debug, Clone, Default)]
struct BarsSnapshot {
    length: usize,
    first: Option<Bar>,
    penultimate: Option<Bar>,
    last: Option<Bar>,
}

#[derive(Debug, Default)]
struct RsiRuntime {
    avg_gains: Vec<Option<f64>>,
    avg_losses: Vec<Option<f64>>,
}

#[derive(Debug, Default)]
struct StudyRuntime {
    kind: Option<BuiltinKind>,
    rsi: Option<RsiRuntime>,
    /// v2 indicators (define_indicator handles).
    runner: Option<IndicatorRunner>,
}

/// The kind of a canonical built-in EMA/SMA/RSI definition.
fn builtin_kind(def: &Rc<StudyDefinition>) -> Option<BuiltinKind> {
    builtin_studies().iter().find(|builtin| Rc::ptr_eq(builtin, def)).and_then(|builtin| {
        match builtin.name.to_lowercase().as_str() {
            "ema" => Some(BuiltinKind::Ema),
            "sma" => Some(BuiltinKind::Sma),
            "rsi" => Some(BuiltinKind::Rsi),
            _ => None,
        }
    })
}

/// `sameBar`: every field equal (NaN never equals itself, as `===`).
fn same_bar(bar: Option<&Bar>, value: Option<&Bar>) -> bool {
    match (bar, value) {
        (Some(bar), Some(value)) => bar == value,
        (None, None) => true,
        _ => false,
    }
}

/// The close as the calc kernels read it: zero/negative are values,
/// non-finite is a gap.
fn close_of(bar: &Bar) -> f64 {
    source_value(bar, StudySource::Close)
}

/// A StudyInputError's message without its `[raze-charts] study "X" input
/// "y": ` prefix.
fn input_error_detail(error: &StudyInputError) -> &str {
    let at = error.input.as_ref().map(|input| format!(" input \"{input}\"")).unwrap_or_default();
    let prefix = format!("[raze-charts] study \"{}\"{at}: ", error.study);
    error.message.strip_prefix(&prefix).unwrap_or(&error.message)
}

/// The spec an instance is built from: a StudySpec, a snapshot, or an edit.
struct InstanceSpec<'a> {
    id: Option<&'a str>,
    length: Option<f64>,
    color: Option<&'a str>,
    lock: Option<bool>,
    force_overlay: Option<bool>,
    inputs: Option<StudyInputArgs>,
    plots: Option<&'a InputMap<StudyPlotOverride>>,
    plot_styles: Option<&'a StudyPlotStyles>,
}

impl<'a> InstanceSpec<'a> {
    fn of_spec(spec: &'a StudySpec) -> InstanceSpec<'a> {
        InstanceSpec {
            id: spec.id.as_deref(),
            length: spec.length,
            color: spec.color.as_deref(),
            lock: spec.lock,
            force_overlay: spec.force_overlay,
            inputs: spec.inputs.clone(),
            plots: spec.plots.as_ref(),
            plot_styles: spec.plot_styles.as_ref(),
        }
    }

    fn of_snapshot(snapshot: &'a StudySnapshot) -> InstanceSpec<'a> {
        InstanceSpec {
            id: Some(&snapshot.id),
            length: Some(snapshot.length),
            color: Some(&snapshot.color),
            lock: Some(snapshot.lock),
            force_overlay: Some(snapshot.force_overlay),
            inputs: Some(input_args(&snapshot.inputs)),
            plots: snapshot.plots.as_ref(),
            plot_styles: snapshot.plot_styles.as_ref(),
        }
    }
}

/// JavaScript truthiness of an optional number (`x || fallback`).
fn truthy(value: Option<f64>) -> Option<f64> {
    value.filter(|value| *value != 0. && !value.is_nan())
}

// ── History ─────────────────────────────────────────────────────────────────

/// What a study undo step needs from the object that owns the store (the
/// chart): the store and the context it computes against, borrowed together.
pub trait StudyHost {
    fn study_parts(&mut self) -> (&mut StudyStore, &mut ChartContext);
}

/// Where the store records its undo steps (the TypeScript's `commands`).
/// Implemented by `CommandStack<H>` for any [`StudyHost`] `H`.
pub trait StudyHistory {
    fn push_study_command(&mut self, command: StudyCommand);
}

impl<H: StudyHost + 'static> StudyHistory for CommandStack<H> {
    fn push_study_command(&mut self, command: StudyCommand) {
        self.push(Box::new(command));
    }
}

/// One side of a study undo step.
#[derive(Debug, Clone)]
enum StudyStep {
    Remove(String),
    Restore(Vec<(StudySnapshot, usize)>),
    Clear,
    Reapply(String, StudySnapshot),
}

impl StudyStep {
    /// Run the step. The mutations it makes record nothing (the TypeScript's
    /// pushes were dropped by the executing stack).
    fn run(&self, store: &mut StudyStore, ctx: &mut ChartContext) {
        match self {
            StudyStep::Remove(id) => {
                store.remove(ctx, None, id);
            }
            StudyStep::Restore(snapshots) => {
                for (snapshot, index) in snapshots {
                    store.restore(ctx, snapshot, Some(*index));
                }
            }
            StudyStep::Clear => store.clear(ctx, None),
            StudyStep::Reapply(id, snapshot) => store.reapply(ctx, id, snapshot),
        }
    }
}

/// A study undo step: its spec snapshots, never computed values.
#[derive(Debug, Clone)]
pub struct StudyCommand {
    undo: StudyStep,
    redo: StudyStep,
}

impl StudyCommand {
    /// Undo on the store directly (a host that keeps its own history).
    pub fn undo_on(&self, store: &mut StudyStore, ctx: &mut ChartContext) {
        self.undo.run(store, ctx);
    }

    /// Redo on the store directly.
    pub fn redo_on(&self, store: &mut StudyStore, ctx: &mut ChartContext) {
        self.redo.run(store, ctx);
    }
}

impl<H: StudyHost> Command<H> for StudyCommand {
    fn undo(&mut self, host: &mut H) -> Result<(), String> {
        let (store, ctx) = host.study_parts();
        self.undo.run(store, ctx);
        Ok(())
    }

    fn redo(&mut self, host: &mut H) -> Result<(), String> {
        let (store, ctx) = host.study_parts();
        self.redo.run(store, ctx);
        Ok(())
    }
}

// ── Store ───────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
pub struct StudyStore {
    pub registry: StudyRegistry,
    items: Vec<StudyInstance>,
    runtimes: HashMap<String, StudyRuntime>,
    bars_snapshot: BarsSnapshot,
    pending_recompute: Vec<String>,
    /// When the throttled recompute runs (the TypeScript's timer), in
    /// `ctx.now()` milliseconds.
    recompute_timer: Option<f64>,
    last_recompute_at: Option<f64>,
    changes: Vec<StudyChange>,
}

impl StudyStore {
    /// A store over the built-in catalogue, for a context without bars yet.
    pub fn new() -> StudyStore {
        StudyStore::default()
    }

    /// The TypeScript constructor: a registry, and the context's current bars
    /// as the baseline of the next data change.
    pub fn with_registry(ctx: &ChartContext, registry: StudyRegistry) -> StudyStore {
        let mut store = StudyStore { registry, ..StudyStore::default() };
        store.bars_snapshot = capture_bars(&ctx.bars);
        store
    }

    pub fn list(&self) -> &[StudyInstance] {
        &self.items
    }

    pub fn get(&self, id: &str) -> Option<&StudyInstance> {
        self.items.iter().find(|study| study.id == id)
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|study| study.id == id)
    }

    /// Distinct definitions of active sub-pane studies, in insertion order.
    pub fn pane_defs(&self) -> Vec<Rc<StudyDefinition>> {
        let mut out: Vec<Rc<StudyDefinition>> = Vec::new();
        for s in &self.items {
            if s.def.pane == StudyPane::Pane && !s.force_overlay && !out.iter().any(|d| Rc::ptr_eq(d, &s.def)) {
                out.push(s.def.clone());
            }
        }
        out
    }

    /// Instances rendered in the sub-pane of `def`.
    pub fn pane_studies(&self, def: &Rc<StudyDefinition>) -> Vec<&StudyInstance> {
        self.items.iter().filter(|s| Rc::ptr_eq(&s.def, def)).collect()
    }

    /// The changes since the last call (the `changed` delegate): every add,
    /// remove, input/style change, recompute and compute error.
    pub fn take_changes(&mut self) -> Vec<StudyChange> {
        std::mem::take(&mut self.changes)
    }

    /// Returns the new study id, or None when `spec.name` is not in the
    /// registry or `spec.id` is already live. A StudyInputError for invalid
    /// inputs unless `spec.invalid_inputs` is `Default`.
    pub fn add(
        &mut self,
        ctx: &mut ChartContext,
        history: Option<&mut dyn StudyHistory>,
        spec: StudySpec,
    ) -> Result<Option<String>, StudyInputError> {
        let Some(def) = self.registry.resolve(&spec.name) else { return Ok(None) };
        if spec.id.as_deref().is_some_and(|id| self.has(id)) {
            return Ok(None);
        }
        let mut study = self.instantiate(&def, InstanceSpec::of_spec(&spec), self.items.len(), spec.invalid_inputs.unwrap_or_default())?;
        let id = match &spec.id {
            Some(id) => {
                ctx.ids.reserve(IdNamespace::Study, id);
                id.clone()
            }
            None => {
                let label = format!("study_{}", id_slug(&def.name));
                let is_taken = |candidate: &str| self.has(candidate);
                match ctx.ids.next(IdNamespace::Study, NextIdOptions { label: Some(&label), is_taken: Some(&is_taken) }) {
                    Ok(id) => id,
                    Err(error) => {
                        warn(error);
                        return Ok(None);
                    }
                }
            }
        };
        study.id = id.clone();
        self.initialise_runtime(&study);
        self.recompute_new(ctx, &mut study);
        self.items.push(study);
        ctx.request_paint();
        self.emit(StudyChangeKind::Add, &id, None);
        if !spec.disable_undo {
            if let Some(history) = history {
                let index = self.items.len() - 1;
                let snapshot = self.snapshot(&self.items[index]);
                history.push_study_command(StudyCommand {
                    undo: StudyStep::Remove(id.clone()),
                    redo: StudyStep::Restore(vec![(snapshot, index)]),
                });
            }
        }
        Ok(Some(id))
    }

    pub fn remove(&mut self, ctx: &ChartContext, history: Option<&mut dyn StudyHistory>, id: &str) -> bool {
        let Some(index) = self.position(id) else { return false };
        let before = self.items.remove(index);
        let snapshot = self.snapshot(&before);
        self.drop_runtime(id);
        ctx.request_paint();
        self.emit(StudyChangeKind::Remove, id, None);
        if let Some(history) = history {
            history.push_study_command(StudyCommand {
                undo: StudyStep::Restore(vec![(snapshot, index)]),
                redo: StudyStep::Remove(id.to_string()),
            });
        }
        true
    }

    pub fn clear(&mut self, ctx: &ChartContext, history: Option<&mut dyn StudyHistory>) {
        if self.items.is_empty() {
            return;
        }
        let snapshots: Vec<(StudySnapshot, usize)> =
            self.items.iter().enumerate().map(|(index, study)| (self.snapshot(study), index)).collect();
        let ids: Vec<String> = self.items.iter().map(|study| study.id.clone()).collect();
        self.items.clear();
        for id in &ids {
            self.drop_runtime(id);
        }
        ctx.request_paint();
        for id in &ids {
            self.emit(StudyChangeKind::Remove, id, None);
        }
        if let Some(history) = history {
            history.push_study_command(StudyCommand { undo: StudyStep::Restore(snapshots), redo: StudyStep::Clear });
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.position(id).is_some()
    }

    /// Change inputs, length, colour or plot styles in place: the id is
    /// kept, the study recomputes and one undo step is recorded. Ok(false)
    /// for an unknown id; a StudyInputError for invalid inputs.
    pub fn update(
        &mut self,
        ctx: &ChartContext,
        history: Option<&mut dyn StudyHistory>,
        id: &str,
        patch: StudyPatch,
    ) -> Result<bool, StudyInputError> {
        let Some(index) = self.position(id) else { return Ok(false) };
        let current = &self.items[index];
        let before = self.snapshot(current);
        let mut inputs = input_args(&before.inputs);
        if let Some(patch_inputs) = &patch.inputs {
            inputs.extend(patch_inputs.iter().map(|(k, v)| (k, StudyInputArg::from(v))));
        }
        // A schema-declared `length` input is the length: keep the shorthand
        // in sync.
        let patch_sets_length = patch.inputs.as_ref().is_some_and(|inputs| inputs.contains_key("length"));
        if let (Some(length), true, false) = (patch.length, before.inputs.contains_key("length"), patch_sets_length) {
            inputs.insert("length", StudyInputArg::Number(length));
        }
        let plots = match &patch.plots {
            Some(patch_plots) => {
                let mut plots = before.plots.clone().unwrap_or_default();
                plots.extend(patch_plots.iter().map(|(k, v)| (k, v.clone())));
                Some(plots)
            }
            None => before.plots.clone(),
        };
        let spec = InstanceSpec {
            id: Some(&before.id),
            length: Some(patch.length.unwrap_or(before.length)),
            color: Some(patch.color.as_deref().unwrap_or(&before.color)),
            lock: Some(before.lock),
            force_overlay: Some(before.force_overlay),
            inputs: Some(inputs),
            plots: plots.as_ref(),
            plot_styles: before.plot_styles.as_ref(),
        };
        let mut next = self.instantiate(&current.def.clone(), spec, 0, InvalidInputs::Throw)?;
        next.id = id.to_string();
        let after = self.snapshot(&next);
        if after == before {
            return Ok(true);
        }
        let inputs_changed = after.length != before.length || after.inputs != before.inputs;
        self.apply_snapshot(ctx, index, &after);
        if let Some(history) = history {
            history.push_study_command(StudyCommand {
                undo: StudyStep::Reapply(id.to_string(), before),
                redo: StudyStep::Reapply(id.to_string(), after),
            });
        }
        self.emit(if inputs_changed { StudyChangeKind::Inputs } else { StudyChangeKind::Style }, id, None);
        Ok(true)
    }

    /// The spec a study would be saved or restored from.
    pub fn snapshot(&self, study: &StudyInstance) -> StudySnapshot {
        StudySnapshot {
            id: study.id.clone(),
            name: study.name.clone(),
            length: study.length,
            color: study.color.clone(),
            lock: study.lock,
            force_overlay: study.force_overlay,
            inputs: study.inputs.clone(),
            plots: study.plots.clone(),
            plot_styles: study.plot_styles.clone(),
        }
    }

    /// Restore a snapshot without allocating a new public entity id. Inputs
    /// that no longer validate fall back to their defaults with a warning
    /// (`InvalidInputs::Default`).
    pub fn restore(&mut self, ctx: &mut ChartContext, snapshot: &StudySnapshot, index: Option<usize>) -> bool {
        let Some(def) = self.registry.resolve(&snapshot.name) else { return false };
        let palette_index = index.unwrap_or(self.items.len());
        let mut study = match self.instantiate(&def, InstanceSpec::of_snapshot(snapshot), palette_index, InvalidInputs::Default) {
            Ok(study) => study,
            Err(error) => {
                // Only a malformed schema still fails in lenient mode.
                warn(error.message);
                return false;
            }
        };
        study.id = snapshot.id.clone();
        ctx.ids.reserve(IdNamespace::Study, &study.id);
        self.initialise_runtime(&study);
        self.recompute_new(ctx, &mut study);
        let id = study.id.clone();
        match (self.position(&id), index) {
            // Map.set on a live id keeps its place.
            (Some(existing), _) => self.items[existing] = study,
            (None, Some(index)) if index < self.items.len() => self.items.insert(index, study),
            _ => self.items.push(study),
        }
        ctx.request_paint();
        self.emit(StudyChangeKind::Add, &id, None);
        true
    }

    // ── Instances ─────────────────────────────────────────────────────────────

    /// Resolve a spec against its definition: length, colour and effective
    /// inputs. `invalid_inputs` decides whether invalid inputs fail or fall
    /// back to their defaults (restores).
    fn instantiate(
        &self,
        def: &Rc<StudyDefinition>,
        spec: InstanceSpec<'_>,
        palette_index: usize,
        invalid_inputs: InvalidInputs,
    ) -> Result<StudyInstance, StudyInputError> {
        let defaults = &def.defaults;
        // Lenient mode collects each problem instead of failing.
        let lenient = invalid_inputs == InvalidInputs::Default;
        let mut issues: Vec<String> = Vec::new();
        let note = |issues: &mut Vec<String>, error: &StudyInputError, dropped: bool| {
            issues.push(format!(
                "input \"{}\" {}: {}",
                error.input.as_deref().unwrap_or("?"),
                if dropped { "dropped" } else { "reset to its default" },
                input_error_detail(error)
            ));
        };
        let default_length = defaults.get("length").and_then(StudyInputPrimitive::as_f64);
        let inputs: StudyInputValues;
        let length: f64;
        if let Some(schema) = &def.inputs {
            let mut raw = spec.inputs.clone().unwrap_or_default();
            // The classic shorthand feeds a declared `length`/`color` input.
            if let Some(spec_length) = truthy(spec.length) {
                if schema.contains_key("length") && !raw.contains_key("length") {
                    raw.insert("length", StudyInputArg::Number(spec_length));
                }
            }
            if let Some(color) = spec.color.filter(|color| !color.is_empty()) {
                let declares_color = schema.get("color").is_some_and(|input| input.input_type() == crate::studies::types::StudyInputType::Color);
                if declares_color && !raw.contains_key("color") {
                    raw.insert("color", StudyInputArg::from(color));
                }
            }
            let name = def.name.clone();
            let mut on_clamp = |clamp: StudyInputClamp| {
                warn(format!(
                    "[raze-charts] study \"{name}\" input \"{}\" = {} is out of range; clamped to {}",
                    clamp.id,
                    crate::studies::js::number_string(clamp.value),
                    crate::studies::js::number_string(clamp.clamped)
                ));
            };
            let mut on_invalid = |error: StudyInputError| {
                let dropped = error.code == StudyInputErrorCode::UnknownInput;
                note(&mut issues, &error, dropped);
            };
            let options = ResolveInputsOptions {
                on_clamp: Some(&mut on_clamp),
                on_invalid: if lenient { Some(&mut on_invalid) } else { None },
            };
            inputs = resolve_study_inputs(schema, Some(&raw), &def.name, options)?;
            length = match inputs.get("length") {
                Some(StudyInputPrimitive::Number(declared)) => *declared,
                _ => 0f64.max(truthy(spec.length).or(truthy(default_length)).unwrap_or(0.).floor()),
            };
        } else {
            let mut values = StudyInputValues::new();
            for (key, value) in defaults.iter() {
                if key != "length" && key != "color" {
                    values.insert(key, value.clone());
                }
            }
            // Without a schema any number, string or boolean is forwarded;
            // other values (objects, arrays) cannot be saved or edited.
            for (key, value) in spec.inputs.iter().flat_map(|inputs| inputs.iter()) {
                let primitive = match value {
                    StudyInputArg::Null => continue,
                    StudyInputArg::Bool(value) => StudyInputPrimitive::Bool(*value),
                    StudyInputArg::Number(value) => StudyInputPrimitive::Number(*value),
                    StudyInputArg::String(value) => StudyInputPrimitive::String(value.clone()),
                    StudyInputArg::Json(_) => {
                        let error = StudyInputError::new(
                            StudyInputErrorCode::InvalidValue,
                            &def.name,
                            Some(key),
                            &format!("expected a number, string or boolean, got {}", describe_input_value(value)),
                        );
                        if !lenient {
                            return Err(error);
                        }
                        note(&mut issues, &error, !values.contains_key(key));
                        continue;
                    }
                };
                values.insert(key, primitive);
            }
            inputs = values;
            length = 1f64.max(truthy(spec.length).or(truthy(default_length)).unwrap_or(14.).floor());
        }
        let default_color = defaults.get("color").and_then(StudyInputPrimitive::as_str).filter(|color| !color.is_empty());
        let color = spec
            .color
            .filter(|color| !color.is_empty())
            .or(default_color)
            .unwrap_or(FALLBACK_COLORS[palette_index % FALLBACK_COLORS.len()])
            .to_string();
        let mut study = StudyInstance {
            id: String::new(),
            def: def.clone(),
            name: def.name.clone(),
            length,
            color,
            values: Vec::new(),
            series: Vec::new(),
            lock: spec.lock.unwrap_or(false),
            force_overlay: spec.force_overlay.unwrap_or(false),
            inputs,
            plots: spec.plots.cloned(),
            plot_styles: copy_plot_styles(&def.name, spec.plot_styles),
            outputs: None,
            error: None,
            input_warning: None,
        };
        if !issues.is_empty() {
            let warning = issues.join("; ");
            let at = spec.id.map(|id| format!(" ({id})")).unwrap_or_default();
            warn(format!(
                "[raze-charts] study \"{}\"{at}: saved inputs no longer match its definition — {warning}. Save the layout again to store the current inputs.",
                def.name
            ));
            study.input_warning = Some(warning);
        }
        Ok(study)
    }

    /// Replace an instance's spec in place (update/undo/redo) and recompute
    /// it.
    fn apply_snapshot(&mut self, ctx: &ChartContext, index: usize, snapshot: &StudySnapshot) {
        // Snapshots are history: `update()` validated them strictly already,
        // and a definition re-registered since then must not make undo/redo
        // fail.
        let def = self.items[index].def.clone();
        let resolved = match self.instantiate(&def, InstanceSpec::of_snapshot(snapshot), 0, InvalidInputs::Default) {
            Ok(resolved) => resolved,
            Err(error) => {
                warn(error.message);
                return;
            }
        };
        let study = &mut self.items[index];
        study.length = resolved.length;
        study.color = resolved.color;
        study.inputs = resolved.inputs;
        study.plots = resolved.plots;
        study.plot_styles = resolved.plot_styles;
        study.input_warning = resolved.input_warning;
        let id = study.id.clone();
        let runtime = new_runtime(study);
        self.runtimes.insert(id, runtime);
        self.recompute_at(ctx, index);
        ctx.request_paint();
    }

    fn reapply(&mut self, ctx: &ChartContext, id: &str, snapshot: &StudySnapshot) {
        let Some(index) = self.position(id) else { return };
        let study = &self.items[index];
        let inputs_changed = snapshot.length != study.length || snapshot.inputs != study.inputs;
        self.apply_snapshot(ctx, index, snapshot);
        self.emit(if inputs_changed { StudyChangeKind::Inputs } else { StudyChangeKind::Style }, id, None);
    }

    fn emit(&mut self, kind: StudyChangeKind, id: &str, error: Option<String>) {
        self.changes.push(StudyChange { kind, id: id.to_string(), error });
    }

    // ── Runtimes ──────────────────────────────────────────────────────────────

    fn initialise_runtime(&mut self, study: &StudyInstance) {
        self.runtimes.insert(study.id.clone(), new_runtime(study));
    }

    fn drop_runtime(&mut self, id: &str) {
        self.runtimes.remove(id);
        self.pending_recompute.retain(|pending| pending != id);
    }

    /// Recompute a study that is not in `items` yet (add, restore).
    fn recompute_new(&mut self, ctx: &ChartContext, study: &mut StudyInstance) {
        let runtime = self.runtimes.get_mut(&study.id);
        recompute(study, runtime, ctx, &mut self.changes);
        // A recompute requested before the study is live is dropped, as
        // scheduleRecompute ignores unknown ids.
    }

    /// Recompute the study at `index`.
    fn recompute_at(&mut self, ctx: &ChartContext, index: usize) {
        let study = &mut self.items[index];
        let runtime = self.runtimes.get_mut(&study.id);
        if recompute(study, runtime, ctx, &mut self.changes) {
            let id = study.id.clone();
            self.schedule_recompute(ctx, &id);
        }
    }

    /// A wholesale replacement of `ctx.bars` (a new symbol, a reload): every
    /// study recomputes in full. The TypeScript told it from a new array.
    pub fn on_bars_replaced(&mut self, ctx: &ChartContext) {
        self.apply_data_change(ctx, BarsMutation::Full);
    }

    /// `ChartEvent::DataChanged`.
    pub fn on_data_changed(&mut self, ctx: &ChartContext) {
        let mutation = classify_bars_mutation(&ctx.bars, &self.bars_snapshot);
        self.apply_data_change(ctx, mutation);
    }

    fn apply_data_change(&mut self, ctx: &ChartContext, mutation: BarsMutation) {
        self.bars_snapshot = capture_bars(&ctx.bars);
        if mutation == BarsMutation::None || self.items.is_empty() {
            return;
        }
        let mut requested: Vec<String> = Vec::new();
        for index in 0..self.items.len() {
            let study = &mut self.items[index];
            let runtime = self.runtimes.get_mut(&study.id);
            if let Some(mode) = match mutation {
                BarsMutation::Append => Some(StudyUpdateMode::Append),
                BarsMutation::ReplaceLast => Some(StudyUpdateMode::ReplaceLast),
                _ => None,
            } {
                let (handled, runtime) = tick(study, runtime, ctx, mode, &mut self.changes, &mut requested);
                if handled {
                    continue;
                }
                if recompute(study, runtime, ctx, &mut self.changes) {
                    requested.push(study.id.clone());
                }
                continue;
            }
            if recompute(study, runtime, ctx, &mut self.changes) {
                requested.push(study.id.clone());
            }
        }
        ctx.request_paint();
        for id in requested {
            self.schedule_recompute(ctx, &id);
        }
    }

    // ── Context-driven recomputes ─────────────────────────────────────────────

    /// `ChartEvent::RangeChanged`.
    pub fn on_range_changed(&mut self, ctx: &ChartContext, _change: &ViewportChange) {
        self.schedule_dependents(ctx, StudyDependency::VisibleRange);
    }

    /// `ChartEvent::ViewportChanged`. Drag, wheel, pinch and axis gestures
    /// still write visibleRange directly and publish only viewportChanged
    /// (until every writer goes through set_viewport). set_viewport fires
    /// both events; the pending set coalesces them.
    pub fn on_viewport_changed(&mut self, ctx: &ChartContext) {
        self.schedule_dependents(ctx, StudyDependency::VisibleRange);
    }

    /// `ChartEvent::TimezoneChanged`.
    pub fn on_timezone_changed(&mut self, ctx: &ChartContext) {
        self.schedule_dependents(ctx, StudyDependency::Timezone);
    }

    fn schedule_dependents(&mut self, ctx: &ChartContext, dependency: StudyDependency) {
        let ids: Vec<String> =
            self.items.iter().filter(|study| study.def.depends_on(dependency)).map(|study| study.id.clone()).collect();
        for id in ids {
            self.schedule_recompute(ctx, &id);
        }
    }

    /// A throttled full recompute of one study (`ctx.requestRecompute()`,
    /// for example after an asynchronous resource resolves).
    pub fn request_recompute(&mut self, ctx: &ChartContext, id: &str) {
        self.schedule_recompute(ctx, id);
    }

    /// Throttled full recompute: at most one pass per
    /// STUDY_RECOMPUTE_THROTTLE_MS.
    fn schedule_recompute(&mut self, ctx: &ChartContext, id: &str) {
        if !self.has(id) {
            return;
        }
        if !self.pending_recompute.iter().any(|pending| pending == id) {
            self.pending_recompute.push(id.to_string());
        }
        if self.recompute_timer.is_some() {
            return;
        }
        let now = ctx.now();
        let wait = self.last_recompute_at.map_or(0., |last| (last + STUDY_RECOMPUTE_THROTTLE_MS - now).max(0.));
        self.recompute_timer = Some(now + wait);
    }

    /// When the throttled recompute is due (`ctx.now()` milliseconds), or
    /// None when nothing is pending.
    pub fn next_recompute_at(&self) -> Option<f64> {
        self.recompute_timer
    }

    /// Run the throttled recompute once it is due (the timer firing). Returns
    /// whether it ran.
    pub fn poll_recompute(&mut self, ctx: &ChartContext) -> bool {
        match self.recompute_timer {
            Some(due) if ctx.now() >= due => {
                self.flush_recompute(ctx);
                true
            }
            _ => false,
        }
    }

    fn flush_recompute(&mut self, ctx: &ChartContext) {
        self.recompute_timer = None;
        self.last_recompute_at = Some(ctx.now());
        let ids = std::mem::take(&mut self.pending_recompute);
        let mut changed = false;
        for id in ids {
            let Some(index) = self.position(&id) else { continue };
            self.recompute_at(ctx, index);
            changed = true;
        }
        if changed {
            ctx.request_paint();
        }
    }

    pub fn destroy(&mut self) {
        self.recompute_timer = None;
        self.pending_recompute.clear();
        self.items.clear();
        self.runtimes.clear();
        self.changes.clear();
    }
}

fn new_runtime(study: &StudyInstance) -> StudyRuntime {
    let def = &study.def;
    let palette_offset = FALLBACK_COLORS.iter().position(|color| *color == study.color).map_or(0, |index| index + 1);
    StudyRuntime {
        // The exported definitions are shared and immutable here, so the
        // canonical built-in object is also its canonical calculator.
        kind: builtin_kind(def),
        rsi: None,
        runner: def.indicator.as_ref().map(|indicator| {
            create_indicator_runner(
                indicator.clone(),
                study.inputs.clone(),
                IndicatorSeriesStyle {
                    color: study.color.clone(),
                    palette: FALLBACK_COLORS.iter().map(|color| color.to_string()).collect(),
                    palette_offset,
                    overrides: study.plots.clone(),
                },
            )
        }),
    }
}

/// Read-only, live view of the chart for compute()/init()/update().
fn with_compute_context<R>(ctx: &ChartContext, def: &StudyDefinition, body: impl FnOnce(&StudyComputeContext<'_>) -> R) -> (R, bool) {
    let pricescale = ctx.symbol_info.as_ref().map_or(100., |info| info.pricescale);
    let format_price = |value: f64| ctx.format_price.format(value, pricescale);
    let now = || ctx.now();
    let wants_range = def.depends_on(StudyDependency::VisibleRange);
    let compute_ctx = StudyComputeContext::new(
        &ctx.symbol,
        ctx.symbol_info.as_ref(),
        &ctx.resolution,
        ctx.resolved_timezone(),
        wants_range.then_some(ctx.visible_range),
        &format_price,
        &now,
    );
    let result = body(&compute_ctx);
    (result, compute_ctx.recompute_requested())
}

/// One full compute. Returns whether the compute asked for another
/// (`ctx.requestRecompute()`).
fn recompute(study: &mut StudyInstance, runtime: Option<&mut StudyRuntime>, ctx: &ChartContext, changes: &mut Vec<StudyChange>) -> bool {
    let def = study.def.clone();
    let mut runtime = runtime;
    let (result, requested) = with_compute_context(ctx, &def, |compute_ctx| -> Result<(), String> {
        if def.indicator.is_some() {
            let Some(runner) = runtime.as_deref_mut().and_then(|runtime| runtime.runner.as_mut()) else {
                return Err(format!(
                    "study \"{}\" has an indicator definition but was not created by defineIndicator(); register the handle it returns",
                    study.name
                ));
            };
            let run = runner.full(&ctx.bars, compute_ctx)?;
            study.series = run.series;
            study.outputs = Some(run.outputs);
            study.values = run.values;
        } else {
            let mut inputs = study.inputs.clone();
            inputs.insert("length", StudyInputPrimitive::Number(study.length));
            match def.compute(&ctx.bars, &inputs, compute_ctx)? {
                StudyComputeResult::Values(values) => {
                    study.series = vec![StudySeries {
                        values: values.clone(),
                        style: Some(StudySeriesStyle::Line),
                        color: Some(study.color.clone()),
                        ..StudySeries::default()
                    }];
                    study.values = values;
                }
                StudyComputeResult::Series(series) => {
                    study.series = series
                        .into_iter()
                        .map(|mut item| {
                            if item.color.as_deref().is_none_or(str::is_empty) {
                                item.color = Some(study.color.clone());
                            }
                            item
                        })
                        .collect();
                    study.values = study.series.first().map(|item| item.values.clone()).unwrap_or_default();
                }
            }
            if let Some(runtime) = runtime.as_deref_mut() {
                runtime.rsi = (runtime.kind == Some(BuiltinKind::Rsi)).then(|| build_rsi_runtime(&ctx.bars, study.length));
            }
        }
        apply_plot_styles(study);
        study.error = None;
        Ok(())
    });
    match result {
        Ok(()) => changes.push(StudyChange { kind: StudyChangeKind::Values, id: study.id.clone(), error: None }),
        Err(error) => fail(study, runtime, error, "compute", changes),
    }
    requested
}

/// The O(1) or update() path for an appended or replaced forming bar.
/// Returns whether it brought the study up to date, and the runtime back for
/// the full path.
fn tick<'a>(
    study: &mut StudyInstance,
    mut runtime: Option<&'a mut StudyRuntime>,
    ctx: &ChartContext,
    mode: StudyUpdateMode,
    changes: &mut Vec<StudyChange>,
    requested: &mut Vec<String>,
) -> (bool, Option<&'a mut StudyRuntime>) {
    let previous_length = study.values.len();
    if update_builtin_last_value(study, runtime.as_deref_mut(), &ctx.bars, mode) {
        let n = study.values.len();
        let index = n - 1;
        // `study.series = [{ values: study.values, style: "line", color }]`,
        // keeping the series' own copy of the values in step in O(1).
        let mirrored = study.series.drain(..).next().map(|item| item.values).filter(|values| values.len() == previous_length);
        let values = match mirrored {
            Some(mut values) => {
                values.resize(n, None);
                values[index] = study.values[index];
                values
            }
            None => study.values.clone(),
        };
        study.series = vec![StudySeries {
            values,
            style: Some(StudySeriesStyle::Line),
            color: Some(study.color.clone()),
            ..StudySeries::default()
        }];
        apply_plot_styles(study);
        changes.push(StudyChange { kind: StudyChangeKind::Values, id: study.id.clone(), error: None });
        return (true, runtime);
    }
    let def = study.def.clone();
    let Some(runner) = runtime.as_deref_mut().and_then(|runtime| runtime.runner.as_mut()) else { return (false, runtime) };
    let Some(outputs) = study.outputs.as_mut() else { return (false, runtime) };
    let (result, again) = with_compute_context(ctx, &def, |compute_ctx| {
        runner.tick(&ctx.bars, mode, compute_ctx, &mut study.series, outputs, &mut study.values)
    });
    if again {
        requested.push(study.id.clone());
    }
    match result {
        Ok(true) => {
            changes.push(StudyChange { kind: StudyChangeKind::Values, id: study.id.clone(), error: None });
            (true, runtime)
        }
        Ok(false) => (false, runtime),
        Err(error) => {
            fail(study, runtime, error, "update", changes);
            (true, None)
        }
    }
}

fn fail(study: &mut StudyInstance, runtime: Option<&mut StudyRuntime>, message: String, phase: &str, changes: &mut Vec<StudyChange>) {
    warn(format!("[raze-charts] study \"{}\" {phase} failed {message}", study.name));
    study.values = Vec::new();
    study.series = Vec::new();
    study.error = Some(message.clone());
    if let Some(runtime) = runtime {
        runtime.rsi = None;
        if let Some(runner) = runtime.runner.as_mut() {
            runner.invalidate();
        }
    }
    study.outputs = None;
    changes.push(StudyChange { kind: StudyChangeKind::Error, id: study.id.clone(), error: Some(message) });
}

// ── Built-in O(1) ticks ───────────────────────────────────────────────────

/// Update only the forming/new sample for built-ins whose recurrence is
/// known. Custom v1 definitions keep their public, full-array `compute`
/// contract; guessing their dependency window would be incorrect.
fn update_builtin_last_value(study: &mut StudyInstance, runtime: Option<&mut StudyRuntime>, bars: &[Bar], mode: StudyUpdateMode) -> bool {
    let Some(runtime) = runtime else { return false };
    let Some(kind) = runtime.kind else { return false };
    // Extra inputs (source, offset, in_N lengths) change the recurrence, and
    // a non-finite sample is a gap only the full path skips correctly.
    if !study.inputs.is_empty() {
        return false;
    }

    let n = bars.len();
    let previous_length = if mode == StudyUpdateMode::Append { n.wrapping_sub(1) } else { n };
    if n == 0 || study.values.len() != previous_length {
        return false;
    }

    let index = n - 1;
    let length = study.length as usize;
    let lengthf = study.length;
    study.values.resize(n, None);

    match kind {
        BuiltinKind::Sma => {
            if n < length {
                study.values[index] = None;
                return true;
            }
            let mut sum = 0.;
            for bar in &bars[n - length..n] {
                sum += close_of(bar);
            }
            if !sum.is_finite() {
                return false;
            }
            study.values[index] = Some(sum / lengthf);
            true
        }
        BuiltinKind::Ema => {
            if index + 1 < length {
                study.values[index] = None;
                return true;
            }
            if index + 1 == length {
                let mut sum = 0.;
                for bar in &bars[..length] {
                    sum += close_of(bar);
                }
                if !sum.is_finite() {
                    return false;
                }
                study.values[index] = Some(sum / lengthf);
                return true;
            }
            let previous = study.values[index - 1];
            let close = close_of(&bars[index]);
            let Some(previous) = previous.filter(|_| close.is_finite()) else { return false };
            let weight = 2. / (lengthf + 1.);
            study.values[index] = Some(close * weight + previous * (1. - weight));
            true
        }
        BuiltinKind::Rsi => {
            let Some(rsi) = runtime.rsi.as_mut() else { return false };
            if rsi.avg_gains.len() != previous_length || rsi.avg_losses.len() != previous_length {
                return false;
            }
            rsi.avg_gains.resize(n, None);
            rsi.avg_losses.resize(n, None);
            if index < length {
                study.values[index] = None;
                rsi.avg_gains[index] = None;
                rsi.avg_losses[index] = None;
                return true;
            }

            let (avg_gain, avg_loss);
            if index == length {
                let mut gain = 0.;
                let mut loss = 0.;
                for i in 1..=length {
                    let delta = close_of(&bars[i]) - close_of(&bars[i - 1]);
                    if !delta.is_finite() {
                        return false;
                    }
                    if delta >= 0. {
                        gain += delta;
                    } else {
                        loss -= delta;
                    }
                }
                avg_gain = gain / lengthf;
                avg_loss = loss / lengthf;
            } else {
                let (Some(previous_gain), Some(previous_loss)) = (rsi.avg_gains[index - 1], rsi.avg_losses[index - 1]) else {
                    return false;
                };
                let delta = close_of(&bars[index]) - close_of(&bars[index - 1]);
                if !delta.is_finite() {
                    return false;
                }
                let gain = if delta > 0. { delta } else { 0. };
                let loss = if delta < 0. { -delta } else { 0. };
                avg_gain = (previous_gain * (lengthf - 1.) + gain) / lengthf;
                avg_loss = (previous_loss * (lengthf - 1.) + loss) / lengthf;
            }
            rsi.avg_gains[index] = Some(avg_gain);
            rsi.avg_losses[index] = Some(avg_loss);
            study.values[index] = Some(if avg_loss == 0. { 100. } else { 100. - 100. / (1. + avg_gain / avg_loss) });
            true
        }
    }
}

fn build_rsi_runtime(bars: &[Bar], length: f64) -> RsiRuntime {
    let closes: Vec<f64> = bars.iter().map(close_of).collect();
    let state = rsi_state(&closes, length);
    RsiRuntime { avg_gains: state.avg_gain, avg_losses: state.avg_loss }
}

fn classify_bars_mutation(bars: &[Bar], before: &BarsSnapshot) -> BarsMutation {
    let n = bars.len();
    let at = |index: Option<usize>| index.and_then(|index| bars.get(index));
    let penultimate = at(n.checked_sub(2));
    let last = at(n.checked_sub(1));
    if n == before.length {
        let first_same = same_bar(bars.first(), before.first.as_ref());
        let penultimate_same = same_bar(penultimate, before.penultimate.as_ref());
        if first_same && penultimate_same && same_bar(last, before.last.as_ref()) {
            return BarsMutation::None;
        }
        if n > 0 && first_same && penultimate_same && before.last.is_some_and(|before| bars[n - 1].time == before.time) {
            return BarsMutation::ReplaceLast;
        }
        return BarsMutation::Full;
    }

    if n == before.length.wrapping_add(1) && same_bar(bars.first(), before.first.as_ref()) && same_bar(penultimate, before.last.as_ref()) {
        return BarsMutation::Append;
    }
    BarsMutation::Full
}

fn capture_bars(bars: &[Bar]) -> BarsSnapshot {
    let n = bars.len();
    BarsSnapshot {
        length: n,
        first: bars.first().copied(),
        penultimate: n.checked_sub(2).and_then(|index| bars.get(index)).copied(),
        last: bars.last().copied(),
    }
}

/// Whether plot reference `reference` names the series at `index`: an index
/// ref ("0") matches by position, a name ref by the case-insensitive series
/// name or its last word (`upper` matches `BB upper`).
pub fn plot_ref_matches(reference: &str, index: usize, name: Option<&str>) -> bool {
    if !reference.is_empty() && reference.bytes().all(|b| b.is_ascii_digit()) {
        return reference.parse::<usize>().ok() == Some(index);
    }
    let Some(lower) = name.map(str::to_lowercase).filter(|lower| !lower.is_empty()) else { return false };
    lower == reference || lower.ends_with(&format!(" {reference}"))
}

/// Paint the per-plot overrides onto freshly computed series.
fn apply_plot_styles(study: &mut StudyInstance) {
    let Some(styles) = &study.plot_styles else { return };
    for (index, series) in study.series.iter_mut().enumerate() {
        for (reference, style) in styles.iter() {
            if plot_ref_matches(reference, index, series.name.as_deref()) {
                if let Some(color) = &style.color {
                    series.color = Some(color.clone());
                }
                if let Some(width) = style.line_width {
                    series.line_width = Some(width);
                }
                if let Some(visible) = style.visible {
                    series.visible = Some(visible);
                }
            }
        }
    }
}

/// A validated copy of `plot_styles` (refs lower-cased); invalid entries
/// warn and are dropped.
fn copy_plot_styles(study: &str, styles: Option<&StudyPlotStyles>) -> Option<StudyPlotStyles> {
    let styles = styles?;
    let mut out = StudyPlotStyles::new();
    let mut invalid: Vec<String> = Vec::new();
    for (reference, style) in styles.iter() {
        let key = reference.to_lowercase();
        let mut merge = |apply: &dyn Fn(&mut crate::studies::types::StudyPlotStyleOverride)| {
            if out.get(&key).is_none() {
                out.insert(key.clone(), Default::default());
            }
            if let Some(entry) = out.get_mut(&key) {
                apply(entry);
            }
        };
        if let Some(color) = &style.color {
            if color.is_empty() {
                invalid.push(format!("{reference}.color"));
            } else {
                merge(&|entry| entry.color = Some(color.clone()));
            }
        }
        if let Some(width) = style.line_width {
            if width.is_finite() && width > 0. {
                merge(&|entry| entry.line_width = Some(width));
            } else {
                invalid.push(format!("{reference}.lineWidth"));
            }
        }
        if let Some(visible) = style.visible {
            merge(&|entry| entry.visible = Some(visible));
        }
    }
    if !invalid.is_empty() {
        warn(format!("[raze-charts] study \"{study}\": ignored invalid plotStyles entries: {}", invalid.join(", ")));
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    use crate::core::context::{
        apply_symbol_info, create_chart_context, ChartContextInit, ChartEvent, ChartOptions, IndexRange, ViewportChangeReason,
    };
    use crate::core::ids::IdAllocator;
    use crate::studies::calc::fixtures::{assert_series, is_num, seeded_walk, MINUTE};
    use crate::studies::calc::source_value;
    use crate::studies::console::capture;
    use crate::studies::define_indicator::{define_indicator, incremental, run_indicator};
    use crate::studies::inputs::{bool, float, int, select, source, StudyNumberInputOptions};
    use crate::studies::types::{
        IndicatorDefinition, StudyFillBetween, StudyFillDescriptor, StudyInputs, StudyLevelDescriptor, StudyPlotDescriptor,
        StudyPlotStyle, StudyPointValues, StudyPrecision, StudyRange, StudyValues,
    };
    use crate::types::{ChartStyleName, LibrarySymbolInfo, VolumeMode};

    struct Host {
        store: StudyStore,
        ctx: ChartContext,
    }

    impl StudyHost for Host {
        fn study_parts(&mut self) -> (&mut StudyStore, &mut ChartContext) {
            (&mut self.store, &mut self.ctx)
        }
    }

    fn history(commands: &mut CommandStack<Host>) -> Option<&mut dyn StudyHistory> {
        Some(commands)
    }

    fn bar(i: f64, close: f64) -> Bar {
        Bar { time: 1_700_000_000_000. + i * 60_000., open: close - 0.5, high: close + 1., low: close - 1., close, volume: Some(100. + i) }
    }

    fn series(n: usize) -> Vec<Bar> {
        (0..n).map(|i| bar(i as f64, 100. + (i as f64 / 3.).sin() * 5. + i as f64 * 0.1)).collect()
    }

    /// A context at a fixed time (what older tests and headless hosts pass).
    fn plain_context(bars: Vec<Bar>) -> ChartContext {
        let mut ctx = crate::core::context::tests::context();
        ctx.bars = bars;
        ctx
    }

    /// A context with the symbol, the `exchange` zone setting and a clock the
    /// test moves, as the widget builds it.
    fn seam_context(bars: Vec<Bar>) -> (ChartContext, Rc<Cell<f64>>) {
        let clock = Rc::new(Cell::new(1_700_000_000_000.));
        let now = clock.clone();
        let mut ctx = create_chart_context(
            ChartContextInit {
                options: ChartOptions { timezone: Some("exchange".into()), ..ChartOptions::default() },
                locale: "en".into(),
                font_family: "sans-serif".into(),
                symbol: "AAPL".into(),
                resolution: "60".into(),
                theme: crate::core::context::tests::theme(),
                chart_style: ChartStyleName::Candles,
                volume_mode: VolumeMode::Overlay,
            },
            Some(Box::new(move || now.get())),
        );
        apply_symbol_info(
            &mut ctx,
            Some(LibrarySymbolInfo {
                name: "AAPL".into(),
                timezone: "America/New_York".into(),
                session: "0930-1600".into(),
                pricescale: 100.,
                ..LibrarySymbolInfo::default()
            }),
        );
        ctx.bars = bars;
        ctx.visible_range = IndexRange { from: 0., to: 10. };
        ctx.take_events();
        (ctx, clock)
    }

    /// The chart's event pump: hand each queued context event to the store.
    fn pump(store: &mut StudyStore, ctx: &ChartContext) {
        for event in ctx.take_events() {
            match event {
                ChartEvent::DataChanged => store.on_data_changed(ctx),
                ChartEvent::RangeChanged(change) => store.on_range_changed(ctx, &change),
                ChartEvent::ViewportChanged { .. } => store.on_viewport_changed(ctx),
                ChartEvent::TimezoneChanged { .. } => store.on_timezone_changed(ctx),
                _ => {}
            }
        }
    }

    /// `await wait(ms)`: the clock moves on and a due timer fires.
    fn wait(store: &mut StudyStore, ctx: &ChartContext, clock: &Cell<f64>, ms: f64) {
        clock.set(clock.get() + ms);
        store.poll_recompute(ctx);
    }

    fn registry(defs: Vec<Rc<StudyDefinition>>) -> StudyRegistry {
        StudyRegistry::new(defs)
    }

    fn builtins(names: &[&str]) -> Vec<Rc<StudyDefinition>> {
        builtin_studies().into_iter().filter(|def| names.contains(&def.name.as_str())).collect()
    }

    fn spec(name: &str, length: Option<f64>) -> StudySpec {
        StudySpec { name: name.into(), length, ..StudySpec::default() }
    }

    fn with_inputs(name: &str, entries: &[(&str, StudyInputArg)]) -> StudySpec {
        StudySpec { name: name.into(), inputs: Some(entries.iter().map(|(k, v)| (*k, v.clone())).collect()), ..StudySpec::default() }
    }

    fn add(store: &mut StudyStore, ctx: &mut ChartContext, spec: StudySpec) -> String {
        store.add(ctx, None, spec).unwrap().unwrap()
    }

    /// `study.def.compute(bars, { length: study.length })`, series 0.
    fn full_values(study: &StudyInstance, bars: &[Bar]) -> Vec<Option<f64>> {
        let format = |value: f64| value.to_string();
        let now = || 0.;
        let ctx = StudyComputeContext::new("", None, "", "Etc/UTC".into(), None, &format, &now);
        let inputs: StudyInputs = [("length", study.length.into())].into_iter().collect();
        study.def.compute(bars, &inputs, &ctx).unwrap().series_values(0).unwrap().to_vec()
    }

    fn close_enough(actual: &[Option<f64>], expected: &[Option<f64>]) {
        assert_eq!(actual.len(), expected.len());
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            match (a, e) {
                (Some(a), Some(e)) => assert!((a - e).abs() < 1e-10, "study value {i}: {a} vs {e}"),
                _ => assert_eq!(a, e, "warm-up value {i}"),
            }
        }
    }

    // ── tests/study-store.mjs ───────────────────────────────────────────────

    fn store_bar(time: f64, close: f64) -> Bar {
        Bar { time, open: close, high: close + 1., low: close - 1., close, volume: Some(close * 10.) }
    }

    #[test]
    fn builtin_ticks_match_full_computes() {
        let initial: Vec<Bar> = [10., 11., 9., 12., 13., 11.].iter().enumerate().map(|(i, &c)| store_bar(i as f64 * MINUTE, c)).collect();
        let mut ctx = plain_context(initial);
        let mut store = StudyStore::with_registry(&ctx, registry(builtins(&["EMA", "SMA", "RSI"])));
        for name in ["EMA", "SMA", "RSI"] {
            assert!(store.add(&mut ctx, None, spec(name, Some(3.))).unwrap().is_some());
        }
        ctx.take_paint_request();
        store.on_data_changed(&ctx);
        assert!(!ctx.take_paint_request(), "mark-only events do not schedule a redundant study paint");

        let check = |store: &StudyStore, ctx: &ChartContext| {
            for study in store.list() {
                close_enough(&study.values, &full_values(study, &ctx.bars));
                assert_eq!(study.series[0].values, study.values, "the painted series follows the values");
            }
        };
        let last = ctx.bars.len() - 1;
        ctx.bars[last] = store_bar(5. * MINUTE, 15.);
        store.on_data_changed(&ctx);
        check(&store, &ctx);
        ctx.bars.push(store_bar(6. * MINUTE, 14.));
        store.on_data_changed(&ctx);
        check(&store, &ctx);

        // Exercise repeated forming-bar corrections followed by new bars.
        // This is where recurrence caches most commonly drift from full
        // calculations.
        for step in 0..24 {
            let last = ctx.bars.len() - 1;
            let next_close = 8. + ((step * 17) % 13) as f64 / 3.;
            let time = ctx.bars[last].time;
            if step % 3 == 0 {
                ctx.bars.push(store_bar(time + MINUTE, next_close));
            } else {
                ctx.bars[last] = store_bar(time, next_close);
            }
            store.on_data_changed(&ctx);
            check(&store, &ctx);
        }

        ctx.bars.insert(0, store_bar(-MINUTE, 8.));
        store.on_data_changed(&ctx);
        check(&store, &ctx);
        store.destroy();
    }

    // The TypeScript mutated a public built-in's compute; a shared Rc
    // definition cannot change, so a different object with the built-in's
    // name stands in: only the canonical object takes the O(1) path.
    #[test]
    fn other_definitions_keep_their_compute_contract() {
        let mut ctx = plain_context(vec![store_bar(0., 1.), store_bar(MINUTE, 2.), store_bar(2. * MINUTE, 3.)]);
        let impostor = Rc::new(StudyDefinition::new("EMA", StudyPane::Overlay, |bars, _, _| {
            Ok(StudyComputeResult::Values(bars.iter().map(|_| Some(42.)).collect()))
        }));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![impostor]));
        add(&mut store, &mut ctx, spec("EMA", Some(2.)));
        ctx.bars[2] = store_bar(2. * MINUTE, 4.);
        store.on_data_changed(&ctx);
        assert_eq!(store.list()[0].values, vec![Some(42.); 3], "non-canonical definitions fall back to their compute contract");
    }

    #[test]
    fn custom_studies_skip_unchanged_bars() {
        let calls = Rc::new(Cell::new(0));
        let counter = calls.clone();
        let custom = Rc::new(StudyDefinition::new("Custom cumulative", StudyPane::Overlay, move |bars, _, _| {
            counter.set(counter.get() + 1);
            let mut total = 0.;
            Ok(StudyComputeResult::Values(bars.iter().map(|bar| {
                total += bar.close;
                Some(total)
            }).collect()))
        }));
        let mut ctx = plain_context(vec![store_bar(0., 1.), store_bar(MINUTE, 2.)]);
        let mut store = StudyStore::with_registry(&ctx, registry(vec![custom]));
        add(&mut store, &mut ctx, StudySpec::named("Custom cumulative"));
        store.on_data_changed(&ctx);
        assert_eq!(calls.get(), 1, "unchanged bars are memoized for custom studies too");
        ctx.bars[1] = store_bar(MINUTE, 3.);
        store.on_data_changed(&ctx);
        assert_eq!(calls.get(), 2, "custom studies retain their full-array correctness contract");
        store.destroy();
        ctx.bars[1] = store_bar(MINUTE, 4.);
        store.on_data_changed(&ctx);
        assert_eq!(calls.get(), 2, "a destroyed store computes nothing");
    }

    #[test]
    fn vwap_bollinger_and_macd_series() {
        let bars: Vec<Bar> = [10., 12., 11., 13., 14., 12., 15., 16.].iter().enumerate().map(|(i, &c)| store_bar(i as f64 * MINUTE, c)).collect();
        let mut ctx = plain_context(bars);
        let mut store = StudyStore::with_registry(&ctx, registry(builtins(&["VWAP", "Bollinger Bands", "MACD"])));
        add(&mut store, &mut ctx, StudySpec::named("VWAP"));
        add(&mut store, &mut ctx, spec("Bollinger Bands", Some(3.)));
        add(&mut store, &mut ctx, StudySpec::named("MACD"));
        let find = |name: &str| store.list().iter().find(|s| s.name == name).unwrap();
        let vwap = find("VWAP");
        assert!(vwap.series.len() == 1 && vwap.values.iter().any(|v| v.is_some()), "VWAP emits a line series");
        let bb = find("Bollinger Bands");
        assert!(
            bb.series.iter().any(|s| s.style == Some(StudySeriesStyle::Band)) && bb.series.iter().any(|s| s.style == Some(StudySeriesStyle::Line)),
            "Bollinger emits band plus midline"
        );
        let macd = find("MACD");
        assert!(macd.series.iter().any(|s| s.style == Some(StudySeriesStyle::Histogram)) && macd.def.pane == StudyPane::Pane, "MACD emits a pane histogram");
        assert_eq!(store.pane_defs().len(), 1);
        assert_eq!(store.pane_studies(&macd.def.clone()).len(), 1);
    }

    // ── tests/study-reference.mjs (store parts) ─────────────────────────────

    #[test]
    fn incremental_and_full_agree_on_negative_zero_and_nan_ticks() {
        let initial = crate::studies::calc::fixtures::bars(&seeded_walk(40, -3., 1.5, 11.));
        let mut ctx = plain_context(initial);
        let mut store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        for name in ["EMA", "SMA", "RSI"] {
            add(&mut store, &mut ctx, spec(name, Some(5.)));
        }
        let tick = |store: &mut StudyStore, ctx: &mut ChartContext, bar: Bar, append: bool| {
            if append {
                ctx.bars.push(bar);
            } else {
                let last = ctx.bars.len() - 1;
                ctx.bars[last] = bar;
            }
            store.on_data_changed(ctx);
            for study in store.list() {
                let label = format!("{} after {} {}", study.name, if append { "append" } else { "replace" }, bar.close);
                assert_series(&study.values, &full_values(study, &ctx.bars), &label, 1e-10);
            }
        };
        let mut time = ctx.bars.last().unwrap().time;
        let at = |time: f64, open: f64, high: f64, low: f64, close: f64, volume: f64| Bar { time, open, high, low, close, volume: Some(volume) };
        let nan = |time: f64| Bar { time, open: f64::NAN, high: f64::NAN, low: f64::NAN, close: f64::NAN, volume: Some(0.) };
        time += MINUTE;
        tick(&mut store, &mut ctx, at(time, -1., 0., -2., -1.5, 1.), true);
        tick(&mut store, &mut ctx, at(time, -1., 0., -3., 0., 2.), false);
        time += MINUTE;
        tick(&mut store, &mut ctx, nan(time), true);
        time += MINUTE;
        tick(&mut store, &mut ctx, at(time, 1., 2., 0., 0.5, 1.), true);
        tick(&mut store, &mut ctx, at(time, 1., 2., -9., -8.25, 3.), false);
        for i in 0..8 {
            let i = f64::from(i);
            time += MINUTE;
            tick(&mut store, &mut ctx, at(time, -i, 1., -i - 1., -i / 2., 1.), true);
        }
        tick(&mut store, &mut ctx, nan(time), false);
        tick(&mut store, &mut ctx, at(time, 2., 3., 1., 2.5, 1.), false);
    }

    #[test]
    fn the_store_resolves_names_exactly() {
        let mut ctx = plain_context(crate::studies::calc::fixtures::bars(&crate::studies::calc::fixtures::walk()[..50]));
        let mut store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        for name in ["Double Exponential Moving Average", "Anchored VWAP", "MACD 4C", "Simple Moving Average Ribbon"] {
            assert_eq!(store.add(&mut ctx, None, StudySpec::named(name)).unwrap(), None, "StudyStore rejects {name}");
        }
        assert!(store.add(&mut ctx, None, spec("Moving Average Exponential", Some(5.))).unwrap().is_some());
    }

    // ── tests/study-contract.mjs ────────────────────────────────────────────

    #[test]
    fn defaults_are_forwarded() {
        let seen: Rc<RefCell<Vec<StudyInputs>>> = Rc::default();
        let record = seen.clone();
        let mut custom = StudyDefinition::new("Offset close", StudyPane::Overlay, move |bars, inputs, _| {
            record.borrow_mut().push(inputs.clone());
            let offset = inputs.get("offset").and_then(StudyInputPrimitive::as_f64).unwrap_or(0.);
            Ok(StudyComputeResult::Values(bars.iter().map(|bar| Some(bar.close + offset)).collect()))
        });
        custom.defaults = [("length", 5.0.into()), ("color", "#123456".into()), ("offset", 3.0.into()), ("source", "high".into())].into_iter().collect();
        let mut ctx = plain_context(series(8));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![Rc::new(custom)]));
        let id = add(&mut store, &mut ctx, StudySpec::named("Offset close"));
        let expected: StudyInputs = [("offset", 3.0.into()), ("source", "high".into()), ("length", 5.0.into())].into_iter().collect();
        assert_eq!(seen.borrow().last(), Some(&expected), "compute receives every default except color, plus length");
        let study = store.get(&id).unwrap();
        let effective: StudyInputValues = [("offset", 3.0.into()), ("source", "high".into())].into_iter().collect();
        assert_eq!(study.inputs, effective, "the effective inputs (what save() persists) include the defaults");
        assert!(study.color == "#123456" && study.length == 5., "length and color keep their shorthand");
        store.add(&mut ctx, None, StudySpec { length: Some(9.), ..with_inputs("Offset close", &[("offset", 7.into())]) }).unwrap();
        let expected: StudyInputs = [("offset", 7.0.into()), ("source", "high".into()), ("length", 9.0.into())].into_iter().collect();
        assert_eq!(seen.borrow().last(), Some(&expected), "caller inputs override defaults; length is the shorthand");
    }

    #[test]
    fn typed_schema_on_a_v1_definition() {
        let received: Rc<RefCell<Option<StudyInputs>>> = Rc::default();
        let record = received.clone();
        let mut schema_def = StudyDefinition::new("Schema study", StudyPane::Pane, move |bars, inputs, _| {
            *record.borrow_mut() = Some(inputs.clone());
            Ok(StudyComputeResult::Values(vec![Some(1.); bars.len()]))
        });
        let bounds = |min: f64, max: f64| StudyNumberInputOptions { min: Some(min), max: Some(max), ..Default::default() };
        schema_def.inputs = Some(
            [
                ("length", int(14., bounds(2., 50.))),
                ("smooth", bool(false, Default::default())),
                ("mode", select(vec!["sma".into(), "ema".into()], Some("ema"), Default::default())),
                ("level", float(0.5, bounds(0., 1.))),
                ("src", source(StudySource::Close, Default::default())),
            ]
            .into_iter()
            .collect(),
        );
        let schema = schema_def.inputs.clone().unwrap();
        let mut ctx = plain_context(series(20));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![Rc::new(schema_def)]));
        add(&mut store, &mut ctx, StudySpec::named("Schema study"));
        let values = |entries: &[(&str, StudyInputPrimitive)]| -> StudyInputValues { entries.iter().map(|(k, v)| (*k, v.clone())).collect() };
        assert_eq!(
            received.borrow().clone().unwrap(),
            values(&[("length", 14.0.into()), ("smooth", false.into()), ("mode", "ema".into()), ("level", 0.5.into()), ("src", "close".into())]),
            "schema defaults reach compute"
        );

        let (clamped_id, warnings) = capture(|| {
            store.add(&mut ctx, None, StudySpec { length: Some(100.), ..with_inputs("Schema study", &[("level", (-3).into())]) }).unwrap().unwrap()
        });
        let clamped = store.get(&clamped_id).unwrap();
        assert!(clamped.length == 50. && clamped.inputs.get("length") == Some(&50.0.into()), "the length shorthand feeds the declared input and clamps to max");
        assert_eq!(clamped.inputs.get("level"), Some(&0.0.into()), "floats clamp to min");
        assert!(warnings.iter().any(|w| w.contains("\"length\" = 100") && w.contains("clamped to 50")), "clamping warns with the input and the bound");

        let coerced = add(
            &mut store,
            &mut ctx,
            with_inputs("Schema study", &[("length", "21.4".into()), ("smooth", "true".into()), ("src", "HL2".into()), ("in_2", "sma".into())]),
        );
        assert_eq!(
            store.get(&coerced).unwrap().inputs,
            values(&[("length", 21.0.into()), ("smooth", true.into()), ("mode", "sma".into()), ("level", 0.5.into()), ("src", "hl2".into())]),
            "numeric strings, boolean strings, case-insensitive sources and TradingView in_N ids are coerced"
        );

        let before = store.list().len();
        let mut reject = |inputs: &[(&str, StudyInputArg)], code: StudyInputErrorCode, fragment: &str| {
            let error = store.add(&mut ctx, None, with_inputs("Schema study", inputs)).unwrap_err();
            assert_eq!(error.name(), "StudyInputError");
            assert!(error.code == code && error.study == "Schema study" && error.message.contains(fragment), "{code:?}: {}", error.message);
        };
        reject(&[("smooth", "yes".into())], StudyInputErrorCode::InvalidValue, "expected true or false");
        reject(&[("mode", "wma".into())], StudyInputErrorCode::InvalidValue, "one of sma, ema");
        reject(&[("src", "typical".into())], StudyInputErrorCode::InvalidValue, "one of open, high");
        reject(&[("length", f64::NAN.into())], StudyInputErrorCode::InvalidValue, "a finite number");
        reject(&[("lenght", 3.into())], StudyInputErrorCode::UnknownInput, "Supported inputs: length, smooth, mode, level, src");
        reject(&[("in_9", 3.into())], StudyInputErrorCode::UnknownInput, "Supported inputs");
        assert_eq!(store.list().len(), before, "rejected inputs add nothing");
        let normalized = crate::studies::inputs::normalize_input_schema(&schema, "Schema study").unwrap();
        assert_eq!(normalized.get("length").unwrap().title, "Length", "normalize_input_schema() fills titles from ids");
    }

    #[test]
    fn every_input_type_resolves_in_the_store() {
        use crate::studies::inputs::{color, price, resolution, session, symbol, text, time};
        use crate::studies::types::StudySelectOption;
        let probe = define_indicator(IndicatorDefinition {
            name: "Every input".into(),
            pane: StudyPane::Pane,
            inputs: [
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
            .collect(),
            plots: vec![StudyPlotDescriptor::new("v", "", StudyPlotStyle::Line)],
            compute: Some(Box::new(|bars, _, _| Ok([("v", StudyValues::Float(vec![0.; bars.len()]))].into_iter().collect()))),
            ..Default::default()
        })
        .unwrap();
        let mut ctx = plain_context(series(3));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![probe]));
        let id = add(&mut store, &mut ctx, with_inputs("Every input", &[("r", 60.into()), ("sym", "AAPL".into()), ("sess", " 24x7 ".into()), ("t", "1700000100".into())]));
        let values = &store.get(&id).unwrap().inputs;
        assert!(
            values.get("r") == Some(&"60".into())
                && values.get("sym") == Some(&"AAPL".into())
                && values.get("sess") == Some(&"24x7".into())
                && values.get("t") == Some(&1_700_000_100.0.into()),
            "text-like inputs accept numbers; sessions trim; time accepts numeric strings: {values:?}"
        );
    }

    #[derive(Debug, Clone)]
    struct Seen {
        symbol: String,
        resolution: String,
        timezone: String,
        symbol_timezone: Option<String>,
        visible_range: Option<IndexRange>,
        price: String,
    }

    fn values_of(bars: &[Bar], value: f64) -> StudyOutputsAlias {
        [("v", StudyValues::Nullable(vec![Some(value); bars.len()]))].into_iter().collect()
    }

    type StudyOutputsAlias = crate::studies::types::StudyOutputs;

    #[test]
    fn compute_context_and_throttled_recomputes() {
        let contexts: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let record = contexts.clone();
        let session = define_indicator(IndicatorDefinition {
            name: "Session probe".into(),
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            compute: Some(Box::new(move |bars, _, ctx| {
                record.borrow_mut().push(Seen {
                    symbol: ctx.symbol.into(),
                    resolution: ctx.resolution.into(),
                    timezone: ctx.timezone.clone(),
                    symbol_timezone: ctx.symbol_info.map(|info| info.timezone.clone()),
                    visible_range: ctx.visible_range,
                    price: ctx.format_price(1.5),
                });
                Ok(values_of(bars, 1.))
            })),
            ..Default::default()
        })
        .unwrap();
        let range_computes = Rc::new(Cell::new(0));
        let last_range: Rc<Cell<Option<IndexRange>>> = Rc::default();
        let (counter, last) = (range_computes.clone(), last_range.clone());
        let visible = define_indicator(IndicatorDefinition {
            name: "Visible range probe".into(),
            depends_on: vec![StudyDependency::VisibleRange],
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            compute: Some(Box::new(move |bars, _, ctx| {
                counter.set(counter.get() + 1);
                last.set(ctx.visible_range);
                Ok(values_of(bars, ctx.visible_range.map_or(f64::NAN, |range| range.to)))
            })),
            ..Default::default()
        })
        .unwrap();
        let (mut ctx, clock) = seam_context(series(40));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![session, visible]));
        let session_id = add(&mut store, &mut ctx, StudySpec::named("Session probe"));
        let seen = contexts.borrow()[0].clone();
        assert!(
            seen.symbol_timezone.as_deref() == Some("America/New_York") && seen.resolution == "60" && seen.symbol == "AAPL",
            "ctx exposes symbolInfo, resolution and symbol"
        );
        assert_eq!(seen.timezone, "America/New_York", "ctx.timezone resolves the \"exchange\" setting against the symbol");
        assert_eq!(seen.visible_range, None, "visibleRange is only exposed to studies that depend on it");
        assert_eq!(seen.price, ctx.format_price.format(1.5, 100.), "ctx.formatPrice uses the symbol formatter and pricescale");
        ctx.set_timezone(Some("Asia/Tokyo".into()));
        pump(&mut store, &ctx);

        add(&mut store, &mut ctx, StudySpec::named("Visible range probe"));
        assert!(range_computes.get() == 1 && last_range.get() == Some(IndexRange { from: 0., to: 10. }), "visible-range studies receive the range");
        for step in 1..=5 {
            let step = f64::from(step);
            ctx.set_viewport(IndexRange { from: step, to: 10. + step }, ViewportChangeReason::Pan);
            pump(&mut store, &ctx);
        }
        assert_eq!(range_computes.get(), 1, "panning schedules instead of recomputing synchronously");
        wait(&mut store, &ctx, &clock, 20.);
        assert!(range_computes.get() == 2 && last_range.get().unwrap().to == 15., "a burst of pans recomputes once, with the latest range");
        ctx.set_viewport(IndexRange { from: 6., to: 16. }, ViewportChangeReason::Pan);
        pump(&mut store, &ctx);
        wait(&mut store, &ctx, &clock, 30.);
        assert_eq!(range_computes.get(), 2, "the next recompute waits for the throttle window");
        wait(&mut store, &ctx, &clock, 120.);
        assert!(range_computes.get() == 3 && last_range.get().unwrap().to == 16., "the trailing pan recomputes once the window passes");
        let computes_before = contexts.borrow().len();
        ctx.set_viewport(IndexRange { from: 7., to: 17. }, ViewportChangeReason::Pan);
        pump(&mut store, &ctx);
        wait(&mut store, &ctx, &clock, 150.);
        assert_eq!(contexts.borrow().len(), computes_before, "studies that do not depend on the range never recompute on pan");

        // request_recompute() is throttled through the same queue, and the
        // context it computes with is live.
        store.request_recompute(&ctx, &session_id);
        assert_eq!(contexts.borrow().len(), computes_before, "a requested recompute is scheduled");
        wait(&mut store, &ctx, &clock, 150.);
        assert_eq!(contexts.borrow().len(), computes_before + 1, "request_recompute() schedules one recompute");
        assert_eq!(contexts.borrow().last().unwrap().timezone, "Asia/Tokyo", "ctx is a live view of the chart");
        store.destroy();
        ctx.set_viewport(IndexRange { from: 8., to: 18. }, ViewportChangeReason::Pan);
        pump(&mut store, &ctx);
        wait(&mut store, &ctx, &clock, 150.);
        assert_eq!(range_computes.get(), 4, "a destroyed store recomputes nothing");
    }

    #[test]
    fn compute_can_ask_for_a_recompute() {
        let computes = Rc::new(Cell::new(0));
        let counter = computes.clone();
        let asking = Rc::new(StudyDefinition::new("Asking", StudyPane::Pane, move |bars, _, ctx| {
            counter.set(counter.get() + 1);
            if counter.get() < 3 {
                ctx.request_recompute();
            }
            Ok(StudyComputeResult::Values(vec![Some(1.); bars.len()]))
        }));
        let (mut ctx, clock) = seam_context(series(5));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![asking]));
        add(&mut store, &mut ctx, StudySpec::named("Asking"));
        assert_eq!(computes.get(), 1);
        assert_eq!(store.next_recompute_at(), None, "a request made before the study is live is dropped");
        store.on_bars_replaced(&ctx);
        assert_eq!(computes.get(), 2);
        assert!(store.next_recompute_at().is_some(), "ctx.requestRecompute() schedules a recompute");
        wait(&mut store, &ctx, &clock, 0.);
        assert_eq!(computes.get(), 3);
        wait(&mut store, &ctx, &clock, 200.);
        assert_eq!(computes.get(), 3, "no further request, no further recompute");
    }

    struct Mean {
        sum: f64,
        count: f64,
    }

    #[test]
    fn incremental_update_runs_once_per_tick() {
        let calls: Rc<RefCell<Vec<(usize, StudyUpdateMode)>>> = Rc::default();
        let inits = Rc::new(Cell::new(0));
        let (spy, init_counter) = (calls.clone(), inits.clone());
        let (init, update) = incremental(
            move |_, _| {
                init_counter.set(init_counter.get() + 1);
                Mean { sum: 0., count: 0. }
            },
            move |input, state: &Mean, inputs, _| {
                spy.borrow_mut().push((input.index, input.mode));
                let src = inputs.get("src").and_then(StudyInputPrimitive::as_source).unwrap_or_default();
                let sum = state.sum + source_value(input.bar, src);
                let count = state.count + 1.;
                (Mean { sum, count }, [("mean", Some(sum / count)), ("count", Some(count))].into_iter().collect())
            },
        );
        let running = define_indicator(IndicatorDefinition {
            name: "Running mean".into(),
            short_title: Some("RM".into()),
            inputs: [("src", source(StudySource::Close, Default::default()))].into_iter().collect(),
            plots: vec![
                StudyPlotDescriptor { color: Some("#ff9800".into()), ..StudyPlotDescriptor::new("mean", "Mean", StudyPlotStyle::Line) },
                StudyPlotDescriptor { visible: Some(false), ..StudyPlotDescriptor::new("count", "Count", StudyPlotStyle::Columns) },
            ],
            init: Some(init),
            update: Some(update),
            ..Default::default()
        })
        .unwrap();
        let expected = |bars: &[Bar]| -> Vec<Option<f64>> {
            let mut sum = 0.;
            bars.iter().enumerate().map(|(i, bar)| {
                sum += source_value(bar, StudySource::Hl2);
                Some(sum / (i + 1) as f64)
            }).collect()
        };
        let mut ctx = plain_context(series(50));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![running.clone()]));
        let id = add(&mut store, &mut ctx, with_inputs("Running mean", &[("src", "hl2".into())]));
        let study = store.get(&id).unwrap();
        assert!(calls.borrow().len() == 50 && inits.get() == 1, "the first compute replays update() once per bar from init()");
        assert_eq!(study.values, expected(&ctx.bars), "replayed values match a reference");
        assert!(
            study.series.len() == 1 && study.series[0].id.as_deref() == Some("mean") && study.series[0].color.as_deref() == Some("#ff9800"),
            "hidden plots are not painted; plot colours apply"
        );
        let count = study.outputs.as_ref().unwrap().get("count").unwrap();
        assert!(count.len() == 50 && count[49] == Some(50.), "hidden plots still compute into outputs");
        assert!(study.def.label.as_deref() == Some("RM") && study.def.short_title.as_deref() == Some("RM"), "shortTitle labels the study");

        calls.borrow_mut().clear();
        let indicator = running.indicator.clone().unwrap();
        for step in 0..30 {
            let last = ctx.bars.len() - 1;
            let close = 90. + ((step * 7) % 11) as f64;
            let append = step % 3 == 0;
            if append {
                ctx.bars.push(bar(last as f64 + 1., close));
            } else {
                ctx.bars[last] = bar(last as f64, close);
            }
            store.on_data_changed(&ctx);
            assert_eq!(calls.borrow().len(), 1, "tick {step}: exactly one update() call");
            let mode = if append { StudyUpdateMode::Append } else { StudyUpdateMode::ReplaceLast };
            assert_eq!(calls.borrow()[0], (ctx.bars.len() - 1, mode), "tick {step}: mode and index");
            let study = store.get(&id).unwrap();
            assert_eq!(study.values, expected(&ctx.bars), "tick {step}: incremental values match a full recompute");
            assert_eq!(study.series[0].values, study.values, "tick {step}: the painted series follows");
            // run_indicator() replays the definition itself; keep its calls
            // out of the spy.
            let format = |value: f64| value.to_string();
            let now = || 0.;
            let compute_ctx = StudyComputeContext::new("", None, "", "Etc/UTC".into(), None, &format, &now);
            let args: StudyInputArgs = [("src", StudyInputArg::from("hl2"))].into_iter().collect();
            let reference = run_indicator(&indicator, &ctx.bars, Some(&args), &compute_ctx).unwrap();
            inits.set(inits.get() - 1);
            calls.borrow_mut().clear();
            assert_eq!(Some(&study.values), reference.get("mean"), "tick {step}: parity with run_indicator");
        }
        assert_eq!(inits.get(), 1, "ticks never call init() again (no full recompute)");

        ctx.bars.insert(0, bar(-1., 80.));
        store.on_data_changed(&ctx);
        assert!(inits.get() == 2 && calls.borrow().len() == ctx.bars.len(), "a history prepend takes the full replay path");
        assert_eq!(store.get(&id).unwrap().values, expected(&ctx.bars));
    }

    // "update() purity is enforced loudly": the borrow already forbids the
    // mutation, so this checks the failure path the TypeScript test drove.
    #[test]
    fn a_failing_update_clears_the_plot_and_warns_once() {
        let (init, _) = incremental(|_, _| 0., |_, state: &f64, _, _| (*state, StudyPointValues::new()));
        let failing = define_indicator(IndicatorDefinition {
            name: "Failing".into(),
            pane: StudyPane::Pane,
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            init: Some(init),
            update: Some(Box::new(|input, state, _, _| {
                if input.mode == StudyUpdateMode::ReplaceLast {
                    return Err("update() must return a new state".to_string());
                }
                Ok(crate::studies::types::StudyUpdateStep { state: state.clone(), values: [("v", Some(1.))].into_iter().collect() })
            })),
            ..Default::default()
        })
        .unwrap();
        let mut ctx = plain_context(series(5));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![failing]));
        let id = add(&mut store, &mut ctx, StudySpec::named("Failing"));
        store.take_changes();
        ctx.bars[4] = bar(4., 120.);
        let ((), warnings) = capture(|| store.on_data_changed(&ctx));
        let study = store.get(&id).unwrap();
        assert!(study.error.as_deref().is_some_and(|error| error.contains("must return a new state")), "the failure is recorded");
        assert!(study.series.is_empty() && warnings.len() == 1, "a failed update clears the plot and warns once");
        let recorded = study.error.clone();
        let changes = store.take_changes();
        assert!(
            changes.iter().any(|change| change.kind == StudyChangeKind::Error && change.id == id && change.error == recorded),
            "failures are published on the change stream"
        );
        // The next tick recomputes in full.
        ctx.bars.push(bar(5., 121.));
        store.on_data_changed(&ctx);
        assert_eq!(store.get(&id).unwrap().error, None);
    }

    #[test]
    fn compute_only_indicators_and_fill_series() {
        let computes = Rc::new(Cell::new(0));
        let counter = computes.clone();
        let channel = define_indicator(IndicatorDefinition {
            name: "Channel".into(),
            inputs: [("width", float(2., StudyNumberInputOptions { min: Some(0.), ..Default::default() }))].into_iter().collect(),
            plots: vec![
                StudyPlotDescriptor { color: Some("#26a69a".into()), line_width: Some(2.), ..StudyPlotDescriptor::new("upper", "Upper", StudyPlotStyle::Line) },
                StudyPlotDescriptor {
                    color: Some("#ef5350".into()),
                    line_style: Some(crate::studies::types::StudyLineStyle::Dashed),
                    ..StudyPlotDescriptor::new("lower", "Lower", StudyPlotStyle::Line)
                },
            ],
            fills: vec![StudyFillDescriptor {
                id: "band".into(),
                title: Some("Channel".into()),
                between: StudyFillBetween::Plots("upper".into(), "lower".into()),
                color: "#2962ff".into(),
            }],
            compute: Some(Box::new(move |bars, inputs, _| {
                counter.set(counter.get() + 1);
                let width = inputs.get("width").and_then(StudyInputPrimitive::as_f64).unwrap_or(0.);
                Ok([
                    ("upper", StudyValues::Float(bars.iter().map(|bar| bar.close + width).collect())),
                    ("lower", StudyValues::Nullable(bars.iter().enumerate().map(|(i, bar)| (i > 0).then_some(bar.close - width)).collect())),
                ]
                .into_iter()
                .collect())
            })),
            ..Default::default()
        })
        .unwrap();
        let mut ctx = plain_context(series(6));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![channel]));
        let id = add(&mut store, &mut ctx, StudySpec::named("Channel"));
        let study = store.get(&id).unwrap();
        let (upper, lower, edge_a, edge_b) = (&study.series[0], &study.series[1], &study.series[2], &study.series[3]);
        assert!(
            upper.color.as_deref() == Some("#26a69a")
                && upper.line_width == Some(2.)
                && lower.line_style == Some(crate::studies::types::StudyLineStyle::Dashed)
                && lower.color.as_deref() == Some("#ef5350"),
            "plot descriptors style the series"
        );
        assert_eq!(upper.values.len(), 6, "Float64Array outputs become aligned arrays");
        assert!(
            edge_a.style == Some(StudySeriesStyle::Band) && edge_b.style == Some(StudySeriesStyle::Band) && edge_a.values == upper.values && edge_b.values == lower.values,
            "the fill is a band pair with the plot values"
        );
        assert!(edge_a.fill.as_deref() == Some("band") && edge_a.color.as_deref() == Some("#2962ff") && edge_a.in_legend == Some(false), "fill edges carry the fill id and colour and stay out of the legend");
        ctx.bars[5] = bar(5., 130.);
        store.on_data_changed(&ctx);
        assert!(computes.get() == 2 && store.get(&id).unwrap().series[0].values[5] == Some(132.), "compute-only indicators fall back to a full recompute on ticks");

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
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            fills: vec![StudyFillDescriptor { id: "zone".into(), title: None, between: StudyFillBetween::Levels(30., 70.), color: "#7e57c2".into() }],
            init: Some(init),
            update: Some(update),
            ..Default::default()
        })
        .unwrap();
        let mut zone_ctx = plain_context(series(3));
        let mut zone_store = StudyStore::with_registry(&zone_ctx, registry(vec![zone]));
        let zone_id = add(&mut zone_store, &mut zone_ctx, StudySpec::named("Zone"));
        let edges = |store: &StudyStore| -> Vec<Vec<Option<f64>>> {
            store.get(&zone_id).unwrap().series.iter().filter(|s| s.fill.as_deref() == Some("zone")).map(|s| s.values.clone()).collect()
        };
        let level_edges = edges(&zone_store);
        assert!(
            level_edges.len() == 2 && level_edges[0].iter().all(|v| *v == Some(30.)) && level_edges[1].iter().all(|v| *v == Some(70.)),
            "level fills become constant band edges"
        );
        zone_ctx.bars.push(bar(3., 100.));
        zone_store.on_data_changed(&zone_ctx);
        assert!(edges(&zone_store).iter().all(|edge| edge.len() == 4 && edge[3].is_some()), "level-fill edges grow with incremental appends");
        let zone_def = &zone_store.get(&zone_id).unwrap().def;
        assert!(
            zone_def.range.unwrap().max == 100. && zone_def.levels.len() == 2 && zone_def.levels[0].axis_label && zone_def.format_value.as_ref().unwrap()(12.345) == "12.3",
            "range, levels and precision map onto the v1 definition"
        );

        let misaligned = define_indicator(IndicatorDefinition {
            name: "Misaligned".into(),
            pane: StudyPane::Pane,
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            compute: Some(Box::new(|_, _, _| Ok([("v", StudyValues::Nullable(vec![Some(1.)]))].into_iter().collect()))),
            ..Default::default()
        })
        .unwrap();
        let mut mis_ctx = plain_context(series(4));
        let mut mis_store = StudyStore::with_registry(&mis_ctx, registry(vec![misaligned]));
        let (mis_id, _) = capture(|| add(&mut mis_store, &mut mis_ctx, StudySpec::named("Misaligned")));
        assert!(mis_store.get(&mis_id).unwrap().error.as_deref().unwrap().contains("has 1 values for 4 bars"), "misaligned outputs are reported as errors");
    }

    #[test]
    fn ids_come_from_the_context_allocator() {
        let make = || {
            let (ctx, _) = seam_context(series(5));
            let store = StudyStore::with_registry(&ctx, StudyRegistry::default());
            (ctx, store)
        };
        let (mut a_ctx, mut a) = make();
        let (mut b_ctx, mut b) = make();
        let ids_a: Vec<String> = ["EMA", "RSI", "EMA"].iter().map(|name| add(&mut a, &mut a_ctx, StudySpec::named(name))).collect();
        let ids_b: Vec<String> = ["EMA", "RSI", "EMA"].iter().map(|name| add(&mut b, &mut b_ctx, StudySpec::named(name))).collect();
        assert_eq!(ids_a, ["study_ema_1", "study_rsi_2", "study_ema_3"], "study ids keep the historical shape");
        assert_eq!(ids_b, ids_a, "two charts produce identical ids for identical operations");
        assert_eq!(a_ctx.ids.peek(IdNamespace::Study), 3, "ids come from the context allocator");
        let snapshot = StudySnapshot {
            id: "study_sma_40".into(),
            name: "SMA".into(),
            length: 5.,
            color: "#fff".into(),
            lock: false,
            force_overlay: false,
            inputs: StudyInputValues::new(),
            plots: None,
            plot_styles: None,
        };
        assert!(a.restore(&mut a_ctx, &snapshot, None));
        assert_eq!(add(&mut a, &mut a_ctx, StudySpec::named("SMA")), "study_sma_41", "restored ids are reserved");
        let mut plain = plain_context(series(5));
        let mut plain_store = StudyStore::with_registry(&plain, StudyRegistry::default());
        assert_eq!(add(&mut plain_store, &mut plain, StudySpec::named("EMA")), "study_ema_1", "every context has its own allocator");
        let mut shared = IdAllocator::new();
        shared.next(IdNamespace::Study, NextIdOptions { label: Some("study_ema"), ..Default::default() }).unwrap();
        let (mut shared_ctx, _) = seam_context(series(5));
        shared_ctx.ids = shared;
        let mut shared_store = StudyStore::with_registry(&shared_ctx, StudyRegistry::default());
        assert_eq!(add(&mut shared_store, &mut shared_ctx, StudySpec::named("EMA")), "study_ema_2", "a host-supplied allocator continues its own sequence");
    }

    #[test]
    fn update_edits_in_place_with_one_undo_step() {
        let mut commands = CommandStack::<Host>::new();
        let ctx = plain_context(series(40));
        let store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        let mut host = Host { store, ctx };
        let id = host.store.add(&mut host.ctx, history(&mut commands), spec("RSI", Some(14.))).unwrap().unwrap();
        let original = host.store.get(&id).unwrap().values.clone();
        let patch = StudyPatch { length: Some(7.), color: Some("#ff0000".into()), ..Default::default() };
        assert!(host.store.update(&host.ctx, history(&mut commands), &id, patch).unwrap(), "update() applies to live studies");
        let edited = host.store.get(&id).unwrap();
        assert!(edited.id == id && edited.length == 7. && edited.color == "#ff0000", "the id is kept");
        assert_eq!(edited.values, full_values(edited, &host.ctx.bars), "the study recomputes");
        commands.undo(&mut host).unwrap();
        let undone = host.store.get(&id).unwrap();
        assert!(undone.length == 14. && undone.color != "#ff0000", "one undo restores the previous spec");
        assert_eq!(undone.values, original);
        commands.redo(&mut host).unwrap();
        assert_eq!(host.store.get(&id).unwrap().length, 7., "redo re-applies the edit");
        let kinds: Vec<StudyChangeKind> = host.store.take_changes().iter().map(|change| change.kind).collect();
        assert!(kinds.contains(&StudyChangeKind::Add) && kinds.contains(&StudyChangeKind::Inputs), "edits publish change events");
        let depth = commands.undo_depth();
        let same = StudyPatch { length: Some(7.), ..Default::default() };
        assert!(host.store.update(&host.ctx, history(&mut commands), &id, same).unwrap() && commands.undo_depth() == depth, "no-op edits record no undo step");
        assert!(!host.store.update(&host.ctx, history(&mut commands), "study_missing_1", StudyPatch { length: Some(3.), ..Default::default() }).unwrap(), "unknown ids return false");
    }

    // "perf-undo-study-clones: spec-only undo" (without the heap
    // measurement: a snapshot holds no value arrays by construction).
    #[test]
    fn undo_restores_studies_from_their_specs() {
        let n = 5_000;
        let bars: Vec<Bar> = (0..n).map(|i| bar(i as f64, 100. + (i as f64 / 50.).sin() * 10. + (i % 7) as f64 * 0.01)).collect();
        let mut commands = CommandStack::<Host>::new();
        let ctx = plain_context(bars);
        let store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        let mut host = Host { store, ctx };
        let names = ["EMA", "SMA", "RSI", "VWAP", "Bollinger Bands", "MACD"];
        let ids: Vec<String> = names.iter().map(|name| host.store.add(&mut host.ctx, history(&mut commands), StudySpec::named(name)).unwrap().unwrap()).collect();
        let tails = |store: &StudyStore, id: &str| -> Vec<Vec<Option<f64>>> {
            store.get(id).unwrap().series.iter().map(|s| s.values[s.values.len() - 5..].to_vec()).collect()
        };
        let values: Vec<Vec<Vec<Option<f64>>>> = ids.iter().map(|id| tails(&host.store, id)).collect();
        for id in &ids {
            host.store.remove(&host.ctx, history(&mut commands), id);
        }
        let live = |host: &Host| -> Vec<String> { host.store.list().iter().map(|study| study.id.clone()).collect() };
        for _ in 0..6 {
            commands.undo(&mut host).unwrap(); // undo the removals, newest first
        }
        assert_eq!(live(&host), ids, "undo restores the original ids in order");
        for (id, expected) in ids.iter().zip(&values) {
            assert_eq!(&tails(&host.store, id), expected, "undo restores identical values for {id}");
        }
        for _ in 0..6 {
            commands.undo(&mut host).unwrap(); // undo the additions
        }
        assert!(host.store.list().is_empty(), "undoing the additions removes every study");
        for _ in 0..12 {
            commands.redo(&mut host).unwrap();
        }
        assert!(live(&host).is_empty(), "redo replays additions and removals");
        for _ in 0..6 {
            commands.undo(&mut host).unwrap();
        }
        assert_eq!(live(&host), ids, "redo/undo keep the ids stable");

        // clear() is one step.
        host.store.clear(&host.ctx, history(&mut commands));
        assert!(host.store.list().is_empty());
        commands.undo(&mut host).unwrap();
        assert_eq!(live(&host), ids, "undoing clear() restores every study in order");
    }

    #[test]
    fn disabled_undo_adds_without_a_step() {
        let mut commands = CommandStack::<Host>::new();
        let ctx = plain_context(series(5));
        let store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        let mut host = Host { store, ctx };
        host.store.add(&mut host.ctx, history(&mut commands), StudySpec { disable_undo: true, ..StudySpec::named("EMA") }).unwrap();
        assert!(commands.undo_depth() == 0 && host.store.list().len() == 1, "disableUndo adds without an undo step");
    }

    #[test]
    fn invalid_inputs_strict_creates_lenient_restores() {
        let evolving = define_indicator(IndicatorDefinition {
            name: "Evolving".into(),
            pane: StudyPane::Pane,
            inputs: [
                ("len", int(10., StudyNumberInputOptions { min: Some(1.), max: Some(50.), ..Default::default() })),
                ("mode", select(vec!["fast".into(), "slow".into()], Some("fast"), Default::default())),
                ("show", bool(true, Default::default())),
            ]
            .into_iter()
            .collect(),
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            compute: Some(Box::new(|bars, inputs, _| {
                let len = inputs.get("len").and_then(StudyInputPrimitive::as_f64);
                Ok([("v", StudyValues::Nullable(vec![len; bars.len()]))].into_iter().collect())
            })),
            ..Default::default()
        })
        .unwrap();
        let mut plain = StudyDefinition::new("Plain v1", StudyPane::Overlay, |bars, inputs, _| {
            let offset = inputs.get("offset").and_then(StudyInputPrimitive::as_f64).unwrap_or(0.);
            let flag = if inputs.get("flag").and_then(StudyInputPrimitive::as_bool) == Some(true) { 1. } else { 0. };
            Ok(StudyComputeResult::Values(bars.iter().map(|bar| Some(bar.close + offset + flag)).collect()))
        });
        plain.defaults = [("length", 5.0.into()), ("offset", 2.0.into())].into_iter().collect();
        let bars = series(12);
        let mut ctx = plain_context(bars.clone());
        let mut store = StudyStore::with_registry(&ctx, registry(vec![evolving, Rc::new(plain)]));
        // A layout saved before the plugin renamed an input and dropped a
        // select option.
        let stale: [(&str, StudyInputArg); 3] = [("len", 20.into()), ("mode", "medium".into()), ("removed", 3.into())];

        let error = store.add(&mut ctx, None, with_inputs("Evolving", &stale)).unwrap_err();
        assert_eq!(error.name(), "StudyInputError", "add() is strict by default");
        let (id, warnings) = capture(|| {
            let spec = StudySpec { id: Some("study_evolving_7".into()), invalid_inputs: Some(InvalidInputs::Default), ..with_inputs("Evolving", &stale) };
            store.add(&mut ctx, None, spec).unwrap().unwrap()
        });
        let study = store.get(&id).unwrap();
        let expected: StudyInputValues = [("len", 20.0.into()), ("mode", "fast".into()), ("show", true.into())].into_iter().collect();
        assert_eq!(study.inputs, expected, "lenient adds keep valid inputs and default the rest");
        assert_eq!(warnings.len(), 1, "one warning per study");
        let warning = &warnings[0];
        assert!(
            warning.contains("study \"Evolving\" (study_evolving_7)")
                && warning.contains("input \"mode\" reset to its default: expected one of fast, slow, got \"medium\"")
                && warning.contains("input \"removed\" dropped: unknown input. Supported inputs: len, mode, show")
                && warning.contains("Save the layout again"),
            "the warning names the study, each input and the fix: {warning}"
        );
        let input_warning = study.input_warning.as_deref().unwrap();
        assert!(input_warning.starts_with("input \"mode\" reset to its default") && input_warning.contains("input \"removed\" dropped"), "the problem is recorded on input_warning");
        assert!(study.error.is_none() && study.values.iter().all(|v| *v == Some(20.)), "the restored study computes with its surviving inputs");

        // restore() (undo/redo, snapshots) never fails for stale inputs either.
        let snapshot = StudySnapshot {
            id: "study_evolving_9".into(),
            name: "Evolving".into(),
            length: 0.,
            color: "#fff".into(),
            lock: false,
            force_overlay: false,
            inputs: [("len", 999.0.into()), ("show", "maybe".into())].into_iter().collect(),
            plots: None,
            plot_styles: None,
        };
        let (restored, restore_warnings) = capture(|| store.restore(&mut ctx, &snapshot, None));
        let restored_study = store.get("study_evolving_9").unwrap();
        assert!(
            restored && restored_study.inputs.get("show") == Some(&true.into()) && restored_study.inputs.get("len") == Some(&50.0.into()),
            "restore() clamps and defaults invalid values instead of failing"
        );
        assert!(restore_warnings.iter().any(|line| line.contains("input \"show\" reset to its default")), "restore() warns about the reset input");

        // Edits stay strict, and a successful edit clears the warning.
        let medium = StudyPatch { inputs: Some([("mode", "medium".into())].into_iter().collect()), ..Default::default() };
        assert_eq!(store.update(&ctx, None, &id, medium).unwrap_err().code, StudyInputErrorCode::InvalidValue, "update() stays strict");
        let slow = StudyPatch { inputs: Some([("mode", "slow".into())].into_iter().collect()), ..Default::default() };
        assert!(store.update(&ctx, None, &id, slow).unwrap() && store.get(&id).unwrap().input_warning.is_none(), "a successful edit clears input_warning");

        // Definitions without a schema: numbers, strings and booleans only.
        let plain_id = add(&mut store, &mut ctx, with_inputs("Plain v1", &[("flag", true.into())]));
        let plain_study = store.get(&plain_id).unwrap();
        assert!(plain_study.inputs.get("flag") == Some(&true.into()) && plain_study.values[0] == Some(bars[0].close + 3.), "definitions without a schema receive booleans");
        let object = StudyInputArg::Json(serde_json::json!({ "value": 3 }));
        let error = store.add(&mut ctx, None, with_inputs("Plain v1", &[("offset", object)])).unwrap_err();
        assert!(
            error.code == StudyInputErrorCode::InvalidValue && error.input.as_deref() == Some("offset") && error.message.contains("expected a number, string or boolean, got {\"value\":3}"),
            "objects reject for definitions without a schema: {}",
            error.message
        );
        let (lenient_plain, plain_warnings) = capture(|| {
            let inputs = [("offset", StudyInputArg::Json(serde_json::json!([1]))), ("extra", StudyInputArg::Json(serde_json::json!([2])))];
            store.add(&mut ctx, None, StudySpec { invalid_inputs: Some(InvalidInputs::Default), ..with_inputs("Plain v1", &inputs) }).unwrap().unwrap()
        });
        let expected: StudyInputValues = [("offset", 2.0.into())].into_iter().collect();
        assert_eq!(store.get(&lenient_plain).unwrap().inputs, expected, "lenient mode keeps the default and drops values that have none");
        assert!(
            plain_warnings.len() == 1
                && plain_warnings[0].contains("input \"offset\" reset to its default")
                && plain_warnings[0].contains("input \"extra\" dropped: expected a number, string or boolean, got [2]"),
            "the schema-less warning says which values were reset or dropped: {plain_warnings:?}"
        );
    }

    // "Gesture pans publish only viewportChanged".
    #[test]
    fn gesture_pans_recompute_visible_range_studies() {
        let computes = Rc::new(Cell::new(0));
        let counter = computes.clone();
        let gesture = define_indicator(IndicatorDefinition {
            name: "Gesture range probe".into(),
            pane: StudyPane::Pane,
            depends_on: vec![StudyDependency::VisibleRange],
            plots: vec![StudyPlotDescriptor::new("v", "V", StudyPlotStyle::Line)],
            compute: Some(Box::new(move |bars, _, ctx| {
                counter.set(counter.get() + 1);
                Ok(values_of(bars, ctx.visible_range.map_or(f64::NAN, |range| range.to)))
            })),
            ..Default::default()
        })
        .unwrap();
        let (mut ctx, clock) = seam_context(series(40));
        let mut store = StudyStore::with_registry(&ctx, registry(vec![gesture]));
        let id = add(&mut store, &mut ctx, StudySpec::named("Gesture range probe"));
        // What drag, wheel, pinch and axis-scale gestures do today: write the
        // range, then publish the public event (no rangeChanged).
        for step in 1..=4 {
            let step = f64::from(step);
            ctx.visible_range = IndexRange { from: step, to: 20. + step };
            ctx.emit(ChartEvent::ViewportChanged { from: 0., to: 0. });
            pump(&mut store, &ctx);
        }
        assert_eq!(computes.get(), 1, "gesture pans schedule the recompute instead of running it synchronously");
        wait(&mut store, &ctx, &clock, 30.);
        assert!(computes.get() == 2 && store.get(&id).unwrap().values[0] == Some(24.), "a burst of gesture pans recomputes once, with the latest range");
        wait(&mut store, &ctx, &clock, 120.);
        ctx.set_viewport(IndexRange { from: 5., to: 30. }, ViewportChangeReason::Pan); // fires rangeChanged and viewportChanged
        pump(&mut store, &ctx);
        wait(&mut store, &ctx, &clock, 30.);
        assert!(computes.get() == 3 && store.get(&id).unwrap().values[0] == Some(30.), "set_viewport's two events coalesce into one recompute");
        store.destroy();
        ctx.emit(ChartEvent::ViewportChanged { from: 0., to: 0. });
        pump(&mut store, &ctx);
        wait(&mut store, &ctx, &clock, 150.);
        assert_eq!(computes.get(), 3, "a destroyed store recomputes nothing");
    }

    #[test]
    fn plot_styles_apply_by_reference() {
        assert!(plot_ref_matches("0", 0, None) && !plot_ref_matches("1", 0, Some("x")));
        assert!(plot_ref_matches("upper", 1, Some("BB upper")) && plot_ref_matches("signal", 1, Some("Signal")));
        assert!(!plot_ref_matches("per", 1, Some("BB upper")));
        let styles: StudyPlotStyles = [
            ("Upper", crate::studies::types::StudyPlotStyleOverride { color: Some("#f00".into()), line_width: Some(0.), visible: None }),
            ("0", crate::studies::types::StudyPlotStyleOverride { visible: Some(false), ..Default::default() }),
        ]
        .into_iter()
        .collect();
        let mut ctx = plain_context(series(30));
        let mut store = StudyStore::with_registry(&ctx, StudyRegistry::default());
        let (id, warnings) = capture(|| add(&mut store, &mut ctx, StudySpec { plot_styles: Some(styles), ..spec("Bollinger Bands", Some(5.)) }));
        assert!(warnings.iter().any(|w| w.contains("ignored invalid plotStyles entries: Upper.lineWidth")), "{warnings:?}");
        let study = store.get(&id).unwrap();
        assert_eq!(study.series[0].visible, Some(false), "an index reference styles that plot");
        assert_eq!(study.series[1].color.as_deref(), Some("#f00"), "a name reference matches the last word, case-insensitively");
        assert!(study.plot_styles.as_ref().unwrap().contains_key("upper"), "references are stored lower-cased");
        assert!(is_num(study.values[10]));
    }
}
