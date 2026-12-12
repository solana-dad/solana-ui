//! Port of raze-charts `src/engine/paint/candles.ts`.
//!
//! Main-series painters: candles, hollow candles, OHLC bars, columns,
//! baseline (and, through [`draw_price_series`], line and area; Heikin Ashi
//! paints its transformed bars as candles).
//!
//! Candles and bars paint in device pixels through `pixel.rs` (AD-04): the
//! wick is one hairline (`max(1, floor(dpr))` device pixels) and the body
//! width has the wick's parity, so every body sits symmetrically around its
//! wick at any DPR. All main-series painters clip to the price pane; a wick
//! that autoscale trims shows a small arrowhead at the pane edge instead of
//! bleeding into the volume pane or sub-panes. Wick, border, body and
//! arrowhead never overlap, so each candle pixel is painted once and
//! translucent colours blend only with what is behind the candle.

use crate::canvas::Canvas;
use crate::core::context::OverrideValue;
use crate::engine::layout::CANDLE_MAX_WIDTH;
use crate::engine::paint::line_area::draw_line_area;
use crate::engine::paint::pixel::{
    clip_to_rect, device_line_width, fill_rect_border, line_start, with_bitmap_space, BitmapSpace, DeviceRect,
};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{bar_spacing, x_for_index, y_for_price};
use crate::studies::console;
use crate::types::{Bar, ChartStyleName};
use crate::util::format::{js_number_to_string, js_round};

/// Keep an OHLC body discernible when a short plot maps open and close to
/// the same (or adjacent) pixel. Two CSS pixels remain clear on high-DPI
/// canvases without materially changing normally sized candles.
const MIN_CANDLE_BODY_HEIGHT: f64 = 2.;
const THIN_DOJI_TICK_HALF_WIDTH: f64 = 1.;
/// Candle bodies take this share of the bar spacing (capped by CANDLE_MAX_WIDTH).
const BODY_SPACING_RATIO: f64 = 0.74;
/// Bodies narrower than this many hairlines are painted without a border.
const BORDER_MIN_BODY_HAIRLINES: f64 = 3.;
/// Rows of the arrowhead drawn where the pane edge trims a wick.
const CLIP_MARKER_ROWS: usize = 3;

/// Per-frame horizontal geometry shared by every candle, bar, column and volume bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CandleColumns {
    /// Device width of a wick / OHLC stem (one hairline).
    pub wick_w: f64,
    /// Device width of a body; `body_w - wick_w` is even, so the wick is centred.
    pub body_w: f64,
    /// Bodies would be no wider than the wick: paint wick-only "thin" candles.
    pub thin: bool,
    /// Whole device pixels between two bar centres (at least 1).
    pub slot: f64,
}

/// Horizontal candle geometry for a bar spacing, in device pixels.
///
/// The body is the width nearest to `spacing × 0.74` (capped at
/// CANDLE_MAX_WIDTH) that has the wick's parity, leaving at least one
/// hairline between neighbouring bodies, so `left margin === right margin`
/// around the wick and every visible body has the same width.
pub fn candle_columns(spacing_css: f64, hpr: f64) -> CandleColumns {
    let wick_w = device_line_width(1., hpr);
    let slot = (spacing_css * hpr).floor().max(1.);
    let target = CANDLE_MAX_WIDTH.min(spacing_css * BODY_SPACING_RATIO).max(1.) * hpr;
    // Nearest width with the wick's parity; ties go to the narrower body.
    let below = wick_w.max(wick_w + 2. * ((target - wick_w) / 2.).floor());
    let above = below + 2.;
    let mut body_w = if above - target < target - below { above } else { below };
    let cap = slot - wick_w;
    if body_w > cap {
        body_w = wick_w.max(cap - (cap - wick_w) % 2.);
    }
    CandleColumns { wick_w, body_w, thin: body_w <= wick_w, slot }
}

/// Device column where a bar's wick starts.
pub fn wick_column(s: &BitmapSpace<'_, '_>, cols: &CandleColumns, x: f64) -> f64 {
    line_start(s.x(x), cols.wick_w)
}

/// Device column where a bar's body starts (centred on its wick).
pub fn body_left(s: &BitmapSpace<'_, '_>, cols: &CandleColumns, x: f64) -> f64 {
    wick_column(s, cols, x) - (cols.body_w - cols.wick_w) / 2.
}

