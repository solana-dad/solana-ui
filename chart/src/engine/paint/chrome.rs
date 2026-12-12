//! Port of raze-charts `src/engine/paint/chrome.ts`.
//!
//! Axis chrome for the finance widget: the timezone caption in the reserved
//! price-axis x time-axis corner cell, the bar-close countdown under the
//! last-price tag, timescale-mark badges above the time axis, compare series
//! normalised to their own base, and the optional time navigator.

use std::f64::consts::PI;

use crate::canvas::{Canvas, LineJoin, TextAlign, TextBaseline};
use crate::core::context::{ChartContext, CompareSeries};
use crate::core::theme::is_light_color;
use crate::data::time_index::TimeIndex;
use crate::engine::paint::axes::display_time_zone_id;
use crate::engine::paint::primitives::{round_rect, time_axis_top_of};
use crate::engine::paint::view::{
    AxisTag, AxisTagSource, AxisTagSourceKind, FinanceView, Rect, TagAxis, TimescaleMarkHit,
};
use crate::engine::plot_scale::{to_display, x_for_index, y_for_price, PlotScale};
use crate::studies::console;
use crate::types::{Bar, TimescaleMark};
use crate::util::format::{js_round, js_to_fixed};
use crate::util::resolution::{parse_resolution, resolution_to_ms, ResolutionKind};
use crate::util::time::zone::{fields_from_wall, get_time_zone, wall_from_fields};

// ── Timezone caption (corner cell) ───────────────────────────────────────────

/// Font size of the corner caption; shrinks down to the minimum before giving up.
const CAPTION_FONT_PX: f64 = 10.;
const CAPTION_MIN_FONT_PX: f64 = 8.;
/// Horizontal inset inside the corner cell; matches the price labels' right edge.
const CAPTION_INSET: f64 = 7.;

/// Compact UTC-offset label for a zone at an instant: "UTC", "UTC-4",
/// "UTC+5:30". Evaluated at `at_ms`, so it follows daylight-saving changes.
/// An unknown zone id is returned unchanged.
pub fn utc_offset_label(zone_id: &str, at_ms: f64) -> String {
    let Ok(zone) = get_time_zone(zone_id) else {
        return zone_id.to_string();
    };
    let offset_ms = zone.offset(at_ms);
    if !offset_ms.is_finite() {
        return zone_id.to_string();
    }
    let total_minutes = js_round(offset_ms / 60_000.);
    if total_minutes == 0. {
        return "UTC".to_string();
    }
    let sign = if total_minutes < 0. { "-" } else { "+" };
    let abs = total_minutes.abs();
    let hours = (abs / 60.).floor();
    let minutes = abs % 60.;
    let minutes = if minutes != 0. { format!(":{minutes:02}") } else { String::new() };
    format!("UTC{sign}{hours}{minutes}")
}

/// Pick the caption for the corner cell: the IANA name when it fits in
/// `max_width`, otherwise the compact UTC offset ("UTC-4"). Returns the
/// offset label even when it is too wide; the painter then shrinks the font.
pub fn timezone_caption(zone_id: &str, at_ms: f64, max_width: f64, measure: &mut dyn FnMut(&str) -> f64) -> String {
    if measure(zone_id) <= max_width {
        return zone_id.to_string();
    }
    utc_offset_label(zone_id, at_ms)
}

/// The display zone the corner caption names: the zone the time axis
/// resolved (`set_timezone()` / `options.timezone`, `"exchange"` following
/// the symbol, `custom_timezones` aliases, `Etc/UTC` for an unknown zone).
pub fn display_timezone(context: &ChartContext) -> String {
    display_time_zone_id(context)
}

/// The chart's clock: `context.now()`, which carries the datafeed's server
/// offset.
fn now_of(context: &ChartContext) -> f64 {
    context.now()
}

/// Gap between the caption and the nearest time-axis label in the row.
const ROW_CAPTION_GAP: f64 = 6.;

/// Whether host chrome (the `scale_bar` price-scale toggles, mounted on the
/// primary chart only) fills the corner cell. The caption then moves to the
/// right end of the time-axis row, just left of the corner, instead of
/// hiding under them.
pub fn scale_bar_in_corner(context: &ChartContext) -> bool {
    context.axis_corner_taken
}

#[derive(Debug, Clone, PartialEq)]
struct CaptionLayout {
    label: String,
    font: String,
    size: f64,
    width: f64,
    /// Right edge of the text.
    right: f64,
    mid_y: f64,
}

/// Where and how the caption paints, or `None` when it is off or cannot fit.
fn caption_layout(ctx: &mut Canvas<'_>, v: &FinanceView<'_>) -> Option<CaptionLayout> {
    if !v.context.features.contains("timezone_display") {
        return None;
    }
    let cell = v.axis_chrome_rect;
    let in_row = scale_bar_in_corner(v.context);
    // The same width either way, so a zone abbreviates identically (UTC-5)
    // and the row gives up no more space than the corner cell holds.
    let max_width =
        if in_row { (cell.w - CAPTION_INSET * 2.).min(v.scale.plot_w / 4.) } else { cell.w - CAPTION_INSET * 2. };
    if max_width <= 0. || cell.h <= 0. {
        return None;
    }
    ctx.save();
    let mut size = CAPTION_FONT_PX;
    let mut font = format!("{size}px {}", v.font_family);
    ctx.set_font(&font);
    let label = timezone_caption(&display_timezone(v.context), now_of(v.context), max_width, &mut |s| {
        ctx.measure_text(s).width
    });
    let mut width = ctx.measure_text(&label).width;
    while width > max_width && size > CAPTION_MIN_FONT_PX {
        size -= 1.;
        font = format!("{size}px {}", v.font_family);
        ctx.set_font(&font);
        width = ctx.measure_text(&label).width;
    }
    ctx.restore();
    if width > max_width {
        return None;
    }
    let right = if in_row { cell.x - CAPTION_INSET } else { cell.x + cell.w - CAPTION_INSET };
    Some(CaptionLayout { label, font, size, width, right, mid_y: cell.y + cell.h / 2. })
}

/// Right bound for time-axis labels: the corner cell's left edge, or, while
/// the caption sits in the time-axis row, the caption's left edge minus a
/// gap, so a tick label never overprints it.
pub fn time_axis_label_right(ctx: &mut Canvas<'_>, v: &FinanceView<'_>) -> f64 {
    let corner = (v.scale.plot_l + v.scale.plot_w).min(v.axis_chrome_rect.x);
    if !scale_bar_in_corner(v.context) {
        return corner;
    }
    match caption_layout(ctx, v) {
        Some(caption) => corner.min(caption.right - caption.width - ROW_CAPTION_GAP),
        None => corner,
    }
}

/// Paint the timezone caption inside `v.axis_chrome_rect`, the reserved
/// corner cell under the price axis, so it can never overprint a time-axis
/// tick. When the price-scale toggles fill that cell, the caption sits at the
/// right end of the time-axis row instead and the tick labels keep clear of
/// it (see [`time_axis_label_right`]). Long zone names abbreviate to their
/// UTC offset. Returns the caption's box.
pub fn draw_timezone_caption(ctx: &mut Canvas<'_>, v: &FinanceView<'_>) -> Option<Rect> {
    let CaptionLayout { label, font, size, width, right, mid_y } = caption_layout(ctx, v)?;
    ctx.save();
    ctx.set_font(&font);
    ctx.set_fill_style(&v.context.theme.scale_text);
    ctx.set_text_align(TextAlign::Right);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(&label, right, mid_y);
    ctx.restore();
    Some(Rect { x: right - width, y: mid_y - size / 2., w: width, h: size })
}

// ── Bar-close countdown ──────────────────────────────────────────────────────

/// Close time of the bar that opens at `open_ms`. Months step by calendar
/// months (UTC fields, the datafeed convention for D/W/M bars) instead of the
/// 30-day approximation; every other resolution adds its fixed length. An
/// unparsable resolution is the error the TypeScript threw.
pub fn bar_close_time(open_ms: f64, resolution: &str) -> Result<f64, String> {
    let parsed = parse_resolution(resolution)?;
    if parsed.kind != ResolutionKind::Months {
        return Ok(open_ms + parsed.ms);
    }
    let d = fields_from_wall(open_ms);
    let target_month = d.month + parsed.amount;
    // Clamp the day so 31 Jan + 1M closes on the last day of February.
    let last_day = fields_from_wall(wall_from_fields(d.year, target_month + 1., 0., 0., 0., 0., 0.)).day;
    Ok(wall_from_fields(d.year, target_month, d.day.min(last_day), d.hour, d.minute, d.second, d.millisecond))
}

