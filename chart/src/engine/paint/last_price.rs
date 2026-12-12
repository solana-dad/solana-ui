//! Port of raze-charts `src/engine/paint/lastPrice.ts`.
//!
//! The last-price line across the plot and its pill on the price axis.

use crate::canvas::Canvas;
use crate::engine::paint::pixel::{dashed_h_line, with_bitmap_space};
use crate::engine::paint::primitives::draw_axis_tag;
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{format_axis_price, y_for_price};

const PRICE_LINE_DASH: [f64; 2] = [3., 3.];
const PRICE_LINE_ALPHA: f64 = 0.85;

/// Last-price line and axis pill. Any finite close is shown, including zero
/// and negative prices; a log scale cannot place a close at or below zero, so
/// the line and pill are omitted there.
pub fn draw_last_price(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    // Heikin-Ashi tags the plotted (HA) close like TradingView, unless
    // `mainSeriesProperties.haStyle.showRealLastPrice` asks for the real one.
    let show_real =
        v.context.override_value("mainSeriesProperties.haStyle.showRealLastPrice").and_then(|value| value.as_bool())
            == Some(true);
    let bars = if !show_real && v.series_bars.len() == v.context.bars.len() { v.series_bars } else { &v.context.bars };
    let Some(last) = bars.last() else {
        return;
    };
    if !last.close.is_finite() {
        return;
    }
    let s = &v.scale;
    if s.log_scale && last.close <= 0. {
        return;
    }
    let t = &v.context.theme;
    let price = last.close;
    let up = last.close >= last.open;
    let color = if up { &t.candle_up } else { &t.candle_down };
    let pricescale = v.context.symbol_info.as_ref().map_or(100., |info| info.pricescale);
    let y = y_for_price(s, price);

    if y >= s.plot_t && y <= s.plot_t + s.plot_h {
        with_bitmap_space(ctx, v.dpr, |sp| {
            sp.ctx.set_fill_style(color);
            sp.ctx.set_global_alpha(PRICE_LINE_ALPHA);
            dashed_h_line(sp, y, s.plot_l, s.plot_l + s.plot_w, 1., &PRICE_LINE_DASH);
        });
    }
    let cy = (s.plot_t + 8.).max((s.plot_t + s.plot_h - 8.).min(y));
    draw_axis_tag(ctx, v, cy, &format_axis_price(s, price, pricescale), color, "#10100e", true, None, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Op;
    use crate::core::context::OverrideValue;
    use crate::engine::paint::axes::testing::{context, fixture, record, Fixture, ViewOptions};
    use crate::engine::paint::candles::pixel_testing::{ohlc, UP};
    use crate::types::Bar;
    use crate::util::heikin_ashi::heikin_ashi;

    fn tag(fx: &mut Fixture) -> Option<String> {
        let rec = record(6., 1., |ctx| draw_last_price(ctx, &mut fx.view()));
        rec.texts().last().map(|t| t.to_string())
    }

    // legend.mjs: "Heikin-Ashi last price".
    #[test]
    fn heikin_ashi_tags_the_plotted_close() {
        let bars: Vec<Bar> =
            (0..30).map(|i| ohlc(f64::from(i), 100. + f64::from(i), 101. + f64::from(i) * 1.5, 120., 90.)).collect();
        let ha = heikin_ashi(&bars);
        let mut fx = fixture(context(bars.clone(), "1", None), ViewOptions::default());
        let label = |fx: &mut Fixture, price: f64| format_axis_price(&fx.view().scale, price, 100.);
        fx.series_bars = Some(ha.clone());
        let want = label(&mut fx, ha.last().unwrap().close);
        assert_eq!(tag(&mut fx), Some(want), "Heikin-Ashi tags the HA close by default");
        fx.series_bars = None;
        let want = label(&mut fx, bars.last().unwrap().close);
        assert_eq!(tag(&mut fx), Some(want.clone()), "other styles tag the real close");
        fx.context
            .options
            .overrides
            .insert("mainSeriesProperties.haStyle.showRealLastPrice".into(), OverrideValue::Bool(true));
        fx.series_bars = Some(ha);
        assert_eq!(tag(&mut fx), Some(want), "haStyle.showRealLastPrice tags the real close");
    }

    #[test]
    fn the_pill_clamps_into_the_plot_and_the_line_is_dashed() {
        let bars = vec![ohlc(0., 100., 110., 115., 95.)];
        let mut fx =
            fixture(context(bars, "1", None), ViewOptions { price_min: 0., price_max: 100., ..ViewOptions::default() });
        fx.context.theme.candle_up = UP.into();
        // 110 is above the plot: no line, and the pill clamps to the top.
        let rec = record(6., 1., |ctx| draw_last_price(ctx, &mut fx.view()));
        let Some(Op::FillPath { path, color, .. }) = rec.ops.first() else { panic!("the pill") };
        assert_eq!(color.to_hex(), UP);
        let b = path.bounds().unwrap();
        assert!((b.y - 0.).abs() < 1e-9 && (b.h - 16.).abs() < 1e-6, "clamped to the top ({b:?})");
        // In range: a dashed line of whole-pixel rectangles, at 85 % alpha.
        fx.scale.price_max = 200.;
        let rec = record(6., 1., |ctx| draw_last_price(ctx, &mut fx.view()));
        let Some(Op::FillPath { path, color, .. }) = rec.ops.first() else { panic!("the dashes") };
        assert!(path.subpaths.len() > 10 && (color.a - 0.85).abs() < 1e-6);
    }
}
