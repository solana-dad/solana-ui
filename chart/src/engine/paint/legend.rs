//! Port of raze-charts `src/engine/paint/legend.ts`.
//!
//! Financial legend. Every frame builds one [`LegendModel`]: the title row
//! (symbol, interval, exchange, market status), the OHLC and change of the
//! bar under the crosshair, volume, and one row per study with every plot
//! value in its colour.
//!
//! The TypeScript rendered the model as DOM (`attachLegendView`, the legend's
//! buttons) and painted it on the canvas only for headless renderers and
//! screenshots. Here the legend is always painted ([`draw_legend`], as
//! `paintLegendModel` did), clipped to the plot; the model carries each
//! painted row's rectangle and its study id, so the host places its own
//! controls (hide, settings, remove a study) over the rows. The DOM view
//! registry (`attachLegendView`) and `composeLegendSnapshot` are not ported.
//!
//! On a Heikin-Ashi chart the OHLC readout shows the transformed bar that is
//! plotted under the crosshair, like TradingView.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::core::context::{ChartContext, OverrideValue};
use crate::core::theme::with_alpha;
use crate::engine::paint::view::{FinanceView, Rect, ScreenPoint};
use crate::engine::plot_scale::index_for_x;
use crate::studies::label::study_instance_label;
use crate::studies::study_store::StudyInstance;
use crate::studies::types::StudyPane;
use crate::types::{LibrarySymbolInfo, VolumeMode};
use crate::util::format::{format_volume, js_round, js_to_fixed};
use crate::util::resolution::resolution_label;
use crate::util::time::zone::get_time_zone;

// ── Model ───────────────────────────────────────────────────────────────────

/// One labelled value: an OHLC field, volume, or one study plot.
#[derive(Debug, Clone, PartialEq)]
pub struct LegendValue {
    /// Short visible label ("O") or plot title ("Upper"); may be empty.
    pub title: String,
    pub text: String,
    pub color: String,
}

/// Whether the symbol's regular session is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarketStatus {
    Open,
    Closed,
}

