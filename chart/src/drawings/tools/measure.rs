//! Port of raze-charts `src/drawings/tools/measure.ts`.
//!
//! Measure (TradingView's date_and_price_range): a shaded box between two
//! anchors and a label with the price change (symbol-formatted), the
//! percentage, and the bar count with a humanised span. The label sits on a
//! theme backdrop outside the box so it never covers the measured candles.

use std::rc::Rc;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingEnv, DrawingGeometry, DrawingHit, DrawingPaintEnv, DrawingPropField, DrawingToolGroup,
};
use crate::engine::paint::primitives::round_rect;
use crate::engine::paint::view::{Rect, ScreenPoint};
use crate::util::format::{js_round, js_to_fixed};

use super::common::{
    apply_stroke, dist_to_segment, hit_anchor, in_rect, is_false, line_color_of, measurer, opacity_of, price_of,
    reach_of, rect_from, stroke_fields, AnyState, ToolDef, BODY,
};

const FONT_SIZE: f64 = 11.;
const LINE: f64 = 15.;
const PAD: f64 = 6.;

/// "+1.23", "−0.00000012": the sign, then the symbol formatter on the magnitude.
fn signed(value: f64, format: &dyn Fn(f64) -> String, suffix: &str) -> String {
    let sign = if value > 0. {
        "+"
    } else if value < 0. {
        "−"
    } else {
        ""
    };
    format!("{sign}{}{suffix}", format(value.abs()))
}

/// The label lines: price change with percentage, then bars and span.
pub fn measure_label(drawing: &AnyState, env: &DrawingEnv) -> Vec<String> {
    let (Some(p0), Some(p1)) = (drawing.points.first(), drawing.points.get(1)) else { return Vec::new() };
    let (Some(first), Some(second)) = (price_of(drawing, 0), price_of(drawing, 1)) else { return Vec::new() };
    let change = second - first;
    let x0 = env.time_to_x(p0.time);
    let x1 = env.time_to_x(p1.time);
    let bars = match (x0, x1) {
        (Some(x0), Some(x1)) if env.bar_spacing > 0. => js_round((x1 - x0) / env.bar_spacing),
        _ => 0.,
    };
    let percent = if first != 0. { (change / first.abs()) * 100. } else { 0. };
    vec![
        format!(
            "{} ({})",
            signed(change, &|v| env.format_price(v), ""),
            signed(percent, &|v| js_to_fixed(v, 2), "%")
        ),
        env.format_duration(bars, (p1.time - p0.time).abs()),
    ]
}

struct Layout {
    a: ScreenPoint,
    b: ScreenPoint,
    bounds: Rect,
    lines: Vec<String>,
    label: Rect,
}

/// Box between the anchors and the label rect, placed below a fall and above a rise, kept in the plot.
fn layout(drawing: &AnyState, geometry: &DrawingGeometry, env: &DrawingEnv, ctx: Option<&mut Canvas<'_>>) -> Option<Layout> {
    let a = geometry.anchors.first().copied().flatten()?;
    let b = geometry.anchors.get(1).copied().flatten()?;
    let plot = geometry.plot;
    let bounds = rect_from(a, b);
    let lines = measure_label(drawing, env);
    let mut measure = measurer(&format!("{FONT_SIZE}px {}", env.font_family), FONT_SIZE, ctx, env.extras.measure_text.clone());
    let widest = lines.iter().map(|line| measure(line)).fold(0., f64::max);
    let w = widest.ceil() + PAD * 3.;
    let h = lines.len() as f64 * LINE + PAD * 2.;
    let below = bounds.y + bounds.h + PAD;
    let above = bounds.y - PAD - h;
    let preferred = if b.y >= a.y { below } else { above };
    let y = if preferred + h > plot.y + plot.h {
        above
    } else if preferred < plot.y {
        below
    } else {
        preferred
    };
    let x = (plot.x + 2.).max((plot.x + plot.w - w - 2.).min(bounds.x + bounds.w / 2. - w / 2.));
    let label = Rect { x, y: (plot.y + 2.).max((plot.y + plot.h - h - 2.).min(y)), w, h };
    Some(Layout { a, b, bounds, lines, label })
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let Some(l) = layout(drawing, geometry, env, Some(ctx)) else { return };
    let p = &drawing.props;
    let color = line_color_of(p, env);
    let alpha = ctx.global_alpha();
    if !is_false(p, "fillBackground") {
        ctx.set_global_alpha(alpha * opacity_of(p.get("transparency"), 90.));
        ctx.set_fill_style(&color);
        ctx.fill_rect(l.bounds.x, l.bounds.y, l.bounds.w, l.bounds.h);
        ctx.set_global_alpha(alpha);
    }
    apply_stroke(ctx, p, env, 2, Some(&color));
    ctx.begin_path();
    ctx.move_to(l.a.x, l.a.y);
    ctx.line_to(l.b.x, l.b.y);
    ctx.stroke();
    if l.lines.is_empty() {
        return;
    }
    ctx.set_line_dash(&[]);
    ctx.set_line_width(1.);
    ctx.set_fill_style(&env.theme.label_background);
    round_rect(ctx, l.label.x, l.label.y, l.label.w, l.label.h, 4.);
    ctx.fill();
    ctx.stroke();
    ctx.set_font(&format!("{FONT_SIZE}px {}", env.font_family));
    ctx.set_fill_style(&env.theme.label_text);
    ctx.set_text_align(TextAlign::Center);
    ctx.set_text_baseline(TextBaseline::Middle);
    for (i, line) in l.lines.iter().enumerate() {
        ctx.fill_text(line, l.label.x + l.label.w / 2., l.label.y + PAD + LINE * (i as f64 + 0.5));
    }
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let l = layout(drawing, geometry, env, None)?;
    let hit = dist_to_segment(point, (l.a, l.b)) <= reach_of(tolerance, &drawing.props)
        || (!is_false(&drawing.props, "fillBackground") && in_rect(point, l.bounds, 0.))
        || (!l.lines.is_empty() && in_rect(point, l.label, 0.));
    hit_anchor(point, &geometry.anchors, tolerance).or_else(|| (hit && in_rect(point, geometry.plot, 0.)).then_some(BODY))
}

pub fn measure_tool() -> ToolDef {
    let mut props = stroke_fields(2);
    props.extend([
        ("fillBackground".into(), DrawingPropField::boolean("Background", true)),
        ("transparency".into(), DrawingPropField::number("Background transparency", 90., Some(0.), Some(100.))),
    ]);
    ToolDef {
        id: "measure".into(),
        title: "Measure".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M3 14H15M3 14V11M15 14V11M9 14V6" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Measure),
        aliases: vec!["date_and_price_range".into()],
        anchors: DrawingAnchorSpec::Count(2),
        props,
        text: false,
        paint: Rc::new(paint),
        hit_test: Rc::new(hit_test),
        handles: None,
        constrain: None,
        validate_props: None,
        describe: None,
    }
}
