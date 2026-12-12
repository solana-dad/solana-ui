//! Port of raze-charts `src/engine/interaction/coords.ts`.
//!
//! Coordinate mapping shared by every interaction handler: client pixels to
//! canvas pixels, canvas pixels to (time, price), and axis/plot zones.

use crate::canvas::Rect;
use crate::chart::Chart;
use crate::data::time_index::TimeIndex;
use crate::engine::layout::time_axis_top;
use crate::engine::paint::view::ScreenPoint;
use crate::engine::plot_scale::{index_for_x, price_for_y};
use crate::util::format::js_round;
use crate::util::resolution::resolution_to_ms;

use super::types::PointerZone;

/// Client coordinates of a pointer in canvas CSS pixels. `rect` is the chart
/// element's box in the host's client pixels (`getBoundingClientRect()`);
/// a host that already hands in element CSS pixels does not need this.
pub fn pointer_xy(host: &Chart, rect: Rect, client_x: f64, client_y: f64) -> ScreenPoint {
    let or_one = |v: f64| if v == 0. || v.is_nan() { 1. } else { v };
    let rw = or_one(rect.w);
    let rh = or_one(rect.h);
    let cw = or_one(host.renderer.css_width);
    let ch = or_one(host.renderer.css_height);
    ScreenPoint { x: (client_x - rect.x) * (cw / rw), y: (client_y - rect.y) * (ch / rh) }
}

/// Unix time (seconds) and price under a canvas point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimePrice {
    pub unix_time: f64,
    pub price: f64,
}

/// Unix time (seconds) and price under a canvas point. The time snaps to the
/// nearest bar centre (so anchors sit on a candle, not between two) unless
/// `raze.snap_drawings_to_bars` is false. With the magnet on, a point over a
/// bar snaps to that bar's time and closest OHLC price. The magnet does not
/// reach into empty space: before the first bar or in the right offset the
/// point keeps the extrapolated bar time and the raw price, so lines can
/// still be projected into the future.
pub fn time_price_at(host: &Chart, x: f64, y: f64) -> TimePrice {
    let s = host.plot_scale();
    let ctx = &host.context;
    let bars = &ctx.bars;
    let price = price_for_y(&s, y);
    if bars.is_empty() {
        return TimePrice { unix_time: 0., price };
    }
    let mut idx = index_for_x(&s, x);
    let nearest = js_round(idx);
    let bar = if ctx.magnet && nearest >= 0. && nearest < bars.len() as f64 { bars.get(nearest as usize) } else { None };
    if let Some(bar) = bar {
        let mut best = bar.close;
        for candidate in [bar.open, bar.high, bar.low] {
            if (price - candidate).abs() < (price - best).abs() {
                best = candidate;
            }
        }
        return TimePrice { unix_time: bar.time / 1000., price: best };
    }
    if ctx.options.snap_drawings_to_bars != Some(false) {
        idx = js_round(idx);
    }
    let time_index = TimeIndex::new(bars, resolution_to_ms(&ctx.resolution));
    TimePrice { unix_time: time_index.time_at(idx).unwrap_or(0.) / 1000., price }
}

pub fn zone_at(host: &Chart, x: f64, y: f64) -> PointerZone {
    let r = &host.renderer;
    let right = r.plot_l + r.plot_w;
    let bottom = r.plot_t + r.plot_h;
    let content_bottom = time_axis_top(r.plot_t, r.plot_h, &r.sub_panes, r.volume_pane);
    PointerZone {
        in_price_axis: x > right && y < bottom,
        in_time_axis: y >= content_bottom && x < right,
        in_plot: x <= right && y >= r.plot_t && y <= bottom,
        content_bottom,
    }
}