impl MarketStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MarketStatus::Open => "open",
            MarketStatus::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegendTitle {
    pub symbol: String,
    pub interval: String,
    pub exchange: Option<String>,
    pub description: Option<String>,
    /// `None` when the session is unknown or unparsable.
    pub status: Option<MarketStatus>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegendSeries {
    /// O, H, L, C (only C below LEGEND_NARROW_WIDTH).
    pub values: Vec<LegendValue>,
    /// "+18 (+0.26%)", or `None` when the change is hidden or undefined.
    pub change: Option<String>,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegendStudy {
    /// The study's id in the study store (what the host's row controls act on).
    pub id: String,
    /// "EMA 9", "BB 20 2"; always set, so it can name the row's controls.
    pub label: String,
    /// Whether the label is painted (`showStudyTitles`).
    pub show_label: bool,
    pub values: Vec<LegendValue>,
    pub removable: bool,
    /// The row's rectangle in CSS px: its line of the legend, from the
    /// legend's left edge to the end of what it paints (the whole legend
    /// width until [`paint_legend_model`] measures it). `None` when the row
    /// does not fit and is counted in the "+N" row instead.
    pub rect: Option<Rect>,
}

/// The "+N" row that counts the studies that do not fit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegendMore {
    pub count: usize,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegendTheme {
    pub text: String,
    /// Row backdrop colour, or "" for none.
    pub background: String,
    pub font: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegendModel {
    pub title: Option<LegendTitle>,
    pub series: Option<LegendSeries>,
    pub volume: Option<LegendValue>,
    pub studies: Vec<LegendStudy>,
    /// The plot is narrower than LEGEND_NARROW_WIDTH: O/H/L and the description are dropped.
    pub narrow: bool,
    pub theme: LegendTheme,
    /// The first line's rectangle (title, OHLC and change), when it shows anything.
    pub main_rect: Option<Rect>,
    /// The volume line's rectangle.
    pub volume_rect: Option<Rect>,
    /// The "+N" row, when some studies do not fit.
    pub more: Option<LegendMore>,
}

/// Where the legend sits this frame. Coordinates are CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegendFrame<'m> {
    /// `None` hides the legend (feature disabled, `showLegend: false`).
    pub model: Option<&'m LegendModel>,
    pub left: f64,
    pub top: f64,
    /// Maximum width: glyphs never reach the price axis.
    pub width: f64,
    /// Height of the main price pane.
    pub height: f64,
    /// Mouse crosshair position, for hover affordances; `None` when inactive.
    pub pointer: Option<ScreenPoint>,
}

/// Plot width below which the legend drops O/H/L and the symbol description.
pub const LEGEND_NARROW_WIDTH: f64 = 420.;
/// Share of the price pane the legend may cover before study rows collapse into "+N".
pub const LEGEND_MAX_HEIGHT_FRACTION: f64 = 0.75;
/// Plot width below which the exchange is dropped too.
const LEGEND_TINY_WIDTH: f64 = 300.;
const INSET_X: f64 = 8.;
const INSET_Y: f64 = 6.;

// ── Options (TradingView `paneProperties.legendProperties.*` overrides) ─────

/// A `paneProperties.legendProperties.<key>` override; every flag defaults to on.
fn legend_flag(context: &ChartContext, key: &str) -> bool {
    let value = context.override_value(&format!("paneProperties.legendProperties.{key}"));
    !matches!(value, Some(OverrideValue::Bool(false)))
}

/// `Number(value)` of an override.
fn override_number(value: &OverrideValue) -> f64 {
    match value {
        OverrideValue::Number(n) => *n,
        OverrideValue::Bool(b) => f64::from(u8::from(*b)),
        OverrideValue::Text(s) => crate::studies::js::parse_number(s),
    }
}

// ── Market status ───────────────────────────────────────────────────────────

/// Weekday (0 = Sunday) and minute of day at `now_ms` in `time_zone`, or
/// `None` for an unknown zone.
fn wall_clock(time_zone: &str, now_ms: f64) -> Option<(u32, f64)> {
    let zone = get_time_zone(time_zone).ok()?;
    let parts = zone.wall_parts(now_ms);
    if !parts.weekday.is_finite() {
        return None;
    }
    Some((parts.weekday as u32, (parts.hour % 24.) * 60. + parts.minute))
}

/// One `HHMM-HHMM[:days]` part of a session string
/// (`/^(\d{2})(\d{2})-(\d{2})(\d{2})(?::([1-7]+))?$/`): start and end
/// minutes of day, and the days if listed.
fn session_part(part: &str) -> Option<(f64, f64, Option<&str>)> {
    let (range, days) = match part.split_once(':') {
        Some((range, days)) => (range, Some(days)),
        None => (part, None),
    };
    if let Some(days) = days {
        if days.is_empty() || !days.bytes().all(|b| (b'1'..=b'7').contains(&b)) {
            return None;
        }
    }
    let bytes = range.as_bytes();
    if bytes.len() != 9 || bytes[4] != b'-' {
        return None;
    }
    let digits = |from: usize| -> Option<f64> {
        let s = &range[from..from + 2];
        s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<f64>().ok()).flatten()
    };
    let start = digits(0)? * 60. + digits(2)?;
    let end = digits(5)? * 60. + digits(7)?;
    Some((start, end, days))
}

/// Whether the symbol's regular session is open at `now_ms`, from a
/// TradingView session string ("24x7", "0930-1600", "1700-1600:23456",
/// "0930-1200,1300-1600"). Days are 1 = Sunday ... 7 = Saturday and default
/// to Monday-Friday; a session whose end is not after its start opens the day
/// before. Returns `None` when the session or timezone cannot be interpreted.
pub fn market_status(info: Option<&LibrarySymbolInfo>, now_ms: f64) -> Option<MarketStatus> {
    let info = info?;
    let session = info.session.trim();
    if session.is_empty() {
        return None;
    }
    if session.eq_ignore_ascii_case("24x7") {
        return Some(MarketStatus::Open);
    }
    let zone = if info.timezone.is_empty() { "Etc/UTC" } else { info.timezone.as_str() };
    let (weekday, minute) = wall_clock(zone, now_ms)?;
    let today = char::from(b'1' + weekday as u8);
    let tomorrow = char::from(b'1' + ((weekday + 1) % 7) as u8);
    let mut parsed = false;
    for part in session.split(['|', ',']) {
        let Some((start, end, days)) = session_part(part.trim()) else {
            continue;
        };
        parsed = true;
        let days = days.unwrap_or("23456");
        if start < end {
            if days.contains(today) && minute >= start && minute < end {
                return Some(MarketStatus::Open);
            }
        } else if start == end {
            if days.contains(today) {
                return Some(MarketStatus::Open);
            }
        } else if (minute >= start && days.contains(tomorrow)) || (minute < end && days.contains(today)) {
            return Some(MarketStatus::Open);
        }
    }
    if parsed {
        Some(MarketStatus::Closed)
    } else {
        None
    }
}

thread_local! {
    /// Last status per chart (by the context's address), keyed by session,
    /// zone and minute.
    static STATUS_CACHE: RefCell<HashMap<usize, (String, Option<MarketStatus>)>> = RefCell::new(HashMap::new());
}

fn cached_market_status(context: &ChartContext) -> Option<MarketStatus> {
    let info = context.symbol_info.as_ref()?;
    let now = context.now();
    let key = format!("{}|{}|{}", info.session, info.timezone, (now / 60_000.).floor());
    let address = context as *const ChartContext as usize;
    STATUS_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((cached_key, status)) = cache.get(&address) {
            if *cached_key == key {
                return *status;
            }
        }
        let status = market_status(Some(info), now);
        cache.insert(address, (key, status));
        status
    })
}

// ── Model builder ───────────────────────────────────────────────────────────

