//! Port of raze-charts `src/drawings/tools/common.ts`.
//!
//! Shared geometry, styling and hit-testing helpers for the built-in drawing
//! tools. Everything here is CSS-pixel math over the DrawingToolDefinition
//! contract (../types.rs); tools never reach into engine internals.

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;

use crate::canvas::Canvas;
use crate::core::theme::is_light_color;
use crate::drawings::types::{
    DrawingCursor, DrawingEnv, DrawingHit, DrawingLineStyle, DrawingPaintEnv, DrawingPropField, DrawingProps,
    DrawingState,
};
use crate::engine::paint::view::{Rect, ScreenPoint};
use crate::util::format::js_round;

/// The host's text measurer for a CSS `font` (hit tests run between frames,
/// where the TypeScript measured on a detached canvas): `(text, font)`.
pub type TextMeasureFn = Rc<dyn Fn(&str, &str) -> f64>;

/// Engine-provided extras visible only to the built-in tools. Host tools see
/// the plain contract; built-ins degrade gracefully when an extra is absent
/// (for example when a tool is painted by a synthetic test view).
#[derive(Clone, Default)]
pub struct BuiltinEnvExtras {
    /// Price formatted exactly like the price axis (percent/log aware).
    pub format_axis_price: Option<Rc<dyn Fn(f64) -> String>>,
    /// Stacked label positions for horizontal lines (id -> label y).
    pub horizontal_label_y: Option<Rc<HashMap<String, f64>>>,
    /// Width of a text in a CSS font, for hit tests made without a canvas.
    /// Absent, the average glyph width is used.
    pub measure_text: Option<TextMeasureFn>,
}

impl std::fmt::Debug for BuiltinEnvExtras {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinEnvExtras")
            .field("format_axis_price", &self.format_axis_price.is_some())
            .field("horizontal_label_y", &self.horizontal_label_y)
            .field("measure_text", &self.measure_text.is_some())
            .finish()
    }
}

/// [`DrawingEnv`] with the extras (`DrawingEnv & BuiltinEnvExtras`): the
/// extras are a field of every environment here.
pub type BuiltinEnv = DrawingEnv;
/// [`DrawingPaintEnv`] with the extras.
pub type BuiltinPaintEnv<'a> = DrawingPaintEnv<'a>;
pub type Props = DrawingProps;
pub type AnyState = DrawingState;
/// Built-ins are typed with erased props and coerce every value they read.
pub use crate::drawings::registry::RegisteredDrawingTool as ToolDef;

/// JavaScript's `\s` (and what `trim()` removes).
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\x0b'
            | '\x0c'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `props[key] === true`.
pub fn is_true(props: &Props, key: &str) -> bool {
    props.get(key) == Some(&Value::Bool(true))
}

/// `props[key] === false`.
pub fn is_false(props: &Props, key: &str) -> bool {
    props.get(key) == Some(&Value::Bool(false))
}

// ── Shared property fields ──────────────────────────────────────────────────

/// Stroke fields shared by every line-based tool; empty colour = theme default.
pub fn stroke_fields(style: DrawingLineStyle) -> Vec<(String, DrawingPropField)> {
    vec![
        ("linecolor".into(), DrawingPropField::color("Line color", "")),
        ("linewidth".into(), DrawingPropField::line_width("Line width", 1.)),
        ("linestyle".into(), DrawingPropField::line_style("Line style", style)),
    ]
}

// ── Props and colours ───────────────────────────────────────────────────────

/// A colour prop, or the fallback when it is empty/unset ("auto").
pub fn color_or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(Value::String(s)) if !s.trim_matches(is_js_space).is_empty() => s.clone(),
        _ => fallback.to_string(),
    }
}

/// Stroke colour: `linecolor`, then legacy `color`, then the theme default.
pub fn line_color_of(props: &Props, env: &DrawingEnv) -> String {
    color_or(props.get("linecolor"), &color_or(props.get("color"), &env.theme.drawing_default))
}

/// Text colour with >= 4.5:1 contrast on a solid pill of `background`.
pub fn readable_text_on(background: &str) -> &'static str {
    if is_light_color(background) {
        "#131722"
    } else {
        "#ffffff"
    }
}

