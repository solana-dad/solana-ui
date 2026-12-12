//! Port of raze-charts `src/drawings/tools/horizontalLine.ts`.
//!
//! Horizontal line: one price anchor across the whole plot, an optional
//! right-aligned text label and a price-axis tag (showPrice). The tag is queued
//! through env.push_axis_tag so the axis-overlay pass paints it after the price
//! axis instead of underneath it.

use std::rc::Rc;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingAxisTag, DrawingConstrainInput, DrawingCursor, DrawingEnv, DrawingGeometry, DrawingHit,
    DrawingPaintEnv, DrawingPropField, DrawingPropGroup, DrawingToolGroup,
};
use crate::engine::paint::view::{Rect, ScreenPoint, TagAxis};
use crate::types::ShapePoint;
use crate::util::format::{js_number_to_string, js_round};

use super::common::{
    apply_stroke, color_or, crisp, hit_anchor, in_rect, is_false, is_true, line_color_of, measurer, num, price_of,
    reach_of, readable_text_on, stroke_fields, AnyState, BuiltinEnv, ToolDef,
};

fn line_y(drawing: &AnyState, env: &DrawingEnv) -> Option<f64> {
    price_of(drawing, 0).map(|price| env.price_to_y(price))
}

/// Label layout: the stacked y from the runtime, the font and the text box.
struct Label {
    font: String,
    label_y: f64,
    baseline: f64,
    right: f64,
    bounds: Rect,
}

fn label(drawing: &AnyState, env: &BuiltinEnv, y: f64, ctx: Option<&mut Canvas<'_>>) -> Label {
    let p = &drawing.props;
    let size = num(p.get("fontsize"), 11.).max(6.);
    let font = format!(
        "{}{}{}px {}",
        if is_true(p, "italic") { "italic " } else { "" },
        if is_true(p, "bold") { "bold " } else { "" },
        js_number_to_string(size),
        env.font_family
    );
    let label_y = env.extras.horizontal_label_y.as_ref().and_then(|m| m.get(&drawing.id).copied()).unwrap_or(y);
    let baseline = js_round(label_y) - 3.;
    let width = measurer(&font, size, ctx, env.extras.measure_text.clone())(&drawing.text);
    let right = env.plot.x + env.plot.w - 6.;
    Label { font, label_y, baseline, right, bounds: Rect { x: right - width - 2., y: baseline - size, w: width + 4., h: size + 4. } }
}

/// The single handle: at the anchor's time, kept inside the plot.
fn handle(drawing: &AnyState, geometry: &DrawingGeometry, env: &DrawingEnv) -> Option<ScreenPoint> {
    let y = line_y(drawing, env)?;
    let Rect { x, w, .. } = geometry.plot;
    let at = geometry.anchors.first().copied().flatten().map_or(x + w / 2., |a| a.x);
    Some(ScreenPoint { x: (x + 8.).max((x + w - 8.).min(at)), y })
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, _geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let Some(y) = line_y(drawing, env) else { return };
    let p = &drawing.props;
    let color = line_color_of(p, env);
    let Rect { x, y: top, w, h } = env.plot;
    let width = apply_stroke(ctx, p, env, 0, None);
    let yy = crisp(y, width);
    ctx.begin_path();
    ctx.move_to(x, yy);
    ctx.line_to(x + w, yy);
    ctx.stroke();

    if !drawing.text.is_empty() {
        let l = label(drawing, env, y, Some(ctx));
        ctx.set_font(&l.font);
        ctx.set_text_align(TextAlign::Right);
        ctx.set_text_baseline(TextBaseline::Bottom);
        if (l.label_y - y).abs() > 2. {
            // Pushed down by the stacking pass: a backdrop keeps it from reading as another line's label.
            ctx.set_fill_style(&env.theme.label_background);
            ctx.fill_rect(l.bounds.x, l.bounds.y, l.bounds.w, l.bounds.h);
        }
        ctx.set_fill_style(&color_or(p.get("textcolor"), &color));
        ctx.fill_text(&drawing.text, l.right, l.baseline);
    }

    if !is_false(p, "showPrice") && y >= top && y <= top + h {
        let price = price_of(drawing, 0).expect("line_y had a price");
        let text = match &env.extras.format_axis_price {
            Some(format) => format(price),
            None => env.format_price(price),
        };
        let tag = DrawingAxisTag {
            axis: TagAxis::Price,
            coord: y,
            text,
            background: color.clone(),
            color: readable_text_on(&color).to_string(),
            bold: false,
            clamp: None,
            priority: None,
        };
        env.push_axis_tag(tag);
    }
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let y = line_y(drawing, env)?;
    if !in_rect(point, geometry.plot, tolerance) {
        return None;
    }
    let cursor = Some(DrawingCursor::NsResize);
    if hit_anchor(point, &[handle(drawing, geometry, env)], tolerance).is_some() {
        return Some(DrawingHit::Anchor { index: 0, cursor });
    }
    if !drawing.text.is_empty() && in_rect(point, label(drawing, env, y, None).bounds, 0.) {
        return Some(DrawingHit::Label { cursor });
    }
    ((point.y - y).abs() <= reach_of(tolerance, &drawing.props)).then_some(DrawingHit::Body { cursor })
}

fn handles(drawing: &AnyState, geometry: &DrawingGeometry, env: &DrawingEnv) -> Vec<ScreenPoint> {
    handle(drawing, geometry, env).into_iter().collect()
}

fn constrain(input: &DrawingConstrainInput<'_>) -> ShapePoint {
    ShapePoint { time: input.points.get(input.index).map_or(input.point.time, |p| p.time), ..input.point }
}

pub fn horizontal_line_tool() -> ToolDef {
    let mut props = stroke_fields(0);
    props.extend([
        ("showPrice".into(), DrawingPropField::boolean("Price label", true)),
        ("textcolor".into(), DrawingPropField::color("Text color", "").in_group(DrawingPropGroup::Text)),
        (
            "fontsize".into(),
            DrawingPropField::number("Font size", 11., Some(6.), Some(72.)).in_group(DrawingPropGroup::Text),
        ),
        ("bold".into(), DrawingPropField::boolean("Bold", false).in_group(DrawingPropGroup::Text)),
        ("italic".into(), DrawingPropField::boolean("Italic", false).in_group(DrawingPropGroup::Text)),
    ]);
    ToolDef {
        id: "horizontal_line".into(),
        title: "Horizontal line".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M2 9H16" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><path d="M9 5V13" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" opacity="0.35"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Lines),
        aliases: Vec::new(),
        anchors: DrawingAnchorSpec::Count(1),
        props,
        text: true,
        paint: Rc::new(paint),
        hit_test: Rc::new(hit_test),
        handles: Some(Rc::new(handles)),
        constrain: Some(Rc::new(constrain)),
        validate_props: None,
        describe: None,
    }
}