/// Strip the alpha channel so translucent band colours stay legible as text.
pub fn opaque_color(color: &str) -> String {
    let value = color.trim();
    // `#rgba` / `#rrggbbaa`.
    if let Some(hex) = value.strip_prefix('#') {
        if (hex.len() == 4 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{}", &hex[..hex.len() / 4 * 3]);
        }
    }
    // `rgb(r,g,b[,a])` / `rgba(…)`, whitespace ignored.
    let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    let prefix = if lower.starts_with("rgba(") {
        5
    } else if lower.starts_with("rgb(") {
        4
    } else {
        0
    };
    if prefix > 0 && compact.ends_with(')') {
        let inner = &compact[prefix..compact.len() - 1];
        let mut parts = inner.splitn(3, ',');
        if let (Some(r), Some(g), Some(rest)) = (parts.next(), parts.next(), parts.next()) {
            let (b, alpha) = match rest.split_once(',') {
                Some((b, alpha)) => (b, Some(alpha)),
                None => (rest, None),
            };
            let ok = !r.is_empty()
                && !g.is_empty()
                && !b.is_empty()
                && !b.contains(')')
                && alpha.is_none_or(|a| !a.contains(')'));
            if ok {
                return format!("rgb({r},{g},{b})");
            }
        }
    }
    value.to_string()
}

/// The bar index the legend describes: under the crosshair, else the last bar.
fn legend_index(v: &FinanceView<'_>, count: usize) -> usize {
    if !v.crosshair.active {
        return count - 1;
    }
    js_round(index_for_x(&v.scale, v.crosshair.x)).clamp(0., (count - 1) as f64) as usize
}

fn study_value_text(study: &StudyInstance, value: f64, format_price: &dyn Fn(f64) -> String) -> String {
    if let Some(format) = &study.def.format_value {
        return format(value);
    }
    if study.def.pane == StudyPane::Pane {
        js_to_fixed(value, 1)
    } else {
        format_price(value)
    }
}

fn study_values(study: &StudyInstance, index: usize, format_price: &dyn Fn(f64) -> String) -> Vec<LegendValue> {
    // The TypeScript also read plot metadata (`title`, `inLegend: false`) off
    // `def.plots`; a study definition never carries it (a v2 indicator's
    // plots live on `def.indicator`), so each series' own name is the title.
    study
        .series
        .iter()
        .map(|series| {
            let raw = series.values.get(index).copied().flatten().filter(|v| v.is_finite());
            let color = match series.color.as_deref() {
                Some(c) if !c.is_empty() => c,
                _ => study.color.as_str(),
            };
            LegendValue {
                title: series.name.clone().unwrap_or_default(),
                text: raw.map_or_else(|| "∅".to_string(), |value| study_value_text(study, value, format_price)),
                color: opaque_color(color),
            }
        })
        .collect()
}

fn legend_title(context: &ChartContext, plot_w: f64) -> LegendTitle {
    let info = context.symbol_info.as_ref();
    let symbol = info.map(|i| i.name.as_str()).filter(|n| !n.is_empty()).unwrap_or(&context.symbol).to_string();
    let description = info.and_then(|i| i.description.as_deref()).map(str::trim).filter(|d| !d.is_empty());
    LegendTitle {
        interval: resolution_label(&context.resolution),
        exchange: if plot_w < LEGEND_TINY_WIDTH {
            None
        } else {
            info.map(|i| i.exchange.clone()).filter(|e| !e.is_empty())
        },
        description: match description {
            Some(d) if plot_w >= LEGEND_NARROW_WIDTH && d.to_lowercase() != symbol.to_lowercase() => {
                Some(d.to_string())
            }
            _ => None,
        },
        status: cached_market_status(context),
        symbol,
    }
}