/// Finite numeric prop, else the fallback.
pub fn num(value: Option<&Value>, fallback: f64) -> f64 {
    value.and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(fallback)
}

/// Opacity for a TradingView `transparency` prop (0 opaque .. 100 invisible).
pub fn opacity_of(transparency: Option<&Value>, fallback: f64) -> f64 {
    1. - num(transparency, fallback).clamp(0., 100.) / 100.
}

/// Stroke width (TradingView 1-4; any positive width up to 16 here).
pub fn width_of(props: &Props) -> f64 {
    let width = num(props.get("linewidth"), 1.);
    if width > 0. {
        width.min(16.)
    } else {
        1.
    }
}

/// Price of a data-space anchor, or `None` for a missing/non-finite price.
pub fn price_of(drawing: &AnyState, index: usize) -> Option<f64> {
    drawing.points.get(index).and_then(|p| p.price).filter(|p| p.is_finite())
}

// ── Stroke styles ───────────────────────────────────────────────────────────

/// TradingView line styles: 0 solid, 1 dotted, 2 dashed, 3 large dashed, 4 sparse dotted.
const DASHES: [&[f64]; 5] = [&[], &[2., 3.], &[5., 4.], &[8., 6.], &[2., 8.]];

/// Dash pattern for a line style, scaled by width so thick dotted lines still read as dots.
pub fn dash_pattern(style: Option<&Value>, width: f64, fallback: usize) -> Vec<f64> {
    let index = style
        .and_then(Value::as_f64)
        .filter(|s| s.fract() == 0. && *s >= 0. && (*s as usize) < DASHES.len())
        .map_or(fallback, |s| s as usize);
    DASHES[index.min(DASHES.len() - 1)].iter().map(|length| length * width.max(1.)).collect()
}

/// Apply a drawing's stroke colour, width and dash (`linestyle`, or `style`
/// when unset); `color` defaults to [`line_color_of`]. Returns the width.
pub fn apply_stroke(ctx: &mut Canvas<'_>, props: &Props, env: &DrawingEnv, style: usize, color: Option<&str>) -> f64 {
    let width = width_of(props);
    let color = color.map_or_else(|| line_color_of(props, env), str::to_string);
    ctx.set_stroke_style(&color);
    ctx.set_line_width(width);
    ctx.set_line_dash(&dash_pattern(props.get("linestyle"), width, style));
    width
}

/// Snap a coordinate so a stroke of `width` covers whole device pixels.
pub fn crisp(value: f64, width: f64) -> f64 {
    if js_round(width) % 2. != 0. {
        js_round(value) + 0.5
    } else {
        js_round(value)
    }
}

// ── Geometry ────────────────────────────────────────────────────────────────

pub type Segment = (ScreenPoint, ScreenPoint);

/// Clip the line through `a` and `b` to `rect` (Liang-Barsky). t = 0 is `a` and
/// t = 1 is `b`; `extend_start`/`extend_end` make either end infinite (a ray or
/// a full line). Returns `None` when nothing lies inside, so rays and extended
/// lines always reach the plot edges instead of stopping after a fixed length.
pub fn clip_line(a: ScreenPoint, b: ScreenPoint, rect: Rect, extend_start: bool, extend_end: bool) -> Option<Segment> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let mut t0 = if extend_start { f64::NEG_INFINITY } else { 0. };
    let mut t1 = if extend_end { f64::INFINITY } else { 1. };
    let edges = [(-dx, a.x - rect.x), (dx, rect.x + rect.w - a.x), (-dy, a.y - rect.y), (dy, rect.y + rect.h - a.y)];
    for (p, q) in edges {
        if p == 0. {
            if q < 0. {
                return None;
            }
        } else if p < 0. {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    if t0 > t1 || !(t0 - t1).is_finite() {
        return None;
    }
    Some((ScreenPoint { x: a.x + t0 * dx, y: a.y + t0 * dy }, ScreenPoint { x: a.x + t1 * dx, y: a.y + t1 * dy }))
}

/// Whether `p` is inside `r` grown by `pad` on every side.
pub fn in_rect(p: ScreenPoint, r: Rect, pad: f64) -> bool {
    p.x >= r.x - pad && p.x <= r.x + r.w + pad && p.y >= r.y - pad && p.y <= r.y + r.h + pad
}

/// Normalised rectangle spanned by two points.
pub fn rect_from(a: ScreenPoint, b: ScreenPoint) -> Rect {
    Rect { x: a.x.min(b.x), y: a.y.min(b.y), w: (b.x - a.x).abs(), h: (b.y - a.y).abs() }
}

/// Distance from `p` to the segment `a`-`b`.
pub fn dist_to_segment(p: ScreenPoint, (a, b): Segment) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / if len2 == 0. || len2.is_nan() { 1. } else { len2 }).clamp(0., 1.);
    (p.x - a.x - t * dx).hypot(p.y - a.y - t * dy)
}

