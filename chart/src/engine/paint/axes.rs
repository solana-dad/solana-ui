//! Port of raze-charts `src/engine/paint/axes.ts`.
//!
//! The price axis (labels, width), the time axis (calendar-aware ticks in the
//! chart's display zone, their labels) and the crosshair time label, with the
//! per-chart binding of the financial time axis to the display zone and
//! locale.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::core::context::ChartContext;
use crate::engine::layout::{PRICE_AXIS_W_MAX, PRICE_AXIS_W_MIN, TIME_AXIS_H};
use crate::engine::paint::chrome::time_axis_label_right;
use crate::engine::paint::primitives::time_axis_top_of;
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{
    bar_spacing, format_axis_price, from_display, index_for_x, x_for_index, y_for_price, PriceTickMark, TimeTick,
};
use crate::engine::time_axis::{
    resolve_display_time_zone, CustomTimezoneAlias, FinancialTimeAxis, TimeAxisOptions, TimeAxisResolutionKind,
    TimeAxisTick, TimeAxisTickRequest,
};
use crate::studies::console;
use crate::util::format::{js_number_to_string, js_round};
use crate::util::intl::resolve_locale;
use crate::util::resolution::{parse_resolution, ResolutionKind};
use crate::util::time::calendar_ticks::{TickFormatFn, TickFormatInput, TickUnit};
use crate::util::time::zone::UTC_ZONE_ID;

// ── Price axis ──────────────────────────────────────────────────────────────

/// A price-axis tick: a bare price, or a tick object from the price-scale
/// math that carries its preformatted `label` (fixed precision per axis).
/// Painters prefer `label` and format the value only without one.
pub trait PriceAxisTick {
    /// The price the tick sits at (`NaN` when it names none).
    fn value(&self) -> f64;
    /// The preformatted label, when the tick carries one.
    fn label(&self) -> Option<&str> {
        None
    }
}

impl PriceAxisTick for f64 {
    fn value(&self) -> f64 {
        *self
    }
}

impl PriceAxisTick for PriceTickMark {
    fn value(&self) -> f64 {
        self.price
    }

    fn label(&self) -> Option<&str> {
        Some(&self.label)
    }
}

/// The object form of a price-axis tick: `{ value?, price?, label? }`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PriceAxisTickObject {
    pub value: Option<f64>,
    pub price: Option<f64>,
    pub label: Option<String>,
}

impl PriceAxisTick for PriceAxisTickObject {
    fn value(&self) -> f64 {
        self.value.or(self.price).unwrap_or(f64::NAN)
    }

    fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
}

impl<T: PriceAxisTick + ?Sized> PriceAxisTick for &T {
    fn value(&self) -> f64 {
        (**self).value()
    }

    fn label(&self) -> Option<&str> {
        (**self).label()
    }
}

/// The price a tick sits at.
pub fn price_tick_value(tick: &impl PriceAxisTick) -> f64 {
    tick.value()
}

fn price_tick_label(v: &FinanceView<'_>, tick: &impl PriceAxisTick, pricescale: f64) -> String {
    match tick.label() {
        Some(label) => label.to_string(),
        None => format_axis_price(&v.scale, price_tick_value(tick), pricescale),
    }
}

/// The symbol's pricescale, 100 without one.
fn pricescale_of(v: &FinanceView<'_>) -> f64 {
    v.context.symbol_info.as_ref().map_or(100., |info| info.pricescale)
}

/// The price-axis width that fits every label this frame can show: the
/// ticks, the top and bottom of the scale and the last close, plus 16 px of
/// padding, within [`PRICE_AXIS_W_MIN`]..[`PRICE_AXIS_W_MAX`].
pub fn adjust_price_axis_width<T: PriceAxisTick>(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, ticks: &[T]) -> f64 {
    let pricescale = pricescale_of(v);
    ctx.set_font(&format!("11px {}", v.font_family));
    let mut widest: f64 = 0.;
    let mut consider = |ctx: &mut Canvas<'_>, text: &str| {
        let w = ctx.measure_text(text).width;
        if w > widest {
            widest = w;
        }
    };
    for tick in ticks {
        consider(ctx, &price_tick_label(v, tick, pricescale));
    }
    let s = &v.scale;
    consider(ctx, &format_axis_price(s, from_display(s, s.price_max), pricescale));
    consider(ctx, &format_axis_price(s, from_display(s, s.price_min), pricescale));
    if let Some(last) = v.context.bars.last() {
        consider(ctx, &format_axis_price(s, last.close, pricescale));
    }
    js_round(PRICE_AXIS_W_MIN.max(PRICE_AXIS_W_MAX.min(widest + 16.)))
}

/// The price axis: its background and the tick labels, right-aligned 7 px
/// from the canvas edge. Labels too close to the plot's top (6 px) or bottom
/// (2 px) are left out.
pub fn draw_price_axis<T: PriceAxisTick>(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, ticks: &[T]) {
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let s = &v.scale;
    let pricescale = pricescale_of(v);
    ctx.set_fill_style(&t.scale_background);
    ctx.fill_rect(s.plot_l + s.plot_w, 0., v.price_axis_w, v.css_height);
    ctx.set_fill_style(&t.scale_text);
    ctx.set_font(&format!("11px {}", v.font_family));
    ctx.set_text_align(TextAlign::Right);
    ctx.set_text_baseline(TextBaseline::Middle);
    let right_edge = s.plot_l + s.plot_w + v.price_axis_w - 7.;
    for tick in ticks {
        let y = y_for_price(s, price_tick_value(tick));
        if !(y >= s.plot_t + 6. && y <= s.plot_t + s.plot_h - 2.) {
            continue;
        }
        ctx.fill_text(&price_tick_label(v, tick, pricescale), right_edge, y);
    }
}

// ── Time axis: display zone ─────────────────────────────────────────────────

/// Minimum distance between time-axis labels in CSS pixels (lightweight-charts uses 80 at 12 px).
pub const TIME_LABEL_MIN_SPACING: f64 = 80.;
/// Label centres stay this far inside the plot so their text is never clipped.
const TIME_LABEL_EDGE: f64 = 16.;

/// What the zone and locale were resolved from.
#[derive(Debug, Clone, PartialEq)]
struct BindingInputs {
    setting: Option<String>,
    symbol_zone: Option<String>,
    locale: String,
    custom: Vec<CustomTimezoneAlias>,
}

struct TicksCache {
    key: String,
    /// Address of the bars the ticks were computed for.
    source: usize,
    /// The `tickMarkFormatter` they were labelled with.
    formatter: Option<usize>,
    ticks: Rc<[TimeAxisTick]>,
}

struct TimeAxisBinding {
    axis: Rc<RefCell<FinancialTimeAxis>>,
    /// What the zone and locale were resolved from: setting, symbol zone,
    /// locale, custom zones. `None` before the first resolution.
    inputs: Option<BindingInputs>,
    /// The resolved display zone id (Etc/UTC for an unknown zone).
    zone: String,
    /// Warnings already printed for this chart (paint runs every frame).
    warned: HashSet<String>,
    ticks: Option<TicksCache>,
}

impl TimeAxisBinding {
    fn new() -> TimeAxisBinding {
        let options = TimeAxisOptions { min_spacing: Some(TIME_LABEL_MIN_SPACING), ..TimeAxisOptions::default() };
        TimeAxisBinding {
            axis: Rc::new(RefCell::new(FinancialTimeAxis::new(&options).unwrap_or_default())),
            inputs: None,
            zone: UTC_ZONE_ID.to_string(),
            warned: HashSet::new(),
            ticks: None,
        }
    }

    fn warn_once(&mut self, key: &str, message: &str) {
        if self.warned.insert(key.to_string()) {
            console::warn(format!("[raze-charts] {message}"));
        }
    }
}

/// Bindings kept at once; past it the table starts over (a dropped chart
/// leaves its entry behind, as nothing tells the table it is gone).
const MAX_BINDINGS: usize = 64;