/// Build the legend model for this frame, or `None` when the legend is off.
/// Each row's rectangle spans the legend's width; painting narrows it to what
/// the row shows.
pub fn build_legend_model(v: &FinanceView<'_>) -> Option<LegendModel> {
    let context = v.context;
    if !context.features.contains("legend_widget") || !legend_flag(context, "showLegend") {
        return None;
    }
    let flag = |key: &str| legend_flag(context, key);
    let disabled = &context.options.disabled_features;
    let removable = !disabled.iter().any(|f| f == "edit_buttons_in_legend" || f == "delete_button_in_legend");
    let transparency =
        context.override_value("paneProperties.legendProperties.backgroundTransparency").map_or(50., override_number);

    let theme = &context.theme;
    let narrow = v.scale.plot_w < LEGEND_NARROW_WIDTH;
    let real = &context.bars;
    // series_bars is the plotted series (Heikin-Ashi when that style is active).
    let plotted = if v.series_bars.len() == real.len() { v.series_bars } else { real.as_slice() };
    let index = if real.is_empty() { None } else { Some(legend_index(v, real.len())) };
    let bar = index.and_then(|i| plotted.get(i));
    let pricescale = context.symbol_info.as_ref().map_or(100., |i| i.pricescale);
    let format_price = |value: f64| context.format_price.format(value, pricescale);

    let mut series = None;
    let mut volume = None;
    if let (Some(bar), Some(index)) = (bar, index) {
        let color = if bar.close >= bar.open { &theme.candle_up } else { &theme.candle_down };
        let value = |title: &str, price: f64| LegendValue {
            title: title.into(),
            text: format_price(price),
            color: color.clone(),
        };
        let mut values = Vec::new();
        if flag("showSeriesOHLC") {
            if !narrow {
                values.push(value("O", bar.open));
                values.push(value("H", bar.high));
                values.push(value("L", bar.low));
            }
            values.push(value("C", bar.close));
        }
        let mut change = None;
        if flag("showBarChange") && bar.open > 0. {
            let abs = bar.close - bar.open;
            let sign = if abs >= 0. { "+" } else { "-" };
            change = Some(format!(
                "{sign}{} ({sign}{}%)",
                format_price(abs.abs()),
                js_to_fixed(((abs / bar.open) * 100.).abs(), 2)
            ));
        }
        if !values.is_empty() || change.is_some() {
            series = Some(LegendSeries { values, change, color: color.clone() });
        }
        let volume_value = real.get(index).and_then(|b| b.volume);
        if let Some(volume_value) = volume_value {
            if flag("showVolume")
                && context.volume_mode != VolumeMode::Hidden
                && volume_value != 0.
                && volume_value.is_finite()
            {
                volume =
                    Some(LegendValue { title: "Vol".into(), text: format_volume(volume_value), color: color.clone() });
            }
        }
    }

    let studies = v
        .studies
        .list()
        .iter()
        .map(|study| LegendStudy {
            id: study.id.clone(),
            label: study_instance_label(study.into(), flag("showStudyArguments")),
            show_label: flag("showStudyTitles"),
            values: match index {
                Some(index) if flag("showStudyValues") => study_values(study, index, &format_price),
                _ => Vec::new(),
            },
            removable: removable && !study.lock,
            rect: None,
        })
        .collect();

    let mut model = LegendModel {
        title: if flag("showSeriesTitle") { Some(legend_title(context, v.scale.plot_w)) } else { None },
        series,
        volume,
        studies,
        narrow,
        theme: LegendTheme {
            text: theme.scale_text.clone(),
            // TradingView default: a backdrop at 50% transparency.
            background: if flag("showBackground") && transparency < 100. {
                let transparency = if transparency.is_nan() { 0. } else { transparency };
                with_alpha(&theme.pane_background, 1. - transparency.max(0.) / 100.)
            } else {
                String::new()
            },
            font: context.font_family.clone(),
        },
        main_rect: None,
        volume_rect: None,
        more: None,
    };
    layout_rows(&mut model, &legend_frame(v, None));
    Some(model)
}

/// Legend placement for this frame (inside the main price pane).
pub fn legend_frame<'m>(v: &FinanceView<'_>, model: Option<&'m LegendModel>) -> LegendFrame<'m> {
    let s = &v.scale;
    LegendFrame {
        model,
        left: s.plot_l + INSET_X,
        top: s.plot_t + INSET_Y,
        width: (s.plot_w - INSET_X * 2.).max(0.),
        height: (s.plot_h - INSET_Y).max(0.),
        pointer: if v.crosshair.active { Some(ScreenPoint { x: v.crosshair.x, y: v.crosshair.y }) } else { None },
    }
}

/// Legend mark of the finance scene: build this frame's model and paint it.
/// Returns the painted model, its rows' rectangles measured, for the host's
/// row controls; `None` when the legend is off.
pub fn draw_legend(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) -> Option<LegendModel> {
    let mut model = build_legend_model(v)?;
    paint_legend_model(ctx, v, &mut model);
    Some(model)
}

// ── Canvas painter ──────────────────────────────────────────────────────────

const LINE_H: f64 = 16.;

/// Most lines the legend may use: LEGEND_MAX_HEIGHT_FRACTION of the frame, at least two.
fn max_lines(frame: &LegendFrame<'_>) -> usize {
    ((frame.height * LEGEND_MAX_HEIGHT_FRACTION) / LINE_H).floor().max(2.) as usize
}

/// The rectangle of line `line` (1-based), across the whole legend width.
fn line_rect(frame: &LegendFrame<'_>, line: usize) -> Rect {
    Rect { x: frame.left, y: frame.top + (line - 1) as f64 * LINE_H, w: frame.width, h: LINE_H }
}

/// How many study rows fit below the first `lines` lines; the rest are "+N".
fn fitting_studies(count: usize, lines: usize, max: usize) -> usize {
    if count + lines <= max {
        count
    } else {
        max.saturating_sub(lines + 1)
    }
}

/// Give every row its line's rectangle (the lines [`paint_legend_model`]
/// paints): the first line, volume, each study that fits, then "+N".
fn layout_rows(model: &mut LegendModel, frame: &LegendFrame<'_>) {
    let mut lines = 1;
    model.main_rect = (model.title.is_some() || model.series.is_some()).then(|| line_rect(frame, 1));
    model.volume_rect = None;
    if model.volume.is_some() {
        lines += 1;
        model.volume_rect = Some(line_rect(frame, lines));
    }
    let fit = fitting_studies(model.studies.len(), lines, max_lines(frame));
    for (i, study) in model.studies.iter_mut().enumerate() {
        study.rect = if i < fit {
            lines += 1;
            Some(line_rect(frame, lines))
        } else {
            None
        };
    }
    model.more = (fit < model.studies.len()).then(|| {
        lines += 1;
        LegendMore { count: model.studies.len() - fit, rect: line_rect(frame, lines) }
    });
}