/// Milliseconds until the forming bar closes, or `None` when the countdown
/// must be hidden. When the last bar has already closed but the next period
/// is still running (a quiet market with no tick yet), this counts down that
/// period. When the last bar is more than one period old (stale feed, market
/// closed, historical data) it returns `None` instead of a frozen "0:00".
/// An unparsable resolution hides it too.
pub fn bar_countdown_ms(last_open_ms: f64, resolution: &str, now_ms: f64) -> Option<f64> {
    if !last_open_ms.is_finite() || !now_ms.is_finite() {
        return None;
    }
    let close = bar_close_time(last_open_ms, resolution).ok()?;
    let period = close - last_open_ms;
    if !positive(period) {
        return None;
    }
    let mut remain = close - now_ms;
    if remain <= 0. {
        let next = bar_close_time(close, resolution).ok()?;
        if now_ms >= next {
            return None;
        }
        remain = next - now_ms;
    }
    // A client clock behind the server can overshoot; never show more than one bar.
    Some(remain.min(period))
}

/// `x > 0`: false for NaN (the TypeScript's `!(x > 0)` tests).
fn positive(x: f64) -> bool {
    x > 0.
}

fn pad2(n: f64) -> String {
    format!("{n:02}")
}

/// Format a countdown: "m:ss" under an hour, "h:mm:ss" under a day and
/// "Nd hh:mm" from one day up (so 1D reads "22:55:25", 1W "4d 03:12").
pub fn format_bar_countdown(remain_ms: f64) -> String {
    let total = (remain_ms / 1000.).floor().max(0.);
    let days = (total / 86_400.).floor();
    let hours = ((total % 86_400.) / 3_600.).floor();
    let minutes = ((total % 3_600.) / 60.).floor();
    let seconds = total % 60.;
    if days > 0. {
        return format!("{days}d {}:{}", pad2(hours), pad2(minutes));
    }
    if hours > 0. {
        return format!("{hours}:{}:{}", pad2(minutes), pad2(seconds));
    }
    format!("{minutes}:{}", pad2(seconds))
}

/// Whether the countdown should show: the `countdown` featureset (on by
/// default) gated by the TradingView `mainSeriesProperties.showCountdown`
/// override. Enabling the override while the feature is disabled warns once
/// per chart.
pub fn countdown_enabled(context: &ChartContext) -> bool {
    let value = context.override_value("mainSeriesProperties.showCountdown").and_then(|v| v.as_bool());
    let feature = context.features.contains("countdown");
    if value == Some(true) && !feature {
        console::warn_once_by(
            &format!("showCountdown:{:p}", context as *const ChartContext),
            "[raze-charts] overrides[\"mainSeriesProperties.showCountdown\"] is true but the \"countdown\" feature is disabled; \
             remove \"countdown\" from disabled_features to show the bar countdown.",
        );
    }
    feature && value != Some(false)
}

/// Text colour of the last-price tag (kept in step with paint/last_price.rs).
const LAST_PRICE_TAG_TEXT: &str = "#10100e";
/// Geometry of the last-price tag drawn by draw_axis_tag (paint/primitives.rs).
const TAG_H: f64 = 16.;
const COUNTDOWN_LINE_H: f64 = 13.;

/// The countdown's line box, its text and colour.
#[derive(Debug, Clone, PartialEq)]
pub struct CountdownBox {
    pub rect: Rect,
    pub text: String,
    pub color: String,
    /// Under the last-price tag (else above it, near the bottom edge).
    pub below: bool,
}

/// Countdown line box under (or, near the bottom edge, above) the last-price
/// tag, or `None` when the countdown is hidden.
pub fn countdown_box(v: &FinanceView<'_>) -> Option<CountdownBox> {
    if !countdown_enabled(v.context) {
        return None;
    }
    let last = v.context.bars.last()?;
    if !last.close.is_finite() {
        return None;
    }
    let remain = bar_countdown_ms(last.time, &v.context.resolution, now_of(v.context))?;
    let t = &v.context.theme;
    let color = if last.close >= last.open { &t.candle_up } else { &t.candle_down };
    // Mirror draw_last_price + draw_axis_tag so the countdown joins the tag.
    let s = &v.scale;
    let y = y_for_price(s, last.close);
    let cy = (s.plot_t + 8.).max((s.plot_t + s.plot_h - 8.).min(y));
    let tag_top = s.plot_t.max((s.plot_t + s.plot_h - TAG_H).min(cy - TAG_H / 2.));
    let below = tag_top + TAG_H + COUNTDOWN_LINE_H <= s.plot_t + s.plot_h;
    let line_top = if below { tag_top + TAG_H } else { tag_top - COUNTDOWN_LINE_H };
    Some(CountdownBox {
        rect: Rect { x: s.plot_l + s.plot_w + 3., y: line_top, w: v.price_axis_w - 5., h: COUNTDOWN_LINE_H },
        text: format_bar_countdown(remain),
        color: color.clone(),
        below,
    })
}

/// Paint the bar countdown as a second line of the last-price tag, like
/// TradingView. The countdown paints on the overlay layer, above the scene's
/// last-price tag, so it must not overlap the tag: it squares the corners on
/// the side it shares with the tag instead of extending under it.
pub fn draw_bar_countdown(ctx: &mut Canvas<'_>, v: &FinanceView<'_>) {
    let Some(b) = countdown_box(v) else {
        return;
    };
    let rect = b.rect;
    ctx.save();
    ctx.set_fill_style(&b.color);
    round_rect(ctx, rect.x, rect.y, rect.w, rect.h, 3.);
    ctx.fill();
    ctx.fill_rect(rect.x, if b.below { rect.y } else { rect.y + rect.h - 3. }, rect.w, 3.);
    let mut size = 10.;
    ctx.set_font(&format!("{size}px {}", v.font_family));
    let max_width = rect.w - 6.;
    while ctx.measure_text(&b.text).width > max_width && size > CAPTION_MIN_FONT_PX {
        size -= 1.;
        ctx.set_font(&format!("{size}px {}", v.font_family));
    }
    ctx.set_fill_style(LAST_PRICE_TAG_TEXT);
    ctx.set_text_align(TextAlign::Right);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(&b.text, rect.x + rect.w - 2., rect.y + rect.h / 2.);
    ctx.restore();
}

/// Axis chrome pass: the timezone caption in the corner cell and the
/// countdown under the last-price tag. The countdown is exported separately
/// so the overlay layer can repaint it on its own timer.
pub fn draw_axis_chrome(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    draw_timezone_caption(ctx, v);
    draw_bar_countdown(ctx, v);
}

// ── Timescale marks ──────────────────────────────────────────────────────────

/// TradingView's named mark colours.
const MARK_CONST_COLORS: [(&str, &str); 4] =
    [("red", "#f23645"), ("green", "#089981"), ("blue", "#2962ff"), ("yellow", "#f9a825")];
const DEFAULT_MARK_COLOR: &str = "#2962ff";
const BADGE_R: f64 = 8.;
const BADGE_GAP: f64 = 2.;
const BADGE_MAX_STACK: usize = 3;
const MARK_SHAPES: [&str; 4] = ["circle", "earning", "earningUp", "earningDown"];

fn mark_color(mark: &TimescaleMark) -> String {
    let c = mark.color.as_str();
    if !c.is_empty() {
        return MARK_CONST_COLORS.iter().find(|(name, _)| *name == c).map_or(c, |(_, hex)| *hex).to_string();
    }
    DEFAULT_MARK_COLOR.to_string()
}

/// The badge shape a mark asks for (`shape`, `imageUrl` in TradingView's
/// mark). An unsupported shape draws a circle, and an image is not drawn
/// (the label badge is); each warns once.
pub fn mark_shape(shape: Option<&str>, image_url: Option<&str>) -> &'static str {
    if image_url.is_some_and(|url| !url.is_empty()) {
        console::warn_once_by(
            "timescale-mark-image-url",
            "[raze-charts] timescale mark imageUrl is not supported; drawing the label badge instead.",
        );
    }
    let shape = shape.unwrap_or("circle");
    if let Some(known) = MARK_SHAPES.iter().find(|s| **s == shape) {
        return known;
    }
    console::warn_once_by(
        &format!("timescale-mark-shape:{shape}"),
        format!(
            "[raze-charts] timescale mark shape \"{shape}\" is not supported; drawing a circle. Supported shapes: {}.",
            MARK_SHAPES.join(", ")
        ),
    );
    "circle"
}

