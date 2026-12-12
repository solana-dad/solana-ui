//! Port of raze-charts `src/drawings/tools/fibRetracement.ts`.
//!
//! Fibonacci retracement with TradingView's direction: level 1 sits at the
//! first anchor and level 0 at the second, so a low-to-high draw puts 0% at the
//! high and 61.8% at high - 0.618 * range; `reverse` flips it. Levels are
//! computed in price space (exact on log and percent scales) and every painted
//! level line is part of the hit area.

use std::rc::Rc;

use serde_json::Value;

use crate::canvas::{Canvas, TextBaseline};
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingEnv, DrawingGeometry, DrawingHit, DrawingLevel, DrawingPaintEnv, DrawingPropField,
    DrawingPropGroup, DrawingToolGroup,
};
use crate::engine::paint::view::ScreenPoint;
use crate::util::format::js_to_fixed;

use super::common::{
    apply_stroke, color_or, crisp, dist_to_segment, hit_anchor, in_rect, is_false, is_true, line_color_of, opacity_of,
    price_of, reach_of, stroke_fields, AnyState, ToolDef, BODY,
};

const fn level(value: f64) -> DrawingLevel {
    DrawingLevel { value, color: None, visible: None }
}

pub const DEFAULT_FIB_LEVELS: &[DrawingLevel] =
    &[level(0.), level(0.236), level(0.382), level(0.5), level(0.618), level(0.786), level(1.)];

/// Price of a retracement level (TradingView direction unless `reverse`).
pub fn fib_level_price(first: f64, second: f64, level: f64, reverse: bool) -> f64 {
    if reverse {
        first + (second - first) * level
    } else {
        second + (first - second) * level
    }
}

/// One painted level line.
#[derive(Debug, Clone, PartialEq)]
pub struct LevelLine {
    pub level: DrawingLevel,
    pub price: f64,
    pub y: f64,
    pub color: String,
}

/// Painted level lines (visible levels only) and their shared x extent.
#[derive(Debug, Clone, PartialEq)]
pub struct FibLevels {
    pub lines: Vec<LevelLine>,
    pub left: f64,
    pub right: f64,
}

/// A `levels` entry as the props hold it: `{ value, color?, visible? }`
/// (`None` when it has no finite value or is hidden).
fn visible_level(entry: &Value) -> Option<DrawingLevel> {
    if entry.get("visible") == Some(&Value::Bool(false)) {
        return None;
    }
    let value = entry.get("value")?.as_f64().filter(|v| v.is_finite())?;
    let color = entry.get("color").and_then(Value::as_str).map(str::to_string);
    Some(DrawingLevel { value, color, visible: entry.get("visible").and_then(Value::as_bool) })
}