/// Paint a legend model on a canvas: title and OHLC on the first line, then
/// volume and one line per study, clipped to the plot so no glyph reaches the
/// price axis. Studies that do not fit are summarised as "+N". Each row's
/// rectangle is set to its line, as wide as what the row painted.
pub fn paint_legend_model(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, model: &mut LegendModel) {
    let frame = legend_frame(v, None);
    layout_rows(model, &frame);
    let right = frame.left + frame.width;
    let max = max_lines(&frame);
    ctx.save();
    ctx.begin_path();
    ctx.rect(frame.left - 2., frame.top, frame.width + 2., frame.height);
    ctx.clip();
    ctx.set_text_align(TextAlign::Left);
    ctx.set_text_baseline(TextBaseline::Alphabetic);
    ctx.set_font(&format!("12px {}", model.theme.font));

    /// The pen: where the next text goes, and where the current row's text ends.
    struct Pen {
        x: f64,
        y: f64,
        end: f64,
    }
    let mut pen = Pen { x: frame.left, y: frame.top + 13., end: frame.left };
    let text = |ctx: &mut Canvas<'_>, pen: &mut Pen, value: &str, color: &str, gap: f64| {
        if value.is_empty() || pen.x >= right {
            return;
        }
        ctx.set_fill_style(color);
        ctx.fill_text(value, pen.x, pen.y);
        let width = ctx.measure_text(value).width;
        pen.end = (pen.x + width).min(right);
        pen.x += width + gap;
    };
    let values = |ctx: &mut Canvas<'_>, pen: &mut Pen, items: &[LegendValue], text_color: &str| {
        for item in items {
            text(ctx, pen, &item.title, text_color, 3.);
            text(ctx, pen, &item.text, &item.color, 9.);
        }
    };
    // The painted part of the current row.
    let painted = |pen: &Pen, rect: Rect| Rect { w: pen.end - rect.x, ..rect };
    let newline = |pen: &mut Pen| {
        pen.x = frame.left;
        pen.end = frame.left;
        pen.y += LINE_H;
    };

    let theme_text = model.theme.text.clone();
    if let Some(title) = &model.title {
        let parts: Vec<&str> = [Some(title.symbol.as_str()), Some(title.interval.as_str()), title.exchange.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect();
        text(ctx, &mut pen, &parts.join(" · "), &theme_text, 12.);
    }
    if let Some(series) = &model.series {
        values(ctx, &mut pen, &series.values, &theme_text);
        if let Some(change) = &series.change {
            text(ctx, &mut pen, change, &series.color, 12.);
        }
    }
    if let Some(rect) = model.main_rect {
        model.main_rect = Some(painted(&pen, rect));
    }
    let mut lines = 1;
    if let Some(volume) = &model.volume {
        newline(&mut pen);
        lines += 1;
        values(ctx, &mut pen, std::slice::from_ref(volume), &theme_text);
        model.volume_rect = model.volume_rect.map(|rect| painted(&pen, rect));
    }
    let count = model.studies.len();
    let fit = fitting_studies(count, lines, max);
    for study in model.studies.iter_mut().take(fit) {
        newline(&mut pen);
        if study.show_label {
            text(ctx, &mut pen, &study.label, &theme_text, 6.);
        }
        for value in &study.values {
            text(ctx, &mut pen, &value.text, &value.color, 8.);
        }
        study.rect = study.rect.map(|rect| painted(&pen, rect));
    }
    if fit < count {
        newline(&mut pen);
        text(ctx, &mut pen, &format!("+{}", count - fit), &theme_text, 0.);
        if let Some(more) = &mut model.more {
            more.rect = painted(&pen, more.rect);
        }
    }
    ctx.restore();
}

/// Paint the legend into an export the whole scene was just repainted into
/// (`ChartRenderer.snapshot()`). The TypeScript painted it only while a DOM
/// legend replaced the canvas one; here the scene always paints the legend,
/// so the export already carries it and there is nothing to add.
pub fn paint_legend_for_export(_ctx: &mut Canvas<'_>, _v: &FinanceView<'_>) {}

#[cfg(test)]
mod tests {
    //! The model, market-status and canvas cases of the upstream
    //! `tests/legend.mjs` (its DOM legend is the host's).

    use std::rc::Rc;

    use super::*;
    use crate::canvas::Canvas;
    use crate::core::context::{ChartOptions, IndexRange};
    use crate::engine::paint::chrome::fixture::{context, Em, World};
    use crate::engine::paint::view::Crosshair;
    use crate::engine::plot_scale::x_for_index;
    use crate::studies::registry::{builtin_studies, StudyRegistry};
    use crate::studies::study_store::{StudySpec, StudyStore};
    use crate::studies::types::{StudyComputeResult, StudyDefinition};
    use crate::types::Bar;
    use crate::util::heikin_ashi::heikin_ashi;
    use crate::util::time::zone::wall_from_fields;

    /// `Date.parse(iso)` of a UTC date and time.
    fn utc(y: f64, m: f64, d: f64, h: f64, min: f64) -> f64 {
        wall_from_fields(y, m - 1., d, h, min, 0., 0.)
    }