/// The shape of `mark`'s badge. The port's [`TimescaleMark`] carries no
/// `shape` or `imageUrl` yet, so every mark is a circle.
fn shape_of(_mark: &TimescaleMark) -> &'static str {
    mark_shape(None, None)
}

/// Badge glyph: the whole label when it is at most two characters, else its
/// first character.
pub fn timescale_mark_glyph(label: &str) -> String {
    let chars: Vec<char> = label.trim().chars().collect();
    if chars.len() <= 2 {
        chars.into_iter().collect()
    } else {
        chars[0].to_string()
    }
}

/// The vertical centre of the badge row: just above the time axis (and above
/// the time navigator when it is shown), below every pane.
pub fn timescale_mark_row_y(v: &FinanceView<'_>) -> f64 {
    let nav_top = time_navigator_top(v);
    nav_top.unwrap_or_else(|| time_axis_top_of(v)) - BADGE_R - 3.
}

/// Topmost timescale-mark badge under a point, for hover, focus and tooltip
/// hit-testing. `slop` widens the badge (the TypeScript default is 2).
pub fn timescale_mark_at(hits: &[TimescaleMarkHit], x: f64, y: f64, slop: f64) -> Option<&TimescaleMarkHit> {
    hits.iter().rev().find(|hit| {
        let dx = x - hit.x;
        let dy = y - hit.y;
        dx * dx + dy * dy <= (hit.r + slop) * (hit.r + slop)
    })
}

fn badge_path(ctx: &mut Canvas<'_>, shape: &str, x: f64, y: f64, r: f64) {
    if shape == "circle" {
        ctx.begin_path();
        ctx.arc(x, y, r, 0., PI * 2., false);
        return;
    }
    round_rect(ctx, x - r, y - r, r * 2., r * 2., 3.);
}

#[allow(clippy::too_many_arguments)]
fn draw_badge(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    mark: Option<&TimescaleMark>,
    glyph: &str,
    color: &str,
    x: f64,
    y: f64,
    hovered: bool,
) {
    let shape = mark.map_or("circle", shape_of);
    badge_path(ctx, shape, x, y, BADGE_R);
    ctx.set_fill_style(color);
    ctx.fill();
    ctx.set_line_width(1.);
    ctx.set_stroke_style(&v.context.theme.pane_background);
    ctx.stroke();
    if shape == "earningUp" || shape == "earningDown" {
        let up = shape == "earningUp";
        let tip = if up { y - BADGE_R - 4. } else { y + BADGE_R + 4. };
        let base = if up { y - BADGE_R } else { y + BADGE_R };
        ctx.begin_path();
        ctx.move_to(x - 3., base);
        ctx.line_to(x, tip);
        ctx.line_to(x + 3., base);
        ctx.close_path();
        ctx.fill();
    }
    if hovered {
        badge_path(ctx, shape, x, y, BADGE_R + 2.5);
        ctx.set_line_width(1.5);
        ctx.set_stroke_style(color);
        ctx.stroke();
    }
    if glyph.is_empty() {
        return;
    }
    // A mark's own `labelFontColor` would win here; the port's TimescaleMark
    // does not carry one.
    ctx.set_fill_style(if is_light_color(color) { "#131722" } else { "#ffffff" });
    // `glyph.length` counts UTF-16 units.
    let size = if glyph.encode_utf16().count() > 1 { 8 } else { 9 };
    ctx.set_font(&format!("600 {size}px {}", v.font_family));
    ctx.set_text_align(TextAlign::Center);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(glyph, x, y + 0.5);
}

/// Paint timescale marks as coloured badges in the row directly above the
/// time axis, so they never overprint tick labels. Marks closer than one
/// badge are stacked (at most three, the last showing "+N"). Every painted
/// badge is recorded in `v.timescale_mark_screen` for hover, focus and
/// tooltips; the hovered mark gets a ring and a guide line up through the
/// panes.
pub fn draw_timescale_marks(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    v.timescale_mark_screen.clear();
    let context = v.context;
    let marks = &context.timescale_marks;
    let bars = &context.bars;
    if marks.is_empty() || bars.is_empty() {
        return;
    }
    let time_index = TimeIndex::new(bars, resolution_to_ms(&context.resolution));

    let mut placed: Vec<(&TimescaleMark, f64)> = Vec::new();
    for mark in marks {
        let Some(logical) = time_index.index_at(mark.time * 1000.) else {
            continue;
        };
        let x = x_for_index(&v.scale, logical);
        if x < v.scale.plot_l + BADGE_R || x > v.scale.plot_l + v.scale.plot_w - BADGE_R {
            continue;
        }
        placed.push((mark, x));
    }
    if placed.is_empty() {
        return;
    }
    placed.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

    // Cluster badges that would overlap horizontally; each cluster stacks up.
    let mut clusters: Vec<(f64, Vec<&TimescaleMark>)> = Vec::new();
    for (mark, x) in placed {
        match clusters.last_mut() {
            Some(prev) if x - prev.0 < BADGE_R * 2. + BADGE_GAP => prev.1.push(mark),
            _ => clusters.push((x, vec![mark])),
        }
    }

    let row_y = timescale_mark_row_y(v);
    let hover = v.hover_timescale_mark.clone();
    let is_hover = |m: &TimescaleMark| hover.as_ref() == Some(m);
    ctx.save();
    if let Some(hover) = &hover {
        if let Some((cx, _)) = clusters.iter().find(|(_, marks)| marks.contains(&hover)) {
            let x = js_round(*cx) + 0.5;
            ctx.set_stroke_style(&mark_color(hover));
            ctx.set_global_alpha(0.6);
            ctx.set_line_width(1.);
            ctx.set_line_dash(&[3., 3.]);
            ctx.begin_path();
            ctx.move_to(x, v.scale.plot_t);
            ctx.line_to(x, row_y - BADGE_R - 2.);
            ctx.stroke();
            ctx.set_line_dash(&[]);
            ctx.set_global_alpha(1.);
        }
    }
    let step = BADGE_R * 2. + BADGE_GAP;
    for (cx, cluster) in &clusters {
        let shown = cluster.len().min(BADGE_MAX_STACK);
        for k in 0..shown {
            let y = row_y - k as f64 * step;
            if y - BADGE_R < v.scale.plot_t {
                break;
            }
            let overflow = k == shown - 1 && cluster.len() > BADGE_MAX_STACK;
            if overflow {
                let rest = &cluster[k..];
                let hovered = rest.iter().any(|m| is_hover(m));
                let glyph = format!("+{}", rest.len());
                draw_badge(ctx, v, None, &glyph, &context.theme.scale_line, *cx, y, hovered);
                // The overflow badge hit-tests as its first hidden mark.
                v.timescale_mark_screen.push(TimescaleMarkHit { mark: rest[0].clone(), x: *cx, y, r: BADGE_R });
                break;
            }
            let mark = cluster[k];
            draw_badge(
                ctx,
                v,
                Some(mark),
                &timescale_mark_glyph(&mark.label),
                &mark_color(mark),
                *cx,
                y,
                is_hover(mark),
            );
            v.timescale_mark_screen.push(TimescaleMarkHit { mark: mark.clone(), x: *cx, y, r: BADGE_R });
        }
    }
    ctx.restore();
}

// ── Compare series ───────────────────────────────────────────────────────────

/// A visible compare point: logical bar index and the price mapped onto the
/// main scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComparePoint {
    pub logical: f64,
    pub price: f64,
}

/// A compare's latest close and its mapped price, for the axis label.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompareLast {
    pub close: f64,
    pub price: f64,
}

/// One compare series projected onto the main scale for the current view.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareProjection<'a> {
    pub item: &'a CompareSeries,
    /// The compare's own close at the first visible bar (its normalisation base).
    pub base: f64,
    /// Visible points: logical bar index and the price mapped onto the main scale.
    pub points: Vec<ComparePoint>,
    /// Latest compare close and its mapped price, for the axis label.
    pub last: Option<CompareLast>,
}