/// Painted level lines (visible levels only) and their shared x extent.
pub fn fib_levels(drawing: &AnyState, geometry: &DrawingGeometry, env: &DrawingEnv) -> FibLevels {
    let first = price_of(drawing, 0);
    let second = price_of(drawing, 1);
    let p = &drawing.props;
    let a = geometry.anchors.first().copied().flatten();
    let b = geometry.anchors.get(1).copied().flatten();
    let (Some(a), Some(b), Some(first), Some(second)) = (a, b, first, second) else {
        return FibLevels { lines: Vec::new(), left: 0., right: 0. };
    };
    let levels: Vec<DrawingLevel> = match p.get("levels") {
        Some(Value::Array(levels)) => levels.iter().filter_map(visible_level).collect(),
        _ => DEFAULT_FIB_LEVELS.to_vec(),
    };
    let lines = levels
        .into_iter()
        .map(|level| {
            let price = fib_level_price(first, second, level.value, is_true(p, "reverse"));
            let color = color_or(level.color.as_ref().map(|c| Value::String(c.clone())).as_ref(), &line_color_of(p, env));
            LevelLine { price, y: env.price_to_y(price), color, level }
        })
        .collect();
    let plot = geometry.plot;
    FibLevels { lines, left: a.x.min(b.x), right: if is_false(p, "extendLines") { a.x.max(b.x) } else { plot.x + plot.w } }
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let p = &drawing.props;
    let FibLevels { lines, left, right } = fib_levels(drawing, geometry, env);
    let (Some(a), Some(b)) = (geometry.anchors.first().copied().flatten(), geometry.anchors.get(1).copied().flatten())
    else {
        return;
    };
    let alpha = ctx.global_alpha();
    if is_true(p, "fillBackground") {
        ctx.set_global_alpha(alpha * opacity_of(p.get("transparency"), 85.));
        for pair in lines.windows(2) {
            let (prev, line) = (&pair[0], &pair[1]);
            ctx.set_fill_style(&line.color);
            ctx.fill_rect(left, prev.y.min(line.y), right - left, (line.y - prev.y).abs());
        }
    }
    // The dashed trend line between the anchors.
    ctx.set_global_alpha(alpha * 0.6);
    let mut dashed = p.clone();
    dashed.insert("linestyle".into(), Value::from(2));
    apply_stroke(ctx, &dashed, env, 0, None);
    ctx.begin_path();
    ctx.move_to(a.x, a.y);
    ctx.line_to(b.x, b.y);
    ctx.stroke();

    ctx.set_font(&format!("10px {}", env.font_family));
    ctx.set_text_baseline(TextBaseline::Bottom);
    for LevelLine { level, price, y, color } in &lines {
        // Colourless default levels keep the 0 and 100% bounds stronger than the inner levels.
        let strong = level.color.as_deref().is_some_and(|c| !c.is_empty()) || level.value == 0. || level.value == 1.;
        ctx.set_global_alpha(alpha * if strong { 1. } else { 0.7 });
        let width = apply_stroke(ctx, p, env, 0, Some(color));
        let yy = crisp(*y, width);
        ctx.begin_path();
        ctx.move_to(left, yy);
        ctx.line_to(right, yy);
        ctx.stroke();
        let mut parts = Vec::new();
        if !is_false(p, "showCoeffs") {
            parts.push(format!("{}%", js_to_fixed(level.value * 100., 1)));
        }
        if !is_false(p, "showPrices") {
            parts.push(match &env.extras.format_axis_price {
                Some(format) => format(*price),
                None => env.format_price(*price),
            });
        }
        let text = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ");
        ctx.set_global_alpha(alpha);
        ctx.set_fill_style(color);
        ctx.fill_text(&text, left + 4., yy - 2.);
    }
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let FibLevels { lines, left, right } = fib_levels(drawing, geometry, env);
    let a = geometry.anchors.first().copied().flatten();
    let b = geometry.anchors.get(1).copied().flatten();
    let reach = reach_of(tolerance, &drawing.props);
    let on_level =
        lines.iter().any(|line| point.x >= left - reach && point.x <= right + reach && (point.y - line.y).abs() <= reach);
    hit_anchor(point, &geometry.anchors, tolerance).or_else(|| {
        let on_trend = matches!((a, b), (Some(a), Some(b)) if dist_to_segment(point, (a, b)) <= reach);
        (in_rect(point, geometry.plot, 0.) && (on_level || on_trend)).then_some(BODY)
    })
}

pub fn fib_retracement_tool() -> ToolDef {
    let mut props = stroke_fields(0);
    props.extend([
        ("levels".into(), DrawingPropField::levels("Levels", DEFAULT_FIB_LEVELS)),
        ("reverse".into(), DrawingPropField::boolean("Reverse", false)),
        ("extendLines".into(), DrawingPropField::boolean("Extend lines right", true)),
        ("showCoeffs".into(), DrawingPropField::boolean("Levels", true).in_group(DrawingPropGroup::Text)),
        ("showPrices".into(), DrawingPropField::boolean("Prices", true).in_group(DrawingPropGroup::Text)),
        ("fillBackground".into(), DrawingPropField::boolean("Background", false)),
        ("transparency".into(), DrawingPropField::number("Background transparency", 85., Some(0.), Some(100.))),
    ]);
    ToolDef {
        id: "fib_retracement".into(),
        title: "Fib retracement".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M3 3.5H15M3 7H15M3 11H15M3 14.5H15" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/><path d="M3 3.5V14.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Fibonacci),
        aliases: Vec::new(),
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
