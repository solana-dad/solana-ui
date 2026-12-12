//! Port of raze-charts `src/engine/paint/marks.ts`.
//!
//! Bar marks (TradingView's `getMarks`): lettered circles stacked above
//! their bar, and the hovered mark's tooltip.

use std::collections::BTreeMap;
use std::f64::consts::PI;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::data::time_index::TimeIndex;
use crate::engine::paint::primitives::round_rect;
use crate::engine::paint::view::{FinanceView, MarkHit};
use crate::engine::plot_scale::{x_for_index, y_for_price};
use crate::types::{Mark, MarkColor};
use crate::util::format::js_round;
use crate::util::resolution::resolution_to_ms;

/// Bar marks render whenever the datafeed delivered them: the data feed
/// requests them only when `configuration.supports_marks` is true, as
/// TradingView does. `disabled_features: ["mark_on_bars"]` remains as the
/// Raze opt-out.
pub fn draw_marks(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    v.mark_screen.clear();
    let context = v.context;
    if context.options.disabled_features.iter().any(|f| f == "mark_on_bars") {
        return;
    }
    let marks = &context.marks;
    let bars = &context.bars;
    if marks.is_empty() || bars.is_empty() {
        return;
    }

    let time_index = TimeIndex::new(bars, resolution_to_ms(&context.resolution));
    let r = 7.;
    let gap = 3.;
    let max_stack = 4;
    let bottom_limit = v.scale.plot_t + v.scale.plot_h - 4.;
    let top_limit = v.scale.plot_t + 4.;

    // Marks by bar index, in ascending index order.
    let mut by_bar: BTreeMap<i64, Vec<&Mark>> = BTreeMap::new();
    for m in marks {
        let time_ms = m.time * 1000.;
        let Some(logical) = time_index.index_at(time_ms) else {
            continue;
        };
        let idx = js_round(logical);
        if idx < 0. || idx >= bars.len() as f64 {
            continue;
        }
        by_bar.entry(idx as i64).or_default().push(m);
    }

    let mut last_drawn_x = f64::NEG_INFINITY;
    for (&idx, group) in &by_bar {
        let x = x_for_index(&v.scale, idx as f64);
        if x < v.scale.plot_l - r || x > v.scale.plot_l + v.scale.plot_w + r {
            continue;
        }
        if x - last_drawn_x < 2. * r + 1. {
            continue;
        }
        last_drawn_x = x;

        let bar = &bars[idx as usize];
        let high_y = y_for_price(&v.scale, bar.high);
        let step_y = 2. * r + gap;
        let shown = group.len().min(max_stack);
        let min_start = top_limit + r + (shown as f64 - 1.) * step_y;
        let mut y = min_start.max((bottom_limit - r).min(high_y - r - 6.));

        for (k, m) in group.iter().take(shown).enumerate() {
            let is_last = k == shown - 1 && group.len() > max_stack;
            let (border, bg) = match &m.color {
                MarkColor::Custom(c) => (c.border.as_str(), c.background.as_str()),
                MarkColor::Const(_) => ("#2962ff", "#2962ff"),
            };

            ctx.begin_path();
            ctx.arc(x, y, r, 0., PI * 2., false);
            ctx.set_fill_style(bg);
            ctx.fill();
            ctx.set_line_width(1.25);
            ctx.set_stroke_style(border);
            ctx.stroke();

            let label = if is_last {
                format!("+{}", group.len() - max_stack + 1)
            } else {
                // `label.slice(0, 2)`: the first two UTF-16 units.
                String::from_utf16_lossy(&m.label.encode_utf16().take(2).collect::<Vec<u16>>())
            };
            if !label.is_empty() {
                ctx.set_fill_style(if m.label_font_color.is_empty() { "#fff" } else { &m.label_font_color });
                ctx.set_font(&format!("bold {}px {}", if is_last { 8 } else { 9 }, v.font_family));
                ctx.set_text_align(TextAlign::Center);
                ctx.set_text_baseline(TextBaseline::Middle);
                ctx.fill_text(&label, x, y + 0.5);
            }
            v.mark_screen.push(MarkHit { mark: (*m).clone(), x, y, r });
            y -= step_y;
        }
    }
}

