//! Port of raze-charts `src/engine/paint/trading.ts`.
//!
//! TradingView-style broker overlays: linked risk/reward zones plus
//! interactive order, position, stop-loss, and take-profit lines.

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::core::trading_store::{
    StoredTradingLine, TradingLineKind, TradingLineStatus, TradingLineStyle, TradingSide,
};
use crate::engine::paint::pixel::{dashed_h_line, fill_device_rect, snap_rect, stroke_rect_inside, with_bitmap_space};
use crate::engine::paint::view::{FinanceView, TradingHit, TradingHitKind};
use crate::engine::plot_scale::{format_axis_price, y_for_price};
use crate::util::format::js_to_fixed;

/// Fill a CSS box whose edges land on whole device pixels (pixel.rs).
fn fill_box(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, x: f64, y: f64, w: f64, h: f64, fill: &str) {
    with_bitmap_space(ctx, v.dpr, |s| {
        s.ctx.set_fill_style(fill);
        let r = snap_rect(s, x, y, w, h);
        fill_device_rect(s, r);
    });
}

/// The dash of a TradingView line style (1 dotted, 2 dashed; else solid).
fn line_dash(style: TradingLineStyle) -> &'static [f64] {
    match style {
        1 => &[2., 3.],
        2 => &[6., 4.],
        _ => &[],
    }
}

/// The shaded risk (to the stop-loss) and reward (to the take-profit) zones
/// of every bracket, with its R:R ratio beside the entry.
fn risk_reward_zones(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, lines: &[&StoredTradingLine]) {
    // Brackets by group id, in the order their first line was listed.
    let mut groups: Vec<(&str, Vec<&StoredTradingLine>)> = Vec::new();
    for line in lines {
        let Some(group_id) = line.group_id.as_deref() else {
            continue;
        };
        match groups.iter_mut().find(|(id, _)| *id == group_id) {
            Some((_, list)) => list.push(line),
            None => groups.push((group_id, vec![line])),
        }
    }
    let s = &v.scale;
    for (_, lines) in &groups {
        let Some(entry) = lines.iter().find(|line| line.kind == TradingLineKind::Position) else {
            continue;
        };
        let stop = lines.iter().find(|line| line.kind == TradingLineKind::StopLoss);
        let target = lines.iter().find(|line| line.kind == TradingLineKind::TakeProfit);
        let x = s.plot_l + (s.plot_w * 0.48).max(0.);
        let w = s.plot_l + s.plot_w - x;
        let entry_y = y_for_price(s, entry.price);
        ctx.save();
        if let Some(stop) = stop {
            let stop_y = y_for_price(s, stop.price);
            ctx.set_global_alpha(0.08);
            fill_box(ctx, v, x, entry_y.min(stop_y), w, (stop_y - entry_y).abs(), "#ef5350");
        }
        if let Some(target) = target {
            let target_y = y_for_price(s, target.price);
            ctx.set_global_alpha(0.08);
            fill_box(ctx, v, x, entry_y.min(target_y), w, (target_y - entry_y).abs(), "#26a69a");
        }
        if let (Some(stop), Some(target)) = (stop, target) {
            let risk = (entry.price - stop.price).abs();
            let reward = (target.price - entry.price).abs();
            if risk > 0. {
                let label = format!("R:R 1:{}", js_to_fixed(reward / risk, 2));
                ctx.set_global_alpha(0.85);
                ctx.set_font(&format!("600 10px {}", v.font_family));
                let tw = ctx.measure_text(&label).width;
                fill_box(ctx, v, x + w - tw - 13., entry_y - 9., tw + 9., 18., &v.context.theme.pane_background);
                ctx.set_fill_style(&v.context.theme.scale_text);
                ctx.set_text_align(TextAlign::Left);
                ctx.set_text_baseline(TextBaseline::Middle);
                ctx.fill_text(&label, x + w - tw - 9., entry_y);
            }
        }
        ctx.restore();
    }
}