thread_local! {
    /// The TypeScript's `WeakMap<ChartContext, TimeAxisBinding>`, keyed by the
    /// context's address. A context that moves gets a fresh binding (its
    /// caches recompute and its warnings may print again).
    static BINDINGS: RefCell<HashMap<usize, TimeAxisBinding>> = RefCell::new(HashMap::new());
}

fn with_binding<R>(context: &ChartContext, f: impl FnOnce(&mut TimeAxisBinding) -> R) -> R {
    let key = context as *const ChartContext as usize;
    BINDINGS.with(|bindings| {
        let mut map = bindings.borrow_mut();
        if !map.contains_key(&key) && map.len() >= MAX_BINDINGS {
            map.clear();
        }
        f(map.entry(key).or_insert_with(TimeAxisBinding::new))
    })
}

fn warn_once(context: &ChartContext, key: &str, message: &str) {
    with_binding(context, |binding| binding.warn_once(key, message));
}

/// The `custom_timezones` of the chart. `ChartOptions` does not carry them,
/// so a chart has none; [`resolve_display_time_zone`] takes them from a host
/// that has them.
fn custom_timezones(_context: &ChartContext) -> Vec<CustomTimezoneAlias> {
    Vec::new()
}

fn resolve_display_zone(
    context: &ChartContext,
    binding: &mut TimeAxisBinding,
    setting: Option<&str>,
    custom: &[CustomTimezoneAlias],
) -> String {
    let symbol_zone = context.symbol_info.as_ref().map(|info| info.timezone.as_str());
    let zone = resolve_display_time_zone(setting, symbol_zone, custom);
    if !zone.valid {
        let source = match (&zone.custom, setting) {
            (Some(entry), _) => format!("custom_timezones \"{}\" alias", entry.id),
            (None, None | Some("exchange")) => format!("symbolInfo.timezone of {},", context.symbol),
            (None, Some(_)) => "timezone".to_string(),
        };
        binding.warn_once(
            &format!("zone:{}", zone.requested),
            &format!(
                "{source} \"{}\" is not a known IANA time zone; showing {UTC_ZONE_ID}. Use a name such as \"America/New_York\", or \"exchange\".",
                zone.requested
            ),
        );
    }
    zone.id
}

/// Intl-safe form of the widget locale (TradingView spells some with "_": "zh_TW").
fn axis_locale(locale: &str) -> String {
    let locale = if locale.is_empty() { "en" } else { locale };
    resolve_locale(&locale.replace('_', "-")).unwrap_or_else(|_| "en".to_string())
}

/// Bring the binding in step with the chart's zone setting, symbol zone and
/// locale; only a change of one of them resolves the zone again.
fn sync_binding(context: &ChartContext, binding: &mut TimeAxisBinding) {
    // The live set_timezone() seam when present, else options.timezone.
    let setting = context.timezone().or(context.options.timezone.as_deref()).map(str::to_string);
    let inputs = BindingInputs {
        setting,
        symbol_zone: context.symbol_info.as_ref().map(|info| info.timezone.clone()),
        locale: context.locale.clone(),
        custom: custom_timezones(context),
    };
    if binding.inputs.as_ref() == Some(&inputs) {
        return;
    }
    let zone = resolve_display_zone(context, binding, inputs.setting.as_deref(), &inputs.custom);
    let options = TimeAxisOptions {
        time_zone: Some(zone.clone()),
        locale: Some(axis_locale(&context.locale)),
        ..TimeAxisOptions::default()
    };
    // Both are valid: the zone was resolved and the locale canonicalised.
    let _ = binding.axis.borrow_mut().set_options(&options);
    binding.inputs = Some(inputs);
    binding.zone = zone;
    binding.ticks = None;
}

/// The financial time axis of a chart, synchronised with its display zone
/// (`set_timezone()` / `options.timezone`, `"exchange"` following
/// `symbol_info.timezone`) and locale. An unknown zone warns once and falls
/// back to UTC instead of failing mid-paint. The zone and locale are only
/// resolved again when one of their inputs changes.
pub fn time_axis_of(context: &ChartContext) -> Rc<RefCell<FinancialTimeAxis>> {
    with_binding(context, |binding| {
        sync_binding(context, binding);
        binding.axis.clone()
    })
}

/// A chart's display zone as resolved (the symbol's zone for `"exchange"`,
/// `Etc/UTC` for an unknown zone), in the spelling it was configured with.
/// The time axis, crosshair, session breaks and the corner caption all show
/// this zone.
pub fn display_time_zone_id(context: &ChartContext) -> String {
    with_binding(context, |binding| {
        sync_binding(context, binding);
        binding.zone.clone()
    })
}

/// Resolution kind of the chart's bars (decides which calendar the bar times
/// belong to). A resolution that does not parse reads as minutes (the
/// TypeScript threw).
pub fn resolution_kind_of(context: &ChartContext) -> TimeAxisResolutionKind {
    parse_resolution(&context.resolution).map_or(ResolutionKind::Minutes, |parsed| parsed.kind)
}

// ── Time axis: custom formatters ────────────────────────────────────────────

/// TradingView `TickMarkType` for a tick unit.
pub fn tick_mark_type(unit: TickUnit) -> &'static str {
    match unit {
        TickUnit::Year => "Year",
        TickUnit::Month => "Month",
        TickUnit::Week | TickUnit::Day => "DayOfMonth",
        TickUnit::Hour | TickUnit::Minute => "Time",
        TickUnit::Second | TickUnit::Millisecond => "TimeWithSeconds",
    }
}

/// What a user formatter returns: a label, `None` for the default label
/// (`null` / `undefined` in the TypeScript), or `Err` for a formatter that
/// threw.
pub type FormatterResult = Result<Option<String>, String>;

/// `custom_formatters.tickMarkFormatter(date, tickMarkType)`: `date` is the
/// local wall time in milliseconds (a `Date` whose UTC fields read the local
/// time, like TradingView's).
pub type TickMarkFormatter = Rc<dyn Fn(f64, &str) -> FormatterResult>;

/// `custom_formatters.dateFormatter.format(date)` /
/// `timeFormatter.format(date)`: `date` is the local wall time in milliseconds.
pub type DateFormatter = Rc<dyn Fn(f64) -> FormatterResult>;

/// TradingView's `custom_formatters` for the time axis and the crosshair.
#[derive(Clone, Default)]
pub struct CustomFormatters {
    pub tick_mark_formatter: Option<TickMarkFormatter>,
    pub date_formatter: Option<DateFormatter>,
    pub time_formatter: Option<DateFormatter>,
}

impl std::fmt::Debug for CustomFormatters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomFormatters")
            .field("tick_mark_formatter", &self.tick_mark_formatter.is_some())
            .field("date_formatter", &self.date_formatter.is_some())
            .field("time_formatter", &self.time_formatter.is_some())
            .finish()
    }
}

/// The chart's `custom_formatters`. `ChartOptions` does not carry them, so a
/// chart has none; the `_with` entry points take them from a host that has
/// them.
fn formatters(_context: &ChartContext) -> CustomFormatters {
    CustomFormatters::default()
}

/// Read a user formatter's result: `None` uses the default label, an error
/// warns once and does too.
fn call_formatter(context: &ChartContext, name: &str, value: FormatterResult, fallback: String) -> String {
    match value {
        Ok(Some(label)) => label,
        // None asks for the default label (lightweight-charts semantics).
        Ok(None) => fallback,
        Err(error) => {
            warn_once(
                context,
                &format!("throw:{name}"),
                &format!("custom_formatters.{name} threw ({error}); using the default label."),
            );
            fallback
        }
    }
}

/// Crosshair time label for a bar time: "14 Jan '24 17:00" in the display
/// zone (the UTC date for daily and coarser bars).
pub fn format_crosshair_time_label(context: &ChartContext, time_ms: f64) -> String {
    format_crosshair_time_label_with(context, time_ms, &formatters(context))
}

