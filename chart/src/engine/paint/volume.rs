//! Port of raze-charts `src/engine/paint/volume.ts`.
//!
//! Volume columns: over the bottom of the price pane (`overlay`), or in their
//! own pane (`pane`), scaled so the tallest visible bar fills the height.

use crate::canvas::Canvas;
use crate::engine::layout::VOLUME_FRACTION;
use crate::engine::paint::candles::{body_left, candle_columns, visible_bar_range, wick_column};
use crate::engine::paint::pixel::{clip_to_rect, fill_device_rect, snap_rect, with_bitmap_space};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{bar_spacing, x_for_index};
use crate::types::VolumeMode;

pub fn draw_volume(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    let mode = v.context.volume_mode;
    if mode == VolumeMode::Hidden {
        return;
    }
    let bars = &v.context.bars;
    if bars.is_empty() {
        return;
    }
    let t = &v.context.theme;
    let p = &v.scale;
    let (start, end) = visible_bar_range(v, bars.len());
    let bar = |i: i64| usize::try_from(i).ok().and_then(|i| bars.get(i));

    let mut max_vol: f64 = 0.;
    for i in start..=end {
        let vol = bar(i).and_then(|b| b.volume).unwrap_or(0.);
        if vol.is_finite() && vol > max_vol {
            max_vol = vol;
        }
    }
    if max_vol <= 0. {
        return;
    }

    let pane = if mode == VolumeMode::Pane { v.volume_pane } else { None };
    let vol_h = pane.map_or(p.plot_h * VOLUME_FRACTION, |pane| pane.h);
    let base_y = pane.map_or(p.plot_t + p.plot_h, |pane| pane.top + pane.h);
    let top_clip = pane.map_or(base_y - vol_h, |pane| pane.top);

    with_bitmap_space(ctx, v.dpr, |s| {
        if let Some(pane) = pane {
            s.ctx.set_fill_style(&t.pane_background);
            let r = snap_rect(s, p.plot_l, pane.top, p.plot_w, pane.h);
            fill_device_rect(s, r);
        }
        let clip = clip_to_rect(s, p.plot_l, top_clip, p.plot_w, vol_h);
        // Volume columns share the candle bodies' device geometry, so each one
        // lines up exactly under its candle. Thin (wick-only) candles would leave
        // hairline columns, so there a column fills its slot minus a hairline gap.
        let cols = candle_columns(bar_spacing(p), s.hpr);
        let width = if cols.thin { cols.wick_w.max(cols.slot - cols.wick_w) } else { cols.body_w };
        let inset = ((width - cols.wick_w) / 2.).floor();
        let base = clip.y + clip.h;
        let min_rows = s.line_h(1.);
        for i in start..=end {
            let Some(b) = bar(i) else {
                continue;
            };
            let Some(vol) = b.volume.filter(|vol| *vol > 0. && vol.is_finite()) else {
                continue;
            };
            let up = b.close >= b.open;
            // A positive volume is never rounded away to nothing.
            let top = (base - min_rows).min(s.y(base_y - (vol / max_vol) * vol_h));
            s.ctx.set_fill_style(if up { &t.vol_up } else { &t.vol_down });
            let x = x_for_index(p, i as f64);
            let left = if cols.thin { wick_column(s, &cols, x) - inset } else { body_left(s, &cols, x) };
            s.fill_rect(left, top, width, base - top);
        }
    });
}