/// A bar with a finite OHLC that this scale can place (log needs positive prices).
fn paintable(v: &FinanceView<'_>, b: &Bar) -> bool {
    if !b.open.is_finite() || !b.high.is_finite() || !b.low.is_finite() || !b.close.is_finite() {
        return false;
    }
    // Log scale can't place non-positive opens/closes; the plot scale falls back
    // for such data. Lows at or below zero still draw (to the pane edge).
    !v.scale.log_scale || (b.open > 0. && b.close > 0.)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rows {
    /// Top/bottom device rows of the full high–low extent.
    high: f64,
    low: f64,
    /// Top/bottom device rows of the body.
    top: f64,
    bottom: f64,
}

fn candle_rows(s: &BitmapSpace<'_, '_>, v: &FinanceView<'_>, b: &Bar, min_body_rows: f64) -> Rows {
    let y_o = y_for_price(&v.scale, b.open);
    let y_c = y_for_price(&v.scale, b.close);
    let mut top = s.y(y_o.min(y_c));
    let mut bottom = s.y(y_o.max(y_c));
    if bottom - top < min_body_rows {
        // Centre an enlarged body on the actual open/close values so the visual
        // minimum does not imply a direction or shift a tiny candle's price.
        top = s.y((y_o + y_c) / 2. - min_body_rows / (2. * s.vpr));
        bottom = top + min_body_rows;
    }
    let high = top.min(s.y(y_for_price(&v.scale, b.high)));
    let low = bottom.max(s.y(y_for_price(&v.scale, b.low)));
    Rows { high, low, top, bottom }
}

/// Arrowhead at the pane edge for a wick that the pane clips. Only drawn
/// while the price scale autoscales (autoscale deliberately trims long
/// wicks) and the body is on screen, so a user-dragged scale does not sprout
/// markers.
fn draw_clip_markers(
    s: &mut BitmapSpace<'_, '_>,
    clip: DeviceRect,
    rows: Rows,
    wick_l: f64,
    wick_w: f64,
    max_extend: f64,
) {
    if rows.bottom <= clip.y || rows.top >= clip.y + clip.h {
        return;
    }
    let step = s.hpr.floor().max(1.);
    let row_h = s.line_h(1.);
    let extend = (step * (CLIP_MARKER_ROWS - 1) as f64).min(max_extend);
    if extend <= 0. {
        return;
    }
    // The wick already fills its own column and the body its rows: paint only
    // the arrowhead's sides, so a translucent wick colour never doubles up.
    let side = |s: &mut BitmapSpace<'_, '_>, y: f64, e: f64| {
        s.rect(wick_l - e, y, e, row_h);
        s.rect(wick_l + wick_w, y, e, row_h);
    };
    s.ctx.begin_path();
    for k in 1..CLIP_MARKER_ROWS {
        let k = k as f64;
        let e = extend.min(k * step);
        let top = clip.y + k * row_h;
        let bottom = clip.y + clip.h - (k + 1.) * row_h;
        if rows.high < clip.y && top + row_h <= rows.top {
            side(s, top, e);
        }
        if rows.low > clip.y + clip.h && bottom >= rows.bottom {
            side(s, bottom, e);
        }
    }
    s.ctx.fill();
}

/// The bars a painter walks: the visible range, one bar of margin either
/// side, within the series (`start..=end`; empty when `end < start`).
pub(crate) fn visible_bar_range(v: &FinanceView<'_>, len: usize) -> (i64, i64) {
    let range = v.scale.visible_range;
    let start = (range.from.floor() - 1.).max(0.);
    let end = (len as f64 - 1.).min(range.to.ceil() + 1.);
    (start as i64, end as i64)
}

/// The bar at index `i` of a walk, if any.
fn bar_at(bars: &[Bar], i: i64) -> Option<&Bar> {
    usize::try_from(i).ok().and_then(|i| bars.get(i))
}

/// Clip to the price pane in device pixels; every main-series painter does this.
fn clip_to_plot(s: &mut BitmapSpace<'_, '_>, v: &FinanceView<'_>) -> DeviceRect {
    let p = &v.scale;
    clip_to_rect(s, p.plot_l, p.plot_t, p.plot_w, p.plot_h)
}

pub fn draw_candles(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, bars: &[Bar], hollow: bool) {
    if bars.is_empty() {
        return;
    }
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let (start, end) = visible_bar_range(v, bars.len());
    let mark_clipped = v.context.auto_scale_price;

    with_bitmap_space(ctx, v.dpr, |s| {
        let clip = clip_to_plot(s, v);
        let cols = candle_columns(bar_spacing(&v.scale), s.hpr);
        let CandleColumns { wick_w, body_w, thin, .. } = cols;
        let bw = s.line_w(1.);
        let bh = s.line_h(1.);
        let min_body_rows = if thin { 0. } else { js_round(MIN_CANDLE_BODY_HEIGHT * s.vpr).max(1.) };
        let with_border = !thin && body_w >= BORDER_MIN_BODY_HAIRLINES * bw;
        let doji_extend = s.line_w(THIN_DOJI_TICK_HALF_WIDTH);
        let doji_fits = cols.slot >= wick_w + 2. * doji_extend + 1.;

        for i in start..=end {
            let Some(b) = bar_at(bars, i).filter(|b| paintable(v, b)) else {
                continue;
            };
            let up = b.close >= b.open;
            let x = x_for_index(&v.scale, i as f64);
            let wl = wick_column(s, &cols, x);
            let rows = candle_rows(s, v, b, min_body_rows);

            s.ctx.set_fill_style(if up { &t.wick_up } else { &t.wick_down });
            if thin {
                // A thin body is a hairline in the body colour in line with the wick;
                // a doji becomes a small horizontal tick so it does not vanish into
                // the wick. The wick stops at the body, as for full candles.
                let doji = rows.bottom - rows.top < bh;
                let e = if doji && doji_fits { doji_extend } else { 0. };
                let top = if doji {
                    let mid = (y_for_price(&v.scale, b.open) + y_for_price(&v.scale, b.close)) / 2.;
                    line_start(s.y(mid), bh)
                } else {
                    rows.top
                };
                let bottom = if doji { top + bh } else { rows.bottom };
                if top > rows.high {
                    s.fill_rect(wl, rows.high, wick_w, top - rows.high);
                }
                if rows.low > bottom {
                    s.fill_rect(wl, bottom, wick_w, rows.low - bottom);
                }
                s.ctx.set_fill_style(if up { &t.candle_up } else { &t.candle_down });
                s.fill_rect(wl - e, top, wick_w + 2. * e, bottom - top);
                continue;
            }

            // Neither the wick nor the border is painted under the body fill, so a
            // translucent body blends only with what is behind the candle.
            if rows.top > rows.high {
                s.fill_rect(wl, rows.high, wick_w, rows.top - rows.high);
            }
            if rows.low > rows.bottom {
                s.fill_rect(wl, rows.bottom, wick_w, rows.low - rows.bottom);
            }
            if mark_clipped {
                draw_clip_markers(s, clip, rows, wl, wick_w, (body_w - wick_w) / 2.);
            }

            let body = DeviceRect { x: wl - (body_w - wick_w) / 2., y: rows.top, w: body_w, h: rows.bottom - rows.top };
            let border = if up { &t.border_up } else { &t.border_down };
            if hollow && up {
                s.ctx.set_fill_style(border);
                fill_rect_border(s, body, bw, bh);
                continue;
            }
            let fill = if up { &t.candle_up } else { &t.candle_down };
            if with_border && border != fill {
                // Frame and fill tile the body without overlapping. A body too short
                // for an interior is all border (fill_rect_border fills it whole).
                s.ctx.set_fill_style(border);
                fill_rect_border(s, body, bw, bh);
                if body.w > 2. * bw && body.h > 2. * bh {
                    s.ctx.set_fill_style(fill);
                    s.fill_rect(body.x + bw, body.y + bh, body.w - 2. * bw, body.h - 2. * bh);
                }
            } else {
                s.ctx.set_fill_style(fill);
                s.fill_rect(body.x, body.y, body.w, body.h);
            }
        }
    });
}

const THIN_BARS_OVERRIDE: &str = "mainSeriesProperties.barStyle.thinBars";

/// TradingView's `mainSeriesProperties.barStyle.thinBars` (default true):
/// OHLC bars are one hairline wide. `false` thickens stems and ticks with the
/// zoom. A value that is not a boolean warns once per overrides map.
fn thin_bars_option(v: &FinanceView<'_>) -> bool {
    let overrides = &v.context.options.overrides;
    match overrides.get(THIN_BARS_OVERRIDE) {
        None => true,
        Some(OverrideValue::Bool(value)) => *value,
        Some(other) => {
            let got = match other {
                OverrideValue::Number(n) => js_number_to_string(*n),
                OverrideValue::Text(text) => serde_json::to_string(text).unwrap_or_else(|_| text.clone()),
                OverrideValue::Bool(b) => b.to_string(),
            };
            let key = format!("thinBars:{:p}", overrides as *const _);
            console::warn_once_by(
                &key,
                format!(
                    "[raze-charts] overrides[\"{THIN_BARS_OVERRIDE}\"] must be a boolean; got {got}. Using true (thin bars)."
                ),
            );
            true
        }
    }
}

pub fn draw_ohlc_bars(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, bars: &[Bar]) {
    if bars.is_empty() {
        return;
    }
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let spacing = bar_spacing(&v.scale);
    let (start, end) = visible_bar_range(v, bars.len());
    let thin_bars = thin_bars_option(v);
    let mark_clipped = v.context.auto_scale_price;

    with_bitmap_space(ctx, v.dpr, |s| {
        let clip = clip_to_plot(s, v);
        let hair = s.line_w(1.);
        let slot = (spacing * s.hpr).floor().max(1.);
        // Thick bars grow with the zoom (about a sixth of the spacing, at most
        // three CSS pixels) and never drop below one hairline.
        let stem_w = if thin_bars { hair } else { hair.max(s.line_w(3.).min((slot / 6.).floor())) };
        let tick_h = if thin_bars { s.line_h(1.) } else { s.line_h(1.).max(js_round((stem_w / s.hpr) * s.vpr)) };
        // Ticks reach about 35 % of the spacing (2..8 CSS px) but always leave a
        // hairline between neighbouring bars.
        let wanted = js_round(8_f64.min(spacing * 0.35).max(2.) * s.hpr);
        let tick_w = wanted.min(((slot - stem_w - hair) / 2.).floor()).max(0.);

        for i in start..=end {
            let Some(b) = bar_at(bars, i).filter(|b| paintable(v, b)) else {
                continue;
            };
            let up = b.close >= b.open;
            let x = x_for_index(&v.scale, i as f64);
            let left = line_start(s.x(x), stem_w);
            let open_row = line_start(s.y(y_for_price(&v.scale, b.open)), tick_h);
            let close_row = line_start(s.y(y_for_price(&v.scale, b.close)), tick_h);
            let high = s.y(y_for_price(&v.scale, b.high)).min(open_row).min(close_row);
            let low = s.y(y_for_price(&v.scale, b.low)).max(open_row + tick_h).max(close_row + tick_h);

            s.ctx.set_fill_style(if up { &t.candle_up } else { &t.candle_down });
            s.ctx.begin_path();
            s.rect(left, high, stem_w, low - high);
            if tick_w > 0. {
                s.rect(left - tick_w, open_row, tick_w, tick_h);
                s.rect(left + stem_w, close_row, tick_w, tick_h);
            }
            s.ctx.fill();
            if mark_clipped {
                let body_top = open_row.min(close_row);
                let body_bottom = open_row.max(close_row) + tick_h;
                draw_clip_markers(
                    s,
                    clip,
                    Rows { high, low, top: body_top, bottom: body_bottom },
                    left,
                    stem_w,
                    tick_w,
                );
            }
        }
    });
}

pub fn draw_columns(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, bars: &[Bar]) {
    if bars.is_empty() {
        return;
    }
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let (start, end) = visible_bar_range(v, bars.len());
    with_bitmap_space(ctx, v.dpr, |s| {
        let clip = clip_to_plot(s, v);
        let cols = candle_columns(bar_spacing(&v.scale), s.hpr);
        // Columns grow from the bottom of the price pane, whatever the scale mode.
        let base = clip.y + clip.h;
        for i in start..=end {
            let Some(b) = bar_at(bars, i) else {
                continue;
            };
            if !b.close.is_finite() || !b.open.is_finite() {
                continue;
            }
            if v.scale.log_scale && b.close <= 0. {
                continue;
            }
            let up = b.close >= b.open;
            let top = (base - s.line_h(1.)).min(s.y(y_for_price(&v.scale, b.close)));
            s.ctx.set_fill_style(if up { &t.candle_up } else { &t.candle_down });
            let left = body_left(s, &cols, x_for_index(&v.scale, i as f64));
            s.fill_rect(left, top, cols.body_w, base - top);
        }
    });
}

/// A close the current scale can place: finite, and positive on a log scale.
pub fn plottable_close(v: &FinanceView<'_>, close: Option<f64>) -> bool {
    close.is_some_and(|c| c.is_finite() && (!v.scale.log_scale || c > 0.))
}

pub fn draw_baseline(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let bars = v.series_bars;
    if bars.is_empty() {
        return;
    }
    let view: &FinanceView<'_> = v;
    let t = &view.context.theme;
    let s = &view.scale;
    let (start, end) = visible_bar_range(view, bars.len());
    let first = bar_at(bars, s.visible_range.from.floor().max(0.) as i64);
    let base = match first {
        Some(first) if plottable_close(view, Some(first.close)) => first.close,
        _ => 0.,
    };
    let y_base = y_for_price(s, base);
    let stroke = |ctx: &mut Canvas<'_>| {
        ctx.begin_path();
        let mut started = false;
        for i in start..=end {
            let Some(b) = bar_at(bars, i).filter(|b| plottable_close(view, Some(b.close))) else {
                started = false;
                continue;
            };
            let x = x_for_index(s, i as f64);
            let y = y_for_price(s, b.close);
            if !started {
                ctx.move_to(x, y);
                started = true;
            } else {
                ctx.line_to(x, y);
            }
        }
    };
    ctx.save();
    ctx.begin_path();
    ctx.rect(s.plot_l, s.plot_t, s.plot_w, s.plot_h);
    ctx.clip();
    ctx.save();
    ctx.begin_path();
    ctx.rect(s.plot_l, s.plot_t, s.plot_w, (y_base - s.plot_t).max(0.));
    ctx.clip();
    stroke(ctx);
    ctx.line_to(x_for_index(s, end as f64), y_base);
    ctx.line_to(x_for_index(s, start as f64), y_base);
    ctx.close_path();
    ctx.set_fill_style(&t.candle_up);
    ctx.set_global_alpha(0.16);
    ctx.fill();
    ctx.restore();
    ctx.save();
    ctx.begin_path();
    ctx.rect(s.plot_l, y_base, s.plot_w, (s.plot_t + s.plot_h - y_base).max(0.));
    ctx.clip();
    stroke(ctx);
    ctx.line_to(x_for_index(s, end as f64), y_base);
    ctx.line_to(x_for_index(s, start as f64), y_base);
    ctx.close_path();
    ctx.set_fill_style(&t.candle_down);
    ctx.set_global_alpha(0.16);
    ctx.fill();
    ctx.restore();
    ctx.restore();
    draw_line_area(ctx, v, false);
}