/// [`format_crosshair_time_label`], with the `custom_formatters.dateFormatter`
/// / `timeFormatter` output when given.
pub fn format_crosshair_time_label_with(context: &ChartContext, time_ms: f64, custom: &CustomFormatters) -> String {
    let axis = time_axis_of(context);
    let kind = resolution_kind_of(context);
    let parts = axis.borrow().crosshair_parts(time_ms, kind);
    if parts.date.is_empty() {
        return String::new();
    }
    let mut date = parts.date;
    let mut time = parts.time;
    if let Some(format) = &custom.date_formatter {
        date = call_formatter(context, "dateFormatter", format(parts.wall), date);
    }
    if !time.is_empty() {
        if let Some(format) = &custom.time_formatter {
            time = call_formatter(context, "timeFormatter", format(parts.wall), time);
        }
    }
    if time.is_empty() {
        date
    } else {
        format!("{date} {time}")
    }
}

// ── Time axis: ticks ────────────────────────────────────────────────────────

/// A time-axis tick as the painters read it: a bar index and time (read by
/// the grid) plus its label and weight. [`TimeTick`] (index and time) and
/// [`TimeAxisTick`] (everything) are both one.
pub trait TimeAxisPaintTick {
    fn index(&self) -> f64;
    fn time(&self) -> f64;
    fn label(&self) -> Option<&str> {
        None
    }
    fn unit(&self) -> Option<TickUnit> {
        None
    }
    fn weight(&self) -> Option<u8> {
        None
    }
    /// Heavier than the lightest unit on screen: a date among times, a month among days.
    fn major(&self) -> bool {
        false
    }
}

impl TimeAxisPaintTick for TimeTick {
    fn index(&self) -> f64 {
        self.index as f64
    }

    fn time(&self) -> f64 {
        self.time
    }
}

impl TimeAxisPaintTick for TimeAxisTick {
    fn index(&self) -> f64 {
        self.index as f64
    }

    fn time(&self) -> f64 {
        self.time
    }

    fn label(&self) -> Option<&str> {
        Some(&self.label)
    }

    fn unit(&self) -> Option<TickUnit> {
        Some(self.unit)
    }

    fn weight(&self) -> Option<u8> {
        Some(self.weight)
    }

    fn major(&self) -> bool {
        self.major
    }
}

/// Calendar-aware time ticks for the visible bars, in the chart's display
/// zone. Density follows pixels per bar (never the wall-clock span, so
/// overnight and weekend gaps do not thin the labels), labels are measured
/// so they never overlap, and every label centre stays far enough inside the
/// plot for its text to fit. Results are cached until the bars, the view or
/// the zone change, so pointer-only repaints reuse them (the same `Rc`).
pub fn compute_time_axis_ticks(ctx: &mut Canvas<'_>, v: &FinanceView<'_>) -> Rc<[TimeAxisTick]> {
    compute_time_axis_ticks_with(ctx, v, &formatters(v.context))
}

/// [`compute_time_axis_ticks`], labelled by `custom.tick_mark_formatter`
/// when given.
pub fn compute_time_axis_ticks_with(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    custom: &CustomFormatters,
) -> Rc<[TimeAxisTick]> {
    let context = v.context;
    let bars = &context.bars;
    let s = &v.scale;
    if bars.is_empty() || s.plot_w.is_nan() || s.plot_w <= 2. * TIME_LABEL_EDGE {
        return Rc::from(Vec::new());
    }
    let axis = time_axis_of(context);
    let kind = resolution_kind_of(context);
    let spacing = bar_spacing(s);
    if !spacing.is_finite() || spacing <= 0. {
        return Rc::from(Vec::new());
    }
    let from = index_for_x(s, s.plot_l + TIME_LABEL_EDGE);
    let to = index_for_x(s, s.plot_l + s.plot_w - TIME_LABEL_EDGE);
    let formatter = custom.tick_mark_formatter.clone();
    let formatter_id = formatter.as_ref().map(|f| Rc::as_ptr(f) as *const () as usize);
    let source = bars.as_ptr() as usize;
    // Labels are measured in the heavier weight dates and months are drawn in.
    // The probe width is part of the key, so a web font that finishes loading
    // re-measures them. A zone or locale change clears the cache on its own.
    ctx.set_font(&format!("600 11px {}", v.font_family));
    let probe = ctx.measure_text("0").width;
    let key = [
        bars.len().to_string(),
        js_number_to_string(bars[0].time),
        js_number_to_string(bars[bars.len() - 1].time),
        js_number_to_string(from),
        js_number_to_string(to),
        js_number_to_string(spacing),
        kind.as_str().to_string(),
        ctx.font().to_string(),
        js_number_to_string(probe),
    ]
    .join("|");
    let cached = with_binding(context, |binding| match &binding.ticks {
        Some(c) if c.key == key && c.source == source && c.formatter == formatter_id => Some(c.ticks.clone()),
        _ => None,
    });
    if let Some(ticks) = cached {
        return ticks;
    }

    let format_label = |tick: &TickFormatInput, fallback: &str| -> String {
        match &formatter {
            Some(format) => call_formatter(
                context,
                "tickMarkFormatter",
                format(tick.wall, tick_mark_type(tick.unit)),
                fallback.to_string(),
            ),
            None => fallback.to_string(),
        }
    };
    let format: Option<TickFormatFn<'_>> = if formatter.is_some() { Some(&format_label) } else { None };
    let canvas = RefCell::new(&mut *ctx);
    let widths: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    let measure = |label: &str| -> f64 {
        if let Some(width) = widths.borrow().get(label) {
            return *width;
        }
        let width = canvas.borrow_mut().measure_text(label).width;
        widths.borrow_mut().insert(label.to_string(), width);
        width
    };
    let request =
        TimeAxisTickRequest { kind, from, to, bar_spacing: spacing, measure: Some(&measure), format, max_ticks: None };
    let result = axis.borrow_mut().ticks(bars, &request);
    let ticks: Rc<[TimeAxisTick]> = match result {
        Ok(ticks) => ticks.into(),
        Err(error) => {
            warn_once(
                context,
                "ticks",
                &format!("time-axis ticks failed ({error}); the axis is left blank for this frame."),
            );
            Rc::from(Vec::new())
        }
    };
    with_binding(context, |binding| {
        binding.ticks = Some(TicksCache { key, source, formatter: formatter_id, ticks: ticks.clone() });
    });
    ticks
}

/// Day, week, month and year: the units a major tick is drawn bold in.
fn is_calendar_unit(unit: TickUnit) -> bool {
    matches!(unit, TickUnit::Day | TickUnit::Week | TickUnit::Month | TickUnit::Year)
}

/// The time axis: its background across the canvas and the tick labels,
/// centred on their bars. Labels that would leave the plot's span are left
/// out.
pub fn draw_time_axis<T: TimeAxisPaintTick>(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, ticks: &[T]) {
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let top = time_axis_top_of(v);
    ctx.set_fill_style(&t.scale_background);
    ctx.fill_rect(0., top, v.css_width, TIME_AXIS_H);
    ctx.set_fill_style(&t.scale_text);
    ctx.set_text_align(TextAlign::Center);
    ctx.set_text_baseline(TextBaseline::Middle);
    let y = top + TIME_AXIS_H / 2.;
    let regular = format!("11px {}", v.font_family);
    let bold = format!("600 11px {}", v.font_family);
    // Labels stay inside the plot's span, so none reaches the corner cell
    // (axis_chrome_rect) or the timezone caption beside it.
    let left = v.scale.plot_l + 2.;
    let right = time_axis_label_right(ctx, v) - 2.;
    for tk in ticks {
        let x = x_for_index(&v.scale, tk.index());
        let Some(label) = tk.label().filter(|label| !label.is_empty()) else {
            continue;
        };
        // Dates among times, months among days and years stand out; an hour among minutes does not.
        ctx.set_font(if tk.major() && tk.unit().is_some_and(is_calendar_unit) { &bold } else { &regular });
        let half = ctx.measure_text(label).width / 2.;
        if x - half < left || x + half > right {
            continue;
        }
        ctx.fill_text(label, x, y);
    }
}