/// Line tolerance: the requested tolerance plus half the stroke.
pub fn reach_of(tolerance: f64, props: &Props) -> f64 {
    tolerance + width_of(props) / 2.
}

pub const BODY: DrawingHit = DrawingHit::Body { cursor: Some(DrawingCursor::Move) };

/// Anchor hit shared by every tool: the closest handle within the tolerance
/// plus 2px of slop, since handles are drawn larger than lines.
pub fn hit_anchor(point: ScreenPoint, handles: &[Option<ScreenPoint>], tolerance: f64) -> Option<DrawingHit> {
    let mut best = None;
    let mut best_distance = tolerance + 2.;
    for (index, handle) in handles.iter().enumerate() {
        let d = handle.map_or(f64::INFINITY, |h| (h.x - point.x).hypot(h.y - point.y));
        if d <= best_distance {
            best = Some(index);
            best_distance = d;
        }
    }
    best.map(|index| DrawingHit::Anchor { index, cursor: Some(DrawingCursor::Move) })
}

// ── Text ────────────────────────────────────────────────────────────────────

/// Width of `text` in `font`. Uses the paint context when given and otherwise
/// the host's measurer (`scratch`, the TypeScript's detached canvas:
/// hit-testing runs between frames), falling back to an average glyph width
/// (0.6em per UTF-16 unit) so hit boxes still follow the text without either.
pub fn measurer<'m>(
    font: &str,
    font_size: f64,
    ctx: Option<&'m mut Canvas<'_>>,
    scratch: Option<TextMeasureFn>,
) -> Box<dyn FnMut(&str) -> f64 + 'm> {
    let fallback = move |text: &str| text.encode_utf16().count() as f64 * font_size * 0.6;
    match (ctx, scratch) {
        (Some(ctx), _) => {
            ctx.set_font(font);
            Box::new(move |text: &str| {
                let width = ctx.measure_text(text).width;
                if width.is_finite() {
                    width
                } else {
                    fallback(text)
                }
            })
        }
        (None, Some(measure)) => {
            let font = font.to_string();
            Box::new(move |text: &str| {
                let width = measure(text, &font);
                if width.is_finite() {
                    width
                } else {
                    fallback(text)
                }
            })
        }
        (None, None) => Box::new(fallback),
    }
}

/// `text.split(/(\s+)/)`: the runs between whitespace, and the whitespace
/// runs themselves, starting and ending with a (possibly empty) run of text.
fn split_keeping_space(paragraph: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = false;
    for (i, c) in paragraph.char_indices() {
        let space = is_js_space(c);
        if space != in_space {
            out.push(&paragraph[start..i]);
            start = i;
            in_space = space;
        }
    }
    out.push(&paragraph[start..]);
    if in_space {
        // The text ended in whitespace: split() yields an empty run after it.
        out.push("");
    }
    out
}