    fn info(session: &str, timezone: &str) -> LibrarySymbolInfo {
        LibrarySymbolInfo { session: session.into(), timezone: timezone.into(), ..LibrarySymbolInfo::default() }
    }

    #[test]
    fn market_status_reads_the_session() {
        let open = Some(MarketStatus::Open);
        let closed = Some(MarketStatus::Closed);
        assert_eq!(market_status(Some(&info("24x7", "Etc/UTC")), 0.), open, "24x7 is always open");
        let equities = info("0930-1600", "America/New_York");
        assert_eq!(
            market_status(Some(&equities), utc(2024., 1., 16., 15., 0.)),
            open,
            "a weekday at 10:00 New York is inside 0930-1600"
        );
        assert_eq!(
            market_status(Some(&equities), utc(2024., 1., 16., 21., 30.)),
            closed,
            "16:30 New York is after the close"
        );
        assert_eq!(
            market_status(Some(&equities), utc(2024., 1., 20., 15., 0.)),
            closed,
            "the default session days exclude Saturday"
        );
        let futures = info("1700-1600:23456", "America/Chicago");
        assert_eq!(
            market_status(Some(&futures), utc(2024., 1., 15., 0., 0.)),
            open,
            "an overnight session opens the evening before its trading day"
        );
        assert_eq!(
            market_status(Some(&futures), utc(2024., 1., 19., 22., 30.)),
            closed,
            "the overnight session is closed between 16:00 and 17:00"
        );
        assert_eq!(
            market_status(Some(&info("0930-1200,1300-1600:23456", "America/New_York")), utc(2024., 1., 16., 17., 30.)),
            closed,
            "a lunch break between sessions is closed"
        );
        assert_eq!(market_status(Some(&info("whenever", "Etc/UTC")), 0.), None, "an unparsable session has no status");
        assert_eq!(market_status(Some(&info("0930-1600", "Not/AZone")), 0.), None, "an unknown timezone has no status");
        assert_eq!(market_status(None, 0.), None, "no symbol info, no status");
    }

    #[test]
    fn opaque_colours() {
        assert_eq!(opaque_color("#2962ff66"), "#2962ff", "8-digit hex loses its alpha for legible text");
        assert_eq!(opaque_color("#f00a"), "#f00", "4-digit hex loses its alpha");
        assert_eq!(opaque_color("rgba(41, 98, 255, 0.4)"), "rgb(41,98,255)", "rgba loses its alpha");
        assert_eq!(opaque_color("#2962ff"), "#2962ff", "opaque colours are unchanged");
    }

    // ── Model ───────────────────────────────────────────────────────────────

    fn bars() -> Vec<Bar> {
        (0..80)
            .map(|i| {
                let f = i as f64;
                let open = 100. + (f / 5.).sin() * 10.;
                let close = open + (f / 3.).cos() * 3.;
                Bar {
                    time: 1_700_000_000_000. + f * 60_000.,
                    open,
                    high: open.max(close) + 2.,
                    low: open.min(close) - 2.,
                    close,
                    volume: Some(1000. + f * 10.),
                }
            })
            .collect()
    }

    /// A v1 study whose compute ignores its inputs.
    fn hl2() -> StudyDefinition {
        let mut def = StudyDefinition::new("HL2", StudyPane::Overlay, |bars, _, _| {
            Ok(StudyComputeResult::Values(bars.iter().map(|b| Some((b.high + b.low) / 2.)).collect()))
        });
        def.defaults.insert("length", 1.into());
        def.defaults.insert("color", "#8ecae6".into());
        def.ignores_inputs = true;
        def
    }

    /// The upstream `makeChart` and `makeView` in one: a MOCK chart with the
    /// fixture's 80 bars on a `plot_w` × `plot_h` plot.
    fn chart(options: ChartOptions, specs: &[StudySpec], plot_w: f64, plot_h: f64) -> World {
        let mut c = context(options, "1", 1_700_000_000_000.);
        c.features = crate::core::context::build_feature_set(&c.options, &Default::default());
        c.symbol = "MOCK".into();
        c.symbol_info = Some(LibrarySymbolInfo {
            name: "MOCK".into(),
            ticker: Some("MOCK".into()),
            description: Some("Mock Industries".into()),
            session: "24x7".into(),
            timezone: "Etc/UTC".into(),
            exchange: "Mock".into(),
            minmov: 1.,
            pricescale: 100.,
            ..LibrarySymbolInfo::default()
        });
        c.bars = bars();
        c.visible_range = IndexRange { from: 0., to: 79. };
        let mut world = World::new(c, plot_w, plot_h, 80., 120.);
        world.scale.pct_base = 1.;
        let mut defs = builtin_studies();
        defs.push(Rc::new(hl2()));
        world.studies = StudyStore::with_registry(&world.context, StudyRegistry::new(defs));
        for spec in specs {
            world.studies.add(&mut world.context, None, spec.clone()).expect("valid inputs").expect("a study");
        }
        world
    }

    fn spec(name: &str, length: Option<f64>) -> StudySpec {
        StudySpec { length, ..StudySpec::named(name) }
    }

