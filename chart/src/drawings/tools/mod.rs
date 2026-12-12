//! Port of raze-charts `src/drawings/tools/index.ts`: the module tree, and its re-exports.
//!
//! The built-in drawing tools, in sidebar order. Each is a plain
//! DrawingToolDefinition registered through the same registry as host tools
//! (../registry.rs registers them lazily on first access).

pub mod common;
pub mod fib_retracement;
pub mod horizontal_line;
pub mod lines;
pub mod measure;
pub mod rectangle;
pub mod text;
pub mod vertical_line;

pub use common::ToolDef;
pub use fib_retracement::fib_retracement_tool;
pub use horizontal_line::horizontal_line_tool;
pub use lines::{extended_line_tool, ray_tool, trend_line_tool};
pub use measure::measure_tool;
pub use rectangle::rectangle_tool;
pub use text::text_tool;
pub use vertical_line::vertical_line_tool;

/// `BUILTIN_DRAWING_TOOLS`: the built-in tools, in sidebar order.
pub fn builtin_drawing_tools() -> Vec<ToolDef> {
    vec![
        trend_line_tool(),
        horizontal_line_tool(),
        vertical_line_tool(),
        ray_tool(),
        extended_line_tool(),
        measure_tool(),
        fib_retracement_tool(),
        rectangle_tool(),
        text_tool(),
    ]
}