/// The main series in the chart's style.
pub fn draw_price_series(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let style = v.context.chart_style;
    let bars = v.series_bars;
    match style {
        ChartStyleName::Line => draw_line_area(ctx, v, false),
        ChartStyleName::Area => draw_line_area(ctx, v, true),
        ChartStyleName::Baseline => draw_baseline(ctx, v),
        ChartStyleName::Columns => draw_columns(ctx, v, bars),
        ChartStyleName::Bars => draw_ohlc_bars(ctx, v, bars),
        ChartStyleName::Candles | ChartStyleName::HeikinAshi | ChartStyleName::HollowCandles => {
            draw_candles(ctx, v, bars, style == ChartStyleName::HollowCandles)
        }
    }
}

/// What the pixel-geometry tests of the main-series painters share.
#[cfg(test)]
pub(crate) mod pixel_testing {
    use std::collections::HashMap;

    use crate::canvas::{Op, Recording, Rect};
    use crate::core::context::{IndexRange, ThemeColors};
    use crate::engine::paint::axes::testing::{context, fixture, Fixture, ViewOptions};
    use crate::types::Bar;

    pub(crate) const UP: &str = "#00aa00";
    pub(crate) const DOWN: &str = "#aa0000";
    pub(crate) const WICK_UP: &str = "#00bb00";
    pub(crate) const WICK_DOWN: &str = "#bb0000";
    pub(crate) const BORDER_UP: &str = "#00cc00";
    pub(crate) const BORDER_DOWN: &str = "#cc0000";
    pub(crate) const VOL: &str = "#0000aa";
    pub(crate) const LINE: &str = "#aaaa00";