    fn five() -> Vec<StudySpec> {
        vec![
            spec("EMA", Some(9.)),
            spec("VWAP", None),
            spec("HL2", None),
            spec("MACD", Some(26.)),
            spec("Bollinger Bands", Some(20.)),
        ]
    }

    fn crosshair_at(world: &mut World, index: f64) {
        world.crosshair = Crosshair { x: x_for_index(&world.scale, index), y: 30., active: true };
    }

    fn model(world: &mut World) -> LegendModel {
        build_legend_model(&world.view()).expect("a legend")
    }

    #[test]
    fn the_model_reads_the_chart() {
        let mut world = chart(ChartOptions::default(), &five(), 900., 400.);
        let format = |w: &World, price: f64| w.context.format_price.format(price, 100.);
        let m = model(&mut world);
        let labels: Vec<&str> = m.studies.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["EMA 9", "VWAP", "HL2", "MACD 12 26 9", "BB 20 2"],
            "legend rows read EMA 9, VWAP, HL2, MACD 12 26 9 and BB 20 2"
        );
        let title = m.title.as_ref().unwrap();
        assert_eq!(title.symbol, "MOCK", "title row shows the symbol");
        assert_eq!(title.interval, "1m", "title row shows the interval");
        assert_eq!(title.exchange.as_deref(), Some("Mock"), "title row shows the exchange");
        assert_eq!(title.description.as_deref(), Some("Mock Industries"), "a wide plot shows the description");
        assert_eq!(title.status, Some(MarketStatus::Open), "title row shows the market status");
        let series = m.series.as_ref().unwrap();
        let titles: Vec<&str> = series.values.iter().map(|v| v.title.as_str()).collect();
        assert_eq!(titles, vec!["O", "H", "L", "C"], "a wide plot shows O, H, L and C");
        let last = *world.context.bars.last().unwrap();
        assert_eq!(
            series.values[3].text,
            format(&world, last.close),
            "without a crosshair the legend shows the last bar"
        );
        let bb = m.studies.iter().find(|s| s.label == "BB 20 2").unwrap();
        let macd = m.studies.iter().find(|s| s.label == "MACD 12 26 9").unwrap();
        assert_eq!(bb.values.len(), 3, "the BB row shows basis, upper and lower");
        assert_eq!(macd.values.len(), 3, "the MACD row shows MACD, signal and histogram");
        let mut colours: Vec<&str> = macd.values.iter().map(|v| v.color.as_str()).collect();
        colours.dedup();
        assert_eq!(colours.len(), 3, "each MACD value has its own plot colour");
        assert!(
            bb.values.iter().all(|v| v.color == "#2962ff"),
            "translucent band colours are made opaque for text: {:?}",
            bb.values
        );
        assert!(m.studies.iter().all(|s| s.removable), "unlocked studies are removable");
        assert!(m.volume.as_ref().is_some_and(|v| !v.text.is_empty()), "the volume value is shown");
        assert!(m.studies.iter().all(|s| s.rect.is_some()) && m.more.is_none(), "every row fits a 400px pane");
        assert_eq!(
            m.studies.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            world.studies.list().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            "rows carry their study ids"
        );

        crosshair_at(&mut world, 40.);
        let m = model(&mut world);
        let bar = world.context.bars[40];
        assert_eq!(
            m.series.as_ref().unwrap().values[0].text,
            format(&world, bar.open),
            "the crosshair selects the bar the legend describes"
        );
        let ema = world.studies.list()[0].values[40].unwrap();
        assert_eq!(m.studies[0].values[0].text, format(&world, ema), "study values follow the crosshair");

        let mut narrow = chart(ChartOptions::default(), &five(), 400., 400.);
        let m = model(&mut narrow);
        assert_eq!(m.title.as_ref().unwrap().description, None, "below 420px the description is dropped");
        assert_eq!(
            m.title.as_ref().unwrap().exchange.as_deref(),
            Some("Mock"),
            "below 420px the title keeps the exchange"
        );
        let titles: Vec<&str> = m.series.as_ref().unwrap().values.iter().map(|v| v.title.as_str()).collect();
        assert_eq!(titles, vec!["C"], "below 420px only the close is shown");
        let mut tiny = chart(ChartOptions::default(), &five(), 280., 400.);
        let m = model(&mut tiny);
        assert_eq!(m.title.as_ref().unwrap().exchange, None, "on a tiny plot the exchange is dropped too");
        assert_eq!(m.title.as_ref().unwrap().symbol, "MOCK", "the symbol is never dropped");