/// Whether two resolutions name the same bar: equal strings, or the same
/// kind and length ("D" and "1D"). An unparsable one matches only itself.
fn same_resolution(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (parse_resolution(a), parse_resolution(b)) {
        (Ok(pa), Ok(pb)) => pa.kind == pb.kind && pa.ms == pb.ms,
        _ => false,
    }
}

fn lower_bound_by_time(bars: &[Bar], time_ms: f64) -> usize {
    bars.partition_point(|b| b.time < time_ms)
}

/// Project every compare series onto the main price scale. Each compare is
/// normalised to its own close at the first visible bar, and mapped to
/// `pct_base * close / base`, where `pct_base` is the main series' close at
/// that bar. In percent mode that is exactly "percent change from the first
/// visible bar"; in price and log mode it overlays the compare on the main
/// series (TradingView's "same % scale"). Either way both series share a y at
/// the first visible bar, whatever their magnitudes. Compares still loaded at
/// another resolution are skipped until they are reloaded.
pub fn project_compares<'c>(scale: &PlotScale, context: &'c ChartContext) -> Vec<CompareProjection<'c>> {
    let bars = &context.bars;
    if context.compare.is_empty() || bars.is_empty() {
        return Vec::new();
    }
    let from = scale.visible_range.from;
    let to = scale.visible_range.to;
    let last_index = (bars.len() - 1) as f64;
    let start = 0f64.max(last_index.min(from.floor()));
    let end = start.max(last_index.min(to.ceil()));
    let (start, end) = (start as usize, end as usize);
    let time_index = TimeIndex::new(bars, resolution_to_ms(&context.resolution));
    let window_from = time_index.time_at(from - 1.).unwrap_or(bars[start].time);
    let window_to = time_index.time_at(to + 1.).unwrap_or(bars[end].time);
    let base_time = bars[start].time;
    let main_base = if scale.pct_base > 0. { scale.pct_base } else { 1. };

    let mut out = Vec::new();
    for item in &context.compare {
        if let Some(resolution) = item.resolution.as_deref().filter(|r| !r.is_empty()) {
            if !same_resolution(resolution, &context.resolution) {
                continue;
            }
        }
        let series = &item.bars;
        if series.is_empty() {
            continue;
        }
        let mut base_index = lower_bound_by_time(series, base_time);
        while base_index < series.len() && !positive(series[base_index].close) {
            base_index += 1;
        }
        let Some(base_bar) = series.get(base_index) else {
            continue;
        };
        if base_bar.time > window_to {
            continue;
        }
        let base = base_bar.close;
        let map = |close: f64| main_base * (close / base);

        let mut points = Vec::new();
        for bar in &series[lower_bound_by_time(series, window_from)..] {
            if bar.time > window_to {
                break;
            }
            if !positive(bar.close) {
                continue;
            }
            let Some(logical) = time_index.index_at(bar.time) else {
                continue;
            };
            points.push(ComparePoint { logical, price: map(bar.close) });
        }
        let last = series
            .iter()
            .rev()
            .map(|b| b.close)
            .find(|close| *close > 0.)
            .map(|close| CompareLast { close, price: map(close) });
        out.push(CompareProjection { item, base, points, last });
    }
    out
}

/// Display-space values of the visible compare points, for autoscale: their
/// low and high, or nothing. The renderer merges them into the fitted range
/// so every compare line stays inside the plot.
pub fn compare_auto_scale_levels(scale: &PlotScale, context: &ChartContext) -> Vec<f64> {
    let mut levels = Vec::new();
    let from = scale.visible_range.from;
    let to = scale.visible_range.to;
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for projection in project_compares(scale, context) {
        for p in &projection.points {
            if p.logical < from.floor() || p.logical > to.ceil() {
                continue;
            }
            let d = to_display(scale, p.price);
            if !d.is_finite() {
                continue;
            }
            lo = lo.min(d);
            hi = hi.max(d);
        }
    }
    if lo.is_finite() {
        levels.push(lo);
        levels.push(hi);
    }
    levels
}

/// Compare prices are formatted by magnitude: the compare symbol's
/// pricescale is unknown here.
fn compare_decimals(value: f64) -> usize {
    let abs = value.abs();
    if abs >= 1. || abs == 0. {
        return 2;
    }
    ((-abs.log10()).ceil() + 3.).clamp(0., 8.) as usize
}

/// Axis label for a compare's latest value: its percent change in percent
/// mode, else its own price.
pub fn compare_axis_label(scale: &PlotScale, projection: &CompareProjection<'_>) -> Option<String> {
    let last = projection.last?;
    if scale.percent_scale {
        let pct = (last.close / projection.base - 1.) * 100.;
        return Some(format!("{}{}%", if pct >= 0. { "+" } else { "" }, js_to_fixed(pct, 2)));
    }
    Some(js_to_fixed(last.close, compare_decimals(last.close)))
}

/// Paint every compare line, clipped to the plot, and queue each one's
/// last-value tag on the price axis.
pub fn draw_compare(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let context = v.context;
    let projections = project_compares(&v.scale, context);
    if projections.is_empty() {
        return;
    }
    let s = &v.scale;
    ctx.save();
    ctx.begin_path();
    ctx.rect(s.plot_l, s.plot_t, s.plot_w, s.plot_h);
    ctx.clip();
    ctx.set_line_width(1.5);
    ctx.set_line_join(LineJoin::Round);
    for projection in &projections {
        ctx.set_stroke_style(&projection.item.color);
        ctx.begin_path();
        let mut drawing = false;
        for p in &projection.points {
            let x = x_for_index(s, p.logical);
            let y = y_for_price(s, p.price);
            if !drawing {
                ctx.move_to(x, y);
                drawing = true;
            } else {
                ctx.line_to(x, y);
            }
        }
        ctx.stroke();
    }
    ctx.restore();

    for projection in &projections {
        let Some(text) = compare_axis_label(&v.scale, projection) else {
            continue;
        };
        let Some(last) = projection.last else {
            continue;
        };
        let color = &projection.item.color;
        let coord = y_for_price(&v.scale, last.price);
        v.axis_tags.push(AxisTag {
            axis: TagAxis::Price,
            coord,
            text,
            background: color.clone(),
            color: if is_light_color(color) { "#131722" } else { "#ffffff" }.to_string(),
            bold: false,
            clamp: None,
            priority: None,
            source: AxisTagSource { kind: AxisTagSourceKind::Compare, id: Some(projection.item.id.clone()) },
        });
    }
}

// ── Time navigator ───────────────────────────────────────────────────────────

const NAVIGATOR_H: f64 = 28.;

/// Top of the time navigator strip, or `None` when it is not painted.
fn time_navigator_top(v: &FinanceView<'_>) -> Option<f64> {
    if !v.context.features.contains("time_navigator") || v.context.bars.len() < 2 {
        return None;
    }
    let top = time_axis_top_of(v) - NAVIGATOR_H;
    if top < v.scale.plot_t + 40. {
        None
    } else {
        Some(top)
    }
}

/// The `time_navigator` strip above the time axis: the whole series' closes
/// as a line, with the visible window highlighted.
pub fn draw_time_navigator(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let Some(top) = time_navigator_top(v) else {
        return;
    };
    let bars = &v.context.bars;
    let t = &v.context.theme;
    let s = &v.scale;
    let h = NAVIGATOR_H;
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for bar in bars {
        if bar.close < min {
            min = bar.close;
        }
        if bar.close > max {
            max = bar.close;
        }
    }
    if !min.is_finite() || min == max {
        return;
    }
    ctx.save();
    ctx.set_global_alpha(0.85);
    ctx.set_fill_style(&t.scale_background);
    ctx.fill_rect(s.plot_l, top, s.plot_w, h);
    ctx.begin_path();
    let n = bars.len() as f64;
    for (i, bar) in bars.iter().enumerate() {
        let x = s.plot_l + (i as f64 / (n - 1.).max(1.)) * s.plot_w;
        let y = top + 2. + (1. - (bar.close - min) / (max - min)) * (h - 4.);
        if i == 0 {
            ctx.move_to(x, y);
        } else {
            ctx.line_to(x, y);
        }
    }
    ctx.set_stroke_style(t.line_color.as_deref().unwrap_or(&t.candle_up));
    ctx.set_line_width(1.);
    ctx.stroke();
    let left = s.plot_l + (s.visible_range.from.max(0.) / (n - 1.).max(1.)) * s.plot_w;
    let right = s.plot_l + ((n - 1.).min(s.visible_range.to) / (n - 1.).max(1.)) * s.plot_w;
    ctx.set_fill_style("rgba(102,216,158,0.16)");
    ctx.fill_rect(left, top, (right - left).max(2.), h);
    ctx.restore();
}