/// Display lines: hard breaks on `\n`, then greedy word wrapping when `wrap`
/// is set (a word wider than the wrap width breaks by glyph).
pub fn wrap_text(text: &str, measure: &mut dyn FnMut(&str) -> f64, wrap: Option<f64>) -> Vec<String> {
    let mut lines = Vec::new();
    let trim_end = |s: &str| s.trim_end_matches(is_js_space).to_string();
    let blank = |s: &str| s.trim_matches(is_js_space).is_empty();
    // A falsy wrap (0) does not wrap, as in the TypeScript.
    let wrap = wrap.filter(|w| *w != 0. && !w.is_nan());
    for paragraph in text.split('\n').map(|p| p.strip_suffix('\r').unwrap_or(p)) {
        let mut line = String::new();
        let tokens = if wrap.is_some() { split_keeping_space(paragraph) } else { vec![paragraph] };
        for token in tokens {
            let Some(wrap) = wrap else {
                line.push_str(token);
                continue;
            };
            if measure(&format!("{line}{token}")) <= wrap {
                line.push_str(token);
                continue;
            }
            if !blank(&line) {
                lines.push(trim_end(&line));
            }
            line.clear();
            if blank(token) {
                continue;
            }
            for glyph in token.chars() {
                if !line.is_empty() && measure(&format!("{line}{glyph}")) > wrap {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(glyph);
            }
        }
        lines.push(trim_end(&line));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLOT: Rect = Rect { x: 0., y: 0., w: 800., h: 400. };

    // tests/drawing-tools.mjs, "Ray / extended line": Liang-Barsky.
    #[test]
    fn liang_barsky_clips_to_the_plot() {
        let (a, b) = clip_line(ScreenPoint { x: -100., y: -100. }, ScreenPoint { x: 0., y: 0. }, PLOT, true, true).unwrap();
        assert!(a.x.abs() < 1e-6 && (b.x - 400.).abs() < 1e-6 && (b.y - 400.).abs() < 1e-6, "an extended diagonal clips exactly at the plot corners");
        assert!(
            clip_line(ScreenPoint { x: -100., y: 500. }, ScreenPoint { x: -50., y: 450. }, PLOT, false, false).is_none(),
            "segments outside the plot are dropped"
        );
        let p = ScreenPoint { x: 10., y: 10. };
        assert!(clip_line(p, p, PLOT, true, true).is_none(), "a zero-length extended line has no direction");
    }

    // tests/drawing-tools.mjs, "Text": wrapping.
    #[test]
    fn words_wrap_and_long_words_break_by_glyph() {
        let mut six = |s: &str| s.chars().count() as f64 * 6.;
        assert_eq!(wrap_text("alpha beta gamma delta", &mut six, Some(70.)), vec!["alpha beta", "gamma delta"]);
        assert_eq!(wrap_text("abcdefghij", &mut six, Some(30.)).join("|"), "abcde|fghij");
        assert_eq!(wrap_text("one\r\ntwo", &mut six, None), vec!["one", "two"], "hard breaks split lines");
        assert_eq!(split_keeping_space(" a  b "), vec!["", " ", "a", "  ", "b", " ", ""]);
    }

    #[test]
    fn dashes_scale_with_the_width() {
        assert_eq!(dash_pattern(Some(&Value::from(2)), 3., 0), vec![15., 12.]);
        assert_eq!(dash_pattern(Some(&Value::from(9)), 1., 1), vec![2., 3.], "an unknown style uses the fallback");
        assert_eq!(dash_pattern(None, 1., 0), Vec::<f64>::new());
        assert_eq!((crisp(10.4, 1.), crisp(10.4, 2.), crisp(10.5, 3.)), (10.5, 10., 11.5));
    }

    #[test]
    fn the_closest_handle_wins() {
        let handles = [Some(ScreenPoint { x: 0., y: 0. }), None, Some(ScreenPoint { x: 4., y: 0. })];
        assert_eq!(hit_anchor(ScreenPoint { x: 3., y: 0. }, &handles, 5.).and_then(|h| h.anchor_index()), Some(2));
        assert_eq!(hit_anchor(ScreenPoint { x: 30., y: 0. }, &handles, 5.), None);
        let seg = (ScreenPoint { x: 0., y: 0. }, ScreenPoint { x: 10., y: 0. });
        assert_eq!(dist_to_segment(ScreenPoint { x: 5., y: 3. }, seg), 3.);
        assert_eq!(dist_to_segment(ScreenPoint { x: 13., y: 4. }, seg), 5.);
    }
}