    /// The tests' theme: every role its own colour.
    pub(crate) fn theme() -> ThemeColors {
        ThemeColors {
            pane_background: "#000000".into(),
            vert_grid: "#010101".into(),
            horz_grid: "#020202".into(),
            crosshair: "#030303".into(),
            scale_text: "#040404".into(),
            scale_background: "#000000".into(),
            scale_line: "#050505".into(),
            candle_up: UP.into(),
            candle_down: DOWN.into(),
            border_up: UP.into(),
            border_down: DOWN.into(),
            wick_up: WICK_UP.into(),
            wick_down: WICK_DOWN.into(),
            vol_up: VOL.into(),
            vol_down: VOL.into(),
            line_color: Some(LINE.into()),
            drawing_default: None,
            handle_fill: None,
            handle_stroke: None,
            label_background: None,
            label_text: None,
            show_price_scale_crosshair_label: true,
            show_time_scale_crosshair_label: true,
        }
    }

    pub(crate) fn ohlc(time: f64, open: f64, close: f64, high: f64, low: f64) -> Bar {
        Bar { time, open, high, low, close, volume: None }
    }

    /// pixel-geometry.mjs' `view(bars)`: a 580 × 338 plot over 80..130 at
    /// DPR `dpr`, showing every bar.
    pub(crate) fn px_view(bars: Vec<Bar>, dpr: f64) -> Fixture {
        let n = bars.len() as f64;
        let mut c = context(bars, "1", None);
        c.theme = theme();
        c.volume_mode = crate::types::VolumeMode::Hidden;
        let mut fx = fixture(
            c,
            ViewOptions {
                plot_w: 580.,
                plot_h: 338.,
                to: Some(n),
                price_min: 80.,
                price_max: 130.,
                ..ViewOptions::default()
            },
        );
        fx.dpr = dpr;
        fx
    }