/// The body label: the side, the line's text and, for a position, its P&L
/// against the last close.
fn line_body_text(v: &FinanceView<'_>, line: &StoredTradingLine) -> String {
    let side = if line.side == TradingSide::Buy { "BUY" } else { "SELL" };
    let mut pnl = String::new();
    if line.kind == TradingLineKind::Position {
        let last = v.context.bars.last().map(|b| b.close);
        // `Number(quantity)`.
        let amount = crate::studies::js::parse_number(&line.quantity);
        if let Some(last) = last {
            if amount.is_finite() && amount != 0. {
                let value = (last - line.price) * if line.side == TradingSide::Buy { 1. } else { -1. } * amount;
                let pricescale = v.context.symbol_info.as_ref().map_or(100., |i| i.pricescale);
                pnl = format!(
                    "  P&L {}{}",
                    if value >= 0. { "+" } else { "" },
                    v.context.format_price.format(value, pricescale)
                );
            }
        }
    }
    format!("{side}  {}{pnl}", line.text)
}

/// Paint every trading line: the dashed price line across the plot, the
/// body label, the quantity box and (for a working order) the cancel
/// button, and the price pill on the axis. Publishes the cancel buttons and
/// the lines' bodies to `v.trading_screen`.
pub fn draw_trading(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    v.trading_screen.clear();
    let store = v.trading;
    let lines: Vec<&StoredTradingLine> = store.list().iter().collect();
    if lines.is_empty() {
        return;
    }
    risk_reward_zones(ctx, v, &lines);
    let pricescale = v.context.symbol_info.as_ref().map_or(100., |i| i.pricescale);
    let axis_x = v.scale.plot_l + v.scale.plot_w;

    for line in lines {
        let y = y_for_price(&v.scale, line.price);
        if y < v.scale.plot_t - 24. || y > v.scale.plot_t + v.scale.plot_h + 24. {
            continue;
        }
        let selected = v.selected_trading_line_id.as_deref() == Some(line.id.as_str());
        let price = format_axis_price(&v.scale, line.price, pricescale);
        let body_text = line_body_text(v, line);
        let body_x = v.scale.plot_l + 8.;
        let body_h = 20.;
        ctx.save();
        let line_width = if line.line_width.is_finite() && line.line_width > 0. { line.line_width } else { 1. };
        let plot_l = v.scale.plot_l;
        with_bitmap_space(ctx, v.dpr, |s| {
            s.ctx.set_fill_style(&line.line_color);
            dashed_h_line(
                s,
                y,
                plot_l,
                axis_x,
                if selected { line_width + 1.5 } else { line_width },
                line_dash(line.line_style),
            );
        });

        ctx.set_font(&format!("600 10px {}", v.font_family));
        let body_w = (v.scale.plot_w - 60.).min(ctx.measure_text(&body_text).width + 14.);
        fill_box(ctx, v, body_x, y - body_h / 2., body_w, body_h, &line.body_background_color);
        ctx.set_fill_style(&line.body_text_color);
        ctx.set_text_align(TextAlign::Left);
        ctx.set_text_baseline(TextBaseline::Middle);
        ctx.save();
        ctx.begin_path();
        ctx.rect(body_x + 5., y - body_h / 2., (body_w - 10.).max(1.), body_h);
        ctx.clip();
        ctx.fill_text(&body_text, body_x + 7., y);
        ctx.restore();

        let mut cancel_x = body_x + body_w + 3.;
        if !line.quantity.is_empty() {
            let quantity_w = ctx.measure_text(&line.quantity).width + 12.;
            fill_box(ctx, v, cancel_x, y - body_h / 2., quantity_w, body_h, &line.quantity_background_color);
            with_bitmap_space(ctx, v.dpr, |s| {
                s.ctx.set_fill_style(&line.line_color);
                stroke_rect_inside(s, cancel_x, y - body_h / 2., quantity_w, body_h, 1.);
            });
            ctx.set_fill_style(&line.quantity_text_color);
            ctx.set_text_align(TextAlign::Center);
            ctx.fill_text(&line.quantity, cancel_x + quantity_w / 2., y);
            cancel_x += quantity_w + 3.;
        }
        if line.status == TradingLineStatus::Working {
            fill_box(ctx, v, cancel_x, y - body_h / 2., body_h, body_h, &line.cancel_button_background_color);
            ctx.set_stroke_style(&line.cancel_button_icon_color);
            ctx.set_line_width(1.5);
            ctx.begin_path();
            ctx.move_to(cancel_x + 6., y - 4.);
            ctx.line_to(cancel_x + 14., y + 4.);
            ctx.move_to(cancel_x + 14., y - 4.);
            ctx.line_to(cancel_x + 6., y + 4.);
            ctx.stroke();
            v.trading_screen.push(TradingHit {
                line: line.clone(),
                y,
                x1: cancel_x,
                x2: cancel_x + body_h,
                hit: TradingHitKind::Cancel,
            });
        }
        v.trading_screen.push(TradingHit {
            line: line.clone(),
            y,
            x1: v.scale.plot_l,
            x2: axis_x,
            hit: TradingHitKind::Body,
        });

        let axis_w = (v.css_width - axis_x).max(1.);
        fill_box(ctx, v, axis_x, y - 10., axis_w, 20., &line.line_color);
        ctx.set_fill_style("#ffffff");
        ctx.set_font(&format!("600 10px {}", v.font_family));
        ctx.set_text_align(TextAlign::Center);
        ctx.fill_text(&price, axis_x + axis_w / 2., y);
        ctx.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Canvas;
    use crate::core::context::{ChartOptions, IndexRange};
    use crate::core::trading_store::{BracketOrderOptions, TradingLineOptions, TradingQuantity};
    use crate::engine::paint::chrome::fixture::{context, rgb, same_rgb, series, Em, World};

    const T0: f64 = 1_700_000_000_000.;

    fn world() -> World {
        let mut c = context(ChartOptions::default(), "1", T0);
        c.bars = series(100, T0, 60_000., 100., 0.002);
        c.visible_range = IndexRange { from: 0., to: 99. };
        World::new(c, 700., 400., 90., 130.)
    }

    fn paint(world: &mut World) -> Em {
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_trading(&mut ctx, &mut world.view());
        }
        em
    }

    #[test]
    fn a_bracket_shades_risk_and_reward_and_reads_its_ratio() {
        let mut world = world();
        let mut options = BracketOrderOptions::new(TradingSide::Buy, 100.);
        options.stop_loss_price = Some(98.);
        options.take_profit_price = Some(104.);
        options.quantity = Some(TradingQuantity::Number(2.));
        world.trading.create_bracket(&mut world.context, options).expect("a bracket");
        let em = paint(&mut world);
        let texts: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert!(
            texts.contains(&"R:R 1:2.00".to_string()),
            "bracket orders show risk/reward from linked SL and TP lines: {texts:?}"
        );
        let zones: Vec<_> = em.rects().into_iter().filter(|(_, c, _)| (c.a - 0.08).abs() < 1e-3).collect();
        assert!(zones.iter().any(|(_, c, _)| same_rgb(*c, rgb("#ef5350"))), "the risk zone");
        assert!(zones.iter().any(|(_, c, _)| same_rgb(*c, rgb("#26a69a"))), "the reward zone");
        let y = |price: f64| y_for_price(&world.scale, price);
        let risk = zones.iter().find(|(_, c, _)| same_rgb(*c, rgb("#ef5350"))).unwrap().0;
        assert_eq!(
            (risk.y, risk.y + risk.h),
            (y(100.).round(), y(98.).round()),
            "the risk zone spans entry to stop on whole pixels"
        );
        assert_eq!(risk.x, (700. * 0.48_f64).round(), "the zones start right of the middle of the plot");

        // Every leg publishes a body target; working legs also a cancel button.
        let lines = world.trading.list().to_vec();
        for line in &lines {
            let bodies =
                world.trading_screen.iter().filter(|h| h.line.id == line.id && h.hit == TradingHitKind::Body).count();
            assert_eq!(bodies, 1, "{} has a body target", line.id);
            let cancels =
                world.trading_screen.iter().filter(|h| h.line.id == line.id && h.hit == TradingHitKind::Cancel).count();
            assert_eq!(cancels, usize::from(line.status == TradingLineStatus::Working), "{} cancel button", line.id);
        }

        // The position's body shows its P&L against the last close.
        let entry = lines.iter().find(|l| l.kind == TradingLineKind::Position).unwrap();
        let last = world.context.bars.last().unwrap().close;
        let value = (last - 100.) * 2.;
        let body = format!(
            "BUY  {}  P&L {}{}",
            entry.text,
            if value >= 0. { "+" } else { "" },
            world.context.format_price.format(value, 100.)
        );
        assert!(texts.contains(&body), "the position reads {body}: {texts:?}");
    }

    #[test]
    fn an_order_line_paints_its_body_quantity_cancel_button_and_price_pill() {
        let mut world = world();
        let options = TradingLineOptions {
            side: Some(TradingSide::Sell),
            price: Some(103.),
            quantity: Some(TradingQuantity::Text("1.5".into())),
            text: Some("Limit".into()),
            ..TradingLineOptions::default()
        };
        let id = world.trading.create(&mut world.context, options).expect("an order");
        let em = paint(&mut world);
        let texts: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert_eq!(texts, vec!["SELL  Limit", "1.5", "103.00"], "body, quantity and the axis price");
        let y = y_for_price(&world.scale, 103.);
        let body_w = (700. - 60_f64).min("SELL  Limit".len() as f64 * 6. + 14.);
        let quantity_w = 3. * 6. + 12.;
        let cancel_x = 8. + body_w + 3. + quantity_w + 3.;
        let cancel = world
            .trading_screen
            .iter()
            .find(|h| h.hit == TradingHitKind::Cancel)
            .expect("a working order can be cancelled");
        assert_eq!(
            (cancel.line.id.as_str(), cancel.y, cancel.x1, cancel.x2),
            (id.as_str(), y, cancel_x, cancel_x + 20.)
        );
        let body = world.trading_screen.iter().find(|h| h.hit == TradingHitKind::Body).unwrap();
        assert_eq!((body.x1, body.x2), (0., 700.), "the body target spans the plot");
        let cross = em.strokes().into_iter().find(|(_, s, _)| s.width == 1.5).expect("the cancel cross");
        assert_eq!(cross.0.subpaths[0].points[0], (cancel_x + 6., y - 4.));

        // Selected, the line is thicker.
        let thin = em.rects().into_iter().find(|(r, c, _)| r.w > 600. && same_rgb(*c, rgb("#f23645"))).is_some();
        world.selected_trading_line_id = Some(id.clone());
        let selected = paint(&mut world);
        let heights = |em: &Em| {
            em.fills()
                .into_iter()
                .filter(|(_, c)| same_rgb(*c, rgb("#f23645")))
                .filter_map(|(p, _)| p.bounds())
                .filter(|b| b.w > 600.)
                .map(|b| b.h)
                .fold(0., f64::max)
        };
        assert!(!thin, "the dashed line is filled dash by dash");
        assert!(heights(&selected) > heights(&em), "a selected line is thicker");
    }

    #[test]
    fn lines_far_off_the_plot_are_skipped() {
        let mut world = world();
        let options = TradingLineOptions { price: Some(1_000.), ..TradingLineOptions::default() };
        world.trading.create(&mut world.context, options).expect("an order");
        world.trading_screen.push(TradingHit {
            line: world.trading.list()[0].clone(),
            y: 0.,
            x1: 0.,
            x2: 0.,
            hit: TradingHitKind::Body,
        });
        let em = paint(&mut world);
        assert!(em.texts().is_empty() && world.trading_screen.is_empty(), "nothing painted and no stale targets");
    }
}
