//! Port of raze-charts `src/drawings/tools/rectangle.ts`.
//!
//! Rectangle: two opposite corners, a border and an optional fill honouring
//! TradingView's backgroundColor / fillBackground / transparency. A filled
//! interior is part of the hit area because it is part of what is painted.

use std::rc::Rc;

use crate::canvas::Canvas;
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingEnv, DrawingGeometry, DrawingHit, DrawingPaintEnv, DrawingPropField, DrawingToolGroup,
};
use crate::engine::paint::view::{Rect, ScreenPoint};

use super::common::{
    apply_stroke, color_or, crisp, hit_anchor, in_rect, is_false, line_color_of, opacity_of, reach_of, rect_from,
    stroke_fields, AnyState, ToolDef, BODY,
};

/// A rectangle's fill colour and opacity.
#[derive(Debug, Clone, PartialEq)]
pub struct RectangleFill {
    pub color: String,
    pub opacity: f64,
}

/// Fill colour and opacity, or `None` when unfilled. An empty backgroundColor
/// follows the border colour at 12%; `transparency` (0-100) applies on top.
pub fn rectangle_fill(drawing: &AnyState, env: &DrawingEnv) -> Option<RectangleFill> {
    let p = &drawing.props;
    let own = color_or(p.get("backgroundColor"), "");
    let opacity = opacity_of(p.get("transparency"), 0.) * if own.is_empty() { 0.12 } else { 1. };
    if is_false(p, "fillBackground") || opacity <= 0. {
        return None;
    }
    Some(RectangleFill { color: if own.is_empty() { line_color_of(p, env) } else { own }, opacity })
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let (Some(a), Some(b)) = (geometry.anchors.first().copied().flatten(), geometry.anchors.get(1).copied().flatten())
    else {
        return;
    };
    let bounds = rect_from(a, b);
    if let Some(fill) = rectangle_fill(drawing, env) {
        ctx.set_global_alpha(ctx.global_alpha() * fill.opacity);
        ctx.set_fill_style(&fill.color);
        ctx.fill_rect(bounds.x, bounds.y, bounds.w, bounds.h);
        ctx.set_global_alpha(ctx.global_alpha() / fill.opacity);
    }
    let width = apply_stroke(ctx, &drawing.props, env, 0, None);
    let x = crisp(bounds.x, width);
    let y = crisp(bounds.y, width);
    ctx.stroke_rect(x, y, crisp(bounds.x + bounds.w, width) - x, crisp(bounds.y + bounds.h, width) - y);
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let a = geometry.anchors.first().copied().flatten()?;
    let b = geometry.anchors.get(1).copied().flatten()?;
    let bounds = rect_from(a, b);
    let reach = reach_of(tolerance, &drawing.props);
    // A plain struct: the inner box may be negative when the rectangle is thinner than the reach.
    let inner = Rect { x: bounds.x + reach, y: bounds.y + reach, w: bounds.w - 2. * reach, h: bounds.h - 2. * reach };
    let on_edge = in_rect(point, bounds, reach) && (inner.w < 0. || inner.h < 0. || !in_rect(point, inner, 0.));
    hit_anchor(point, &geometry.anchors, tolerance).or_else(|| {
        let filled = rectangle_fill(drawing, env).is_some() && in_rect(point, bounds, 0.);
        (in_rect(point, geometry.plot, 0.) && (on_edge || filled)).then_some(BODY)
    })
}

pub fn rectangle_tool() -> ToolDef {
    let mut props = stroke_fields(0);
    props.extend([
        ("backgroundColor".into(), DrawingPropField::color("Background", "")),
        ("fillBackground".into(), DrawingPropField::boolean("Fill background", true)),
        ("transparency".into(), DrawingPropField::number("Transparency", 0., Some(0.), Some(100.))),
    ]);
    ToolDef {
        id: "rectangle".into(),
        title: "Rectangle".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><rect x="3.5" y="4.5" width="11" height="9" rx="1" stroke="currentColor" stroke-width="1.5"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Shapes),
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
