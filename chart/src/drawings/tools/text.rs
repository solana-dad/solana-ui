//! Port of raze-charts `src/drawings/tools/text.ts`.
//!
//! Text: a label whose top-left corner is the anchor. Honours font size,
//! bold/italic, colour, background, border, multi-line text and word
//! wrapping, and hit-tests the measured box it paints (never the empty space
//! beside it).

use std::rc::Rc;

use crate::canvas::{Canvas, TextBaseline};
use crate::drawings::types::{
    DrawingAnchorSpec, DrawingCursor, DrawingEnv, DrawingGeometry, DrawingHit, DrawingPaintEnv, DrawingPropField,
    DrawingPropGroup, DrawingToolGroup,
};
use crate::engine::paint::view::{Rect, ScreenPoint};
use crate::util::format::{js_number_to_string, js_round};

use super::common::{color_or, crisp, hit_anchor, in_rect, is_false, is_true, measurer, num, wrap_text, AnyState, ToolDef};

/// Padding between a text drawing's box and its text (CSS px); the inline editor aligns to it.
pub const TEXT_PAD: f64 = 4.;
const PAD: f64 = TEXT_PAD;

/// Font, lines, line height and box of a text drawing.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    pub font: String,
    pub lines: Vec<String>,
    pub line_height: f64,
    pub bounds: Rect,
}

/// Font, lines, line height and box of a text drawing anchored at `origin`.
pub fn text_layout(drawing: &AnyState, origin: ScreenPoint, env: &DrawingEnv, ctx: Option<&mut Canvas<'_>>) -> TextLayout {
    let p = &drawing.props;
    let size = num(p.get("fontsize"), 14.).clamp(6., 200.);
    let font = format!(
        "{}{}{}px {}",
        if is_true(p, "italic") { "italic " } else { "" },
        if is_true(p, "bold") { "bold " } else { "" },
        js_number_to_string(size),
        env.font_family
    );
    let mut measure = measurer(&font, size, ctx, env.extras.measure_text.clone());
    let wrap = is_true(p, "wordWrap").then(|| num(p.get("wordWrapWidth"), 200.).max(20.));
    let text = if drawing.text.is_empty() { "Text" } else { drawing.text.as_str() };
    let lines = wrap_text(text, &mut *measure, wrap);
    let line_height = js_round(size * 1.3);
    let widest = lines.iter().map(|line| measure(line)).fold(f64::NEG_INFINITY, f64::max);
    let bounds = Rect {
        x: origin.x,
        y: origin.y,
        w: widest.ceil() + PAD * 2.,
        h: lines.len() as f64 * line_height + PAD * 2.,
    };
    TextLayout { font, lines, line_height, bounds }
}

fn paint(ctx: &mut Canvas<'_>, drawing: &AnyState, geometry: &DrawingGeometry, env: &mut DrawingPaintEnv<'_>) {
    let Some(anchor) = geometry.anchors.first().copied().flatten() else { return };
    let p = &drawing.props;
    let TextLayout { font, lines, line_height, bounds } = text_layout(drawing, anchor, env, Some(ctx));
    // `textcolor` is the TradingView alias and `linecolor` the colour earlier
    // releases painted text with (UI-created text saved it there); empty
    // follows the theme label colour (>= 4.5:1).
    let color =
        color_or(p.get("color"), &color_or(p.get("textcolor"), &color_or(p.get("linecolor"), &env.theme.label_text)));
    let x = crisp(bounds.x, 1.);
    let y = crisp(bounds.y, 1.);
    if !is_false(p, "fillBackground") {
        ctx.set_fill_style(&color_or(p.get("backgroundColor"), &env.theme.label_background));
        ctx.fill_rect(x - 0.5, y - 0.5, js_round(bounds.w), js_round(bounds.h));
    }
    if is_true(p, "drawBorder") {
        ctx.set_stroke_style(&color_or(p.get("borderColor"), &color));
        ctx.set_line_width(1.);
        ctx.stroke_rect(x, y, js_round(bounds.w) - 1., js_round(bounds.h) - 1.);
    }
    ctx.set_font(&font);
    ctx.set_fill_style(&color);
    ctx.set_text_baseline(TextBaseline::Middle);
    for (i, line) in lines.iter().enumerate() {
        ctx.fill_text(line, bounds.x + PAD, bounds.y + PAD + line_height * (i as f64 + 0.5));
    }
}

fn hit_test(
    point: ScreenPoint,
    drawing: &AnyState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    let anchor = geometry.anchors.first().copied().flatten()?;
    if !in_rect(point, geometry.plot, 0.) {
        return None;
    }
    hit_anchor(point, &geometry.anchors, tolerance).or_else(|| {
        in_rect(point, text_layout(drawing, anchor, env, None).bounds, 0.)
            .then_some(DrawingHit::Label { cursor: Some(DrawingCursor::Move) })
    })
}

pub fn text_tool() -> ToolDef {
    let text = DrawingPropGroup::Text;
    ToolDef {
        id: "text".into(),
        title: "Text".into(),
        icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M4 4.5H14M9 4.5V14.5M6.5 14.5H11.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#.into(),
        group: Some(DrawingToolGroup::Annotation),
        aliases: Vec::new(),
        anchors: DrawingAnchorSpec::Count(1),
        props: vec![
            ("color".into(), DrawingPropField::color("Text color", "").in_group(text)),
            ("fontsize".into(), DrawingPropField::number("Font size", 14., Some(6.), Some(200.)).in_group(text)),
            ("bold".into(), DrawingPropField::boolean("Bold", false).in_group(text)),
            ("italic".into(), DrawingPropField::boolean("Italic", false).in_group(text)),
            ("backgroundColor".into(), DrawingPropField::color("Background", "")),
            ("fillBackground".into(), DrawingPropField::boolean("Fill background", true)),
            ("borderColor".into(), DrawingPropField::color("Border color", "")),
            ("drawBorder".into(), DrawingPropField::boolean("Border", false)),
            ("wordWrap".into(), DrawingPropField::boolean("Wrap text", false).in_group(text)),
            (
                "wordWrapWidth".into(),
                DrawingPropField::number("Wrap width", 200., Some(20.), Some(2000.)).in_group(text),
            ),
        ],
        text: true,
        paint: Rc::new(paint),
        hit_test: Rc::new(hit_test),
        handles: None,
        constrain: None,
        validate_props: None,
        describe: None,
    }
}
