//! Port of raze-charts `src/engine/paint/primitives.ts`.
//!
//! Shared paint primitives: the rounded rectangle, the price-axis pill, the
//! time axis' place and the neutral pill colours.

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::core::theme::is_light_color;
use crate::engine::layout::TIME_AXIS_H;
use crate::engine::paint::pixel::{align_to_device, context_pixel_ratio};
use crate::engine::paint::view::FinanceView;

/// Build a rounded-rect path (caller fills/strokes). The canvas has no
/// `roundRect`, so this is the TypeScript's `arcTo` fallback.
pub fn round_rect(ctx: &mut Canvas<'_>, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let rr = r.min(w / 2.).min(h / 2.).max(0.);
    ctx.begin_path();
    ctx.move_to(x + rr, y);
    ctx.arc_to(x + w, y, x + w, y + h, rr);
    ctx.arc_to(x + w, y + h, x, y + h, rr);
    ctx.arc_to(x, y + h, x, y, rr);
    ctx.arc_to(x, y, x + w, y, rr);
    ctx.close_path();
}

/// Rounded price-axis pill (crosshair value, last price, shape levels).
/// `clamp_top` / `clamp_bot` default to the main plot.
#[allow(clippy::too_many_arguments)]
pub fn draw_axis_tag(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    y: f64,
    text: &str,
    bg: &str,
    fg: &str,
    bold: bool,
    clamp_top: Option<f64>,
    clamp_bot: Option<f64>,
) {
    let s = &v.scale;
    let clamp_top = clamp_top.unwrap_or(s.plot_t);
    let clamp_bot = clamp_bot.unwrap_or(s.plot_t + s.plot_h);
    let x0 = s.plot_l + s.plot_w;
    let h = 16.;
    // Straight pill edges land on whole device pixels (crisp at fractional DPR).
    let ratio = context_pixel_ratio(ctx, v.dpr);
    let top = align_to_device(clamp_top.max((clamp_bot - h).min(y - h / 2.)), ratio.v);
    let left = align_to_device(x0 + 3., ratio.h);
    let right = align_to_device(x0 + v.price_axis_w - 2., ratio.h);
    ctx.set_fill_style(bg);
    round_rect(ctx, left, top, right - left, h, 3.);
    ctx.fill();
    ctx.set_font(&format!("{}11px {}", if bold { "600 " } else { "" }, v.font_family));
    ctx.set_fill_style(fg);
    ctx.set_text_align(TextAlign::Right);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(text, x0 + v.price_axis_w - 7., top + h / 2. + 0.5);
}

pub fn time_axis_top_of(v: &FinanceView<'_>) -> f64 {
    if let Some(last) = v.sub_panes.last() {
        return last.top + last.h;
    }
    if let Some(pane) = v.volume_pane {
        return pane.top + pane.h;
    }
    v.scale.plot_t + v.scale.plot_h
}

pub fn time_axis_height() -> f64 {
    TIME_AXIS_H
}

/// A pill's background and text colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeutralPill {
    pub bg: &'static str,
    pub fg: &'static str,
}

pub fn neutral_pill(v: &FinanceView<'_>) -> NeutralPill {
    if is_light_color(&v.context.theme.pane_background) {
        NeutralPill { bg: "#131722", fg: "#ffffff" }
    } else {
        NeutralPill { bg: "#3a3833", fg: "#f4eee1" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{Op, Recording};

    #[test]
    fn a_rounded_rect_is_one_closed_path_inside_its_box() {
        let mut rec = Recording::new();
        {
            let mut ctx = Canvas::new(&mut rec);
            round_rect(&mut ctx, 10., 20., 40., 16., 30.);
            ctx.fill();
        }
        let Op::FillPath { path, .. } = &rec.ops[0] else { panic!("a filled path") };
        assert!(path.subpaths[0].closed);
        let b = path.bounds().unwrap();
        assert!((b.x - 10.).abs() < 1e-6 && (b.y - 20.).abs() < 1e-6, "the radius is capped at half the height ({b:?})");
        assert!((b.w - 40.).abs() < 1e-6 && (b.h - 16.).abs() < 1e-6);
    }
}
