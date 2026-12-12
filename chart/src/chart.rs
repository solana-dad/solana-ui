//! **The chart**: everything one chart holds, in one place. The widget's
//! `ChartRenderer` and the stores it shared through closures are fields of
//! one struct here, so the painters borrow it ([`Chart::finance_view`]) and
//! the interaction handlers take it mutably (it is their `GestureHost`).
//!
//! The data side is the part of raze-charts' `DataManager` that is not the
//! TradingView datafeed protocol: how a history replaces the bars and places
//! the first view, how an older page is merged and the view re-anchored on
//! it, how a live bar replaces the forming one or opens the next. The host
//! fetches; the chart says when it wants an older page
//! ([`Chart::take_history_request`]). A series kept continuous
//! ([`Chart::set_continuous`]) is built from the bars the host gave, every
//! bucket filled ([`crate::data::continuous`]).

use crate::canvas::{Backend, Canvas};
use crate::core::command_stack::CommandStack;
use crate::core::context::{
    ChartContext, ChartEvent, ChartTypeChangeReason, DrawingTool, IndexRange, PriceScaleMode, ScaleChangeReason,
    ScaleModePatch,
    SetViewportOptions,
    ViewportChangeReason, DEFAULT_VISIBLE_BARS,
};
use crate::core::shape_store::{ShapeRestoreInput, ShapeStore};
use crate::data::continuous::{self, Step};
use crate::core::trading_store::TradingStore;
use crate::engine::chart_renderer::{
    default_view_range, default_visible_bars_at, fit_all_range, Renderer,
};
use crate::engine::gestures::GestureController;
use crate::engine::layout::{compute_plot_layout, time_axis_top, PRICE_AXIS_W_MIN, TIME_AXIS_H};
use crate::engine::paint::axes::{adjust_price_axis_width, compute_time_axis_ticks};
use crate::engine::paint::chrome::compare_auto_scale_levels;
use crate::engine::plot_scale::{auto_fit_price_range, compute_price_ticks, to_display, PlotScale, ScalePriceFormat};
use crate::engine::scene::paint_finance_scene;
use crate::engine::paint::view::{FinanceView, Rect};
use crate::studies::inputs::{input_args, study_input_fields, StudyInputField};
use crate::studies::registry::builtin_input_schema;
use crate::studies::study_store::{StudyHost, StudyPatch, StudySnapshot, StudySpec, StudyStore};
use crate::studies::types::{StudyInputPrimitive, StudyInputValues};
use serde::{Deserialize, Serialize};
use crate::types::{Bar, ChartStyleName, Mark, TimescaleMark};
use crate::util::format::js_round;

/// What a chart keeps between sessions: the style and the indicators (the
/// host keeps them for every market, as TradingView does), the drawings (the
/// host keeps them per market). Drawings marked `disable_save` stay out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChartLayout {
    pub style: Option<ChartStyleName>,
    pub studies: Vec<StudySnapshot>,
    /// `StoredShape`s as JSON: restored through the store's own validation.
    pub drawings: Vec<serde_json::Value>,
}

/// Bars an older page asks for.
pub const PAGE_BARS: usize = 1000;
/// The left edge, in bars, under which an older page is wanted.
pub const HISTORY_EDGE_BARS: f64 = 50.;

/// An older page the chart wants: the bars before `to_ms` (exclusive),
/// `count` of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistoryRequest {
    pub to_ms: f64,
    pub count: usize,
}

pub struct Chart {
    pub context: ChartContext,
    pub shapes: ShapeStore,
    pub trading: TradingStore,
    pub studies: StudyStore,
    pub commands: CommandStack<Chart>,
    pub renderer: Renderer,
    pub gestures: GestureController,
    /// Older bars exist (the last page was not empty).
    has_more_history: bool,
    /// An older page is on its way.
    history_in_flight: bool,
    /// The page the chart asked for, until the host takes it.
    history_request: Option<HistoryRequest>,
    /// The first history has been applied (the first view is placed once).
    loaded: bool,
    /// Kept continuous: `context.bars` is built from `given`, the bars as the
    /// host gave them.
    continuous: bool,
    /// A continuous series fills the buckets without a trade with flat bars;
    /// without, its bars are only joined.
    fill: bool,
    given: Vec<Bar>,
    /// Now, as the host last said: a continuous series runs flat up to its
    /// bucket.
    until: Option<f64>,
}

impl Chart {
    pub fn new(context: ChartContext) -> Chart {
        Chart {
            context,
            shapes: ShapeStore::new(),
            trading: TradingStore::default(),
            studies: StudyStore::default(),
            commands: CommandStack::new(),
            renderer: Renderer::new(),
            gestures: GestureController::new(),
            has_more_history: true,
            history_in_flight: false,
            history_request: None,
            loaded: false,
            continuous: false,
            fill: true,
            given: Vec::new(),
            until: None,
        }
    }

    // ── the GestureHost ─────────────────────────────────────────────────

    pub fn plot_scale(&self) -> PlotScale {
        let r = &self.renderer;
        PlotScale {
            plot_l: r.plot_l,
            plot_t: r.plot_t,
            plot_w: r.plot_w,
            plot_h: r.plot_h,
            price_min: r.price_min,
            price_max: r.price_max,
            pct_base: r.pct_base,
            visible_range: self.context.visible_range,
            percent_scale: self.context.percent_scale,
            log_scale: self.context.log_scale,
            log_fallback: r.log_fallback,
            price_format: Some(ScalePriceFormat::new(
                self.context.format_price.clone(),
                self.context.symbol_info.as_ref(),
                &self.context.locale,
            )),
        }
    }