    pub(crate) fn set_range(fx: &mut Fixture, from: f64, to: f64) {
        fx.context.visible_range = IndexRange { from, to };
    }

    /// The filled rectangles in `color` (any colour when `None`).
    pub(crate) fn fill_rects(rec: &Recording, color: Option<&str>) -> Vec<Rect> {
        rec.ops
            .iter()
            .filter_map(|op| match op {
                Op::FillRect { rect, color: c, .. } if color.is_none_or(|want| c.to_hex() == want) => Some(*rect),
                _ => None,
            })
            .collect()
    }

    /// Device pixel → how many fills covered it (filled rectangles and the
    /// rectangles of filled paths; the painters fill whole-pixel rectangles).
    pub(crate) fn paints(rec: &Recording, dpr: f64) -> HashMap<(i64, i64), u32> {
        let mut out = HashMap::new();
        let mut paint = |r: Rect| {
            let (x0, y0) = ((r.x * dpr).round() as i64, (r.y * dpr).round() as i64);
            let (x1, y1) = (((r.x + r.w) * dpr).round() as i64, ((r.y + r.h) * dpr).round() as i64);
            for py in y0..y1 {
                for px in x0..x1 {
                    *out.entry((px, py)).or_insert(0) += 1;
                }
            }
        };
        for op in &rec.ops {
            match op {
                Op::FillRect { rect, .. } => paint(*rect),
                Op::FillPath { path, .. } => {
                    for sub in &path.subpaths {
                        let p = crate::canvas::Path { subpaths: vec![sub.clone()] };
                        if let Some(b) = p.bounds() {
                            paint(b);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::pixel_testing::*;
    use super::*;
    use crate::canvas::Op;
    use crate::engine::paint::axes::testing::{record, Fixture};
    use crate::engine::paint::last_price::draw_last_price;

    fn paint(
        fx: &mut Fixture,
        painter: impl FnOnce(&mut Canvas<'_>, &mut FinanceView<'_>),
    ) -> crate::canvas::Recording {
        let dpr = fx.dpr;
        record(6., dpr, |ctx| painter(ctx, &mut fx.view()))
    }

    // pixel-geometry.mjs: "candle columns".
    #[test]
    fn candle_bodies_share_the_wick_parity_and_never_touch() {
        for dpr in [1., 1.25, 1.5, 1.75, 2., 3.] {
            let mut checked = 0;
            let mut spacing = 1.5;
            while spacing <= 64. {
                let c = candle_columns(spacing, dpr);
                assert_eq!((c.body_w - c.wick_w) % 2., 0., "body/wick parity differs at spacing {spacing}, DPR {dpr}");
                assert!(c.body_w >= c.wick_w, "body narrower than the wick at spacing {spacing}, DPR {dpr}");
                assert!(c.thin || c.body_w <= c.slot - c.wick_w, "bodies touch at spacing {spacing}, DPR {dpr}");
                assert!(c.body_w <= (18. * dpr).ceil() + 1., "body exceeds CANDLE_MAX_WIDTH at DPR {dpr}");
                checked += 1;
                spacing += 0.37;
            }
            assert!(checked > 100);
        }
        assert_eq!(
            candle_columns(9.21, 1.),
            CandleColumns { wick_w: 1., body_w: 7., thin: false, slot: 9. },
            "default spacing gives an odd 7px body around a 1px wick"
        );
        assert_eq!(candle_columns(4., 1.).body_w, 3., "spacing 4 keeps a 3px body (thin bars start below 4px)");
        assert!(candle_columns(3.5, 1.).thin, "spacing below 4px at DPR 1 paints thin candles");
        assert!(!candle_columns(3.5, 2.).thin, "the same spacing at DPR 2 has room for real bodies");
    }

    /// Points joined by the stroked paths (a run of n points has n - 1 joins).
    fn line_joins(rec: &crate::canvas::Recording) -> usize {
        rec.ops
            .iter()
            .filter_map(|op| match op {
                Op::StrokePath { path, .. } => Some(path.subpaths.iter().map(|s| s.points.len() - 1).sum::<usize>()),
                _ => None,
            })
            .sum()
    }

    // pixel-geometry.mjs: "All-negative (-80..-60) and zero-crossing bars".
    #[test]
    fn negative_and_zero_crossing_prices_paint() {
        for (name, lo, hi) in [("negative", -80_i32, -60_i32), ("zero-crossing", -10, 10)] {
            let span = hi - lo;
            let bars: Vec<Bar> = (0..20)
                .map(|i| {
                    let open = f64::from(lo + (i * 7) % span);
                    let close = f64::from(lo + (i * 11 + 3) % span);
                    Bar {
                        time: f64::from(i),
                        open,
                        close,
                        high: open.max(close) + 1.,
                        low: open.min(close) - 1.,
                        volume: Some(1.),
                    }
                })
                .collect();
            let mut fx = px_view(bars.clone(), 1.);
            fx.scale.price_min = f64::from(lo) - 5.;
            fx.scale.price_max = f64::from(hi) + 5.;
            let candles = paint(&mut fx, |ctx, v| draw_candles(ctx, v, &bars, false));
            let bodies = fill_rects(&candles, Some(UP)).len() + fill_rects(&candles, Some(DOWN)).len();
            assert_eq!(bodies, bars.len(), "{name}: every candle body paints");
            let wicks = fill_rects(&candles, Some(WICK_UP)).len() + fill_rects(&candles, Some(WICK_DOWN)).len();
            assert!(wicks >= bars.len(), "{name}: wicks paint to the real (non-positive) lows");

            let line = paint(&mut fx, |ctx, v| draw_line_area(ctx, v, false));
            assert_eq!(line_joins(&line), bars.len() - 1, "{name}: the line joins every close");

            let pill = paint(&mut fx, draw_last_price);
            let want = format!("{:.2}", bars.last().unwrap().close);
            assert!(
                pill.texts().contains(&want.as_str()),
                "{name}: the last-price pill shows {want} ({:?})",
                pill.texts()
            );
        }
    }

    // pixel-geometry.mjs: "Whitespace: non-finite OHLC values are skipped, not painted as zero".
    #[test]
    fn whitespace_bars_are_skipped() {
        let bars = vec![
            ohlc(0., 100., 110., 115., 95.),
            ohlc(1., f64::NAN, f64::NAN, f64::NAN, f64::NAN),
            ohlc(2., 110., 100., 115., 95.),
        ];
        let mut fx = px_view(bars.clone(), 1.);
        let rec = paint(&mut fx, |ctx, v| draw_candles(ctx, v, &bars, false));
        assert_eq!(
            fill_rects(&rec, Some(UP)).len() + fill_rects(&rec, Some(DOWN)).len(),
            2,
            "non-finite bars are whitespace"
        );
        // A whitespace bar breaks the line: two runs (of two closes each, as a
        // one-point run strokes nothing).
        let bars = vec![
            ohlc(0., 100., 110., 115., 95.),
            ohlc(1., 100., 105., 115., 95.),
            ohlc(2., f64::NAN, f64::NAN, f64::NAN, f64::NAN),
            ohlc(3., 110., 100., 115., 95.),
            ohlc(4., 110., 104., 115., 95.),
        ];
        let mut fx = px_view(bars, 1.);
        let line = paint(&mut fx, |ctx, v| draw_line_area(ctx, v, false));
        let runs: usize = line
            .ops
            .iter()
            .map(|op| match op {
                Op::StrokePath { path, .. } => path.subpaths.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(runs, 2, "a whitespace bar breaks the line");
    }

    // pixel-geometry.mjs: "Log scale: non-positive closes cannot be placed and are skipped".
    #[test]
    fn log_scale_skips_non_positive_closes() {
        let bars = vec![ohlc(0., 1., 2., 3., 0.5), ohlc(1., 2., -1., 3., -2.)];
        let mut fx = px_view(bars.clone(), 1.);
        fx.context.log_scale = true;
        fx.scale.price_min = -1.;
        fx.scale.price_max = 1.;
        let rec = paint(&mut fx, |ctx, v| draw_candles(ctx, v, &bars, false));
        assert_eq!(
            fill_rects(&rec, Some(UP)).len() + fill_rects(&rec, Some(DOWN)).len(),
            1,
            "log scale skips a candle with a non-positive close"
        );
        let last = paint(&mut fx, draw_last_price);
        assert!(last.texts().is_empty(), "log scale omits a non-positive last price");
    }

    // pixel-geometry.mjs: "Every main-series style clips to the price pane".
    #[test]
    fn every_style_clips_to_the_price_pane() {
        let bars = vec![Bar { time: 0., open: 100., close: 110., high: 400., low: -300., volume: Some(1.) }];
        type Painter = fn(&mut Canvas<'_>, &mut FinanceView<'_>);
        let painters: [(&str, Painter); 7] = [
            ("candles", |ctx, v| {
                let bars = v.series_bars;
                draw_candles(ctx, v, bars, false)
            }),
            ("hollow candles", |ctx, v| {
                let bars = v.series_bars;
                draw_candles(ctx, v, bars, true)
            }),
            ("bars", |ctx, v| {
                let bars = v.series_bars;
                draw_ohlc_bars(ctx, v, bars)
            }),
            ("columns", |ctx, v| {
                let bars = v.series_bars;
                draw_columns(ctx, v, bars)
            }),
            ("line", |ctx, v| draw_line_area(ctx, v, false)),
            ("area", |ctx, v| draw_line_area(ctx, v, true)),
            ("baseline", draw_baseline),
        ];
        for (label, painter) in painters {
            let mut fx = px_view(bars.clone(), 1.);
            let rec = paint(&mut fx, painter);
            // A one-bar line strokes a single point, which paints nothing; every
            // other style paints, and every paint carries the pane clip.
            assert!(!rec.ops.is_empty() || matches!(label, "line" | "area"), "{label} paints");
            for op in &rec.ops {
                let clip = match op {
                    Op::FillRect { clip, .. }
                    | Op::FillPath { clip, .. }
                    | Op::StrokePath { clip, .. }
                    | Op::Text { clip, .. } => *clip,
                };
                let clip = clip.unwrap_or_else(|| panic!("{label} clips to the price pane before painting"));
                assert!(
                    clip.x >= 0. && clip.y >= 0. && clip.right() <= 580. && clip.bottom() <= 338.,
                    "{label}: inside the pane ({clip:?})"
                );
            }
        }
    }

    // pixel-geometry.mjs: "Volume columns: body-wide under normal candles, slot-wide under thin ones".
    #[test]
    fn volume_columns_follow_the_candle_geometry() {
        let bars: Vec<Bar> = (0..400)
            .map(|i| Bar {
                time: f64::from(i),
                open: 100.,
                close: 101.,
                high: 102.,
                low: 99.,
                volume: Some(10. + f64::from(i)),
            })
            .collect();
        let widths = |spacing: f64| {
            let mut fx = px_view(bars.clone(), 1.);
            set_range(&mut fx, 0., 580. / spacing);
            fx.context.volume_mode = crate::types::VolumeMode::Overlay;
            let rec = paint(&mut fx, crate::engine::paint::volume::draw_volume);
            let mut w: Vec<f64> = fill_rects(&rec, Some(VOL)).iter().map(|r| r.w).collect();
            w.dedup();
            w
        };
        assert_eq!(widths(9.21), [candle_columns(9.21, 1.).body_w], "volume columns match the candle body width");
        assert_eq!(widths(3.5), [2.], "thin candles get volume columns that fill the slot minus a hairline gap");
    }

    // pixel-geometry.mjs: "Translucent colours ... need every candle pixel painted exactly once".
    #[test]
    fn every_candle_pixel_is_painted_once() {
        for dpr in [1., 1.5, 2.] {
            for spacing in [2.5_f64, 3., 5.3, 9.21, 22.] {
                let count = (580. / spacing).ceil() as usize + 2;
                let bars: Vec<Bar> = (0..count)
                    .map(|i| {
                        let t = i as f64;
                        if i % 7 == 3 {
                            return ohlc(t, 105., 105., 106., 104.); // doji
                        }
                        if i % 11 == 5 {
                            return ohlc(t, 100., 110., 400., -300.); // trimmed spike
                        }
                        let up = i % 2 == 0;
                        ohlc(t, if up { 100. } else { 110. }, if up { 110. } else { 100. }, 120., 90.)
                    })
                    .collect();
                type Painter = fn(&mut Canvas<'_>, &mut FinanceView<'_>);
                let painters: [(&str, Painter); 3] = [
                    ("candles", |ctx, v| {
                        let bars = v.series_bars;
                        draw_candles(ctx, v, bars, false)
                    }),
                    ("hollow candles", |ctx, v| {
                        let bars = v.series_bars;
                        draw_candles(ctx, v, bars, true)
                    }),
                    ("bars", |ctx, v| {
                        let bars = v.series_bars;
                        draw_ohlc_bars(ctx, v, bars)
                    }),
                ];
                for (label, painter) in painters {
                    let mut fx = px_view(bars.clone(), dpr);
                    fx.context.theme.border_up = BORDER_UP.into();
                    fx.context.theme.border_down = BORDER_DOWN.into();
                    set_range(&mut fx, 0.3, 0.3 + 580. / spacing);
                    let rec = paint(&mut fx, painter);
                    let painted = paints(&rec, dpr);
                    assert!(!painted.is_empty(), "{label} paint something at spacing {spacing}, DPR {dpr}");
                    let twice: Vec<_> = painted.iter().filter(|(_, n)| **n > 1).take(3).collect();
                    assert!(
                        twice.is_empty(),
                        "{label} paint each pixel at most once at spacing {spacing}, DPR {dpr} ({twice:?})"
                    );
                }
            }
        }
        // A bordered body is a frame plus an interior, not a border-filled rect.
        let bars = vec![ohlc(0., 100., 110., 120., 90.)];
        let mut fx = px_view(bars.clone(), 1.);
        fx.context.theme.border_up = BORDER_UP.into();
        fx.context.theme.border_down = BORDER_DOWN.into();
        set_range(&mut fx, -10., 20.);
        let rec = paint(&mut fx, |ctx, v| draw_candles(ctx, v, &bars, false));
        let frame = rec.ops.iter().any(|op| matches!(op, Op::FillPath { color, .. } if color.to_hex() == BORDER_UP));
        assert!(frame, "the border is painted as a frame path");
        assert!(fill_rects(&rec, Some(BORDER_UP)).is_empty(), "the border never fills the whole body");
        assert_eq!(fill_rects(&rec, Some(UP)).len(), 1, "the fill paints the interior once");
    }

    // pixel-geometry.mjs: "Line/area/baseline strokes: 2 CSS px (TradingView's default), floored to device pixels".
    #[test]
    fn the_series_line_is_two_css_pixels_in_whole_device_pixels() {
        for (dpr, lw) in [(1., 2.), (1.25, 2.), (1.5, 3.), (1.75, 3.), (2., 4.), (3., 6.)] {
            let bars = vec![ohlc(0., 100., 105., 106., 99.), ohlc(1., 105., 110., 111., 104.)];
            let mut fx = px_view(bars, dpr);
            let rec = paint(&mut fx, |ctx, v| draw_line_area(ctx, v, false));
            let strokes: Vec<f64> = rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::StrokePath { stroke, .. } => Some((stroke.width * dpr * 1e9).round() / 1e9),
                    _ => None,
                })
                .collect();
            assert_eq!(strokes, [lw], "the series line is {lw} device px at DPR {dpr}");
        }
    }

    // pixel-geometry.mjs: "thinBars override: a non-boolean warns once per overrides object".
    #[test]
    fn a_non_boolean_thin_bars_override_warns_once() {
        let bars = vec![ohlc(0., 100., 110., 115., 95.)];
        let mut fx = px_view(bars.clone(), 1.);
        fx.context.options.overrides.insert(THIN_BARS_OVERRIDE.into(), OverrideValue::Text("yes".into()));
        let ((), warnings) = console::capture(|| {
            paint(&mut fx, |ctx, v| draw_ohlc_bars(ctx, v, &bars));
            paint(&mut fx, |ctx, v| draw_ohlc_bars(ctx, v, &bars));
        });
        assert_eq!(warnings.len(), 1, "a non-boolean thinBars override warns exactly once");
        assert!(
            warnings[0].contains("barStyle.thinBars")
                && warnings[0].contains("boolean")
                && warnings[0].contains("\"yes\"")
        );
    }

    #[test]
    fn thick_bars_grow_with_the_zoom() {
        let bars = vec![ohlc(0., 100., 110., 115., 95.)];
        let stem = |thin: Option<bool>| {
            let mut fx = px_view(bars.clone(), 1.);
            set_range(&mut fx, 0., 10.);
            if let Some(thin) = thin {
                fx.context.options.overrides.insert(THIN_BARS_OVERRIDE.into(), OverrideValue::Bool(thin));
            }
            let rec = paint(&mut fx, |ctx, v| draw_ohlc_bars(ctx, v, &bars));
            let Some(Op::FillPath { path, .. }) = rec.ops.first() else { panic!("one bar path") };
            path.subpaths[0].points[1].0 - path.subpaths[0].points[0].0
        };
        assert_eq!(stem(None), 1., "bars are thin by default");
        assert_eq!(stem(Some(true)), 1.);
        assert_eq!(stem(Some(false)), 3., "thick bars: a sixth of the 58 px slot, at most 3 CSS px");
    }

    #[test]
    fn the_series_follows_the_chart_style() {
        let bars: Vec<Bar> = (0..10).map(|i| ohlc(f64::from(i), 100., 110., 115., 95.)).collect();
        for style in ChartStyleName::ALL {
            let mut fx = px_view(bars.clone(), 1.);
            fx.context.chart_style = *style;
            let rec = paint(&mut fx, draw_price_series);
            let strokes = rec.ops.iter().filter(|op| matches!(op, Op::StrokePath { .. })).count();
            let lined = matches!(style, ChartStyleName::Line | ChartStyleName::Area | ChartStyleName::Baseline);
            assert_eq!(strokes > 0, lined, "{style}: only the line styles stroke");
            assert!(!rec.ops.is_empty(), "{style} paints");
        }
        assert!(plottable_close(&px_view(bars.clone(), 1.).view(), Some(-5.)));
        assert!(!plottable_close(&px_view(bars, 1.).view(), None));
    }
}