/// Fixtures the painters' tests share: a chart context, a finance view over
/// it, bar series and a recording canvas.
#[cfg(test)]
pub(crate) mod testing {
    use crate::canvas::{Canvas, Op, Recording};
    use crate::core::context::{create_chart_context, ChartContext, ChartContextInit, ChartOptions, IndexRange};
    use crate::core::shape_store::ShapeStore;
    use crate::core::trading_store::TradingStore;
    use crate::engine::layout::{SubPaneGeom, VolumePane, TIME_AXIS_H};
    use crate::engine::paint::view::{Crosshair, FinanceView, MarkHit, Rect, ShapeHit, TimescaleMarkHit, TradingHit};
    use crate::engine::plot_scale::PlotScale;
    use crate::studies::study_store::StudyStore;
    use crate::types::{Bar, ChartStyleName, VolumeMode};
    use crate::util::time::zone::{get_time_zone, wall_from_fields, Disambiguation, DAY_MS, HOUR_MS};

    pub(crate) const MIN: f64 = 60_000.;

    /// `Date.UTC(y, m, d, h, min)` (`m` 0-based).
    pub(crate) fn utc(y: i32, m: i32, d: i32, h: i32, min: i32) -> f64 {
        wall_from_fields(f64::from(y), f64::from(m), f64::from(d), f64::from(h), f64::from(min), 0., 0.)
    }

    /// `new Date(t).getUTCDay()`.
    pub(crate) fn utc_weekday(t: f64) -> i64 {
        ((t / DAY_MS).floor() as i64 + 4).rem_euclid(7)
    }

    pub(crate) fn bar(time: f64, i: usize) -> Bar {
        let base = 100. + (i as f64 / 9.).sin() * 20.;
        Bar {
            time,
            open: base,
            high: base + 2.,
            low: base - 2.,
            close: base + 1.,
            volume: Some(1000. + (i % 7) as f64 * 100.),
        }
    }

    pub(crate) fn series(start: f64, end: f64, step: f64, weekdays: bool) -> Vec<Bar> {
        let mut out = Vec::new();
        let (mut t, mut i) = (start, 0);
        while t < end {
            let wd = utc_weekday(t);
            if !(weekdays && (wd == 0 || wd == 6)) {
                out.push(bar(t, i));
            }
            t += step;
            i += 1;
        }
        out
    }

    /// Equity-style 1-minute sessions (09:30-16:00 local, weekdays) in `zone_id`.
    pub(crate) fn sessions(days: usize, zone_id: &str, start: f64) -> Vec<Bar> {
        let zone = get_time_zone(zone_id).unwrap();
        let mut bars = Vec::new();
        let mut day = start;
        while bars.len() < days * 390 {
            let wd = utc_weekday(day);
            if wd != 0 && wd != 6 {
                let open = zone.from_wall(day + 9.5 * HOUR_MS, Disambiguation::Compatible);
                for i in 0..390 {
                    bars.push(bar(open + i as f64 * MIN, i));
                }
            }
            day += DAY_MS;
        }
        bars
    }

    pub(crate) fn context(bars: Vec<Bar>, resolution: &str, timezone: Option<&str>) -> ChartContext {
        let mut c = create_chart_context(
            ChartContextInit {
                options: ChartOptions { timezone: timezone.map(str::to_string), ..ChartOptions::default() },
                locale: "en".into(),
                font_family: "Arial".into(),
                symbol: "TEST".into(),
                resolution: resolution.into(),
                theme: crate::core::context::tests::theme(),
                chart_style: ChartStyleName::Candles,
                volume_mode: VolumeMode::Overlay,
            },
            Some(Box::new(|| 1_705_320_000_000.)),
        );
        c.visible_range = IndexRange { from: 0., to: bars.len().max(1) as f64 };
        c.bars = bars;
        c
    }

    /// What a finance view borrows, owned.
    pub(crate) struct Fixture {
        pub context: ChartContext,
        pub scale: PlotScale,
        pub css_width: f64,
        pub css_height: f64,
        pub dpr: f64,
        pub price_axis_w: f64,
        pub sub_panes: Vec<SubPaneGeom>,
        pub volume_pane: Option<VolumePane>,
        /// `None` paints the context's bars.
        pub series_bars: Option<Vec<Bar>>,
        pub studies: StudyStore,
        pub shapes: ShapeStore,
        pub trading: TradingStore,
        pub mark_screen: Vec<MarkHit>,
        pub shape_screen: Vec<ShapeHit>,
        pub trading_screen: Vec<TradingHit>,
        pub timescale_mark_screen: Vec<TimescaleMarkHit>,
        pub crosshair: Crosshair,
        pub axis_chrome_rect: Rect,
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct ViewOptions {
        pub plot_w: f64,
        pub plot_h: f64,
        pub from: f64,
        /// `None` is the bar count.
        pub to: Option<f64>,
        pub volume_pane: Option<VolumePane>,
        pub price_min: f64,
        pub price_max: f64,
    }

    impl Default for ViewOptions {
        fn default() -> ViewOptions {
            ViewOptions {
                plot_w: 1002.,
                plot_h: 400.,
                from: 0.,
                to: None,
                volume_pane: None,
                price_min: 0.,
                price_max: 200.,
            }
        }
    }

    /// The tests' `makeView`: a plot `plot_w` px wide showing bars `[from, to]`.
    pub(crate) fn fixture(mut context: ChartContext, o: ViewOptions) -> Fixture {
        let to = o.to.unwrap_or(context.bars.len() as f64);
        context.visible_range = IndexRange { from: o.from, to };
        let top = o.volume_pane.map_or(o.plot_h, |p| p.top + p.h);
        Fixture {
            scale: PlotScale {
                plot_l: 0.,
                plot_t: 0.,
                plot_w: o.plot_w,
                plot_h: o.plot_h,
                price_min: o.price_min,
                price_max: o.price_max,
                pct_base: 1.,
                visible_range: context.visible_range,
                ..PlotScale::default()
            },
            context,
            css_width: o.plot_w + 60.,
            css_height: top + TIME_AXIS_H,
            dpr: 1.,
            price_axis_w: 60.,
            sub_panes: Vec::new(),
            volume_pane: o.volume_pane,
            series_bars: None,
            studies: StudyStore::default(),
            shapes: ShapeStore::default(),
            trading: TradingStore::default(),
            mark_screen: Vec::new(),
            shape_screen: Vec::new(),
            trading_screen: Vec::new(),
            timescale_mark_screen: Vec::new(),
            crosshair: Crosshair::default(),
            axis_chrome_rect: Rect { x: o.plot_w, y: top, w: 60., h: TIME_AXIS_H },
        }
    }

    impl Fixture {
        pub(crate) fn view(&mut self) -> FinanceView<'_> {
            let mut scale = self.scale.clone();
            scale.visible_range = self.context.visible_range;
            scale.log_scale = self.context.log_scale;
            scale.percent_scale = self.context.percent_scale;
            FinanceView {
                scale,
                context: &self.context,
                css_width: self.css_width,
                css_height: self.css_height,
                dpr: self.dpr,
                price_axis_w: self.price_axis_w,
                sub_panes: &mut self.sub_panes,
                volume_pane: self.volume_pane,
                series_bars: self.series_bars.as_deref().unwrap_or(&self.context.bars),
                studies: &self.studies,
                shapes: &self.shapes,
                trading: &self.trading,
                mark_screen: &mut self.mark_screen,
                shape_screen: &mut self.shape_screen,
                trading_screen: &mut self.trading_screen,
                timescale_mark_screen: &mut self.timescale_mark_screen,
                crosshair: self.crosshair,
                hover_mark: None,
                hover_timescale_mark: None,
                hover_shape_id: None,
                draft: None,
                selected_shape_id: None,
                selected_trading_line_id: None,
                font_family: "Arial".into(),
                axis_tags: Vec::new(),
                axis_chrome_rect: self.axis_chrome_rect,
            }
        }
    }

    /// A recording backend whose text is `char_width` px per character.
    pub(crate) fn recording(char_width: f64, dpr: f64) -> Recording {
        Recording { ops: Vec::new(), char_width, dpr }
    }

