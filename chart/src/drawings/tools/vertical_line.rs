//! Port of raze-charts `src/drawings/tools/verticalLine.ts`.
//!
//! Vertical line: one time anchor spanning the full plot height.

use std::rc::Rc;

use crate::canvas::Canvas;
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingConstrainInput, DrawingCursor, DrawingEnv, DrawingGeometry, DrawingHit, DrawingPaintEnv,
    DrawingToolGroup,
};
use crate::engine::paint::view::ScreenPoint;
use crate::types::ShapePoint;

use super::common::{apply_stroke, crisp, hit_anchor, in_rect, reach_of, stroke_fields, AnyState, ToolDef};

/// The single handle sits halfway down the plot, on the line.
fn handles(_drawing: &AnyState, geometry: &DrawingGeometry, _env: &DrawingEnv) -> Vec<ScreenPoint> {
    let plot = geometry.plot;
    geometry.anchors.first().copied().flatten().map(|a| ScreenPoint { x: a.x, y: plot.y + plot.h / 2. }).into_iter().collect()
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let Some(anchor) = geometry.anchors.first().copied().flatten() else { return };
    let plot = geometry.plot;
    let width = apply_stroke(ctx, &drawing.props, env, 0, None);
    let x = crisp(anchor.x, width);
    ctx.begin_path();
    ctx.move_to(x, plot.y);
    ctx.line_to(x, plot.y + plot.h);
    ctx.stroke();
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let x = geometry.anchors.first().copied().flatten()?.x;
    if !in_rect(point, geometry.plot, 0.) {
        return None;
    }
    let cursor = Some(DrawingCursor::EwResize);
    let handles: Vec<Option<ScreenPoint>> = handles(drawing, geometry, env).into_iter().map(Some).collect();
    if hit_anchor(point, &handles, tolerance).is_some() {
        return Some(DrawingHit::Anchor { index: 0, cursor });
    }
    ((point.x - x).abs() <= reach_of(tolerance, &drawing.props)).then_some(DrawingHit::Body { cursor })
}

fn constrain(input: &DrawingConstrainInput<'_>) -> ShapePoint {
    ShapePoint { price: input.points.get(input.index).and_then(|p| p.price).or(input.point.price), ..input.point }
}

pub fn vertical_line_tool() -> ToolDef {
    ToolDef {
        id: "vertical_line".into(),
        title: "Vertical line".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M9 2V16" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><path d="M5 9H13" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" opacity="0.35"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Lines),
        aliases: Vec::new(),
        anchors: DrawingAnchorSpec::Count(1),
        props: stroke_fields(0),
        text: false,
        paint: Rc::new(paint),
        hit_test: Rc::new(hit_test),
        handles: Some(Rc::new(handles)),
        constrain: Some(Rc::new(constrain)),
        validate_props: None,
        describe: None,
    }
}