/// A view over owned state, for the painters' tests.
#[cfg(test)]
pub(crate) mod fixture {
    use crate::canvas::{Backend, Font, Op, Path, Recording, Rect, Rgba, Stroke};
    use crate::core::context::{create_chart_context, ChartContext, ChartContextInit, ChartOptions, IndexRange};
    use crate::core::shape_store::ShapeStore;
    use crate::core::trading_store::TradingStore;
    use crate::engine::layout::{SubPaneGeom, VolumePane};
    use crate::engine::paint::view::{
        Crosshair, DraftShape, FinanceView, MarkHit, ShapeHit, TimescaleMarkHit, TradingHit,
    };
    use crate::engine::plot_scale::PlotScale;
    use crate::studies::study_store::StudyStore;
    use crate::types::{Bar, ChartStyleName, LibrarySymbolInfo, Mark, TimescaleMark, VolumeMode};

    /// A recording backend whose text is 0.6 em per glyph, as the upstream
    /// tests measure it.
    #[derive(Debug, Default)]
    pub struct Em {
        pub rec: Recording,
    }

    impl Em {
        pub fn new() -> Em {
            Em { rec: Recording::new() }
        }

        /// Every painted text: (text, left x, baseline y, font size).
        pub fn texts(&self) -> Vec<(String, f64, f64, f64)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Text { text, x, y, font, .. } => Some((text.clone(), *x, *y, font.size)),
                    _ => None,
                })
                .collect()
        }

        /// The path, stroke and colour of every stroke.
        pub fn strokes(&self) -> Vec<(&Path, &Stroke, Rgba)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::StrokePath { path, stroke, color, .. } => Some((path, stroke, *color)),
                    _ => None,
                })
                .collect()
        }

        /// The path and colour of every filled path.
        pub fn fills(&self) -> Vec<(&Path, Rgba)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::FillPath { path, color, .. } => Some((path, *color)),
                    _ => None,
                })
                .collect()
        }

        /// Every filled rectangle, its colour and clip.
        pub fn rects(&self) -> Vec<(Rect, Rgba, Option<Rect>)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::FillRect { rect, color, clip } => Some((*rect, *color, *clip)),
                    _ => None,
                })
                .collect()
        }
    }

    impl Backend for Em {
        fn fill_rect(&mut self, rect: Rect, color: Rgba, clip: Option<Rect>) {
            self.rec.fill_rect(rect, color, clip);
        }

        fn fill_path(&mut self, path: &Path, color: Rgba, clip: Option<Rect>) {
            self.rec.fill_path(path, color, clip);
        }

        fn stroke_path(&mut self, path: &Path, stroke: &Stroke, color: Rgba, clip: Option<Rect>) {
            self.rec.stroke_path(path, stroke, color, clip);
        }

        fn fill_text(&mut self, text: &str, x: f64, y: f64, font: &Font, color: Rgba, clip: Option<Rect>) {
            self.rec.fill_text(text, x, y, font, color, clip);
        }

        fn measure_text(&mut self, text: &str, font: &Font) -> f64 {
            text.chars().count() as f64 * font.size * 0.6
        }
    }

    /// A CSS colour as the canvas reads it, for comparing recorded colours.
    pub fn rgb(css: &str) -> Rgba {
        crate::canvas::parse_color(css).expect("a test colour")
    }

    /// Same colour, whatever the alpha.
    pub fn same_rgb(a: Rgba, b: Rgba) -> bool {
        (a.r - b.r).abs() < 1e-3 && (a.g - b.g).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3
    }

    /// A chart context on a fixed clock, with the default test theme, the
    /// features of `options` and a UTC symbol at pricescale 100.
    pub fn context(options: ChartOptions, resolution: &str, now: f64) -> ChartContext {
        let mut context = create_chart_context(
            ChartContextInit {
                options,
                locale: "en".into(),
                font_family: "sans-serif".into(),
                symbol: "BTC".into(),
                resolution: resolution.into(),
                theme: crate::core::context::tests::theme(),
                chart_style: ChartStyleName::Candles,
                volume_mode: VolumeMode::Overlay,
            },
            Some(Box::new(move || now)),
        );
        context.symbol_info =
            Some(LibrarySymbolInfo { timezone: "Etc/UTC".into(), pricescale: 100., ..LibrarySymbolInfo::default() });
        context
    }

    /// Bars that drift up and down from `base` (the upstream tests' `series`).
    pub fn series(count: usize, start: f64, step: f64, base: f64, drift: f64) -> Vec<Bar> {
        let mut out = Vec::new();
        let mut price = base;
        for i in 0..count {
            let open = price;
            let close = price * (1. + (i as f64 / 5.).sin() * drift + drift / 4.);
            out.push(Bar {
                time: start + i as f64 * step,
                open,
                high: open.max(close) * 1.001,
                low: open.min(close) * 0.999,
                close,
                volume: Some(1.),
            });
            price = close;
        }
        out
    }

    /// Everything a [`FinanceView`] borrows, owned.
    pub struct World {
        pub context: ChartContext,
        pub scale: PlotScale,
        pub css_width: f64,
        pub css_height: f64,
        pub price_axis_w: f64,
        pub sub_panes: Vec<SubPaneGeom>,
        pub volume_pane: Option<VolumePane>,
        /// The plotted series; `None` plots `context.bars`.
        pub series_bars: Option<Vec<Bar>>,
        pub studies: StudyStore,
        pub shapes: ShapeStore,
        pub trading: TradingStore,
        pub mark_screen: Vec<MarkHit>,
        pub shape_screen: Vec<ShapeHit>,
        pub trading_screen: Vec<TradingHit>,
        pub timescale_mark_screen: Vec<TimescaleMarkHit>,
        pub crosshair: Crosshair,
        pub hover_mark: Option<Mark>,
        pub hover_timescale_mark: Option<TimescaleMark>,
        pub hover_shape_id: Option<String>,
        pub draft: Option<DraftShape>,
        pub selected_shape_id: Option<String>,
        pub selected_trading_line_id: Option<String>,
        pub axis_chrome_rect: Rect,
    }

    impl World {
        /// A `plot_w` × `plot_h` plot at the origin with a 64px price axis
        /// and the 22px time axis under it, showing `context.visible_range`.
        pub fn new(context: ChartContext, plot_w: f64, plot_h: f64, price_min: f64, price_max: f64) -> World {
            let scale = PlotScale {
                plot_l: 0.,
                plot_t: 0.,
                plot_w,
                plot_h,
                price_min,
                price_max,
                pct_base: context.bars.first().map_or(1., |b| b.close),
                visible_range: context.visible_range,
                percent_scale: context.percent_scale,
                log_scale: context.log_scale,
                ..PlotScale::default()
            };
            World {
                context,
                scale,
                css_width: plot_w + 64.,
                css_height: plot_h + 22.,
                price_axis_w: 64.,
                sub_panes: Vec::new(),
                volume_pane: None,
                series_bars: None,
                studies: StudyStore::default(),
                shapes: ShapeStore::new(),
                trading: TradingStore::default(),
                mark_screen: Vec::new(),
                shape_screen: Vec::new(),
                trading_screen: Vec::new(),
                timescale_mark_screen: Vec::new(),
                crosshair: Crosshair::default(),
                hover_mark: None,
                hover_timescale_mark: None,
                hover_shape_id: None,
                draft: None,
                selected_shape_id: None,
                selected_trading_line_id: None,
                axis_chrome_rect: Rect { x: plot_w, y: plot_h, w: 64., h: 22. },
            }
        }

        /// Show bars `from..to` (the context's range and the scale's).
        pub fn show(&mut self, from: f64, to: f64) {
            self.context.visible_range = IndexRange { from, to };
            self.scale.visible_range = IndexRange { from, to };
        }

        pub fn view(&mut self) -> FinanceView<'_> {
            FinanceView {
                scale: self.scale.clone(),
                context: &self.context,
                css_width: self.css_width,
                css_height: self.css_height,
                dpr: 1.,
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
                hover_mark: self.hover_mark.clone(),
                hover_timescale_mark: self.hover_timescale_mark.clone(),
                hover_shape_id: self.hover_shape_id.clone(),
                draft: self.draft.clone(),
                selected_shape_id: self.selected_shape_id.clone(),
                selected_trading_line_id: self.selected_trading_line_id.clone(),
                font_family: "sans-serif".into(),
                axis_tags: Vec::new(),
                axis_chrome_rect: self.axis_chrome_rect,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{context, rgb, same_rgb, series, Em, World};
    use super::*;
    use crate::core::context::{build_feature_set, ChartOptions, IndexRange, OverrideValue};

    const MIN: f64 = 60_000.;
    const HOUR: f64 = 60. * MIN;
    const DAY: f64 = 24. * HOUR;

    /// `Date.UTC(y, m, d, h)`.
    fn utc(y: f64, m: f64, d: f64, h: f64) -> f64 {
        wall_from_fields(y, m, d, h, 0., 0., 0.)
    }

    fn options(timezone: &str, disabled: &[&str], overrides: &[(&str, OverrideValue)]) -> ChartOptions {
        let mut options = ChartOptions {
            timezone: Some(timezone.into()),
            disabled_features: disabled.iter().map(|s| s.to_string()).collect(),
            ..ChartOptions::default()
        };
        for (k, v) in overrides {
            options.overrides.insert(k.to_string(), v.clone());
        }
        options
    }

    /// The upstream tests' `makeContext`: `bars` at `resolution`, all of them visible.
    fn chart(bars: Vec<Bar>, resolution: &str, now: f64, options: ChartOptions) -> ChartContext {
        let mut c = context(options, resolution, now);
        c.features = build_feature_set(&c.options, &Default::default());
        c.visible_range = IndexRange { from: 0., to: (bars.len() as f64 - 1.).max(1.) };
        c.bars = bars;
        c
    }

    // ── Countdown format ─────────────────────────────────────────────────────

    #[test]
    fn countdown_format() {
        let f = format_bar_countdown;
        assert_eq!(f(82_525_000.), "22:55:25", "1D countdown with 82,525 s left reads h:mm:ss");
        assert_eq!(f(59_000.), "0:59", "under a minute reads m:ss");
        assert_eq!(f(3_599_000.), "59:59", "just under an hour stays m:ss");
        assert_eq!(f(HOUR), "1:00:00", "one hour switches to h:mm:ss");
        assert_eq!(f(DAY - 1_000.), "23:59:59", "just under a day stays h:mm:ss");
        assert_eq!(f(4. * DAY + 3. * HOUR + 12. * MIN), "4d 03:12", "a weekly countdown reads Nd hh:mm");
        assert_eq!(f(10. * DAY), "10d 00:00", "whole days keep the hh:mm part");
        assert_eq!(f(-5_000.), "0:00", "negative input clamps to zero");
        assert_eq!(f(1_999.), "0:01", "partial seconds floor");
    }

    // ── Countdown per resolution (1S, 1, 60, 1D, 1W, 1M) ─────────────────────

    #[test]
    fn countdown_per_resolution() {
        let c = bar_countdown_ms;
        let f = |remain: Option<f64>| format_bar_countdown(remain.expect("a countdown"));
        let t = utc(2024., 0., 15., 12.);
        assert_eq!(f(c(t, "1S", t)), "0:01", "1S: a fresh second bar counts one second");
        assert_eq!(f(c(t, "1", t + 55_000.)), "0:05", "1: five seconds left in the minute");
        assert_eq!(f(c(t, "60", t + 20. * MIN)), "40:00", "60: forty minutes left in the hour");
        let day = utc(2024., 0., 15., 0.);
        assert_eq!(f(c(day, "1D", day + HOUR + 4. * MIN + 35_000.)), "22:55:25", "1D: reads 22:55:25, not 1375:25");
        assert_eq!(f(c(day, "1W", day + 2. * DAY + 20. * HOUR + 48. * MIN)), "4d 03:12", "1W: reads Nd hh:mm");
        let feb = utc(2024., 1., 1., 0.);
        assert_eq!(
            bar_close_time(feb, "1M"),
            Ok(utc(2024., 2., 1., 0.)),
            "1M closes at the next calendar month, not after 30 days"
        );
        assert_eq!(f(c(feb, "1M", utc(2024., 1., 20., 0.))), "10d 00:00", "1M: 29-day February counts to 1 March");
        assert_eq!(
            bar_close_time(utc(2024., 0., 31., 0.), "1M"),
            Ok(utc(2024., 1., 29., 0.)),
            "month ends clamp to the shorter month"
        );
        assert_eq!(
            bar_close_time(utc(2024., 0., 1., 0.), "3M"),
            Ok(utc(2024., 3., 1., 0.)),
            "multi-month bars step by calendar months"
        );
        assert_eq!(c(t, "1", t + 150_000.), None, "a bar older than one period after its close is stale: hidden");
        assert_eq!(
            c(t, "1", t + 90_000.),
            Some(30_000.),
            "a quiet market with no tick yet counts down the running period"
        );
        assert_eq!(c(t, "1", t - 30_000.), Some(60_000.), "a clock behind the feed never shows more than one bar");
        assert_eq!(c(day, "1D", day + 3. * DAY), None, "a historical daily series shows no countdown");
        assert_eq!(c(f64::NAN, "1", t), None, "a non-finite bar time hides the countdown");
    }

    // ── Timezone caption ─────────────────────────────────────────────────────

    #[test]
    fn timezone_caption_labels() {
        let jan = utc(2024., 0., 15., 0.);
        let jul = utc(2024., 6., 15., 0.);
        assert_eq!(utc_offset_label("America/New_York", jan), "UTC-5", "New York in winter is UTC-5");
        assert_eq!(utc_offset_label("America/New_York", jul), "UTC-4", "New York in summer follows DST: UTC-4");
        assert_eq!(utc_offset_label("Asia/Kolkata", jan), "UTC+5:30", "half-hour offsets keep their minutes");
        assert_eq!(utc_offset_label("Etc/UTC", jan), "UTC", "UTC has no offset suffix");
        assert_eq!(utc_offset_label("Not/AZone", jan), "Not/AZone", "an unknown zone is shown unchanged");
        let mut measure = |s: &str| s.len() as f64 * 6.;
        assert_eq!(
            timezone_caption("Etc/UTC", jan, 50., &mut measure),
            "Etc/UTC",
            "a name that fits the corner cell is shown in full"
        );
        assert_eq!(
            timezone_caption("America/New_York", jan, 50., &mut measure),
            "UTC-5",
            "a long name abbreviates to its UTC offset"
        );

        let mut exchange = context(options("exchange", &[], &[]), "1", 0.);
        exchange.symbol_info =
            Some(crate::types::LibrarySymbolInfo { timezone: "Asia/Tokyo".into(), ..Default::default() });
        assert_eq!(display_timezone(&exchange), "Asia/Tokyo", "exchange follows the symbol zone");
        let mut none = context(ChartOptions::default(), "1", 0.);
        none.symbol_info = None;
        assert_eq!(display_timezone(&none), "Etc/UTC", "no setting and no symbol falls back to Etc/UTC");
    }

    // ── Corner caption and countdown painting ────────────────────────────────

    /// The anchor of a right-aligned, middle-baseline text (the TypeScript's
    /// fillText x and y): its right edge and its vertical middle.
    fn right_middle(text: &(String, f64, f64, f64)) -> (f64, f64) {
        let (s, x, y, size) = text;
        (x + s.chars().count() as f64 * size * 0.6, y - size * 0.3)
    }

    fn paint_chrome(world: &mut World) -> Em {
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            let mut v = world.view();
            draw_axis_chrome(&mut ctx, &mut v);
        }
        em
    }

    #[test]
    fn corner_caption_and_countdown() {
        let day = utc(2024., 0., 15., 0.);
        let bars = series(30, day - 29. * DAY, DAY, 100., 0.002);
        let now = day + HOUR + 4. * MIN + 35_000.;
        let world_with = |bars: &[Bar], now: f64, options: ChartOptions, min: f64, max: f64| {
            World::new(chart(bars.to_vec(), "1D", now, options), 700., 400., min, max)
        };
        let mut world = world_with(&bars, now, options("Etc/UTC", &[], &[]), 90., 130.);
        let em = paint_chrome(&mut world);
        let texts = em.texts();
        let caption = texts.iter().find(|t| t.0 == "Etc/UTC").expect("the timezone caption is painted");
        let cell = world.axis_chrome_rect;
        let caption_width = 7. * 10. * 0.6;
        let (cx, cy) = right_middle(caption);
        assert!(
            cx <= cell.x + cell.w && cx - caption_width >= cell.x,
            "the caption stays inside the reserved corner cell"
        );
        assert!(cy > cell.y && cy < cell.y + cell.h, "the caption is vertically centred in the time-axis row");

        // The price-scale toggles take the corner cell: the caption moves
        // beside it in the time-axis row and the tick labels stop short of it.
        let mut taken = world_with(&bars, now, options("Etc/UTC", &[], &[]), 90., 130.);
        taken.context.axis_corner_taken = true;
        let em_taken = paint_chrome(&mut taken);
        let moved = em_taken.texts().into_iter().find(|t| t.0 == "Etc/UTC").expect("the moved caption");
        let (mx, my) = right_middle(&moved);
        assert!(
            mx <= taken.axis_chrome_rect.x - 6. && my > cell.y && my < cell.y + cell.h,
            "with the corner cell taken the caption sits in the time-axis row, left of the corner"
        );
        let mut scratch = Em::new();
        {
            let mut ctx = Canvas::new(&mut scratch);
            let v = taken.view();
            assert!(
                time_axis_label_right(&mut ctx, &v) <= mx - caption_width,
                "time-axis labels keep clear of the moved caption"
            );
        }
        {
            let mut ctx = Canvas::new(&mut scratch);
            let v = world.view();
            assert_eq!(
                time_axis_label_right(&mut ctx, &v),
                (v.scale.plot_l + v.scale.plot_w).min(cell.x),
                "with a free corner the labels only avoid the corner cell"
            );
        }
        let countdown = texts
            .iter()
            .find(|t| t.0 == "22:55:25")
            .expect("the 1D countdown reads 22:55:25 through the context clock");
        let (kx, ky) = right_middle(countdown);
        assert!(kx > 700. && kx <= 700. + 64., "the countdown sits on the price axis, not in the time axis");
        let last_y = y_for_price(&world.scale, bars[bars.len() - 1].close);
        assert!(ky > last_y && ky - last_y < 30., "the countdown is a second line directly under the last-price tag");
        assert!(
            !texts.iter().any(|t| {
                let (minutes, _) = t.0.split_once(':').unwrap_or(("", ""));
                minutes.len() >= 3 && minutes.bytes().all(|b| b.is_ascii_digit())
            }),
            "no unbounded minute count is painted"
        );

        // Long zone names abbreviate inside the cell.
        let mut ny = world_with(&bars, now, options("America/New_York", &[], &[]), 90., 130.);
        assert!(
            paint_chrome(&mut ny).texts().iter().any(|t| t.0 == "UTC-5"),
            "America/New_York abbreviates to UTC-5 in a 64px cell"
        );

        // Tag near the bottom edge: the countdown flips above it.
        let mut low = world_with(&bars, now, options("Etc/UTC", &[], &[]), 200., 300.);
        let low_box = countdown_box(&low.view()).expect("a countdown");
        assert!(
            !low_box.below && low_box.rect.y + low_box.rect.h <= 400.,
            "a tag clamped to the bottom edge puts the countdown above it"
        );

        // Stale bars hide the countdown; the caption stays.
        let mut stale = world_with(&bars, day + 5. * DAY, options("Etc/UTC", &[], &[]), 90., 130.);
        let stale_texts: Vec<String> = paint_chrome(&mut stale).texts().into_iter().map(|t| t.0).collect();
        assert_eq!(
            stale_texts,
            vec!["Etc/UTC".to_string()],
            "a stale series shows the caption but no frozen 0:00 countdown"
        );

        // Feature and override gating.
        let off = options("Etc/UTC", &[], &[("mainSeriesProperties.showCountdown", OverrideValue::Bool(false))]);
        let mut off = world_with(&bars, now, off, 90., 130.);
        assert_eq!(countdown_box(&off.view()), None, "mainSeriesProperties.showCountdown=false hides the countdown");
        let blocked =
            options("Etc/UTC", &["countdown"], &[("mainSeriesProperties.showCountdown", OverrideValue::Bool(true))]);
        let mut disabled = world_with(&bars, now, blocked, 90., 130.);
        let (_, warnings) = console::capture(|| {
            assert_eq!(countdown_box(&disabled.view()), None, "the countdown feature stays authoritative");
            countdown_box(&disabled.view());
        });
        assert!(
            warnings.len() == 1 && warnings[0].contains("showCountdown") && warnings[0].contains("disabled_features"),
            "an override the feature set blocks warns once with guidance: {warnings:?}"
        );
        let mut no_tz = world_with(&bars, now, options("Etc/UTC", &["timezone_display", "countdown"], &[]), 90., 130.);
        assert!(paint_chrome(&mut no_tz).rec.ops.is_empty(), "both features disabled paints nothing");

        // Server clock: now() includes the datafeed offset.
        world.context.set_server_time_offset(10_000.);
        assert_eq!(
            countdown_box(&world.view()).map(|b| b.text),
            Some("22:55:15".into()),
            "the countdown follows the server clock offset"
        );
    }

    // ── Timescale marks ──────────────────────────────────────────────────────

    fn mark(id: &str, time: f64, color: &str, label: &str) -> TimescaleMark {
        TimescaleMark { id: id.into(), time, color: color.into(), label: label.into(), tooltip: Vec::new() }
    }

    #[test]
    fn timescale_marks() {
        let t0 = utc(2024., 0., 15., 10.);
        let bars = series(100, t0, MIN, 100., 0.002);
        let mut c = chart(bars, "1", t0 + 99. * MIN + 5_000., options("Etc/UTC", &[], &[]));
        c.visible_range = IndexRange { from: 0., to: 99. };
        let sec = |i: f64| (t0 + i * MIN) / 1000.;
        c.timescale_marks = vec![
            mark("1", sec(20.), "red", "Earnings"),
            mark("2", sec(50.), "#ff9800", "D"),
            mark("3", sec(50.), "blue", "S"),
            mark("4", sec(80.), "green", "A"),
            mark("5", sec(80.), "green", "B"),
            mark("6", sec(80.), "green", "C"),
            mark("7", sec(80.), "green", "D"),
            mark("8", sec(500.), "green", "X"),
        ];
        let mut world = World::new(c, 700., 400., 90., 130.);
        let axis_top = 400.;
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_timescale_marks(&mut ctx, &mut world.view());
        }
        let hits = world.timescale_mark_screen.clone();
        assert_eq!(hits.len(), 6, "every visible mark gets a hit target (the fourth in a stack collapses into +N)");
        assert!(
            hits.iter().all(|h| h.y + h.r <= axis_top && h.y - h.r >= 0.),
            "badges sit above the time axis, never on its tick labels"
        );
        let glyphs: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert!(
            glyphs.contains(&"E".to_string()) && !glyphs.iter().any(|g| g.chars().count() > 2 && g != "+2"),
            "long labels collapse to one glyph instead of overprinting text"
        );
        assert!(glyphs.contains(&"+2".to_string()), "a cluster over three marks shows an overflow badge");
        let first = hits.iter().find(|h| h.mark.id == "1").unwrap();
        assert!((first.x - (20. * (700. / 99.) + 0.5 * (700. / 99.))).abs() < 1e-6, "the badge is centred on its bar");
        assert!(
            em.fills().iter().any(|(_, color)| same_rgb(*color, rgb("#f23645"))),
            "named colours map to TradingView's palette"
        );
        assert_eq!(
            timescale_mark_at(&hits, first.x + 3., first.y - 3., 2.).map(|h| h.mark.id.as_str()),
            Some("1"),
            "hit-testing finds the badge under the pointer"
        );
        assert!(timescale_mark_at(&hits, first.x + 30., first.y, 2.).is_none(), "hit-testing misses empty space");
        let stack: Vec<_> = hits.iter().filter(|h| h.mark.id == "2" || h.mark.id == "3").collect();
        assert!(
            stack.len() == 2 && stack[0].x == stack[1].x && stack[0].y != stack[1].y,
            "marks on the same bar stack vertically"
        );

        // Hover: a ring and a guide line in the mark colour.
        world.hover_timescale_mark = Some(world.context.timescale_marks[0].clone());
        let mut hover = Em::new();
        {
            let mut ctx = Canvas::new(&mut hover);
            draw_timescale_marks(&mut ctx, &mut world.view());
        }
        let red = hover.strokes().iter().filter(|(_, _, color)| same_rgb(*color, rgb("#f23645"))).count();
        assert!(red >= 2, "the hovered badge gets a ring and a guide line");

        // The painter resets stale hit targets every frame.
        world.context.timescale_marks.clear();
        world.timescale_mark_screen.push(hits[0].clone());
        {
            let mut scratch = Em::new();
            let mut ctx = Canvas::new(&mut scratch);
            draw_timescale_marks(&mut ctx, &mut world.view());
        }
        assert!(world.timescale_mark_screen.is_empty(), "the painter resets stale hit targets every frame");
        assert_eq!(timescale_mark_glyph("Earnings"), "E", "glyph: first character of a long label");
        assert_eq!(timescale_mark_glyph("Q1"), "Q1", "glyph: two-character labels are kept");
    }

    #[test]
    fn unsupported_mark_shapes_warn_once() {
        let (_, warnings) = console::capture(|| {
            assert_eq!(mark_shape(Some("hexagon"), None), "circle");
            assert_eq!(mark_shape(Some("hexagon"), None), "circle");
            assert_eq!(mark_shape(Some("earningUp"), Some("https://example.test/logo.png")), "earningUp");
            mark_shape(None, Some("https://example.test/logo.png"));
        });
        assert_eq!(
            warnings.iter().filter(|w| w.contains("hexagon") && w.contains("circle")).count(),
            1,
            "an unsupported mark shape warns once with the supported list"
        );
        assert_eq!(
            warnings.iter().filter(|w| w.contains("imageUrl")).count(),
            1,
            "an unsupported mark image warns once instead of being ignored silently"
        );
    }

    // ── Compare normalisation ────────────────────────────────────────────────

    fn eth_compare(bars: Vec<Bar>) -> CompareSeries {
        CompareSeries {
            id: "compare_ETH_1".into(),
            symbol: "ETH".into(),
            bars,
            color: "#f5a623".into(),
            resolution: None,
        }
    }

    #[test]
    fn compares_normalise_to_their_own_base() {
        let t0 = utc(2024., 0., 15., 10.);
        let btc = series(200, t0, MIN, 74_000., 0.001);
        let eth = series(200, t0, MIN, 2_978., 0.004);
        for mode in ["percent", "price", "log"] {
            let mut c = chart(btc.clone(), "1", t0, options("Etc/UTC", &[], &[]));
            c.percent_scale = mode == "percent";
            c.log_scale = mode == "log";
            c.compare = vec![eth_compare(eth.clone())];
            c.visible_range = IndexRange { from: 60., to: 180. };
            let first = 60;
            let scale_base = PlotScale {
                plot_w: 700.,
                plot_h: 400.,
                price_min: 0.,
                price_max: 1.,
                pct_base: btc[first].close,
                visible_range: c.visible_range,
                percent_scale: mode == "percent",
                log_scale: mode == "log",
                ..PlotScale::default()
            };
            let levels = compare_auto_scale_levels(&scale_base, &c);
            let main_lo = btc[60..=180].iter().map(|b| to_display(&scale_base, b.low)).fold(f64::INFINITY, f64::min);
            let main_hi =
                btc[60..=180].iter().map(|b| to_display(&scale_base, b.high)).fold(f64::NEG_INFINITY, f64::max);
            let lo = levels.iter().copied().fold(main_lo, f64::min);
            let hi = levels.iter().copied().fold(main_hi, f64::max);
            let scale = PlotScale { price_min: lo, price_max: hi, ..scale_base };
            let projections = project_compares(&scale, &c);
            let projection = &projections[0];
            assert_eq!(
                projection.base, eth[first].close,
                "{mode}: the compare is normalised to its own close at the first visible bar"
            );
            let start = projection.points.iter().find(|p| p.logical == first as f64).unwrap();
            assert!(
                (y_for_price(&scale, start.price) - y_for_price(&scale, btc[first].close)).abs() < 1e-6,
                "{mode}: compare y at the first visible bar equals the main series y"
            );
            let ys: Vec<f64> = projection
                .points
                .iter()
                .filter(|p| p.logical >= first as f64 && p.logical <= 180.)
                .map(|p| y_for_price(&scale, p.price))
                .collect();
            assert!(
                ys.iter().all(|y| *y >= -1e-6 && *y <= 400. + 1e-6),
                "{mode}: with compares in autoscale ETH (≈3,000) stays inside a BTC (≈74,000) plot"
            );
            assert!(projection.points.len() <= 125, "{mode}: only the visible window (±1 bar) is projected");
            let label = compare_axis_label(&scale, projection).unwrap();
            if mode == "percent" {
                let body = label.strip_suffix('%').unwrap();
                let (int, frac) = body[1..].split_once('.').unwrap();
                assert!(
                    (body.starts_with('+') || body.starts_with('-'))
                        && !int.is_empty()
                        && int.bytes().all(|b| b.is_ascii_digit())
                        && frac.len() == 2
                        && frac.bytes().all(|b| b.is_ascii_digit()),
                    "percent mode labels the compare with its own percent change: {label}"
                );
            } else {
                assert_eq!(
                    label,
                    js_to_fixed(eth[eth.len() - 1].close, 2),
                    "{mode}: price modes label the compare with its own price"
                );
            }
        }

        // Painter: the line is drawn from the projection and queues a compare axis tag.
        let mut c = chart(btc.clone(), "1", t0, options("Etc/UTC", &[], &[]));
        c.percent_scale = true;
        c.compare = vec![eth_compare(eth.clone())];
        c.visible_range = IndexRange { from: 60., to: 180. };
        let mut world = World::new(c, 700., 400., -20., 20.);
        world.scale.pct_base = btc[60].close;
        let mut em = Em::new();
        let tags = {
            let mut ctx = Canvas::new(&mut em);
            let mut v = world.view();
            draw_compare(&mut ctx, &mut v);
            v.axis_tags
        };
        let line = em.strokes().into_iter().find(|(_, _, color)| same_rgb(*color, rgb("#f5a623")));
        assert!(line.is_some_and(|(path, _, _)| path.subpaths[0].points.len() > 100), "the compare line is stroked");
        assert!(
            tags.len() == 1
                && tags[0].source.kind == AxisTagSourceKind::Compare
                && tags[0].source.id.as_deref() == Some("compare_ETH_1"),
            "the compare queues its last-value axis tag"
        );

        // A compare still loaded at another resolution is skipped until reloaded.
        world.context.compare[0].resolution = Some("5".into());
        assert_eq!(
            project_compares(&world.scale, &world.context).len(),
            0,
            "a compare at a stale resolution is not painted against the new axis"
        );
        world.context.compare[0].resolution = Some("1".into());
        assert_eq!(
            project_compares(&world.scale, &world.context).len(),
            1,
            "a compare at the chart resolution is painted"
        );
        world.context.compare[0].bars = eth.iter().map(|b| Bar { time: b.time + 10. * DAY, ..*b }).collect();
        assert_eq!(
            project_compares(&world.scale, &world.context).len(),
            0,
            "a compare with no data in the visible window is skipped"
        );
    }

    #[test]
    fn time_navigator_needs_room_and_the_feature() {
        let t0 = utc(2024., 0., 15., 10.);
        let mut world = World::new(
            chart(series(50, t0, MIN, 100., 0.01), "1", t0, options("Etc/UTC", &[], &[])),
            700.,
            400.,
            90.,
            130.,
        );
        assert_eq!(time_navigator_top(&world.view()), None, "off unless the time_navigator feature is on");
        world.context.features.insert("time_navigator".into());
        assert_eq!(time_navigator_top(&world.view()), Some(400. - NAVIGATOR_H));
        assert_eq!(
            timescale_mark_row_y(&world.view()),
            400. - NAVIGATOR_H - BADGE_R - 3.,
            "badges sit above the navigator"
        );
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_time_navigator(&mut ctx, &mut world.view());
        }
        assert_eq!(em.rects().len(), 2, "the strip and the visible window");
        assert_eq!(em.strokes()[0].0.subpaths[0].points.len(), 50, "one point per bar");
    }
}