    /// Paint with `paint` into a fresh recording.
    pub(crate) fn record(char_width: f64, dpr: f64, paint: impl FnOnce(&mut Canvas<'_>)) -> Recording {
        let mut rec = recording(char_width, dpr);
        {
            let mut ctx = Canvas::new(&mut rec);
            paint(&mut ctx);
        }
        rec
    }

    /// The text painted: (text, centre x of its run, weight).
    pub(crate) fn texts_with_centres(rec: &Recording) -> Vec<(String, f64, u16)> {
        rec.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text { text, x, font, .. } => {
                    Some((text.clone(), x + text.chars().count() as f64 * rec.char_width / 2., font.weight))
                }
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::canvas::{Backend, Font, Op, Path, Rect as CanvasRect, Rgba, Stroke};
    use crate::core::context::{apply_symbol_info, IndexRange};
    use crate::types::{Bar, LibrarySymbolInfo};
    use crate::util::time::zone::{fields_from_wall, get_time_zone, DAY_MS, HOUR_MS};

    const CHAR_W: f64 = 6.2;

    struct Painted {
        ticks: Rc<[TimeAxisTick]>,
        /// (label, centre x, bold)
        drawn: Vec<(String, f64, bool)>,
    }

    impl Painted {
        fn labels(&self) -> Vec<String> {
            self.drawn.iter().map(|d| d.0.clone()).collect()
        }
    }

    /// Paint the time axis and return the drawn labels with their x centres.
    fn paint_axis(fx: &mut Fixture) -> Painted {
        paint_axis_with(fx, &CustomFormatters::default())
    }

    fn paint_axis_with(fx: &mut Fixture, custom: &CustomFormatters) -> Painted {
        let mut ticks = None;
        let rec = record(CHAR_W, 1., |ctx| {
            let mut v = fx.view();
            let t = compute_time_axis_ticks_with(ctx, &v, custom);
            draw_time_axis(ctx, &mut v, &t);
            ticks = Some(t);
        });
        let drawn = texts_with_centres(&rec).into_iter().map(|(l, x, w)| (l, x, w == 600)).collect();
        Painted { ticks: ticks.unwrap(), drawn }
    }

    fn view_w(plot_w: f64) -> ViewOptions {
        ViewOptions { plot_w, ..ViewOptions::default() }
    }

    fn symbol_zone(c: &mut ChartContext, zone: &str) {
        apply_symbol_info(c, Some(LibrarySymbolInfo { timezone: zone.into(), ..LibrarySymbolInfo::default() }));
    }

    fn is_digits(l: &str) -> bool {
        !l.is_empty() && l.chars().all(|c| c.is_ascii_digit())
    }

    // time-axis.mjs: "A 14:30Z bar reads 09:30 in New York in winter and 10:30
    // in summer", and the audits' fixtures.
    #[test]
    fn a_bar_reads_its_display_zone_time() {
        for (date, local, month) in [(utc(2024, 0, 16, 0, 0), "09:30", "Jan"), (utc(2024, 6, 16, 0, 0), "10:30", "Jul")]
        {
            let bars = series(date + 12. * HOUR_MS, date + 20. * HOUR_MS, 30. * MIN, false);
            let n = bars.len() as f64;
            let mut fx = fixture(context(bars, "30", Some("America/New_York")), view_w(n * 90.));
            let p = paint_axis(&mut fx);
            let at = p.ticks.iter().find(|t| t.time == date + 14.5 * HOUR_MS).map(|t| t.label.clone());
            assert_eq!(at.as_deref(), Some(local), "14:30Z tick ({:?})", p.labels());
            assert_eq!(
                format_crosshair_time_label(&fx.context, date + 14.5 * HOUR_MS),
                format!("16 {month} '24 {local}")
            );
        }
        // 12:00Z reads 07:00 in New York; 22:00Z on 14 Jan reads 17:00.
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 15, 18, 0), HOUR_MS, false);
        let n = bars.len() as f64;
        let mut fx = fixture(context(bars, "60", Some("America/New_York")), view_w(n * 90.));
        let p = paint_axis(&mut fx);
        let at = p.ticks.iter().find(|t| t.time == utc(2024, 0, 15, 12, 0)).map(|t| t.label.as_str());
        assert_eq!(at, Some("07:00"));
        assert_eq!(format_crosshair_time_label(&fx.context, utc(2024, 0, 15, 12, 0)), "15 Jan '24 07:00");
        assert_eq!(format_crosshair_time_label(&fx.context, utc(2024, 0, 14, 22, 0)), "14 Jan '24 17:00");
    }

    // time-axis.mjs: "run-tz: 1h bars ending 2026-11-01T12:00Z".
    #[test]
    fn each_zone_labels_its_own_local_times() {
        let bars = series(utc(2026, 10, 1, 12, 0) - 47. * HOUR_MS, utc(2026, 10, 1, 13, 0), HOUR_MS, false);
        let last = bars.last().unwrap().time;
        let n = bars.len() as f64;
        for (zone, label) in
            [("America/New_York", "1 Nov '26 07:00"), ("Asia/Tokyo", "1 Nov '26 21:00"), ("Etc/UTC", "1 Nov '26 12:00")]
        {
            let mut fx = fixture(context(bars.clone(), "60", Some(zone)), view_w(n * 90.));
            assert_eq!(format_crosshair_time_label(&fx.context, last), label, "{zone} crosshair");
            let p = paint_axis(&mut fx);
            let tz = get_time_zone(zone).unwrap();
            let dates = p
                .ticks
                .iter()
                .filter(|t| t.index > 0 && matches!(t.unit, TickUnit::Day | TickUnit::Week | TickUnit::Month));
            for t in dates {
                assert_eq!(tz.wall_parts(t.time).hour, 0., "{zone}: {} sits at local midnight", t.label);
            }
            if zone == "America/New_York" {
                let ones: Vec<f64> = p
                    .ticks
                    .iter()
                    .filter(|t| t.label == "01:00" && t.time >= utc(2026, 10, 1, 4, 0))
                    .map(|t| t.time)
                    .collect();
                assert_eq!(ones, [utc(2026, 10, 1, 5, 0), utc(2026, 10, 1, 6, 0)], "01:00 twice on the fall-back day");
            }
        }
        // Three zones give three different axes (the audit saw identical UTC axes).
        let axis_in = |zone: &str| {
            let mut fx = fixture(context(bars.clone(), "60", Some(zone)), view_w(1200.));
            paint_axis(&mut fx).ticks.iter().map(|t| format!("{}@{}", t.label, t.time)).collect::<Vec<_>>().join(" ")
        };
        let distinct: HashSet<String> =
            ["America/New_York", "Asia/Tokyo", "Etc/UTC"].iter().map(|z| axis_in(z)).collect();
        assert_eq!(distinct.len(), 3, "each zone labels its own local times");
    }