    /// The painters' view of the chart. Its hit lists are the renderer's: the
    /// last frame's until the next one paints.
    pub fn finance_view(&mut self) -> FinanceView<'_> {
        let scale = self.plot_scale();
        let r = &mut self.renderer;
        let axis_top = time_axis_top(r.plot_t, r.plot_h, &r.sub_panes, r.volume_pane);
        let series_bars = r.series.current(&self.context.bars);
        FinanceView {
            scale,
            context: &self.context,
            css_width: r.css_width,
            css_height: r.css_height,
            dpr: r.dpr,
            price_axis_w: r.price_axis_w,
            volume_pane: r.volume_pane,
            sub_panes: &mut r.sub_panes,
            series_bars,
            studies: &self.studies,
            shapes: &self.shapes,
            trading: &self.trading,
            mark_screen: &mut r.mark_screen,
            shape_screen: &mut r.shape_screen,
            trading_screen: &mut r.trading_screen,
            timescale_mark_screen: &mut r.timescale_mark_screen,
            crosshair: r.crosshair,
            hover_mark: r.hover_mark.clone(),
            hover_timescale_mark: r.hover_timescale_mark.clone(),
            hover_shape_id: r.hover_shape_id.clone(),
            draft: r.draft.clone(),
            selected_shape_id: self.context.selected_shape_id.clone(),
            selected_trading_line_id: self.context.selected_trading_line_id.clone(),
            font_family: self.context.font_family.clone(),
            axis_tags: Vec::new(),
            axis_chrome_rect: Rect { x: r.plot_l + r.plot_w, y: axis_top, w: r.price_axis_w, h: TIME_AXIS_H },
        }
    }

    pub fn request_paint(&self) {
        self.context.request_paint();
    }

    /// Fit every loaded bar in view (F, double-click, the toolbar's Fit) and
    /// re-enable price autoscale. Returns true when the view or the scale
    /// changed.
    pub fn fit_content(&mut self) -> bool {
        let range = fit_all_range(self.context.bars.len() as f64, self.current_plot_width());
        self.apply_view(range, ViewportChangeReason::Fit, ScaleChangeReason::Fit)
    }

    /// Reset to the default view: DEFAULT_BAR_SPACING px per bar anchored to
    /// the latest bar (TradingView's "Reset chart view"), with price
    /// autoscale. Returns true when the view or the scale changed.
    pub fn reset_view(&mut self) -> bool {
        let n = self.context.bars.len() as f64;
        let range = default_view_range(n, self.context.default_visible_bars());
        self.apply_view(range, ViewportChangeReason::Reset, ScaleChangeReason::Reset)
    }

    fn apply_view(&mut self, range: IndexRange, reason: ViewportChangeReason, scale: ScaleChangeReason) -> bool {
        let scaled = self
            .context
            .set_scale_mode(ScaleModePatch { auto_scale: Some(true), ..Default::default() }, scale);
        let moved = !self.context.bars.is_empty() && self.context.set_viewport(range, reason);
        scaled || moved
    }

    /// `DataManager.maybeLoadMoreHistory()`: ask for an older page when the
    /// view nears the oldest bar, once at a time, while older bars exist.
    pub fn maybe_load_more_history(&mut self) {
        if self.history_in_flight || !self.has_more_history || self.history_request.is_some() {
            return;
        }
        let Some(first) = self.context.bars.first() else { return };
        if self.context.visible_range.from > HISTORY_EDGE_BARS {
            return;
        }
        self.history_request = Some(HistoryRequest { to_ms: first.time, count: PAGE_BARS });
    }

    /// The page the chart wants, if any: the host fetches it and calls
    /// [`Chart::prepend_history`] (or [`Chart::history_failed`]).
    pub fn take_history_request(&mut self) -> Option<HistoryRequest> {
        let r = self.history_request.take();
        if r.is_some() {
            self.history_in_flight = true;
        }
        r
    }

    /// A drawing tool finished (stay-in-drawing-mode off): back to the cursor.
    pub fn tool_done(&mut self, _tool: DrawingTool) {
        if !self.context.stay_in_drawing_mode {
            self.context.drawing_tool = DrawingTool::Cursor;
        }
        self.context.request_paint();
    }

    fn plot_width_for(&self, axis_width: f64) -> f64 {
        let w = self.renderer.css_width;
        if w > 0. {
            (w - axis_width).max(0.)
        } else {
            0.
        }
    }

    fn current_plot_width(&self) -> f64 {
        self.plot_width_for(self.renderer.price_axis_w)
    }

    /// Plot width the default view is sized for: the axis width measured on
    /// bars, or PRICE_AXIS_W_MIN before any bar painted.
    fn default_plot_width(&self) -> f64 {
        self.plot_width_for(self.renderer.data_axis_w.unwrap_or(PRICE_AXIS_W_MIN))
    }

    /// Keep the bar spacing across width changes, anchored to the right
    /// edge, as TradingView does: a wider pane shows more history instead of
    /// fatter candles. A chart that booted with no width gets its default
    /// view once it is laid out.
    fn on_resize(&mut self, width: f64, previous_width: f64) {
        let n = self.context.bars.len() as f64;
        if n == 0. {
            return;
        }
        let next = width - self.renderer.price_axis_w;
        let previous = previous_width - self.renderer.price_axis_w;
        if next <= 0. || next == previous {
            return;
        }
        let range = self.context.visible_range;
        if previous <= 0. {
            let fallback = default_view_range(n, DEFAULT_VISIBLE_BARS);
            if self.renderer.default_view_fallback && range == fallback {
                let count = default_visible_bars_at(self.default_plot_width()).unwrap_or(DEFAULT_VISIBLE_BARS);
                self.context.set_viewport(default_view_range(n, count), ViewportChangeReason::Resize);
            }
            self.renderer.default_view_fallback = false;
            return;
        }
        let span = range.to - range.from;
        if !(span > 0.) {
            return;
        }
        let moved = self.context.set_viewport(
            IndexRange { from: range.to - (span * next) / previous, to: range.to },
            ViewportChangeReason::Resize,
        );
        if moved {
            // A wider pane can uncover the left edge of the loaded history.
            self.maybe_load_more_history();
        }
    }

    // ── the frame ───────────────────────────────────────────────────────

    /// Paint one frame of `width` × `height` CSS px through `backend`.
    pub fn paint(&mut self, backend: &mut dyn Backend, width: f64, height: f64) {
        let previous_width = self.renderer.css_width;
        self.renderer.css_width = width;
        self.renderer.css_height = height;
        self.renderer.dpr = backend.device_pixel_ratio();
        if width != previous_width {
            self.on_resize(width, previous_width);
        }
        let count = default_visible_bars_at(self.default_plot_width());
        if count.is_none() {
            self.renderer.default_view_fallback = true;
        }
        self.context.set_default_visible_bars(count);
        if width <= 0. || height <= 0. {
            return;
        }
        self.pump();

        let pane_defs = self.studies.pane_defs();
        let layout =
            compute_plot_layout(width, height, self.renderer.price_axis_w, &pane_defs, self.context.volume_mode);
        let r = &mut self.renderer;
        r.plot_l = layout.plot_l;
        r.plot_t = layout.plot_t;
        r.plot_w = layout.plot_w;
        r.plot_h = layout.plot_h;
        r.sub_panes = layout.sub_panes;
        r.volume_pane = layout.volume_pane;
        r.series.resolve(self.context.chart_style, &self.context.bars);

        let fitted = {
            let series = self.renderer.series.current(&self.context.bars);
            let bars = if series.is_empty() { &self.context.bars[..] } else { series };
            auto_fit_price_range(bars, &self.plot_scale(), self.context.auto_scale_price, self.context.price_range)
        };
        self.renderer.pct_base = fitted.pct_base;
        self.renderer.log_fallback = fitted.log_fallback;
        self.renderer.price_min = fitted.price_min;
        self.renderer.price_max = fitted.price_max;
        if self.context.auto_scale_price {
            let scale = self.plot_scale();
            let mut levels: Vec<f64> = self
                .trading
                .auto_scale_prices()
                .into_iter()
                .map(|p| to_display(&scale, p))
                .filter(|p| p.is_finite())
                .collect();
            levels.extend(compare_auto_scale_levels(&scale, &self.context));
            if !levels.is_empty() {
                let low = levels.iter().copied().fold(self.renderer.price_min, f64::min);
                let high = levels.iter().copied().fold(self.renderer.price_max, f64::max);
                let pad = ((high - low) * 0.06).max(high.abs() * 0.001).max(1e-9);
                self.renderer.price_min = low - pad;
                self.renderer.price_max = high + pad;
            }
        }

        // The hit lists are the frame's.
        self.renderer.mark_screen.clear();
        self.renderer.shape_screen.clear();
        self.renderer.trading_screen.clear();
        self.renderer.timescale_mark_screen.clear();

        let has_bars = !self.context.bars.is_empty();
        let price_axis_w = self.renderer.price_axis_w;
        let background = self.context.theme.pane_background.clone();
        let mut ctx = Canvas::new(backend);
        ctx.set_fill_style(&background);
        ctx.fill_rect(0., 0., width, height);
        let (desired, price_ticks, time_ticks, legend) = {
            let mut v = self.finance_view();
            let price_ticks = compute_price_ticks(&v.scale);
            let time_ticks = compute_time_axis_ticks(&mut ctx, &v);
            let desired = adjust_price_axis_width(&mut ctx, &v, &price_ticks);
            let legend = paint_finance_scene(&mut ctx, &mut v, &price_ticks, &time_ticks);
            (desired, price_ticks, time_ticks, legend)
        };
        self.renderer.price_ticks = price_ticks;
        self.renderer.time_ticks = time_ticks;
        self.renderer.legend = legend;
        GestureController::animation_frame(self);
        if (desired - price_axis_w).abs() > 1. {
            self.renderer.price_axis_w = desired;
            self.context.request_paint();
        }
        if has_bars {
            self.renderer.data_axis_w = Some(self.renderer.price_axis_w);
        }
    }

    // ── events ──────────────────────────────────────────────────────────

    /// Hand the context's queued events to the stores that subscribed to
    /// them, and return them for the host (persistence, its own chrome).
    pub fn pump(&mut self) -> Vec<ChartEvent> {
        let mut out = Vec::new();
        loop {
            let events = self.context.take_events();
            if events.is_empty() {
                break;
            }
            for e in &events {
                match e {
                    ChartEvent::DataChanged => {
                        self.renderer.invalidate_series();
                        self.studies.on_data_changed(&self.context);
                    }
                    ChartEvent::RangeChanged(change) => self.studies.on_range_changed(&self.context, change),
                    ChartEvent::ViewportChanged { .. } => self.studies.on_viewport_changed(&self.context),
                    ChartEvent::TimezoneChanged { .. } => self.studies.on_timezone_changed(&self.context),
                    _ => {}
                }
            }
            out.extend(events);
        }
        // The studies' throttled recomputes (the TypeScript's timer) and
        // their change log, which nothing here reads.
        self.studies.poll_recompute(&self.context);
        self.studies.take_changes();
        out
    }

    // ── what the host's chrome does ─────────────────────────────────────

    /// Undo the last drawing or study step. Whether one was undone.
    pub fn undo(&mut self) -> bool {
        let done = CommandStack::undo_within(self, |c| &mut c.commands).unwrap_or(false);
        self.context.request_paint();
        done
    }

    /// Redo the last undone step. Whether one was redone.
    pub fn redo(&mut self) -> bool {
        let done = CommandStack::redo_within(self, |c| &mut c.commands).unwrap_or(false);
        self.context.request_paint();
        done
    }

    pub fn can_undo(&self) -> bool {
        self.commands.undo_depth() > 0
    }

    pub fn can_redo(&self) -> bool {
        self.commands.redo_depth() > 0
    }

    /// Add a study by its registry name with its defaults; its id.
    pub fn add_study(&mut self, name: &str) -> Option<String> {
        let id = self
            .studies
            .add(&mut self.context, Some(&mut self.commands), StudySpec::named(name))
            .ok()
            .flatten();
        self.context.request_paint();
        id
    }

    pub fn remove_study(&mut self, id: &str) -> bool {
        let removed = self.studies.remove(&self.context, Some(&mut self.commands), id);
        self.context.request_paint();
        removed
    }

    pub fn remove_all_studies(&mut self) {
        self.studies.clear(&self.context, Some(&mut self.commands));
        self.context.request_paint();
    }

    pub fn remove_all_drawings(&mut self) {
        self.shapes.remove_all(&mut self.context, &mut self.commands);
        self.context.selected_shape_id = None;
        self.context.request_paint();
    }

    /// Remove the selected drawing, if any.
    pub fn remove_selected_drawing(&mut self) -> bool {
        let Some(id) = self.context.selected_shape_id.take() else { return false };
        self.shapes.remove(&mut self.context, &mut self.commands, &id);
        self.context.request_paint();
        true
    }

    /// Pick a tool of the left toolbar: a draft in progress goes.
    pub fn select_tool(&mut self, tool: DrawingTool) {
        self.context.drawing_tool = tool;
        self.renderer.draft = None;
        self.context.request_paint();
    }

    /// The price scale's three toggles: log, percent, autoscale.
    pub fn set_price_scale_mode(&mut self, mode: PriceScaleMode) {
        self.context.set_scale_mode(ScaleModePatch { mode: Some(mode), ..Default::default() }, ScaleChangeReason::ScaleBar);
    }

    pub fn set_auto_scale(&mut self, on: bool) {
        self.context.set_scale_mode(ScaleModePatch { auto_scale: Some(on), ..Default::default() }, ScaleChangeReason::ScaleBar);
    }

    /// A study's settings form: one field per input, with its current value.
    pub fn study_fields(&self, id: &str) -> Vec<StudyInputField> {
        let Some(s) = self.studies.get(id) else { return Vec::new() };
        // A built-in's schema lives in the registry's table, not on its definition.
        let Some(schema) = s.def.inputs.clone().or_else(|| builtin_input_schema(&s.def)) else { return Vec::new() };
        study_input_fields(&schema, Some(&input_args(&s.inputs)), &s.name).unwrap_or_default()
    }

    /// Change one input of a study (one undo step). Whether it took: a value
    /// the schema refuses leaves the study as it was.
    pub fn set_study_input(&mut self, id: &str, input: &str, value: StudyInputPrimitive) -> bool {
        let mut inputs = StudyInputValues::new();
        inputs.insert(input, value);
        let patch = StudyPatch { inputs: Some(inputs), ..Default::default() };
        let ok = self.studies.update(&self.context, Some(&mut self.commands), id, patch).unwrap_or(false);
        self.context.request_paint();
        ok
    }

    /// A study's main colour (one undo step).
    pub fn set_study_color(&mut self, id: &str, color: &str) -> bool {
        let patch = StudyPatch { color: Some(color.to_string()), ..Default::default() };
        let ok = self.studies.update(&self.context, Some(&mut self.commands), id, patch).unwrap_or(false);
        self.context.request_paint();
        ok
    }

    /// One property of a drawing (`linecolor`, `linewidth`, `linestyle`, …,
    /// the tool's schema), one undo step.
    pub fn set_drawing_property(&mut self, id: &str, key: &str, value: serde_json::Value) -> bool {
        let mut props = crate::core::shape_store::ShapeProperties::new();
        props.insert(key.to_string(), value);
        let ok = self.shapes.set_properties(&mut self.context, &mut self.commands, id, &props).is_ok();
        self.context.request_paint();
        ok
    }

    // ── layouts ─────────────────────────────────────────────────────────

    /// The chart's layout as it is now.
    pub fn layout(&self) -> ChartLayout {
        ChartLayout {
            style: Some(self.context.chart_style),
            studies: self.studies.list().iter().map(|s| self.studies.snapshot(s)).collect(),
            drawings: self
                .shapes
                .snapshot()
                .into_iter()
                .filter(|s| !s.disable_save)
                .filter_map(|s| serde_json::to_value(s).ok())
                .collect(),
        }
    }

    /// Put a saved layout on the chart: its style, its indicators, its
    /// drawings, none of it in the undo history. What does not validate any
    /// more is left out.
    pub fn apply_layout(&mut self, layout: &ChartLayout) {
        if let Some(style) = layout.style {
            self.context.set_chart_type(style, ChartTypeChangeReason::Load);
        }
        for (i, snap) in layout.studies.iter().enumerate() {
            self.studies.restore(&mut self.context, snap, Some(i));
        }
        for d in &layout.drawings {
            if let Ok(shape) = serde_json::from_value::<ShapeRestoreInput>(d.clone()) {
                self.shapes.restore(&mut self.context, shape, None, None);
            }
        }
        self.context.request_paint();
    }

    // ── data ────────────────────────────────────────────────────────────

    /// Keep the series continuous (see [`crate::data::continuous`]): every
    /// bucket holds a bar, a bucket without a trade a flat one, and each bar
    /// opens at the close before it.
    pub fn set_continuous(&mut self, on: bool) {
        if on == self.continuous {
            return;
        }
        self.continuous = on;
        if on {
            self.given = std::mem::take(&mut self.context.bars);
            self.rebuild(None);
        } else {
            self.context.bars = std::mem::take(&mut self.given);
        }
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// Whether a continuous series fills the buckets without a trade with
    /// flat bars (the default), or only joins its bars: each opens at the
    /// close before, a quiet bucket has none.
    pub fn set_fill(&mut self, on: bool) {
        if on == self.fill {
            return;
        }
        self.fill = on;
        self.rebuild(None);
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// The bars as the host gave them: `context.bars`, or what a continuous
    /// series is built from.
    fn source(&mut self) -> &mut Vec<Bar> {
        if self.continuous {
            &mut self.given
        } else {
            &mut self.context.bars
        }
    }

    /// The newest bar the host gave (not a continuous series' flat bars
    /// after it): the bar a live trade moves, or opens the next one after.
    pub fn last_given_bar(&self) -> Option<Bar> {
        if self.continuous { self.given.last() } else { self.context.bars.last() }.copied()
    }

    /// Build a continuous series again, from the given bars at `from` and
    /// after (all of it for `None`). Nothing to do for one that is not.
    fn rebuild(&mut self, from: Option<f64>) {
        if !self.continuous {
            return;
        }
        let Some(step) = Step::of(&self.context.resolution) else {
            self.context.bars = self.given.clone();
            return;
        };
        let (keep, start) = match from {
            Some(t) => (
                self.context.bars.partition_point(|b| b.time < t),
                self.given.partition_point(|b| b.time < t),
            ),
            None => (0, 0),
        };
        self.context.bars.truncate(keep);
        continuous::extend(&mut self.context.bars, &self.given[start..], step, self.until, self.fill);
    }

    /// Whether the view holds the last bar (new bars move it along).
    fn pinned(&self) -> bool {
        let n = self.context.bars.len();
        n > 0 && self.context.visible_range.to >= n as f64 - 1.
    }

    /// Now: a continuous series runs flat up to its bucket (the view follows
    /// when pinned to the right edge). Whether bars were added.
    pub fn extend_to(&mut self, now_ms: f64) -> bool {
        self.until = Some(now_ms);
        if !self.continuous || !self.fill {
            return false;
        }
        let Some(step) = Step::of(&self.context.resolution) else { return false };
        let pinned = self.pinned();
        let added = continuous::fill_until(&mut self.context.bars, step, now_ms);
        if added == 0 {
            return false;
        }
        if pinned {
            self.shift_viewport(added as f64, ViewportChangeReason::Realtime);
        }
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
        true
    }

    /// Replace the bars (a new symbol, a new resolution, a fresh history):
    /// sorted, one bar per time, the first view on the latest bars.
    pub fn set_bars(&mut self, bars: Vec<Bar>) {
        *self.source() = normalise_bars(bars);
        self.rebuild(None);
        // A Vec has no identity across pushes: the store is told the series
        // was replaced, not grown.
        self.studies.on_bars_replaced(&self.context);
        self.has_more_history = true;
        self.history_in_flight = false;
        self.history_request = None;
        self.loaded = true;
        self.init_visible_range();
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// Whether a history has been applied since the chart (or its symbol or
    /// resolution) started.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Whether older bars may exist: no older page has come back empty.
    pub fn has_more_history(&self) -> bool {
        self.has_more_history
    }

    /// Forget the bars: a new symbol or resolution is loading.
    pub fn reset_data(&mut self) {
        self.context.bars.clear();
        self.given.clear();
        self.studies.on_bars_replaced(&self.context);
        self.context.marks.clear();
        self.context.timescale_marks.clear();
        self.loaded = false;
        self.has_more_history = true;
        self.history_in_flight = false;
        self.history_request = None;
        self.context.set_viewport_with(
            IndexRange { from: 0., to: 1. },
            ViewportChangeReason::Load,
            SetViewportOptions { notify: Some(false) },
        );
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// Position the initial visible window over the most recent bar slots.
    fn init_visible_range(&mut self) {
        let n = self.context.bars.len() as f64;
        // Loads replace the window silently.
        let quiet = SetViewportOptions { notify: Some(false) };
        if n == 0. {
            self.context.set_viewport_with(IndexRange { from: 0., to: 1. }, ViewportChangeReason::Load, quiet);
            return;
        }
        // Preserve empty slots on the left for sparse/new feeds: fitting only
        // the bars returned spreads a handful of candles across the whole
        // canvas instead of keeping consecutive candles visually grouped.
        let count = self.context.default_visible_bars();
        let visible = if count.is_finite() && count >= 1. { js_round(count) } else { DEFAULT_VISIBLE_BARS };
        self.context.set_viewport_with(default_view_range(n, visible), ViewportChangeReason::Load, quiet);
        self.context
            .set_scale_mode(ScaleModePatch { auto_scale: Some(true), ..Default::default() }, ScaleChangeReason::Load);
    }

    /// The latest page again (a periodic refresh of the newest bars): merged
    /// by time. The bar under the left edge keeps its place (a page that
    /// fills a hole before it moves its index), and bars that open after the
    /// last one follow the view when it was pinned to the right edge, as live
    /// bars do.
    pub fn merge_latest(&mut self, bars: Vec<Bar>) {
        if !self.loaded {
            self.set_bars(bars);
            return;
        }
        let n = self.context.bars.len();
        let pinned = self.pinned();
        let anchor_index = js_round(self.context.visible_range.from).clamp(0., n.saturating_sub(1) as f64) as usize;
        let anchor = self.context.bars.get(anchor_index).map(|b| b.time);
        let last = self.context.bars.last().map(|b| b.time);
        let mut all = std::mem::take(self.source());
        all.extend(bars);
        *self.source() = normalise_bars(all);
        self.rebuild(None);
        if let Some(t) = anchor {
            if let Ok(j) = self.context.bars.binary_search_by(|b| b.time.total_cmp(&t)) {
                self.shift_viewport(j as f64 - anchor_index as f64, ViewportChangeReason::Rebase);
            }
        }
        let after = last.map_or(0, |t| self.context.bars.iter().rev().take_while(|b| b.time > t).count());
        if pinned && after > 0 {
            self.shift_viewport(after as f64, ViewportChangeReason::Realtime);
        }
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// Multiply every price of the bars by `ratio`, in place: the host's
    /// price unit moved (a market cap whose SOL price changed). The view and
    /// the drawings stay.
    pub fn scale_prices(&mut self, ratio: f64) {
        if !(ratio.is_finite() && ratio > 0.) || ratio == 1. {
            return;
        }
        for b in self.context.bars.iter_mut().chain(self.given.iter_mut()) {
            b.open *= ratio;
            b.high *= ratio;
            b.low *= ratio;
            b.close *= ratio;
        }
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// An older page arrived: merged by time and the view re-anchored on the
    /// same time window (placed on the latest bars, for a chart that had
    /// none). Returns the bars added. An empty page, or one with only times
    /// already held, ends the history.
    pub fn prepend_history(&mut self, older: Vec<Bar>) -> usize {
        self.history_in_flight = false;
        if older.is_empty() {
            self.has_more_history = false;
            return 0;
        }
        let before = self.context.bars.len();
        let mut all = older;
        all.append(self.source());
        *self.source() = normalise_bars(all);
        self.rebuild(None);
        let added = self.context.bars.len().saturating_sub(before);
        if added > 0 {
            if before == 0 {
                self.init_visible_range();
            } else {
                // Same time window, re-anchored after the prepend.
                self.shift_viewport(added as f64, ViewportChangeReason::Rebase);
            }
            self.context.emit(ChartEvent::DataChanged);
            self.context.request_paint();
        } else {
            // A page containing only timestamps we already have made no progress.
            self.has_more_history = false;
        }
        added
    }

    /// The older page could not be fetched: asked again at the next edge.
    pub fn history_failed(&mut self) {
        self.history_in_flight = false;
    }

    /// A live bar: replaces the forming bar of the same time, or opens the
    /// next one (the view follows when pinned to the right edge). A bar older
    /// than the last given is ignored.
    pub fn live_bar(&mut self, bar: Bar) {
        if !(bar.time.is_finite() && bar.close.is_finite()) {
            return;
        }
        let n = self.context.bars.len();
        let pinned = self.pinned();
        let source = self.source();
        match source.last_mut() {
            Some(last) if bar.time == last.time => *last = bar,
            Some(last) if bar.time < last.time => return,
            _ => source.push(bar),
        }
        self.rebuild(Some(bar.time));
        let added = self.context.bars.len().saturating_sub(n);
        if pinned && added > 0 {
            self.shift_viewport(added as f64, ViewportChangeReason::Realtime);
        }
        self.context.emit(ChartEvent::DataChanged);
        self.context.request_paint();
    }

    /// Shift the window by `count` bars, keeping the visible time span.
    fn shift_viewport(&mut self, count: f64, reason: ViewportChangeReason) {
        if count == 0. {
            return;
        }
        let IndexRange { from, to } = self.context.visible_range;
        self.context.set_viewport_with(
            IndexRange { from: from + count, to: to + count },
            reason,
            SetViewportOptions { notify: Some(false) },
        );
    }

    pub fn set_marks(&mut self, marks: Vec<Mark>) {
        if marks != self.context.marks {
            self.context.marks = marks;
            self.context.request_paint();
        }
    }

    pub fn set_timescale_marks(&mut self, marks: Vec<TimescaleMark>) {
        if marks != self.context.timescale_marks {
            self.context.timescale_marks = marks;
            self.context.request_paint();
        }
    }
}

impl StudyHost for Chart {
    fn study_parts(&mut self) -> (&mut StudyStore, &mut ChartContext) {
        (&mut self.studies, &mut self.context)
    }
}

/// Sort bars ascending and keep the last bar for each time.
pub fn normalise_bars(batch: Vec<Bar>) -> Vec<Bar> {
    let mut out: Vec<Bar> = Vec::with_capacity(batch.len());
    let mut sorted = batch;
    // Stable: of two bars with one time, the later in the batch wins below.
    sorted.sort_by(|a, b| a.time.total_cmp(&b.time));
    for b in sorted {
        match out.last_mut() {
            Some(last) if last.time == b.time => *last = b,
            _ => out.push(b),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::context::tests::context;

    fn bars(times: impl IntoIterator<Item = i64>) -> Vec<Bar> {
        times
            .into_iter()
            .map(|t| Bar { time: t as f64 * 60_000., open: 1., high: 2., low: 0.5, close: 1.5, volume: None })
            .collect()
    }

    #[test]
    fn a_history_opens_on_its_latest_bars() {
        let mut c = Chart::new(context());
        c.set_bars(bars(0..500));
        let r = c.context.visible_range;
        assert_eq!(r.to, 499. + crate::engine::chart_renderer::default_right_pad_bars(120.));
        assert_eq!(r.from, 500. - 120.);
    }

    #[test]
    fn an_older_page_keeps_the_time_window() {
        let mut c = Chart::new(context());
        c.set_bars(bars(1000..1100));
        c.context.set_viewport(IndexRange { from: 10., to: 60. }, ViewportChangeReason::Pan);
        c.maybe_load_more_history();
        let req = c.take_history_request().expect("near the left edge");
        assert_eq!(req.to_ms, 1000. * 60_000.);
        assert!(c.take_history_request().is_none(), "once at a time");
        assert_eq!(c.prepend_history(bars(900..1000)), 100);
        assert_eq!(c.context.visible_range, IndexRange { from: 110., to: 160. });
        // A page of times already held ends the history.
        assert_eq!(c.prepend_history(bars(900..950)), 0);
        c.context.set_viewport(IndexRange { from: 0., to: 40. }, ViewportChangeReason::Pan);
        c.maybe_load_more_history();
        assert!(c.take_history_request().is_none());
    }

    #[test]
    fn a_live_bar_follows_a_pinned_view_only() {
        let mut c = Chart::new(context());
        c.set_bars(bars(0..200));
        let before = c.context.visible_range;
        let mut b = bars([200])[0];
        c.live_bar(b);
        assert_eq!(c.context.visible_range.from, before.from + 1., "pinned: the view follows");
        b.close = 9.;
        c.live_bar(b);
        assert_eq!(c.context.bars.len(), 201, "same time: replaced");
        assert_eq!(c.context.bars[200].close, 9.);
        c.context.set_viewport(IndexRange { from: 10., to: 50. }, ViewportChangeReason::Pan);
        c.live_bar(bars([201])[0]);
        assert_eq!(c.context.visible_range, IndexRange { from: 10., to: 50. });
        c.live_bar(bars([5])[0]);
        assert_eq!(c.context.bars.len(), 202, "an older bar is ignored");
    }

    #[test]
    fn a_refresh_that_fills_a_hole_keeps_the_left_edge_on_its_bar() {
        let mut c = Chart::new(context());
        c.set_bars(bars((0..100).chain(110..200)));
        c.context.set_viewport(IndexRange { from: 120., to: 150. }, ViewportChangeReason::Pan);
        let anchor = c.context.bars[120].time;
        c.merge_latest(bars(100..110));
        assert_eq!(c.context.bars[c.context.visible_range.from as usize].time, anchor);
        assert_eq!(c.context.bars.len(), 200);
    }

    #[test]
    fn a_frame_paints_the_series_the_axes_and_the_legend() {
        use crate::canvas::{Op, Recording};
        let mut c = Chart::new(context());
        let series: Vec<Bar> = (0..300)
            .map(|i| {
                let base = 100. + (i as f64 / 10.).sin() * 5.;
                Bar {
                    time: 1_700_000_000_000. + i as f64 * 60_000.,
                    open: base,
                    high: base + 1.,
                    low: base - 1.,
                    close: base + 0.5,
                    volume: Some(1_000.),
                }
            })
            .collect();
        c.set_bars(series);
        let mut rec = Recording::new();
        c.paint(&mut rec, 900., 500.);
        // A second frame, as the price axis settles its width.
        let mut rec = Recording::new();
        c.paint(&mut rec, 900., 500.);
        let rects = rec.ops.iter().filter(|o| matches!(o, Op::FillRect { .. })).count();
        assert!(rects > 100, "candle bodies and volume bars: {rects}");
        let texts = rec.texts();
        assert!(texts.iter().any(|t| t.contains('.') && t.chars().any(|c| c.is_ascii_digit())), "price labels: {texts:?}");
        assert!(texts.iter().any(|t| t.contains(':')), "time labels: {texts:?}");
        assert!(c.renderer.plot_w > 700. && c.renderer.price_ticks().len() >= 2);
        assert!(c.renderer.price_min < 95. && c.renderer.price_max > 105.);
    }

    #[test]
    fn a_layout_comes_back_as_it_was_saved() {
        use crate::core::shape_store::ShapeCreateInput;
        use crate::types::ShapePoint;
        let mut c = Chart::new(context());
        c.set_bars(bars(0..300));
        let names: Vec<String> = crate::studies::registry::builtin_studies().iter().map(|d| d.name.clone()).collect();
        let first = c.add_study(&names[0]).expect("a built-in study");
        assert!(c.studies.get(&first).is_some());
        let p = |t: i64, price: f64| ShapePoint { time: (t * 60) as f64, price: Some(price) };
        c.shapes
            .create_points(
                &mut c.context,
                &mut c.commands,
                &[p(10, 1.), p(50, 2.)],
                &ShapeCreateInput { shape: Some("trend_line".into()), ..Default::default() },
            )
            .expect("a trend line");
        c.context.set_chart_type(ChartStyleName::HeikinAshi, ChartTypeChangeReason::Header);
        let saved = c.layout();
        let json = serde_json::to_string(&saved).unwrap();

        let mut d = Chart::new(context());
        d.set_bars(bars(0..300));
        d.apply_layout(&serde_json::from_str(&json).unwrap());
        assert_eq!(d.context.chart_style, ChartStyleName::HeikinAshi);
        assert_eq!(d.studies.list().len(), 1);
        assert_eq!(d.shapes.list().len(), 1);
        assert_eq!(d.layout(), saved);
        assert!(!d.can_undo(), "a load is not an edit");
    }

    #[test]
    fn study_inputs_and_drawing_properties_change_in_one_undo_step() {
        use crate::core::shape_store::ShapeCreateInput;
        use crate::types::ShapePoint;
        let mut c = Chart::new(context());
        c.set_bars(bars(0..300));
        let defs = crate::studies::registry::builtin_studies();
        let (id, field) = defs
            .iter()
            .find_map(|d| {
                let id = c.add_study(&d.name)?;
                let field = c.study_fields(&id).into_iter().find(|f| f.control.as_str() == "number");
                match field {
                    Some(f) => Some((id, f)),
                    None => {
                        c.remove_study(&id);
                        None
                    }
                }
            })
            .expect("a built-in with a number input");
        let StudyInputPrimitive::Number(n) = field.value else { panic!("a number") };
        assert!(c.set_study_input(&id, &field.id, StudyInputPrimitive::Number(n + 1.)));
        let now = c.study_fields(&id).into_iter().find(|f| f.id == field.id).unwrap();
        assert_eq!(now.value, StudyInputPrimitive::Number(n + 1.));
        assert!(c.undo());
        let back = c.study_fields(&id).into_iter().find(|f| f.id == field.id).unwrap();
        assert_eq!(back.value, StudyInputPrimitive::Number(n));

        let p = |t: i64, price: f64| ShapePoint { time: (t * 60) as f64, price: Some(price) };
        let shape = c
            .shapes
            .create_points(
                &mut c.context,
                &mut c.commands,
                &[p(10, 1.), p(50, 2.)],
                &ShapeCreateInput { shape: Some("trend_line".into()), ..Default::default() },
            )
            .unwrap();
        assert!(c.set_drawing_property(&shape, "linewidth", serde_json::json!(3)));
        assert_eq!(c.shapes.get(&shape).unwrap().overrides.get("linewidth"), Some(&serde_json::json!(3)));
        assert!(c.undo());
        assert_ne!(c.shapes.get(&shape).unwrap().overrides.get("linewidth"), Some(&serde_json::json!(3)));
    }

    /// Minute bars at `t` minutes, opening at `t` and closing at `t + 0.5`.
    fn sparse(times: impl IntoIterator<Item = i64>) -> Vec<Bar> {
        times
            .into_iter()
            .map(|t| {
                let p = t as f64;
                Bar { time: p * 60_000., open: p, high: p + 0.5, low: p, close: p + 0.5, volume: Some(1.) }
            })
            .collect()
    }

    fn minutes(c: &Chart) -> Vec<f64> {
        c.context.bars.iter().map(|b| b.time / 60_000.).collect()
    }

    #[test]
    fn a_continuous_series_has_a_bar_in_every_bucket_up_to_now() {
        let mut c = Chart::new(context());
        c.set_continuous(true);
        c.extend_to(12.5 * 60_000.);
        c.set_bars(sparse([2, 5, 6]));
        assert_eq!(minutes(&c), (2..=12).map(f64::from).collect::<Vec<_>>());
        let b = &c.context.bars;
        assert_eq!((b[1].open, b[1].close, b[1].volume), (2.5, 2.5, Some(0.)), "a flat bar at the close before");
        assert_eq!((b[3].open, b[3].low, b[3].close), (2.5, 2.5, 5.5), "opens at the close before");
        assert_eq!(b[4].open, 5.5);
        assert_eq!(b.last().unwrap().close, 6.5);

        // Now moves on: a flat bar more, the pinned view along with it.
        let from = c.context.visible_range.from;
        assert!(c.extend_to(13. * 60_000.));
        assert_eq!(c.context.bars.len(), 12);
        assert_eq!(c.context.visible_range.from, from + 1.);
        assert!(!c.extend_to(13.9 * 60_000.), "the same bucket");

        // A trade in a flat bucket: that bar takes it, the flat ones after
        // follow its close.
        let mut t = sparse([10])[0];
        t.close = 20.;
        t.high = 20.;
        c.live_bar(t);
        let b = &c.context.bars;
        assert_eq!(b.len(), 12);
        assert_eq!((b[8].open, b[8].close), (6.5, 20.));
        assert_eq!((b[9].open, b[9].close, b[11].close), (20., 20., 20.));
        assert_eq!(c.last_given_bar().unwrap().time, 10. * 60_000.);

        // The server's page fills in what the tape missed.
        c.merge_latest(sparse([8]));
        let b = &c.context.bars;
        assert_eq!((b[6].open, b[6].close), (6.5, 8.5));
        assert_eq!((b[7].close, b[8].open), (8.5, 8.5));
    }

    #[test]
    fn an_older_page_joins_a_continuous_series_without_a_hole() {
        let mut c = Chart::new(context());
        c.set_continuous(true);
        c.set_bars(sparse(100..110));
        c.context.set_viewport(IndexRange { from: 2., to: 8. }, ViewportChangeReason::Pan);
        let anchor = c.context.bars[2].time;
        assert_eq!(c.prepend_history(sparse([90, 95])), 10, "90 to 99");
        assert_eq!(minutes(&c), (90..110).map(f64::from).collect::<Vec<_>>());
        assert_eq!(c.context.bars[c.context.visible_range.from as usize].time, anchor);
        assert_eq!(c.context.bars[10].open, 95.5, "the old first bar now opens at the close before");
    }

    #[test]
    fn a_first_page_into_an_empty_chart_places_the_first_view() {
        let mut c = Chart::new(context());
        c.set_bars(Vec::new());
        assert_eq!(c.prepend_history(bars(0..300)), 300);
        assert_eq!(c.context.visible_range.from, 300. - 120.);
    }

    #[test]
    fn normalise_sorts_and_keeps_the_last_of_a_time() {
        let mut v = bars([3, 1, 2]);
        let mut dup = bars([2])[0];
        dup.close = 7.;
        v.push(dup);
        let n = normalise_bars(v);
        assert_eq!(n.iter().map(|b| b.time / 60_000.).collect::<Vec<_>>(), vec![1., 2., 3.]);
        assert_eq!(n[1].close, 7.);
    }
}
