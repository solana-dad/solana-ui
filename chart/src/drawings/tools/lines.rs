//! Port of raze-charts `src/drawings/tools/lines.ts`.
//!
//! Straight-line tools: trend line, ray and extended line. One implementation
//! with TradingView's extendLeft/extendRight; every variant paints and
//! hit-tests exactly the segment it draws, clipped to the plot.

use std::rc::Rc;

use crate::canvas::Canvas;
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingEnv, DrawingGeometry, DrawingHit, DrawingPaintEnv, DrawingPropField, DrawingToolGroup,
};
use crate::engine::paint::view::ScreenPoint;

use super::common::{
    apply_stroke, clip_line, dist_to_segment, hit_anchor, is_true, reach_of, stroke_fields, AnyState, Segment, ToolDef,
    BODY,
};

/// The painted segment: anchors clipped to the plot, extended where requested.
pub fn line_segment(drawing: &AnyState, geometry: &DrawingGeometry) -> Option<Segment> {
    let a = geometry.anchors.first().copied().flatten()?;
    let b = geometry.anchors.get(1).copied().flatten()?;
    clip_line(a, b, geometry.plot, is_true(&drawing.props, "extendLeft"), is_true(&drawing.props, "extendRight"))
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let Some((a, b)) = line_segment(drawing, geometry) else { return };
    apply_stroke(ctx, &drawing.props, env, 0, None);
    ctx.begin_path();
    ctx.move_to(a.x, a.y);
    ctx.line_to(b.x, b.y);
    ctx.stroke();
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    _env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let segment = line_segment(drawing, geometry);
    hit_anchor(point, &geometry.anchors, tolerance).or_else(|| {
        segment.filter(|segment| dist_to_segment(point, *segment) <= reach_of(tolerance, &drawing.props)).map(|_| BODY)
    })
}

fn line_tool(id: &str, title: &str, icon: &str, extend_left: bool, extend_right: bool) -> ToolDef {
    let mut props = stroke_fields(0);
    props.push(("extendLeft".into(), DrawingPropField::boolean("Extend left", extend_left)));
    props.push(("extendRight".into(), DrawingPropField::boolean("Extend right", extend_right)));
    ToolDef {
        id: id.into(),
        title: title.into(),
        icon: icon.into(),
        group: Some(DrawingToolGroup::Lines),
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

pub fn trend_line_tool() -> ToolDef {
    line_tool(
        "trend_line",
        "Trend line",
        r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M3 14L8 8L11 11L15 4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/><circle cx="15" cy="4" r="1.4" fill="currentColor"/><circle cx="3" cy="14" r="1.4" fill="currentColor"/></svg>"#,
        false,
        false,
    )
}

pub fn ray_tool() -> ToolDef {
    line_tool(
        "ray",
        "Ray",
        r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M3 14L15 4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="3" cy="14" r="1.4" fill="currentColor"/></svg>"#,
        false,
        true,
    )
}

pub fn extended_line_tool() -> ToolDef {
    ToolDef {
        aliases: vec!["extended".into()],
        ..line_tool(
            "extended_line",
            "Extended line",
            r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M2 15L16 3" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-dasharray="3 2"/></svg>"#,
            true,
            true,
        )
    }
}