// tests/drawing-tools.mjs, against the tools themselves: the synthetic chart
// (200 one-minute bars, 4px per bar, price 0..400 over 400px) as a
// DrawingEnv, and a Recording canvas for what paint() drew. The runtime half
// of that test (drawShapes, handles, the draft ghost) belongs to
// engine/paint/shapes.
#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use serde_json::{json, Value};

    use super::*;
    use crate::canvas::{parse_color, Canvas, Op, Recording, Rgba};
    use crate::core::theme::build_theme;
    use crate::drawings::format::format_bars_duration;
    use crate::drawings::registry::{define_drawing_tool, drawing_tool_defaults, get_drawing_tool, DefineDrawingToolOptions};
    use crate::drawings::types::{
        DrawingAnchorSpec, DrawingAxisTag, DrawingConstrainInput, DrawingEnv, DrawingGeometry, DrawingHit, DrawingInteractionState,
        DrawingPaintEnv, DrawingPropField, DrawingProps, DrawingState, DrawingThemeTokens,
    };
    use crate::engine::paint::view::{Rect, ScreenPoint, TagAxis};
    use crate::types::{ShapePoint, ThemeName};
    use crate::util::format::format_price;

    const T0: f64 = 1_700_000_000.;
    const BAR: f64 = 60.;
    const PLOT: Rect = Rect { x: 0., y: 0., w: 800., h: 400. };

    fn time_of(index: f64) -> f64 {
        T0 + index * BAR
    }
    fn x_of(index: f64) -> f64 {
        (index + 0.5) * 4.
    }
    fn y_of(price: f64) -> f64 {
        400. - price
    }

    fn tokens(theme: ThemeName) -> DrawingThemeTokens {
        let t = build_theme(Some(theme), &Default::default());
        DrawingThemeTokens {
            drawing_default: t.drawing_default.unwrap(),
            handle_fill: t.handle_fill.unwrap(),
            handle_stroke: t.handle_stroke.unwrap_or_default(),
            label_background: t.label_background.unwrap(),
            label_text: t.label_text.unwrap(),
            pane_background: t.pane_background,
        }
    }

    fn env_at(pricescale: f64) -> DrawingEnv {
        DrawingEnv {
            plot: PLOT,
            dpr: 1.,
            font_family: "sans-serif".into(),
            theme: tokens(ThemeName::Dark),
            state: DrawingInteractionState::default(),
            format_price: Rc::new(move |p| format_price(p, pricescale)),
            format_duration: Rc::new(format_bars_duration),
            bar_ms: BAR * 1000.,
            bar_spacing: 4.,
            time_to_x: Rc::new(|seconds| Some(x_of((seconds - T0) / BAR))),
            price_to_y: Rc::new(y_of),
            x_to_time: Rc::new(|x| time_of(x / 4. - 0.5)),
            y_to_price: Rc::new(|y| 400. - y),
            extras: Default::default(),
        }
    }

    fn env() -> DrawingEnv {
        env_at(100.)
    }

    /// A drawing of `tool` on bar indices and prices, its props the schema
    /// defaults merged with `overrides`.
    fn drawing(tool: &str, points: &[(f64, f64)], overrides: Value, text: &str) -> DrawingState {
        let mut props = drawing_tool_defaults(tool);
        props.extend(overrides.as_object().cloned().unwrap_or_default());
        DrawingState {
            id: format!("{tool}_1"),
            tool_id: tool.into(),
            points: points.iter().map(|&(i, price)| ShapePoint { time: time_of(i), price: Some(price) }).collect(),
            props,
            text: text.into(),
            z: 0.,
            locked: false,
            hidden: false,
        }
    }

    fn geometry(d: &DrawingState, env: &DrawingEnv) -> DrawingGeometry {
        DrawingGeometry {
            plot: env.plot,
            anchors: d
                .points
                .iter()
                .map(|p| env.time_to_x(p.time).map(|x| ScreenPoint { x, y: env.price_to_y(p.price.unwrap_or(0.)) }))
                .collect(),
        }
    }

    struct Painted {
        rec: Recording,
        tags: Vec<DrawingAxisTag>,
    }

    impl Painted {
        fn strokes(&self) -> Vec<(&crate::canvas::Path, &crate::canvas::Stroke, Rgba)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::StrokePath { path, stroke, color, .. } => Some((path, stroke, *color)),
                    _ => None,
                })
                .collect()
        }

        fn fill_rects(&self) -> Vec<(Rect, Rgba)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::FillRect { rect, color, .. } => Some((*rect, *color)),
                    _ => None,
                })
                .collect()
        }

        fn texts(&self) -> Vec<(&str, &crate::canvas::Font, Rgba)> {
            self.rec
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Text { text, font, color, .. } => Some((text.as_str(), font, *color)),
                    _ => None,
                })
                .collect()
        }
    }

    /// Paint one drawing with its registered tool; `char_width` is the
    /// recording's glyph width (0.6em of the font, as the TypeScript test's
    /// measuring context).
    fn paint_with(d: &DrawingState, env: &DrawingEnv, char_width: f64) -> Painted {
        let tool = get_drawing_tool(&d.tool_id).unwrap();
        let mut rec = Recording { char_width, ..Recording::new() };
        let mut tags = Vec::new();
        {
            let mut ctx = Canvas::new(&mut rec);
            let mut paint_env = DrawingPaintEnv::new(env.clone(), |tag| tags.push(tag));
            tool.paint(&mut ctx, d, &geometry(d, env), &mut paint_env);
        }
        Painted { rec, tags }
    }

    fn paint(d: &DrawingState) -> Painted {
        paint_with(d, &env(), 6.)
    }

    fn hit(d: &DrawingState, x: f64, y: f64) -> Option<DrawingHit> {
        let env = env();
        get_drawing_tool(&d.tool_id).unwrap().hit_test(ScreenPoint { x, y }, d, &geometry(d, &env), &env, 5.)
    }

    fn color(css: &str) -> Rgba {
        parse_color(css).unwrap()
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-6
    }

    // ── Default colour, line style and width ──────────────────────────────────
    #[test]
    fn line_styles_widths_and_the_default_colour() {
        let plain = paint(&drawing("trend_line", &[(10., 100.), (20., 150.)], json!({}), ""));
        assert_eq!(plain.strokes()[0].2, color(crate::core::theme::DEFAULT_DRAWING_COLOR), "an API drawing without a colour paints with the theme default");
        let styled = paint(&drawing("trend_line", &[(10., 100.), (20., 150.)], json!({ "linestyle": 2, "linewidth": 3, "linecolor": "#ff0000" }), ""));
        let (_, stroke, c) = styled.strokes()[0];
        assert!(stroke.width == 3. && stroke.dash == vec![15., 12.] && c == color("#ff0000"), "linestyle 2 scaled by linewidth 3");
        let dash = |tool: &str, points: &[(f64, f64)], style: u8| paint(&drawing(tool, points, json!({ "linestyle": style }), "")).strokes()[0].1.dash.clone();
        assert_eq!(dash("vertical_line", &[(40., 100.)], 1), vec![2., 3.], "vertical line honours linestyle 1 (dotted)");
        assert_eq!(dash("ray", &[(10., 100.), (20., 150.)], 3), vec![8., 6.], "large dashed");
        assert_eq!(dash("extended_line", &[(10., 100.), (20., 150.)], 4), vec![2., 8.], "sparse dotted");
        assert_eq!(dash("rectangle", &[(50., 100.), (60., 150.)], 2), vec![5., 4.], "rectangle border honours linestyle");
        let fib = paint(&drawing("fib_retracement", &[(70., 100.), (80., 150.)], json!({ "linestyle": 1 }), ""));
        let strokes = fib.strokes();
        assert_eq!(strokes[0].1.dash, vec![5., 4.], "the fib's trend line is dashed");
        assert!(strokes[1..].iter().all(|s| s.1.dash == vec![2., 3.]) && strokes.len() == 8, "every fib level honours linestyle");
    }

    // ── Ray / extended line: painted and hit along the extension ─────────────
    #[test]
    fn rays_and_extended_lines_reach_the_plot_edges() {
        let ray = drawing("ray", &[(10., 100.), (20., 100.)], json!({}), "");
        let trend = drawing("trend_line", &[(10., 200.), (20., 200.)], json!({}), "");
        let extended = drawing("extended_line", &[(100., 250.), (110., 250.)], json!({}), "");
        let p2 = x_of(20.);
        assert!(hit(&ray, p2 + 500., y_of(100.)).is_some(), "a point on a ray 500px past its second anchor hits");
        assert!(hit(&trend, p2 + 500., y_of(200.)).is_none(), "a plain trend line does not hit past its anchors");
        assert!(hit(&extended, 5., y_of(250.)).is_some() && hit(&extended, 795., y_of(250.)).is_some(), "an extended line hits at both edges");
        let painted = paint(&ray);
        let points = &painted.strokes()[0].0.subpaths[0].points;
        assert!(near(points[1].0, 800.) && points[1].1 == y_of(100.), "the ray is painted exactly to the plot's right edge");
        assert!(hit(&ray, p2 + 500., y_of(100.) + 20.).is_none(), "points well off the line miss");

        // Anchors 9,000 and 8,000 px left of the plot: the ray still crosses it edge to edge.
        let index = |x: f64| x / 4. - 0.5;
        let far = drawing("ray", &[(index(-9000.), 200.), (index(-8000.), 200.)], json!({}), "");
        let painted = paint(&far);
        let strokes = painted.strokes();
        let points = &strokes[0].0.subpaths[0].points;
        assert!(strokes.len() == 1 && near(points[0].0, 0.) && near(points[1].0, 800.), "a ray 9,000px off-plot paints from x=0 to the right edge");
        assert!(hit(&far, 400., y_of(200.)).is_some(), "and is hit in the middle of the plot");
        assert!(lines::line_segment(&trend, &geometry(&trend, &env())).is_some());
    }

    // ── Fibonacci retracement: TradingView direction, labels and level hits ───
    #[test]
    fn fib_levels_follow_tradingview() {
        use fib_retracement::fib_level_price;
        assert!(near(fib_level_price(100., 200., 0.618, false), 138.2), "low-to-high: 61.8% sits at high - 0.618 * range");
        assert!(fib_level_price(100., 200., 0., false) == 200. && fib_level_price(100., 200., 1., false) == 100.);
        assert!(near(fib_level_price(100., 200., 0.618, true), 161.8), "reverse flips the direction");
        let fib = drawing("fib_retracement", &[(10., 100.), (30., 200.)], json!({}), "");
        let painted = paint(&fib);
        let labels: Vec<&str> = painted.texts().iter().map(|t| t.0).collect();
        for label in ["61.8%  138.20", "0.0%  200.00", "100.0%  100.00"] {
            assert!(labels.contains(&label), "level labels show the coefficient and the formatted price ({labels:?})");
        }
        assert!(hit(&fib, 795., y_of(138.2)).is_some(), "a point on the 61.8% line at the right edge hits");
        assert!(hit(&fib, 795., y_of(144.)).is_none(), "a point between levels misses");
        let reversed = paint(&drawing("fib_retracement", &[(10., 100.), (30., 200.)], json!({ "reverse": true }), ""));
        assert!(reversed.texts().iter().any(|t| t.0 == "61.8%  161.80"), "reverse relabels the levels");
        let filled = paint(&drawing("fib_retracement", &[(10., 100.), (30., 200.)], json!({ "fillBackground": true }), ""));
        assert_eq!(filled.fill_rects().len(), 6, "a filled fib shades between consecutive levels");
        assert!((filled.fill_rects()[0].1.a - 0.15).abs() < 1e-6, "at its transparency");
    }

    // ── Text: style, multi-line, wrapping and glyph-accurate hits ─────────────
    #[test]
    fn text_style_lines_and_hits() {
        let label = drawing("text", &[(50., 300.)], json!({}), "Long text label");
        let (ax, ay) = (x_of(50.), y_of(300.));
        let width = "Long text label".len() as f64 * 14. * 0.6;
        assert!(matches!(hit(&label, ax + 4. + width - 3., ay + 10.), Some(DrawingHit::Label { .. })), "the last glyph hits");
        assert!(hit(&label, ax - 18., ay + 10.).is_none(), "18px left of the anchor does not");
        let painted = paint_with(&label, &env(), 14. * 0.6);
        let theme = tokens(ThemeName::Dark);
        let (_, font, fill) = painted.texts()[0];
        assert!(font.size == 14. && font.family == "sans-serif" && fill == color(&theme.label_text), "14px in the label colour");
        assert_eq!(painted.fill_rects()[0].1, color(&theme.label_background), "text sits on the theme label backdrop");

        let styled = drawing(
            "text",
            &[(50., 300.)],
            json!({ "fontsize": 24, "bold": true, "italic": true, "color": "#ff0000", "backgroundColor": "#00ff00", "drawBorder": true, "borderColor": "#0000ff" }),
            "Big bold\nsecond line",
        );
        let painted = paint_with(&styled, &env(), 24. * 0.6);
        let texts = painted.texts();
        assert!(texts.len() == 2 && texts[0].1.size == 24. && texts[0].1.weight == 700 && texts[0].1.italic && texts[0].2 == color("#ff0000"));
        assert_eq!(painted.fill_rects()[0].1, color("#00ff00"), "backgroundColor is honoured");
        assert_eq!(painted.strokes()[0].2, color("#0000ff"), "borderColor/drawBorder are honoured");
        let two_lines = drawing("text", &[], json!({ "fontsize": 24 }), "Big bold\nsecond line");
        let layout = text::text_layout(&two_lines, ScreenPoint { x: 0., y: 0. }, &env(), None);
        assert!(layout.lines.len() == 2 && layout.bounds.h == 2. * 31. + 8., "the hit box grows with every line");
        assert_eq!(layout.font, "24px sans-serif");

        let plain = paint(&drawing("text", &[(50., 300.)], json!({ "fillBackground": false, "textcolor": "#abcdef" }), "x"));
        assert!(plain.fill_rects().is_empty() && plain.texts()[0].2 == color("#abcdef"), "no backdrop; textcolor is an alias");
        // Earlier releases painted text in `linecolor`, and toolbar-drawn text was saved with one.
        let legacy = paint(&drawing("text", &[(50., 300.)], json!({ "linecolor": "#66d89e" }), "saved"));
        assert_eq!(legacy.texts()[0].2, color("#66d89e"), "text saved with only a linecolor keeps that colour");
        let both = paint(&drawing("text", &[(50., 300.)], json!({ "linecolor": "#66d89e", "textcolor": "#abcdef" }), "x"));
        let all = paint(&drawing("text", &[(50., 200.)], json!({ "linecolor": "#66d89e", "color": "#123456", "textcolor": "#abcdef" }), "y"));
        assert!(both.texts()[0].2 == color("#abcdef") && all.texts()[0].2 == color("#123456"), "color, then textcolor, beat linecolor");

        let wrapped = drawing("text", &[(50., 300.)], json!({ "wordWrap": true, "wordWrapWidth": 40, "fontsize": 10 }), "alpha beta gamma");
        assert_eq!(paint_with(&wrapped, &env(), 6.).texts().len(), 3, "wordWrap/wordWrapWidth wrap painted text");
    }

    // ── Rectangle: fill props and filled-interior hits ────────────────────────
    #[test]
    fn rectangle_fill_and_interior_hits() {
        let filled = drawing("rectangle", &[(10., 300.), (60., 100.)], json!({ "backgroundColor": "rgba(0,0,255,0.5)" }), "");
        let fill = paint(&filled).fill_rects()[0].1;
        assert_eq!(fill, color("rgba(0,0,255,0.5)"), "backgroundColor sets the fill at full globalAlpha");
        assert_eq!(hit(&filled, x_of(35.), y_of(200.)), Some(common::BODY), "clicking inside a filled rectangle selects it");

        let empty = drawing("rectangle", &[(10., 300.), (60., 100.)], json!({ "fillBackground": false }), "");
        assert!(paint(&empty).fill_rects().is_empty(), "fillBackground:false removes the fill");
        assert!(hit(&empty, x_of(35.), y_of(200.)).is_none() && hit(&empty, x_of(10.), y_of(200.)).is_some(), "hit on its border only");

        let translucent = drawing("rectangle", &[(10., 300.), (60., 100.)], json!({ "backgroundColor": "#00ff00", "transparency": 75 }), "");
        assert!(near(paint(&translucent).fill_rects()[0].1.a as f64, 0.25), "transparency (0-100) is applied to the fill");
        let auto = drawing("rectangle", &[(10., 300.), (60., 100.)], json!({ "linecolor": "#ff9800" }), "");
        let fill = paint(&auto).fill_rects()[0].1;
        assert!(fill.with_alpha(1.) == color("#ff9800") && (fill.a - 0.12).abs() < 1e-6, "the fill follows the border at 12%");
    }

    // ── Measure: formatted change, bars and span on a theme backdrop ──────────
    #[test]
    fn measure_labels_change_bars_and_span() {
        let mut daily = env_at(1e8);
        daily.time_to_x = Rc::new(|seconds| Some(((seconds - T0) / 86400.) * 4.));
        let state = DrawingState {
            points: vec![ShapePoint { time: T0, price: Some(0.00001234) }, ShapePoint { time: T0 + 42. * 86400., price: Some(0.00001246) }],
            ..drawing("measure", &[], json!({}), "")
        };
        let lines = measure::measure_label(&state, &daily);
        assert_eq!(lines, ["+0.00000012 (+0.97%)", "42 bars, 42d"], "the symbol formatter at pricescale 1e8, and '<n> bars, <span>'");

        let m = drawing("measure", &[(10., 100.), (52., 90.)], json!({}), "");
        let painted = paint(&m);
        let texts = painted.texts();
        assert!(texts.len() == 2 && texts[0].0 == "−10.00 (−10.00%)" && texts[1].0 == "42 bars, 42m", "{texts:?}");
        let theme = tokens(ThemeName::Dark);
        assert_eq!(texts[0].2, color(&theme.label_text), "label text uses the theme label colour");
        assert!(
            painted.rec.ops.iter().any(|op| matches!(op, Op::FillPath { color: c, .. } if *c == color(&theme.label_background))),
            "the label sits on the theme label backdrop"
        );
        assert_eq!(painted.strokes()[0].1.dash, vec![5., 4.], "measure draws dashed by default");

        let micro = drawing("measure", &[(10., 0.00001234), (52., 0.00001246)], json!({}), "");
        assert_eq!(paint_with(&micro, &env_at(1e8), 6.).texts()[0].0, "+0.00000012 (+0.97%)");
        let mut custom = env();
        custom.format_price = Rc::new(|price| format!("≈{price:.1}"));
        assert_eq!(paint_with(&m, &custom, 6.).texts()[0].0, "−≈10.0 (−10.00%)", "a host price formatter is used as is");
        assert!(hit(&m, x_of(30.), y_of(95.)).is_some(), "the shaded box is part of the hit area");
    }

    // ── Horizontal lines: axis tags, labels, hits; none without a price ──────
    #[test]
    fn horizontal_lines_queue_tags_and_hit_their_label() {
        let line = drawing("horizontal_line", &[(5., 125.)], json!({ "linecolor": "#ff0000" }), "Limit");
        let painted = paint(&line);
        let tag = &painted.tags[0];
        assert!(painted.tags.len() == 1 && tag.axis == TagAxis::Price && tag.coord == y_of(125.) && tag.text == "125.00");
        assert!(tag.background == "#ff0000" && tag.color == "#ffffff", "the tag carries the line colour and a readable text colour");
        assert!(painted.texts().iter().any(|t| t.0 == "Limit"), "the horizontal line label is painted");
        let hidden = drawing("horizontal_line", &[(5., 125.)], json!({ "linecolor": "#ff0000", "showPrice": false }), "Limit");
        assert!(paint(&hidden).tags.is_empty(), "showPrice:false hides the tag");
        assert!(matches!(hit(&line, 700., y_of(125.)), Some(DrawingHit::Body { .. })), "hit on the line");
        assert!(matches!(hit(&line, 795. - 6., y_of(125.) - 8.), Some(DrawingHit::Label { .. })), "and on its label");
        let stroke = &painted.strokes()[0].0.subpaths[0].points;
        assert_eq!((stroke[0], stroke[1]), ((0., 275.5), (800., 275.5)), "the line spans the plot on a crisp row");

        // A horizontal line without a price paints nothing and cannot be hit.
        let priceless = DrawingState { points: vec![ShapePoint { time: time_of(50.), price: None }], ..line.clone() };
        let nan = DrawingState { points: vec![ShapePoint { time: time_of(60.), price: Some(f64::NAN) }], ..line };
        for d in [&priceless, &nan] {
            let painted = paint(d);
            assert!(painted.strokes().is_empty() && painted.tags.is_empty() && hit(d, 400., 400.).is_none());
        }
    }

    #[test]
    fn handles_and_constraints() {
        let env = env();
        let h = drawing("horizontal_line", &[(500., 125.)], json!({}), "");
        let tool = get_drawing_tool("horizontal_line").unwrap();
        assert_eq!(tool.handles_or_anchors(&h, &geometry(&h, &env), &env), vec![Some(ScreenPoint { x: 792., y: 275. })], "kept inside the plot");
        let v = drawing("vertical_line", &[(10., 1.)], json!({}), "");
        let tool = get_drawing_tool("vertical_line").unwrap();
        assert_eq!(tool.handles_or_anchors(&v, &geometry(&v, &env), &env), vec![Some(ScreenPoint { x: 42., y: 200. })], "halfway down");
        let constrain = |id: &str, points: &[ShapePoint], point: ShapePoint| {
            let tool = get_drawing_tool(id).unwrap();
            (tool.constrain.as_ref().unwrap())(&DrawingConstrainInput { index: 0, point, points, shift_key: false })
        };
        let p = |time, price| ShapePoint { time, price: Some(price) };
        assert_eq!(constrain("horizontal_line", &[p(5., 1.)], p(9., 2.)).time, 5., "constrain keeps a horizontal line's time");
        assert_eq!(constrain("vertical_line", &[p(5., 1.)], p(9., 2.)).price, Some(1.), "and a vertical line's price");
        assert!(get_drawing_tool("trend_line").unwrap().constrain.is_none());
    }

    // ── External 3-anchor tool: registered, painted, round-tripped ────────────
    #[test]
    fn an_external_tool_paints_and_round_trips() {
        fn in_triangle(p: ScreenPoint, t: [ScreenPoint; 3]) -> bool {
            let s = |p1: ScreenPoint, p2: ScreenPoint, p3: ScreenPoint| (p1.x - p3.x) * (p2.y - p3.y) - (p2.x - p3.x) * (p1.y - p3.y);
            let (d1, d2, d3) = (s(p, t[0], t[1]), s(p, t[1], t[2]), s(p, t[2], t[0]));
            !((d1 < 0. || d2 < 0. || d3 < 0.) && (d1 > 0. || d2 > 0. || d3 > 0.))
        }
        let triangle = ToolDef {
            id: "acme_triangle".into(),
            title: "Triangle".into(),
            icon: r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M9 3L15 15H3Z" stroke="currentColor"/></svg>"#.into(),
            group: Some(crate::drawings::types::DrawingToolGroup::Shapes),
            aliases: Vec::new(),
            anchors: DrawingAnchorSpec::Count(3),
            props: vec![
                ("linecolor".into(), DrawingPropField::color("Line color", "#ff9800")),
                ("fill".into(), DrawingPropField::boolean("Fill", true)),
            ],
            text: false,
            paint: Rc::new(|ctx, drawing, geometry, _env| {
                let points: Vec<ScreenPoint> = geometry.anchors.iter().flatten().copied().collect();
                if points.len() < 2 {
                    return;
                }
                ctx.set_stroke_style(drawing.props["linecolor"].as_str().unwrap_or(""));
                ctx.begin_path();
                for (i, p) in points.iter().enumerate() {
                    if i == 0 {
                        ctx.move_to(p.x, p.y);
                    } else {
                        ctx.line_to(p.x, p.y);
                    }
                }
                ctx.close_path();
                ctx.stroke();
            }),
            hit_test: Rc::new(|point, drawing, geometry, _env, tolerance| {
                let anchors = &geometry.anchors;
                if let Some(index) = anchors.iter().position(|a| a.is_some_and(|a| (a.x - point.x).hypot(a.y - point.y) <= tolerance + 2.)) {
                    return Some(DrawingHit::Anchor { index, cursor: None });
                }
                let all: Vec<ScreenPoint> = anchors.iter().flatten().copied().collect();
                (all.len() == 3 && drawing.props["fill"] == true && in_triangle(point, [all[0], all[1], all[2]])).then_some(DrawingHit::Body { cursor: None })
            }),
            handles: None,
            constrain: None,
            validate_props: None,
            describe: None,
        };
        let registered = define_drawing_tool(triangle, DefineDrawingToolOptions::default()).unwrap();
        assert!(Rc::ptr_eq(&get_drawing_tool("acme_triangle").unwrap(), &registered));
        assert_eq!(crate::drawings::registry::anchors_to_commit("acme_triangle"), 3, "an external tool registers with its anchor count");

        let d = drawing("acme_triangle", &[(10., 100.), (30., 200.), (50., 100.)], json!({}), "");
        let painted = paint(&d);
        let strokes = painted.strokes();
        assert!(strokes.len() == 1 && strokes[0].0.subpaths[0].points.len() == 3 && strokes[0].2 == color("#ff9800"), "painted with its default colour");
        assert!(hit(&d, x_of(30.), y_of(140.)).is_some(), "the triangle is selectable through its own hit_test");
        assert_eq!(hit(&d, x_of(50.), y_of(100.)).and_then(|h| h.anchor_index()), Some(2), "its third handle hits that anchor");

        // Round trip through the store snapshot (save/load) with the registry's catalog.
        use crate::core::command_stack::CommandStack;
        use crate::core::shape_store::{ShapeCreateInput, ShapeRestoreInput, ShapeStore, ShapeStoreHost};
        struct Host {
            shapes: ShapeStore,
            ctx: crate::core::context::ChartContext,
            commands: CommandStack<Host>,
        }
        impl ShapeStoreHost for Host {
            fn shape_parts(&mut self) -> (&mut ShapeStore, &mut crate::core::context::ChartContext, &mut CommandStack<Self>) {
                (&mut self.shapes, &mut self.ctx, &mut self.commands)
            }
        }
        let mut h = Host { shapes: ShapeStore::new(), ctx: crate::core::context::tests::context(), commands: CommandStack::new() };
        let options = ShapeCreateInput { shape: Some("acme_triangle".into()), ..Default::default() };
        let Host { shapes, ctx, commands } = &mut h;
        shapes.create_points(ctx, commands, &d.points, &options).unwrap();
        let saved = serde_json::to_string(&h.shapes.snapshot()).unwrap();
        let mut restored = ShapeStore::new();
        for shape in serde_json::from_str::<Vec<ShapeRestoreInput>>(&saved).unwrap() {
            restored.restore(&mut h.ctx, shape, None, None);
        }
        assert!(restored.list()[0].shape == "acme_triangle" && restored.take_warnings().is_empty(), "the triangle round-trips");
    }

    #[test]
    fn the_builtins_have_their_schemas() {
        let tools = builtin_drawing_tools();
        assert_eq!(tools.len(), 9);
        let defaults: DrawingProps = drawing_tool_defaults("fib_retracement");
        assert_eq!(defaults["levels"].as_array().unwrap().len(), 7);
        assert_eq!(defaults["levels"][4]["value"], 0.618);
        assert_eq!(drawing_tool_defaults("text")["fontsize"], 14.);
        assert!(drawing_tool_defaults("ray")["extendRight"] == true && drawing_tool_defaults("ray")["extendLeft"] == false);
        assert!(get_drawing_tool("text").unwrap().text && get_drawing_tool("horizontal_line").unwrap().text);
    }
}