/// The hovered mark's text in a dark rounded box beside it (flipped to the
/// left near the plot's right edge), at most four lines.
pub fn draw_mark_tooltip(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let Some(hover) = &v.hover_mark else {
        return;
    };
    let Some(hit) = v.mark_screen.iter().find(|m| m.mark == *hover) else {
        return;
    };
    let text = if !hover.text.is_empty() { hover.text.as_str() } else { hover.label.as_str() };
    if text.is_empty() {
        return;
    }
    ctx.set_font(&format!("11px {}", v.font_family));
    let pad = 6.;
    let lines: Vec<&str> = text.split('\n').take(4).collect();
    let tw = lines.iter().map(|l| ctx.measure_text(l).width).fold(40., f64::max);
    let th = lines.len() as f64 * 14. + pad * 2.;
    let mut x = hit.x + hit.r + 8.;
    let mut y = hit.y - th / 2.;
    if x + tw + pad * 2. > v.scale.plot_l + v.scale.plot_w {
        x = hit.x - hit.r - 8. - tw - pad * 2.;
    }
    if y < v.scale.plot_t {
        y = v.scale.plot_t + 4.;
    }
    ctx.set_fill_style("rgba(24,22,21,0.92)");
    ctx.set_stroke_style("rgba(255,255,255,0.12)");
    round_rect(ctx, x, y, tw + pad * 2., th, 4.);
    ctx.fill();
    ctx.stroke();
    ctx.set_fill_style("#f4eee1");
    ctx.set_text_align(TextAlign::Left);
    ctx.set_text_baseline(TextBaseline::Top);
    for (i, l) in lines.iter().enumerate() {
        ctx.fill_text(l, x + pad, y + pad + i as f64 * 14.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Canvas;
    use crate::core::context::{ChartOptions, IndexRange};
    use crate::engine::paint::chrome::fixture::{context, rgb, same_rgb, series, Em, World};
    use crate::types::{MarkConstColor, MarkCustomColor};

    const T0: f64 = 1_700_000_000_000.;

    fn mark(id: &str, bar: f64, label: &str, color: MarkColor) -> Mark {
        Mark {
            id: id.into(),
            time: (T0 + bar * 60_000.) / 1000.,
            color,
            text: format!("Mark {id}"),
            label: label.into(),
            label_font_color: String::new(),
            min_size: 14.,
            border_width: None,
            hovered_border_width: None,
        }
    }

    fn red() -> MarkColor {
        MarkColor::Custom(MarkCustomColor { border: "#ff0000".into(), background: "#880000".into() })
    }

    fn world(marks: Vec<Mark>, options: ChartOptions) -> World {
        let mut c = context(options, "1", T0);
        c.bars = series(100, T0, 60_000., 100., 0.002);
        c.visible_range = IndexRange { from: 0., to: 99. };
        c.marks = marks;
        World::new(c, 700., 400., 90., 130.)
    }

    fn paint(world: &mut World) -> Em {
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            let mut v = world.view();
            draw_marks(&mut ctx, &mut v);
            draw_mark_tooltip(&mut ctx, &mut v);
        }
        em
    }

    #[test]
    fn marks_stack_above_their_bar_and_publish_hit_targets() {
        let marks = vec![
            mark("a", 10., "Earnings", red()),
            mark("b", 10., "B", MarkColor::Const(MarkConstColor::Green)),
            mark("c", 40., "C", red()),
        ];
        let mut world = world(marks, ChartOptions::default());
        let em = paint(&mut world);
        let hits = world.mark_screen.clone();
        assert_eq!(hits.len(), 3, "every mark is a hit target");
        assert!(hits.iter().all(|h| h.r == 7.));
        let (a, b) = (&hits[0], &hits[1]);
        assert_eq!(a.x, b.x, "marks on one bar share its x");
        assert_eq!(a.y - b.y, 2. * 7. + 3., "and stack upwards one circle and a gap apart");
        let high_y = y_for_price(&world.scale, world.context.bars[10].high);
        assert_eq!(a.y, high_y - 7. - 6., "the first sits just above the bar's high");
        let texts: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert_eq!(texts, vec!["Ea", "B", "C"], "a label keeps its first two characters");
        assert!(em.fills().iter().any(|(_, c)| same_rgb(*c, rgb("#880000"))), "a custom colour fills its circle");
        assert!(em.fills().iter().any(|(_, c)| same_rgb(*c, rgb("#2962ff"))), "a named colour paints the default blue");
    }

    #[test]
    fn a_crowded_bar_collapses_into_a_counter() {
        let marks: Vec<Mark> = (0..6).map(|i| mark(&format!("m{i}"), 20., "X", red())).collect();
        let mut world = world(marks, ChartOptions::default());
        let em = paint(&mut world);
        assert_eq!(world.mark_screen.len(), 4, "at most four circles per bar");
        let texts: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert_eq!(texts, vec!["X", "X", "X", "+3"], "the last one counts the rest");
        assert!(world.mark_screen.iter().all(|h| h.y - h.r >= 4.), "the stack stays inside the plot");
    }

    #[test]
    fn mark_on_bars_can_be_disabled() {
        let options = ChartOptions { disabled_features: vec!["mark_on_bars".into()], ..ChartOptions::default() };
        let mut world = world(vec![mark("a", 10., "A", red())], options);
        world.mark_screen.push(MarkHit { mark: world.context.marks[0].clone(), x: 0., y: 0., r: 7. });
        let em = paint(&mut world);
        assert!(em.rec.ops.is_empty() && world.mark_screen.is_empty(), "nothing painted and no stale targets");
    }

    #[test]
    fn the_hovered_mark_shows_its_tooltip() {
        let mut first = mark("a", 10., "A", red());
        first.text = "line one\nline two".into();
        let mut world = world(vec![first.clone(), mark("b", 98., "B", red())], ChartOptions::default());
        world.hover_mark = Some(first);
        let em = paint(&mut world);
        let texts = em.texts();
        let hit = world.mark_screen[0].clone();
        let one = texts.iter().find(|t| t.0 == "line one").expect("the first line");
        let two = texts.iter().find(|t| t.0 == "line two").expect("the second line");
        assert_eq!(one.1, hit.x + hit.r + 8. + 6., "beside the mark, inside its padding");
        assert_eq!(two.2 - one.2, 14., "one line every 14px");

        // Near the right edge the tooltip flips to the left of the mark.
        world.hover_mark = Some(world.context.marks[1].clone());
        let em = paint(&mut world);
        let tip = em.texts().into_iter().find(|t| t.0 == "Mark b").expect("the tooltip");
        let hit = world.mark_screen[1].clone();
        assert!(tip.1 < hit.x, "flipped left of the mark");
    }
}