    // time-axis.mjs: "exchange (and an unset timezone) follow symbolInfo.timezone".
    #[test]
    fn exchange_follows_the_symbol() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 16, 0, 0), HOUR_MS, false);
        for timezone in [Some("exchange"), None] {
            let mut c = context(bars.clone(), "60", timezone);
            symbol_zone(&mut c, "Asia/Tokyo");
            assert_eq!(display_time_zone_id(&c), "Asia/Tokyo", "timezone {timezone:?} follows the symbol");
            assert_eq!(format_crosshair_time_label(&c, utc(2024, 0, 15, 12, 0)), "15 Jan '24 21:00");
        }
        // set_timezone() wins over options.timezone, and is followed live.
        let mut c = context(bars, "60", Some("Etc/UTC"));
        symbol_zone(&mut c, "America/Chicago");
        assert_eq!(format_crosshair_time_label(&c, utc(2024, 0, 15, 12, 0)), "15 Jan '24 12:00");
        c.set_timezone(Some("Asia/Tokyo".into()));
        assert_eq!(
            format_crosshair_time_label(&c, utc(2024, 0, 15, 12, 0)),
            "15 Jan '24 21:00",
            "the crosshair follows the new zone"
        );
        c.set_timezone(Some("exchange".into()));
        assert_eq!(
            format_crosshair_time_label(&c, utc(2024, 0, 15, 12, 0)),
            "15 Jan '24 06:00",
            "exchange uses the symbol's zone (Chicago)"
        );
        c.set_timezone(Some("+05:30".into()));
        assert_eq!(
            format_crosshair_time_label(&c, utc(2024, 0, 15, 12, 0)),
            "15 Jan '24 17:30",
            "fixed offsets are accepted"
        );
    }

    // time-axis.mjs: "An unknown configured zone warns once with guidance and
    // shows UTC; nothing throws mid-paint".
    #[test]
    fn an_unknown_zone_warns_once_and_shows_utc() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 16, 0, 0), HOUR_MS, false);
        let ((), warnings) = console::capture(|| {
            let mut fx = fixture(context(bars.clone(), "60", Some("Mars/Olympus_Mons")), view_w(1200.));
            paint_axis(&mut fx);
            paint_axis(&mut fx);
            assert_eq!(format_crosshair_time_label(&fx.context, utc(2024, 0, 15, 12, 0)), "15 Jan '24 12:00");
            assert_eq!(display_time_zone_id(&fx.context), UTC_ZONE_ID, "the caption names the zone the axis shows");
        });
        assert_eq!(warnings.len(), 1, "one warning, not one per frame ({warnings:?})");
        assert!(
            warnings[0].contains("Mars/Olympus_Mons")
                && warnings[0].contains("IANA")
                && warnings[0].contains("Etc/UTC")
        );
        assert!(warnings[0].starts_with("[raze-charts] timezone \"Mars/Olympus_Mons\""), "{}", warnings[0]);
        let ((), warnings) = console::capture(|| {
            let mut bad = context(bars.clone(), "60", Some("exchange"));
            symbol_zone(&mut bad, "Nowhere/City");
            format_crosshair_time_label(&bad, bars[0].time);
        });
        assert!(
            warnings.len() == 1 && warnings[0].contains("symbolInfo.timezone of TEST, \"Nowhere/City\""),
            "a bad symbol zone names symbolInfo.timezone ({warnings:?})"
        );
    }

    // time-axis.mjs: "Daily bars are trading dates (00:00 UTC stamps): their
    // labels do not move with the display zone".
    #[test]
    fn daily_labels_do_not_move_with_the_zone() {
        let bars = series(utc(2023, 6, 3, 0, 0), utc(2024, 6, 1, 0, 0), DAY_MS, true);
        let labels_in = |zone: &str| {
            let mut fx = fixture(context(bars.clone(), "1D", Some(zone)), ViewOptions::default());
            (paint_axis(&mut fx).labels(), format_crosshair_time_label(&fx.context, utc(2024, 1, 1, 0, 0)))
        };
        let utc_labels = labels_in("Etc/UTC");
        assert_eq!(labels_in("America/New_York"), utc_labels, "New York dailies read like UTC dailies");
        assert_eq!(labels_in("Asia/Tokyo"), utc_labels, "Tokyo dailies too");
        assert_eq!(utc_labels.1, "1 Feb '24");
    }

    // time-axis.mjs: "Gapped equity sessions: 500 visible 1-minute bars over a
    // 1002 px plot show 7-10 labels".
    #[test]
    fn density_follows_pixels_per_bar() {
        let bars = sessions(6, "America/New_York", utc(2024, 0, 2, 0, 0));
        let draw = |plot_w: f64, fixture_bars: &[Bar]| {
            let n = fixture_bars.len() as f64;
            let mut fx = fixture(
                context(fixture_bars.to_vec(), "1", Some("America/New_York")),
                ViewOptions { plot_w, from: n - 500., to: Some(n), ..ViewOptions::default() },
            );
            paint_axis(&mut fx)
        };
        let full = draw(1002., &bars);
        assert!((7..=10).contains(&full.drawn.len()), "7-10 labels on 1002 px ({:?})", full.labels());
        let ny = get_time_zone("America/New_York").unwrap();
        let opens: Vec<&TimeAxisTick> =
            full.ticks.iter().filter(|t| matches!(t.unit, TickUnit::Day | TickUnit::Week)).collect();
        assert!(
            !opens.is_empty()
                && opens.iter().all(|t| ny.wall_parts(t.time).hour == 9. && ny.wall_parts(t.time).minute == 30.),
            "session opens carry the date"
        );
        let day_number = |l: &str| is_digits(l) && l.len() <= 2;
        assert!(
            opens.iter().all(|t| t.major) && full.drawn.iter().filter(|d| day_number(&d.0)).all(|d| d.2),
            "and are drawn emphasised"
        );
        let clock = |l: &str| l.len() == 5 && l.as_bytes()[2] == b':' && is_digits(&l[..2]) && is_digits(&l[3..]);
        assert!(full.labels().iter().filter(|l| !day_number(l)).all(|l| clock(l)), "other labels are HH:mm");
        let counts: Vec<usize> = [500., 1002., 2000.].iter().map(|w| draw(*w, &bars).drawn.len()).collect();
        assert!(counts[0] < counts[1] && counts[1] < counts[2], "label count scales with the plot width ({counts:?})");
        let weekend = sessions(6, "America/New_York", utc(2024, 0, 3, 0, 0));
        let weekdays = sessions(6, "America/New_York", utc(2024, 0, 8, 0, 0));
        let a = draw(1002., &weekend).drawn.len();
        let b = draw(1002., &weekdays).drawn.len();
        assert!(a.abs_diff(b) <= 1, "weekend gaps do not change the density ({a} vs {b})");
    }

    // time-axis.mjs: "Ten years of daily bars label every year; two years show
    // month starts and years".
    #[test]
    fn years_and_month_starts() {
        let daily = series(utc(2015, 0, 1, 0, 0), utc(2025, 0, 1, 0, 0), DAY_MS, true);
        let n = daily.len() as f64;
        let mut fx = fixture(context(daily.clone(), "1D", None), ViewOptions::default());
        let ten = paint_axis(&mut fx);
        let labels = ten.labels();
        let years = labels.iter().filter(|l| l.len() == 4 && is_digits(l)).count();
        assert!(years >= 8, "ten years show their years ({labels:?})");
        assert_eq!(labels.iter().collect::<HashSet<_>>().len(), labels.len(), "with no repeated label");
        assert!(
            ten.ticks.iter().all(|t| matches!(t.unit, TickUnit::Year | TickUnit::Month)),
            "and only calendar boundaries"
        );

        let mut fx =
            fixture(context(daily, "1D", None), ViewOptions { from: n - 522., to: Some(n), ..ViewOptions::default() });
        let two = paint_axis(&mut fx);
        let labels = two.labels();
        for l in ["2024", "Apr", "Jul", "Oct"] {
            assert!(labels.iter().any(|x| x == l), "two years: '2024 Apr Jul Oct' ({labels:?})");
        }
        for t in two.ticks.iter() {
            let d = fields_from_wall(t.time);
            assert!(
                if t.unit == TickUnit::Year { d.month == 0. } else { t.unit == TickUnit::Month },
                "{} is a month start",
                t.label
            );
            assert!(d.day <= 3., "{} sits on the first trading day of its month", t.label);
        }
    }

    // time-axis.mjs: "DST crossings (March and November) on 15-minute New York
    // bars: no label is duplicated or skipped, except the repeated 01:00 hour".
    #[test]
    fn dst_crossings() {
        for (start, name) in [(utc(2024, 2, 9, 12, 0), "spring"), (utc(2024, 10, 2, 12, 0), "fall")] {
            let bars = series(start, start + 30. * HOUR_MS, 15. * MIN, false);
            let n = bars.len() as f64;
            let mut fx = fixture(context(bars, "15", Some("America/New_York")), view_w(n * 24.));
            let p = paint_axis(&mut fx);
            let labels = p.labels();
            let hours: Vec<&TimeAxisTick> =
                p.ticks.iter().filter(|t| matches!(t.unit, TickUnit::Hour | TickUnit::Minute)).collect();
            let zone = get_time_zone("America/New_York").unwrap();
            // Over 30 hours a label can recur on the next day; only same-day repeats count.
            let same_day: Vec<&str> = hours
                .iter()
                .enumerate()
                .filter(|(i, t)| {
                    hours
                        .iter()
                        .position(|u| u.label == t.label && zone.wall_parts(u.time).day == zone.wall_parts(t.time).day)
                        != Some(*i)
                })
                .map(|(_, t)| t.label.as_str())
                .collect();
            if name == "fall" {
                assert_eq!(same_day, ["01:00"], "fall-back repeats only 01:00 ({labels:?})");
            } else {
                assert!(same_day.is_empty(), "spring-forward repeats nothing ({labels:?})");
                assert!(!labels.iter().any(|l| l == "02:00"), "and never labels the skipped 02:00");
            }
            for w in p.ticks.windows(2) {
                assert!(w[1].time > w[0].time, "{name}: ticks advance in time");
                assert!(
                    w[1].time - w[0].time <= 3. * HOUR_MS,
                    "{name}: no hole in the labels ({} -> {})",
                    w[0].label,
                    w[1].label
                );
            }
        }
    }

    // time-axis.mjs: "Labels never overlap, never leave the plot and never enter the corner cell".
    #[test]
    fn labels_never_overlap_or_leave_the_plot() {
        let fixtures = [
            ("1", series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 8, 0, 0), MIN, false)),
            ("60", series(utc(2023, 0, 1, 0, 0), utc(2024, 0, 1, 0, 0), HOUR_MS, false)),
            ("1D", series(utc(2010, 0, 1, 0, 0), utc(2025, 0, 1, 0, 0), DAY_MS, true)),
        ];
        for (resolution, bars) in fixtures {
            let len = bars.len() as f64;
            let mut fx = fixture(context(bars, resolution, Some("Europe/London")), ViewOptions::default());
            for plot_w in [300., 640., 1002., 1600.] {
                for count in [40., 300., 3000.] {
                    let n = len.min(count);
                    fx.context.visible_range = IndexRange { from: len - n, to: len };
                    fx.scale.plot_w = plot_w;
                    fx.css_width = plot_w + 60.;
                    fx.axis_chrome_rect.x = plot_w;
                    let p = paint_axis(&mut fx);
                    let drawn = &p.drawn;
                    assert!(
                        drawn.len() >= 2,
                        "{resolution} {n} bars @{plot_w}px: at least two labels ({:?})",
                        p.labels()
                    );
                    for (i, (label, x, _)) in drawn.iter().enumerate() {
                        let half = label.chars().count() as f64 * CHAR_W / 2.;
                        assert!(
                            x - half >= 0. && x + half <= fx.axis_chrome_rect.x,
                            "{resolution} @{plot_w}px: '{label}' stays inside the plot"
                        );
                        if i > 0 {
                            let (prev, px, _) = &drawn[i - 1];
                            let gap = x - px;
                            assert!(
                                gap >= TIME_LABEL_MIN_SPACING - 1e-6
                                    && gap >= half + prev.chars().count() as f64 * CHAR_W / 2.,
                                "{resolution} @{plot_w}px: '{prev}' and '{label}' do not overlap"
                            );
                        }
                    }
                }
            }
        }
    }

    // axis-chrome.mjs: with the corner cell taken by host chrome the caption
    // moves into the time-axis row, and the tick labels stop short of it.
    #[test]
    fn labels_keep_clear_of_a_caption_in_the_row() {
        let bars = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 8, 0, 0), HOUR_MS, false);
        let mut fx = fixture(context(bars, "60", Some("Asia/Tokyo")), ViewOptions::default());
        fx.context.axis_corner_taken = true;
        let mut rec = recording(CHAR_W, 1.);
        let right = time_axis_label_right(&mut Canvas::new(&mut rec), &fx.view());
        // "UTC+9" (5 characters: "Asia/Tokyo" does not fit the cell) ends 7 px
        // left of the corner, with a 6 px gap before it.
        assert_eq!(right, 1002. - 7. - 5. * CHAR_W - 6., "the caption takes the end of the row");
        let p = paint_axis(&mut fx);
        assert!(!p.drawn.is_empty());
        for (label, x, _) in &p.drawn {
            assert!(x + label.chars().count() as f64 * CHAR_W / 2. <= right - 2., "'{label}' keeps clear of the caption");
        }
    }

    /// A backend that records the font of every measurement.
    struct Measuring {
        fonts: Vec<String>,
        char_width: f64,
    }

    impl Backend for Measuring {
        fn fill_rect(&mut self, _: CanvasRect, _: Rgba, _: Option<CanvasRect>) {}
        fn fill_path(&mut self, _: &Path, _: Rgba, _: Option<CanvasRect>) {}
        fn stroke_path(&mut self, _: &Path, _: &Stroke, _: Rgba, _: Option<CanvasRect>) {}
        fn fill_text(&mut self, _: &str, _: f64, _: f64, _: &Font, _: Rgba, _: Option<CanvasRect>) {}
        fn measure_text(&mut self, text: &str, font: &Font) -> f64 {
            self.fonts.push(format!("{} {}px", font.weight, font.size));
            text.chars().count() as f64 * self.char_width
        }
    }

    // time-axis.mjs: "Ticks are cached across pointer-only repaints and
    // recomputed when the zone changes".
    #[test]
    fn ticks_are_cached_until_the_view_or_the_zone_changes() {
        let bars = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 3, 0, 0), 15. * MIN, false);
        let n = bars.len() as f64;
        let mut fx = fixture(context(bars, "15", Some("Etc/UTC")), ViewOptions::default());
        let labels = |t: &[TimeAxisTick]| t.iter().map(|t| t.label.clone()).collect::<Vec<_>>();
        {
            let mut rec = recording(CHAR_W, 1.);
            let mut ctx = Canvas::new(&mut rec);
            let a = compute_time_axis_ticks(&mut ctx, &fx.view());
            assert!(
                Rc::ptr_eq(&compute_time_axis_ticks(&mut ctx, &fx.view()), &a),
                "an unchanged view reuses its ticks"
            );
            fx.context.set_timezone(Some("Asia/Tokyo".into()));
            let b = compute_time_axis_ticks(&mut ctx, &fx.view());
            assert!(!Rc::ptr_eq(&a, &b) && labels(&a) != labels(&b), "a new zone recomputes the labels");
        }

        // Labels are measured in the bold weight dates and months are drawn in,
        // so a bold label never crowds its neighbour.
        let mut measuring = Measuring { fonts: Vec::new(), char_width: CHAR_W };
        fx.context.visible_range = IndexRange { from: 1., to: n };
        compute_time_axis_ticks(&mut Canvas::new(&mut measuring), &fx.view());
        assert!(
            measuring.fonts.len() > 1 && measuring.fonts.iter().all(|f| f == "600 11px"),
            "labels are measured bold ({:?})",
            measuring.fonts.iter().collect::<HashSet<_>>()
        );

        // A web font that finishes loading (other glyph widths) re-measures the labels.
        fx.context.visible_range = IndexRange { from: 0., to: n };
        let mut same = Measuring { fonts: Vec::new(), char_width: CHAR_W };
        let before = compute_time_axis_ticks(&mut Canvas::new(&mut same), &fx.view());
        let again = compute_time_axis_ticks(&mut Canvas::new(&mut same), &fx.view());
        assert!(Rc::ptr_eq(&again, &before), "unchanged metrics reuse the ticks");
        let mut wider = Measuring { fonts: Vec::new(), char_width: CHAR_W * 1.2 };
        let after = compute_time_axis_ticks(&mut Canvas::new(&mut wider), &fx.view());
        assert!(!Rc::ptr_eq(&after, &before), "new glyph widths recompute the ticks");
    }

    // time-axis.mjs: "A replaced tickMarkFormatter relabels the axis even when
    // the view is unchanged".
    #[test]
    fn a_replaced_tick_mark_formatter_relabels() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 17, 0, 0), HOUR_MS, false);
        let n = bars.len() as f64;
        let mut fx = fixture(context(bars, "60", None), view_w(n * 40.));
        let with = |label: &'static str| CustomFormatters {
            tick_mark_formatter: Some(Rc::new(move |_, _| Ok(Some(label.to_string())))),
            ..CustomFormatters::default()
        };
        let mut rec = recording(CHAR_W, 1.);
        let mut ctx = Canvas::new(&mut rec);
        let a = with("A");
        assert!(
            compute_time_axis_ticks_with(&mut ctx, &fx.view(), &a).iter().all(|t| t.label == "A"),
            "first formatter"
        );
        let b = with("B");
        assert!(
            compute_time_axis_ticks_with(&mut ctx, &fx.view(), &b).iter().all(|t| t.label == "B"),
            "the new formatter is used without a view change"
        );
    }

    // time-axis.mjs: "custom_formatters.tickMarkFormatter / dateFormatter / timeFormatter".
    #[test]
    fn custom_formatters() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 17, 0, 0), HOUR_MS, false);
        let n = bars.len() as f64;
        let calls: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = calls.clone();
        let hour = |wall: f64| fields_from_wall(wall).hour;
        let custom = CustomFormatters {
            tick_mark_formatter: Some(Rc::new(move |wall, kind| {
                seen.borrow_mut().push(kind.to_string());
                Ok(Some(if kind == "Time" { format!("{}h", hour(wall)) } else { format!("<{kind}>") }))
            })),
            date_formatter: Some(Rc::new(|wall| {
                let f = fields_from_wall(wall);
                Ok(Some(format!("{}-{}-{}", f.year, f.month + 1., f.day)))
            })),
            time_formatter: Some(Rc::new(|wall| {
                let f = fields_from_wall(wall);
                Ok(Some(format!("{}:{:02}", f.hour, f.minute)))
            })),
        };
        let mut fx = fixture(context(bars.clone(), "60", Some("America/New_York")), view_w(n * 40.));
        let p = paint_axis_with(&mut fx, &custom);
        let labels = p.labels();
        let hourly = |l: &str| l.strip_suffix('h').is_some_and(is_digits);
        assert!(
            labels.iter().any(|l| hourly(l)) && labels.iter().any(|l| l == "<DayOfMonth>"),
            "tickMarkFormatter labels the axis ({labels:?})"
        );
        let kinds = ["Year", "Month", "DayOfMonth", "Time", "TimeWithSeconds"];
        assert!(
            !calls.borrow().is_empty() && calls.borrow().iter().all(|kind| kinds.contains(&kind.as_str())),
            "with TradingView tick-mark types"
        );
        let ny = get_time_zone("America/New_York").unwrap();
        let hour_ticks: Vec<&TimeAxisTick> = p.ticks.iter().filter(|t| hourly(&t.label)).collect();
        assert!(
            !hour_ticks.is_empty() && hour_ticks.iter().all(|t| format!("{}h", ny.wall_parts(t.time).hour) == t.label),
            "and the local time in the date's UTC fields"
        );
        assert_eq!(
            format_crosshair_time_label_with(&fx.context, utc(2024, 0, 15, 12, 0), &custom),
            "2024-1-15 7:00",
            "dateFormatter + timeFormatter build the crosshair label"
        );

        // None asks for the default label, silently.
        let partial = CustomFormatters {
            tick_mark_formatter: Some(Rc::new(|wall, kind| {
                Ok((kind != "Time").then(|| format!("D{}", fields_from_wall(wall).day)))
            })),
            time_formatter: Some(Rc::new(|_| Ok(None))),
            ..CustomFormatters::default()
        };
        let ((), warnings) = console::capture(|| {
            let mut fx = fixture(context(bars.clone(), "60", Some("America/New_York")), view_w(n * 40.));
            let labels = paint_axis_with(&mut fx, &partial).labels();
            assert!(
                labels.iter().any(|l| l == "D16") && labels.iter().any(|l| l.len() == 5 && l.ends_with(":00")),
                "None keeps the default label ({labels:?})"
            );
            assert_eq!(
                format_crosshair_time_label_with(&fx.context, utc(2024, 0, 15, 12, 0), &partial),
                "15 Jan '24 07:00"
            );
        });
        assert!(warnings.is_empty(), "{warnings:?}");

        let broken = CustomFormatters {
            tick_mark_formatter: Some(Rc::new(|_, _| Err("tick boom".to_string()))),
            date_formatter: Some(Rc::new(|_| Err("boom".to_string()))),
            ..CustomFormatters::default()
        };
        let ((), warnings) = console::capture(|| {
            let mut fx = fixture(context(bars.clone(), "60", None), view_w(n * 40.));
            let drawn = paint_axis_with(&mut fx, &broken).labels();
            assert!(!drawn.is_empty(), "a failing tickMarkFormatter falls back to the default label");
            assert_eq!(
                format_crosshair_time_label_with(&fx.context, utc(2024, 0, 15, 12, 0), &broken),
                "15 Jan '24 12:00",
                "a throwing dateFormatter falls back"
            );
            format_crosshair_time_label_with(&fx.context, utc(2024, 0, 15, 13, 0), &broken);
        });
        assert!(
            warnings.iter().any(|w| w.contains("tickMarkFormatter threw (tick boom)"))
                && warnings.iter().any(|w| w.contains("dateFormatter threw (boom)")),
            "each problem warns ({warnings:?})"
        );
        assert_eq!(warnings.len(), 2, "once");
    }

    // time-axis.mjs: "Price axis".
    #[test]
    fn price_ticks_paint_their_own_labels() {
        let bars = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 2, 0, 0), HOUR_MS, false);
        let mut fx = fixture(context(bars, "1", None), ViewOptions::default());
        let ticks = [
            PriceAxisTickObject { value: Some(100.), label: Some("100.000".into()), ..Default::default() },
            PriceAxisTickObject { price: Some(150.), label: Some("150.000".into()), ..Default::default() },
            PriceAxisTickObject { value: Some(50.), ..Default::default() },
        ];
        let rec = record(CHAR_W, 1., |ctx| draw_price_axis(ctx, &mut fx.view(), &ticks));
        let texts = rec.texts();
        assert!(
            texts.contains(&"100.000") && texts.contains(&"150.000"),
            "tick labels are painted as given ({texts:?})"
        );
        assert!(texts.iter().any(|t| t.starts_with("50")), "bare numbers are still formatted ({texts:?})");
        // Right-aligned 7 px from the canvas edge.
        let Some(Op::Text { x, text, .. }) = rec.ops.iter().find(|op| matches!(op, Op::Text { .. })) else {
            panic!("no text");
        };
        assert_eq!(x + text.chars().count() as f64 * CHAR_W, 1002. + 60. - 7.);
        assert!(price_tick_value(&PriceAxisTickObject::default()).is_nan());
        assert_eq!(price_tick_value(&42.), 42.);
    }

    #[test]
    fn the_price_axis_fits_its_widest_label() {
        let bars = series(utc(2024, 0, 1, 0, 0), utc(2024, 0, 2, 0, 0), HOUR_MS, false);
        let mut rec = recording(6., 1.);
        let mut ctx = Canvas::new(&mut rec);
        let mut fx = fixture(context(bars.clone(), "1", None), ViewOptions::default());
        let narrow = adjust_price_axis_width(&mut ctx, &fx.view(), &[100., 150.]);
        assert_eq!(narrow, PRICE_AXIS_W_MIN, "short labels keep the minimum width");
        let mut wide = fixture(context(bars, "1", None), ViewOptions { price_max: 1e9, ..ViewOptions::default() });
        let view = wide.view();
        let w = adjust_price_axis_width(&mut ctx, &view, &[1e9]);
        let label = format_axis_price(&view.scale, 1e9, 100.);
        assert!(w > narrow && w <= PRICE_AXIS_W_MAX, "a long label widens the axis ({w}, {label})");
        assert_eq!(w, js_round((label.chars().count() as f64 * 6. + 16.).min(PRICE_AXIS_W_MAX)));
    }
}