        let ha = heikin_ashi(&world.context.bars);
        world.series_bars = Some(ha.clone());
        crosshair_at(&mut world, 50.);
        let m = model(&mut world);
        let series = m.series.as_ref().unwrap();
        assert_eq!(
            series.values[0].text,
            format(&world, ha[50].open),
            "on a Heikin-Ashi chart the legend shows the HA open"
        );
        assert_eq!(
            series.values[3].text,
            format(&world, ha[50].close),
            "on a Heikin-Ashi chart the legend shows the HA close"
        );
        assert_ne!(ha[50].open, world.context.bars[50].open, "the fixture's HA open differs from the real open");
    }

    #[test]
    fn legend_overrides_and_featuresets() {
        let mut quiet =
            ChartOptions { disabled_features: vec!["delete_button_in_legend".into()], ..ChartOptions::default() };
        for key in ["showStudyArguments", "showVolume", "showSeriesTitle", "showBarChange", "showBackground"] {
            quiet.overrides.insert(format!("paneProperties.legendProperties.{key}"), OverrideValue::Bool(false));
        }
        let mut world = chart(quiet, &[spec("Bollinger Bands", Some(20.))], 900., 400.);
        let m = model(&mut world);
        assert_eq!(m.studies[0].label, "BB", "showStudyArguments: false keeps only the short title");
        assert_eq!(m.volume, None, "showVolume: false hides volume");
        assert_eq!(m.title, None, "showSeriesTitle: false hides the title");
        assert_eq!(m.series.as_ref().unwrap().change, None, "showBarChange: false hides the change");
        assert_eq!(m.theme.background, "", "showBackground: false removes the row backdrop");
        assert!(!m.studies[0].removable, "delete_button_in_legend disabled hides remove");

        let mut off = ChartOptions::default();
        off.overrides.insert("paneProperties.legendProperties.showLegend".into(), OverrideValue::Bool(false));
        assert!(
            build_legend_model(&chart(off, &[], 900., 400.).view()).is_none(),
            "showLegend: false hides the legend"
        );
        let no_widget = ChartOptions { disabled_features: vec!["legend_widget".into()], ..ChartOptions::default() };
        assert!(
            build_legend_model(&chart(no_widget, &[], 900., 400.).view()).is_none(),
            "legend_widget disabled hides the legend"
        );

        let mut world = chart(ChartOptions::default(), &[], 900., 400.);
        let m = model(&mut world);
        let change = m.series.as_ref().unwrap().change.clone().unwrap();
        assert!(change.starts_with('+') || change.starts_with('-'), "the change carries its sign: {change}");
        assert!(change.ends_with("%)"), "and its percentage: {change}");
        assert_ne!(m.theme.background, "", "a backdrop at 50% transparency by default");
    }

    // ── Canvas: clipped, one line per study, "+N" ──────────────────────────

    #[test]
    fn the_painted_legend_is_clipped_and_counts_what_does_not_fit() {
        let mut specs: Vec<StudySpec> = [5., 8., 13., 21., 34., 55.].iter().map(|l| spec("EMA", Some(*l))).collect();
        specs.push(spec("MACD", None));
        specs.push(spec("Bollinger Bands", Some(20.)));
        for plot_w in [390. - 64., 480. - 64., 600. - 64.] {
            let mut world = chart(ChartOptions::default(), &specs, plot_w, 200.);
            let mut em = Em::new();
            let model = {
                let mut ctx = Canvas::new(&mut em);
                draw_legend(&mut ctx, &mut world.view()).expect("a legend")
            };
            let clips: Vec<Rect> = em
                .rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    crate::canvas::Op::Text { clip, .. } => *clip,
                    _ => None,
                })
                .collect();
            assert!(
                clips.iter().all(|c| c.x + c.w <= plot_w - 4.),
                "canvas legend is clipped left of the price axis at {plot_w}px"
            );
            let texts = em.texts();
            assert!(
                texts.iter().all(|t| t.1 < plot_w - 4.),
                "no canvas legend glyph starts in the price axis at {plot_w}px"
            );
            let mut ys: Vec<f64> = texts.iter().map(|t| t.2).collect();
            ys.dedup();
            let lines = ys.len();
            let counter = texts.iter().find(|t| t.0.starts_with('+') && t.0[1..].bytes().all(|b| b.is_ascii_digit()));
            let shown_rows = lines - 2 - usize::from(counter.is_some());
            let counted = counter.map_or(0, |c| c.0[1..].parse::<usize>().unwrap());
            assert_eq!(shown_rows + counted, 8, "every study is painted or counted in \"+N\" at {plot_w}px");

            // The rows the host places its controls over.
            let painted: Vec<&LegendStudy> = model.studies.iter().filter(|s| s.rect.is_some()).collect();
            assert_eq!(painted.len(), shown_rows, "one rectangle per painted study row");
            assert_eq!(model.more.map(|m| m.count), counter.map(|_| counted), "the \"+N\" row carries its count");
            for (i, study) in painted.iter().enumerate() {
                let rect = study.rect.unwrap();
                assert_eq!(rect.x, 8., "rows start at the legend's left edge");
                assert_eq!(rect.y, 6. + (i + 2) as f64 * 16., "study rows follow the title and volume lines");
                assert!(
                    rect.w > 0. && rect.x + rect.w <= plot_w - 8.,
                    "a row is as wide as what it painted, inside the legend"
                );
                let label = texts
                    .iter()
                    .find(|t| t.0 == study.label && (t.2 - (rect.y + 13.)).abs() < 1e-9)
                    .expect("the row's label");
                assert!(label.1 >= rect.x && label.1 < rect.x + rect.w);
            }
        }
    }
}
