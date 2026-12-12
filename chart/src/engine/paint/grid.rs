//! Port of raze-charts `src/engine/paint/grid.ts`.
//!
//! Grid lines and pane separators are hairlines painted in device pixels, so
//! they stay one full-intensity run at fractional DPRs (`pixel.rs`).

use crate::canvas::Canvas;
use crate::engine::paint::axes::TimeAxisPaintTick;
use crate::engine::paint::pixel::{h_line_rect, path_device_rect, v_line_rect, with_bitmap_space};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{x_for_index, y_for_price};

/// The horizontal grid at the price ticks and the vertical grid at the time
/// ticks, inside the price pane.
pub fn draw_grid<T: TimeAxisPaintTick>(
    ctx: &mut Canvas<'_>,
    v: &mut FinanceView<'_>,
    price_ticks: &[f64],
    time_ticks: &[T],
) {
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let p = &v.scale;
    let top = p.plot_t;
    let bottom = p.plot_t + p.plot_h;
    let left = p.plot_l;
    let right = p.plot_l + p.plot_w;
    with_bitmap_space(ctx, v.dpr, |s| {
        // One path per colour: overlapping lines never double their alpha.
        s.ctx.set_fill_style(&t.horz_grid);
        s.ctx.begin_path();
        for &price in price_ticks {
            let y = y_for_price(p, price);
            if !(y >= top && y <= bottom) {
                continue;
            }
            let r = h_line_rect(s, y, left, right, 1.);
            path_device_rect(s, r);
        }
        s.ctx.fill();
        s.ctx.set_fill_style(&t.vert_grid);
        s.ctx.begin_path();
        for tk in time_ticks {
            let x = x_for_index(p, tk.index());
            if !(x >= left && x <= right) {
                continue;
            }
            let r = v_line_rect(s, x, top, bottom, 1.);
            path_device_rect(s, r);
        }
        s.ctx.fill();
    });
}

/// The price-axis edge, the line under the price pane and the line under
/// every sub-pane.
pub fn draw_separators(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    let t = &v.context.theme;
    let p = &v.scale;
    let axis_top = v.sub_panes.last().map_or(p.plot_t + p.plot_h, |last| last.top + last.h);
    with_bitmap_space(ctx, v.dpr, |s| {
        s.ctx.set_fill_style(&t.scale_line);
        s.ctx.begin_path();
        let r = v_line_rect(s, p.plot_l + p.plot_w, 0., axis_top, 1.);
        path_device_rect(s, r);
        let r = h_line_rect(s, p.plot_t + p.plot_h, 0., v.css_width, 1.);
        path_device_rect(s, r);
        for pane in v.sub_panes.iter() {
            let r = h_line_rect(s, pane.top + pane.h, 0., v.css_width, 1.);
            path_device_rect(s, r);
        }
        s.ctx.fill();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Op;
    use crate::engine::paint::axes::testing::{context, fixture, record, series, utc, ViewOptions, MIN};
    use crate::engine::plot_scale::TimeTick;

    #[test]
    fn one_path_per_colour_of_whole_pixel_lines() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 15, 1, 0), MIN, false);
        for dpr in [1., 1.5] {
            let mut fx = fixture(context(bars.clone(), "1", None), ViewOptions::default());
            fx.dpr = dpr;
            let ticks = [TimeTick { index: 10, time: bars[10].time }, TimeTick { index: 30, time: bars[30].time }];
            // 250 is above the plot (0..200): left out.
            let rec = record(6., dpr, |ctx| draw_grid(ctx, &mut fx.view(), &[50., 100., 250.], &ticks));
            let paths: Vec<_> = rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::FillPath { path, color, .. } => Some((path, color.to_hex())),
                    _ => None,
                })
                .collect();
            assert_eq!(paths.len(), 2, "one path per colour");
            assert_eq!(paths[0].0.subpaths.len(), 2, "the price ticks inside the plot");
            assert_eq!(paths[1].0.subpaths.len(), 2, "the time ticks");
            for (path, _) in &paths {
                for sub in &path.subpaths {
                    for (x, y) in &sub.points {
                        let (dx, dy) = (x * dpr, y * dpr);
                        assert!(
                            (dx - dx.round()).abs() < 1e-9 && (dy - dy.round()).abs() < 1e-9,
                            "whole device pixels"
                        );
                    }
                }
            }
            // A hairline is one device pixel tall: y = 100 maps to row 200 at the 0..200 scale over 400 px.
            let b = crate::canvas::Path { subpaths: vec![paths[0].0.subpaths[1].clone()] }.bounds().unwrap();
            assert!(((b.h * dpr) - 1.).abs() < 1e-9 && ((b.y * dpr) - (200. * dpr).round()).abs() < 1e-9, "{b:?}");
        }
    }

    #[test]
    fn separators_frame_the_panes() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 15, 1, 0), MIN, false);
        let mut fx = fixture(context(bars, "1", None), ViewOptions::default());
        let rec = record(6., 1., |ctx| draw_separators(ctx, &mut fx.view()));
        let Some(Op::FillPath { path, .. }) = rec.ops.first() else { panic!("one path") };
        let bounds: Vec<_> =
            path.subpaths.iter().map(|s| crate::canvas::Path { subpaths: vec![s.clone()] }.bounds().unwrap()).collect();
        assert_eq!(bounds.len(), 2, "the price-axis edge and the line under the price pane");
        assert_eq!((bounds[0].x, bounds[0].w, bounds[0].h), (1002., 1., 400.));
        assert_eq!((bounds[1].y, bounds[1].w, bounds[1].h), (400., 1062., 1.));
    }
}
