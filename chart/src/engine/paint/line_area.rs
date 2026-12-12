//! Port of raze-charts `src/engine/paint/lineArea.ts`.
//!
//! The line and area styles of the main series.

use crate::canvas::{Canvas, LineCap, LineJoin};
use crate::engine::paint::candles::visible_bar_range;
use crate::engine::paint::pixel::{clip_to_rect, device_line_width, line_start, with_bitmap_space, BitmapSpace};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{x_for_index, y_for_price};

/// Main-series line width in CSS pixels: TradingView's default
/// `mainSeriesProperties.lineStyle.linewidth`. Like every other line it is
/// `max(1, floor(width × dpr))` device pixels, so 2 at DPR 1 and 1.25, 3 at
/// 1.5 and 1.75, 4 at 2 and 6 at 3 (1.6 to 2 CSS pixels).
const SERIES_LINE_WIDTH: f64 = 2.;
const AREA_ALPHA: f64 = 0.18;

/// Line and area styles, painted in device pixels. Vertices snap to the
/// centre of the line's device-pixel run, so flat stretches are crisp
/// full-intensity rows at any DPR and vertical steps line up with the candle
/// columns.
///
/// Any finite close is plotted, including zero and negative prices (spreads,
/// P&L, rates); only a log scale skips closes at or below zero. Non-finite
/// closes (whitespace bars) break the line.
pub fn draw_line_area(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, fill: bool) {
    let v: &FinanceView<'_> = v;
    let bars = v.series_bars;
    if bars.is_empty() {
        return;
    }
    let t = &v.context.theme;
    let p = &v.scale;
    let (start, end) = visible_bar_range(v, bars.len());
    let color = t.line_color.as_deref().unwrap_or(&t.candle_up);

    with_bitmap_space(ctx, v.dpr, |s| {
        let clip = clip_to_rect(s, p.plot_l, p.plot_t, p.plot_w, p.plot_h);
        let lw = device_line_width(SERIES_LINE_WIDTH, s.hpr.min(s.vpr));
        let cx = |s: &BitmapSpace<'_, '_>, x: f64| line_start(s.x(x), lw) + lw / 2.;
        let cy = |s: &BitmapSpace<'_, '_>, y: f64| line_start(s.y(y), lw) + lw / 2.;
        let trace = |s: &mut BitmapSpace<'_, '_>, close_runs: bool| {
            s.ctx.begin_path();
            let mut run_start = f64::NAN;
            let mut last_x = f64::NAN;
            let close_run = |s: &mut BitmapSpace<'_, '_>, run_start: f64, last_x: f64| {
                if !close_runs || !run_start.is_finite() {
                    return;
                }
                s.line_to(last_x, clip.y + clip.h);
                s.line_to(run_start, clip.y + clip.h);
                s.ctx.close_path();
            };
            for i in start..=end {
                let b = usize::try_from(i).ok().and_then(|i| bars.get(i));
                let Some(b) = b.filter(|b| b.close.is_finite() && !(p.log_scale && b.close <= 0.)) else {
                    close_run(s, run_start, last_x);
                    run_start = f64::NAN;
                    continue;
                };
                let x = cx(s, x_for_index(p, i as f64));
                let y = cy(s, y_for_price(p, b.close));
                if !run_start.is_finite() {
                    s.move_to(x, y);
                    run_start = x;
                } else {
                    s.line_to(x, y);
                }
                last_x = x;
            }
            close_run(s, run_start, last_x);
        };

        if fill {
            trace(s, true);
            s.ctx.set_fill_style(color);
            s.ctx.set_global_alpha(AREA_ALPHA);
            s.ctx.fill();
            s.ctx.set_global_alpha(1.);
        }
        trace(s, false);
        stroke_line(s, color, lw);
    });
}

fn stroke_line(s: &mut BitmapSpace<'_, '_>, color: &str, lw: f64) {
    s.ctx.set_stroke_style(color);
    s.set_line_width(lw);
    s.ctx.set_line_join(LineJoin::Round);
    s.ctx.set_line_cap(LineCap::Butt);
    s.ctx.stroke();
}
