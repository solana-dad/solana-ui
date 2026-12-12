//! Port of raze-charts `src/engine/paint/shapes.ts`.
//!
//! Drawing runtime: maps stored shapes onto their registered tool
//! definitions ([`crate::drawings::registry`]) and paints them in store z
//! order. Every kind, built-in or host-defined, takes the same path:
//!
//! ```text
//!   stored shape -> DrawingState (schema defaults + overrides)
//!                -> DrawingGeometry (anchors in CSS px, the plot rect)
//!                -> tool.paint(), clipped to the plot
//!                -> handles, only while hovered, selected or drafting
//!                -> ShapeHit { z, hit_test } against the geometry just painted
//! ```
//!
//! Axis pills (horizontal-line prices) are queued on `view.axis_tags`
//! through the paint env's `push_axis_tag`, so the axis-overlay pass paints
//! them after the price axis.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::core::context::DrawingTool;
use crate::core::shape_store::StoredShape;
use crate::core::theme::{with_alpha, DEFAULT_DRAWING_COLOR};
use crate::data::time_index::{TimeIndex, TimePoint};
use crate::drawings::format::format_bars_duration;
use crate::drawings::registry::{
    anchors_to_commit, drawing_tool_defaults, get_drawing_tool, list_drawing_tools, RegisteredDrawingTool,
};
use crate::drawings::tools::common::BuiltinEnvExtras;
use crate::drawings::types::{
    DrawingAxisTag, DrawingConstrainInput, DrawingEnv, DrawingGeometry, DrawingHit, DrawingInteractionState,
    DrawingPaintEnv, DrawingState, DrawingThemeTokens,
};
use crate::engine::paint::view::{
    AxisTag, AxisTagSource, AxisTagSourceKind, FinanceView, ScreenPoint, ShapeHit, ShapeHitKind,
};
use crate::engine::plot_scale::{bar_spacing, format_axis_price, index_for_x, price_for_y, x_for_index, y_for_price};
use crate::studies::console;
use crate::types::{Bar, ShapePoint};
use crate::util::resolution::resolution_to_ms;

/// Base hit tolerance in CSS px for a mouse; touch passes `tol_mul = 2`.
pub const DRAWING_HIT_TOLERANCE_PX: f64 = 5.;

/// A bar's open time: all a time index needs. The env's mapping closures own
/// the series' times this way, so a hit test can run after the frame.
#[derive(Debug, Clone, Copy)]
struct BarTime(f64);

impl TimePoint for BarTime {
    fn time(&self) -> f64 {
        self.0
    }
}

/// The screen position of a drawing anchor: its time on the bar index, its
/// price (the bottom of the scale when it has none) on the price scale.
/// `None` when the time cannot be mapped.
pub fn point_xy(v: &FinanceView<'_>, p: &ShapePoint) -> Option<ScreenPoint> {
    point_xy_with(v, p, &TimeIndex::new(&v.context.bars, resolution_to_ms(&v.context.resolution)))
}

/// [`point_xy`] with the frame's time index (the TypeScript's optional
/// `timeIndex` argument), so a caller mapping many points builds it once.
pub fn point_xy_with(v: &FinanceView<'_>, p: &ShapePoint, time_index: &TimeIndex<'_, Bar>) -> Option<ScreenPoint> {
    let idx = time_index.index_at(p.time * 1000.)?;
    let price = p.price.filter(|p| p.is_finite()).unwrap_or(v.scale.price_min);
    Some(ScreenPoint { x: x_for_index(&v.scale, idx), y: y_for_price(&v.scale, price) })
}

/// A drawing handle: a pane-filled ring in the accent colour, larger and
/// heavier when selected.
pub fn draw_handle(ctx: &mut Canvas<'_>, x: f64, y: f64, stroke: &str, fill: &str, selected: bool) {
    ctx.set_fill_style(fill);
    ctx.set_stroke_style(stroke);
    ctx.set_line_width(if selected { 2. } else { 1.5 });
    ctx.begin_path();
    ctx.arc(x, y, if selected { 4.5 } else { 4. }, 0., PI * 2., false);
    ctx.fill();
    ctx.stroke();
}

/// Drawing theme tokens, with the fallbacks for themes that leave them unset.
pub fn drawing_theme_of(v: &FinanceView<'_>) -> DrawingThemeTokens {
    let theme = &v.context.theme;
    let pane = theme.pane_background.clone();
    DrawingThemeTokens {
        drawing_default: theme.drawing_default.clone().unwrap_or_else(|| DEFAULT_DRAWING_COLOR.to_string()),
        handle_fill: theme.handle_fill.clone().unwrap_or_else(|| pane.clone()),
        // Empty means "the drawing's own colour" (the accent ring).
        handle_stroke: theme.handle_stroke.clone().unwrap_or_default(),
        label_background: theme.label_background.clone().unwrap_or_else(|| with_alpha(&pane, 0.92)),
        label_text: theme.label_text.clone().unwrap_or_else(|| theme.scale_text.clone()),
        pane_background: pane,
    }
}

/// Frame services shared by every drawing painted or hit-tested against `v`
/// (the TypeScript's `Omit<BuiltinEnv, "state">`: the interaction state is
/// the default until [`paint`] sets it). The closures own a copy of the
/// scale and of the bar times, so a hit test can run between frames.
fn env_of(v: &FinanceView<'_>) -> DrawingEnv {
    let context = v.context;
    let pricescale = context.symbol_info.as_ref().map_or(100., |i| i.pricescale);
    let format = context.format_price.clone();
    let bar_ms = resolution_to_ms(&context.resolution);
    let scale = Rc::new(v.scale.clone());
    let times: Rc<Vec<BarTime>> = Rc::new(context.bars.iter().map(|b| BarTime(b.time)).collect());
    let time_to_x = {
        let (scale, times) = (Rc::clone(&scale), Rc::clone(&times));
        Rc::new(move |seconds: f64| {
            TimeIndex::new(&times, bar_ms).index_at(seconds * 1000.).map(|i| x_for_index(&scale, i))
        })
    };
    let x_to_time = {
        let (scale, times) = (Rc::clone(&scale), Rc::clone(&times));
        Rc::new(move |x: f64| TimeIndex::new(&times, bar_ms).time_at(index_for_x(&scale, x)).unwrap_or(0.) / 1000.)
    };
    let price_to_y = {
        let scale = Rc::clone(&scale);
        Rc::new(move |price: f64| y_for_price(&scale, price))
    };
    let y_to_price = {
        let scale = Rc::clone(&scale);
        Rc::new(move |y: f64| price_for_y(&scale, y))
    };
    let format_axis = {
        let scale = Rc::clone(&scale);
        Rc::new(move |price: f64| format_axis_price(&scale, price, pricescale))
    };
    DrawingEnv {
        plot: crate::engine::paint::view::Rect {
            x: v.scale.plot_l,
            y: v.scale.plot_t,
            w: v.scale.plot_w,
            h: v.scale.plot_h,
        },
        // `v.dpr || 1`.
        dpr: if v.dpr == 0. || v.dpr.is_nan() { 1. } else { v.dpr },
        font_family: v.font_family.clone(),
        theme: drawing_theme_of(v),
        state: DrawingInteractionState::default(),
        format_price: Rc::new(move |price| format.format(price, pricescale)),
        format_duration: Rc::new(format_bars_duration),
        bar_ms,
        bar_spacing: bar_spacing(&v.scale),
        time_to_x,
        price_to_y,
        x_to_time,
        y_to_price,
        extras: BuiltinEnvExtras { format_axis_price: Some(format_axis), horizontal_label_y: None, measure_text: None },
    }
}

/// The state a tool reads for `shape`: the schema defaults overridden by the
/// drawing's own properties.
fn state_of(shape: &StoredShape, tool: &RegisteredDrawingTool, z: f64) -> DrawingState {
    let mut props = drawing_tool_defaults(&tool.id);
    for (key, value) in &shape.overrides {
        props.insert(key.clone(), value.clone());
    }
    DrawingState {
        id: shape.id.clone(),
        tool_id: tool.id.clone(),
        points: shape.points.clone(),
        props,
        text: shape.text.clone(),
        z,
        locked: shape.lock,
        hidden: shape.hidden,
    }
}

fn geometry_of(env: &DrawingEnv, points: &[ShapePoint], fallback_price: f64) -> DrawingGeometry {
    DrawingGeometry {
        plot: env.plot,
        anchors: points
            .iter()
            .map(|p| {
                let x = env.time_to_x(p.time)?;
                let price = p.price.filter(|p| p.is_finite()).unwrap_or(fallback_price);
                Some(ScreenPoint { x, y: env.price_to_y(price) })
            })
            .collect(),
    }
}

/// Warn once per key, so a broken tool or an unknown kind does not flood the
/// console every frame.
fn warn_once(key: &str, message: &str) {
    console::warn_once_by(&format!("drawing-runtime:{key}"), format!("[raze-charts] {message}"));
}

/// Run a tool's hit test. A tool that panics (the TypeScript's throw) is a miss.
fn hit(
    tool: &RegisteredDrawingTool,
    point: ScreenPoint,
    state: &DrawingState,
    geometry: &DrawingGeometry,
    env: &DrawingEnv,
    tolerance: f64,
) -> Option<DrawingHit> {
    match catch_unwind(AssertUnwindSafe(|| tool.hit_test(point, state, geometry, env, tolerance))) {
        Ok(hit) => hit,
        Err(_) => {
            warn_once(
                &format!("hit:{}", tool.id),
                &format!("drawing tool \"{}\" threw in hitTest(); treating it as a miss.", tool.id),
            );
            None
        }
    }
}

// Fonts written just before the runtime's save() calls around a tool's
// paint(): OUTER before the save that precedes the plot clip, INNER before
// the saves inside it. The canvas cannot report its save depth, but
// restore() brings these values back exactly, so they mark the runtime's own
// levels. (The TypeScript marked them with `miterLimit`, which this canvas
// does not have; no tool paints in these fonts.)
const OUTER_LEVEL: &str = "1px raze-drawing-runtime-outer";
const INNER_LEVEL: &str = "1px raze-drawing-runtime-inner";

/// restore() until the font is one of `levels` (bounded).
fn unwind_to(ctx: &mut Canvas<'_>, levels: &[&str]) {
    for _ in 0..32 {
        if levels.contains(&ctx.font()) {
            return;
        }
        ctx.restore();
    }
}

/// Paint one drawing clipped to the plot, then its handles when they should
/// show. Returns the env the drawing was painted with (its hit test's).
fn paint(
    ctx: &mut Canvas<'_>,
    axis_tags: &mut Vec<AxisTag>,
    frame: &DrawingEnv,
    tool: &RegisteredDrawingTool,
    state: &DrawingState,
    geometry: &DrawingGeometry,
    interaction: DrawingInteractionState,
) -> DrawingEnv {
    let env = DrawingEnv { state: interaction, ..frame.clone() };
    let id = state.id.clone();
    let mut paint_env = DrawingPaintEnv::new(env.clone(), move |tag: DrawingAxisTag| {
        axis_tags.push(tag.with_source(AxisTagSource { kind: AxisTagSourceKind::Drawing, id: Some(id.clone()) }));
    });
    let theme = &env.theme;
    let plot = env.plot;
    let p = &state.props;
    let accent = ["linecolor", "color", "textcolor"]
        .iter()
        .find_map(|key| p.get(*key).and_then(|c| c.as_str()).filter(|c| !c.trim().is_empty()))
        .unwrap_or(&theme.drawing_default)
        .to_string();

    let font = ctx.font().to_string();
    ctx.set_font(OUTER_LEVEL);
    ctx.save();
    ctx.begin_path();
    ctx.rect(plot.x, plot.y, plot.w, plot.h);
    ctx.clip();
    ctx.set_font(INNER_LEVEL);
    ctx.save();
    // A spare level: a tool that restores once or twice too often still lands inside the clip.
    ctx.save();
    ctx.set_font(&font);
    ctx.set_global_alpha(1.);
    ctx.set_line_dash(&[]);
    ctx.set_text_align(TextAlign::Left);
    ctx.set_text_baseline(TextBaseline::Alphabetic);
    if interaction.selected {
        // Selection style: a soft accent halo around everything the tool paints.
        ctx.set_shadow_color(&with_alpha(&accent, 0.45));
        ctx.set_shadow_blur(4.);
    }
    let painted = catch_unwind(AssertUnwindSafe(|| {
        tool.paint(ctx, state, geometry, &mut paint_env);
        if interaction.selected || interaction.hovered || interaction.draft {
            tool.handles_or_anchors(state, geometry, &paint_env)
        } else {
            Vec::new()
        }
    }));
    let handles = painted.unwrap_or_else(|_| {
        warn_once(
            &format!("paint:{}", tool.id),
            &format!("drawing tool \"{}\" threw while painting; the drawing is skipped.", tool.id),
        );
        Vec::new()
    });
    // Back to a clean, clipped state whatever the tool did: one that panics
    // between its own save() and restore() (or restores too often) must not
    // leave its clip or styles on the rest of the frame.
    unwind_to(ctx, &[INNER_LEVEL, OUTER_LEVEL]);
    if ctx.font() == INNER_LEVEL {
        ctx.set_line_dash(&[]);
        let stroke = if theme.handle_stroke.is_empty() { accent.as_str() } else { theme.handle_stroke.as_str() };
        for handle in handles.iter().flatten() {
            draw_handle(ctx, handle.x, handle.y, stroke, &theme.handle_fill, interaction.selected);
        }
    }
    unwind_to(ctx, &[OUTER_LEVEL]);
    ctx.set_font(&font);
    env
}

/// Stacked label y per horizontal line: labels closer than 14px are pushed
/// down so their text never overprints.
fn label_slots(env: &DrawingEnv, shapes: &[&StoredShape]) -> HashMap<String, f64> {
    let mut rows: Vec<(String, f64)> = shapes
        .iter()
        .filter(|s| {
            !s.hidden
                && s.points.first().and_then(|p| p.price).is_some_and(f64::is_finite)
                && get_drawing_tool(&s.shape).is_some_and(|t| t.id == "horizontal_line")
        })
        .map(|s| (s.id.clone(), env.price_to_y(s.points[0].price.unwrap_or(0.))))
        .collect();
    rows.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    for i in 1..rows.len() {
        if rows[i].1 - rows[i - 1].1 < 14. {
            rows[i].1 = rows[i - 1].1 + 14.;
        }
    }
    rows.into_iter().collect()
}

/// Paint every visible drawing in store z order and publish their hit targets.
pub fn draw_shapes(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    v.shape_screen.clear();
    // hideAllDrawingTools: nothing painted also means nothing to hit-test.
    if v.context.drawings_hidden {
        return;
    }
    let store = v.shapes;
    let shapes = store.list();
    if shapes.is_empty() {
        return;
    }
    let base = env_of(v);
    let slots = Rc::new(label_slots(&base, &shapes));
    let frame =
        DrawingEnv { extras: BuiltinEnvExtras { horizontal_label_y: Some(slots), ..base.extras.clone() }, ..base };

    for (z, shape) in shapes.iter().enumerate() {
        if shape.hidden {
            continue;
        }
        let Some(tool) = get_drawing_tool(&shape.shape) else {
            let kinds: Vec<String> = list_drawing_tools().iter().map(|t| t.id.clone()).collect();
            warn_once(
                &format!("kind:{}", shape.shape),
                &format!(
                    "drawing kind \"{}\" is not registered, so it is not painted. Register it with defineDrawingTool() \
                     or use one of: {}.",
                    shape.shape,
                    kinds.join(", ")
                ),
            );
            continue;
        };
        let id = shape.id.as_str();
        let z = z as f64;
        let state = state_of(shape, &tool, z);
        let geometry = geometry_of(&frame, &shape.points, v.scale.price_min);
        let interaction = DrawingInteractionState {
            selected: v.selected_shape_id.as_deref() == Some(id),
            // hover_shape_id outlives the pointer (leaving the canvas only
            // clears the crosshair), so a hover without an active pointer
            // shows no handles.
            hovered: v.hover_shape_id.as_deref() == Some(id) && v.crosshair.active,
            draft: false,
        };
        let env = paint(ctx, &mut v.axis_tags, &frame, &tool, &state, &geometry, interaction);
        let anchors: Vec<ScreenPoint> = geometry.anchors.iter().flatten().copied().collect();
        let price = shape.points.first().and_then(|p| p.price);
        let horizontal = tool.id == "horizontal_line";
        // Gestures match a horizontal line by its y alone, so one without a
        // price (painted as nothing) publishes no target rather than a
        // fallback y that would hover and select an invisible line.
        let y = match price {
            // Horizontal lines keep their line y: gestures match them by y proximity.
            Some(price) if horizontal && price.is_finite() => frame.price_to_y(price),
            _ if horizontal => continue,
            _ if !anchors.is_empty() => anchors.iter().map(|a| a.y).sum::<f64>() / anchors.len() as f64,
            _ => frame.plot.y + frame.plot.h / 2.,
        };
        v.shape_screen.push(ShapeHit {
            shape: (*shape).clone(),
            y,
            hit: ShapeHitKind::Body,
            z: Some(z),
            hit_test: Some(Box::new(move |point, tolerance| hit(&tool, point, &state, &geometry, &env, tolerance))),
        });
    }
}

/// The in-progress drawing, painted by its own tool with the pointer as the
/// next anchor.
pub fn draw_draft(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let Some(draft) = &v.draft else {
        return;
    };
    if draft.points.is_empty() {
        return;
    }
    let tool_id = if draft.tool == DrawingTool::Cursor { "trend_line" } else { draft.tool.as_str() };
    let Some(tool) = get_drawing_tool(tool_id) else {
        return;
    };
    let mut points = draft.points.clone();
    let index = TimeIndex::new(&v.context.bars, resolution_to_ms(&v.context.resolution));
    let env = env_of(v);
    if v.crosshair.active && points.len() < anchors_to_commit(&tool.id) {
        points.push(ShapePoint {
            time: index.time_at(index_for_x(&v.scale, v.crosshair.x)).unwrap_or(0.) / 1000.,
            price: Some(price_for_y(&v.scale, v.crosshair.y)),
        });
    }
    // The ghost: a stored shape with no overrides of its own.
    let ghost = DrawingState {
        id: "draft".to_string(),
        tool_id: tool.id.clone(),
        points,
        props: drawing_tool_defaults(&tool.id),
        text: if tool.text { "…".to_string() } else { String::new() },
        z: f64::INFINITY,
        locked: false,
        hidden: false,
    };
    let geometry = geometry_of(&env, &ghost.points, v.scale.price_min);
    paint(
        ctx,
        &mut v.axis_tags,
        &env,
        &tool,
        &ghost,
        &geometry,
        DrawingInteractionState { selected: false, hovered: false, draft: true },
    );
}

/// Hit-test one drawing at a canvas point. Uses the geometry painted this
/// frame when there is one (so hits match the pixels exactly), else maps it
/// afresh. `tol_mul` widens the tolerance (2 for touch, else 1).
pub fn hit_drawing(v: &FinanceView<'_>, shape: &StoredShape, x: f64, y: f64, tol_mul: f64) -> Option<DrawingHit> {
    let tolerance = DRAWING_HIT_TOLERANCE_PX * tol_mul;
    let painted = v.shape_screen.iter().find(|s| s.shape.id == shape.id);
    if let Some(hit_test) = painted.and_then(|p| p.hit_test.as_ref()) {
        return hit_test(ScreenPoint { x, y }, tolerance);
    }
    let tool = get_drawing_tool(&shape.shape)?;
    if shape.hidden {
        return None;
    }
    let env = env_of(v);
    hit(
        &tool,
        ScreenPoint { x, y },
        &state_of(shape, &tool, 0.),
        &geometry_of(&env, &shape.points, v.scale.price_min),
        &env,
        tolerance,
    )
}

/// Boolean form of [`hit_drawing`] used by hover hit-testing.
pub fn hit_complex_shape(v: &FinanceView<'_>, shape: &StoredShape, x: f64, y: f64, tol_mul: f64) -> bool {
    hit_drawing(v, shape, x, y, tol_mul).is_some()
}

/// Apply a tool's constrain() hook to a dragged or drafted anchor of a
/// drawing of kind `shape` with anchors `points` (a horizontal line only
/// moves in price, a vertical line only in time).
pub fn constrain_drawing_point(
    shape: &str,
    points: &[ShapePoint],
    index: usize,
    point: ShapePoint,
    shift_key: bool,
) -> ShapePoint {
    match get_drawing_tool(shape).and_then(|t| t.constrain.clone()) {
        Some(constrain) => constrain(&DrawingConstrainInput { index, point, points, shift_key }),
        None => point,
    }
}

/// Anchors a draft of `tool` collects before it is committed (0 for the
/// cursor or unknown tools).
pub fn needed_points(tool: &str) -> usize {
    anchors_to_commit(tool)
}

#[cfg(test)]
mod tests {
    //! The drawing-runtime cases of the upstream `tests/drawing-tools.mjs`:
    //! hits along what was painted, handles, store z order, published hit
    //! tests, queued axis tags, label slots, the draft ghost, and tools that
    //! fail or unbalance the canvas state.

    use std::collections::HashMap;

    use super::*;
    use crate::canvas::{Canvas, Rgba};
    use crate::core::context::{ChartOptions, IndexRange};
    use crate::core::shape_store::{ShapeRestoreInput, ShapeZOrder};
    use crate::core::theme::build_theme;
    use crate::drawings::registry::{define_drawing_tool, remove_drawing_tool, DefineDrawingToolOptions};
    use crate::drawings::types::{DrawingAnchorSpec, DrawingPaintFn, DrawingPropField, DrawingToolDefinition};
    use crate::engine::paint::chrome::fixture::{context, rgb, same_rgb, Em, World};
    use crate::engine::paint::view::{Crosshair, DraftShape, Rect, TagAxis};
    use crate::types::{LibrarySymbolInfo, ThemeName};
    use crate::util::format::create_price_formatter;

    /// Unix seconds of bar 0.
    const T0: f64 = 1_700_000_000.;
    const BAR: f64 = 60.;

    fn time_of(index: f64) -> f64 {
        T0 + index * BAR
    }

    /// 4px per bar.
    fn x_of(index: f64) -> f64 {
        (index + 0.5) * 4.
    }

    /// Price 0..400 over 400px.
    fn y_of(price: f64) -> f64 {
        400. - price
    }

    /// The upstream `makeWorld`: 200 one-minute bars on an 800 × 400 plot.
    fn world(theme: ThemeName) -> World {
        let mut c = context(ChartOptions::default(), "1", time_of(200.) * 1000.);
        c.bars = (0..200)
            .map(|i| Bar {
                time: time_of(i as f64) * 1000.,
                open: 100.,
                high: 110.,
                low: 90.,
                close: 105.,
                volume: Some(1.),
            })
            .collect();
        c.theme = build_theme(Some(theme), &HashMap::new());
        c.symbol_info = Some(LibrarySymbolInfo { pricescale: 100., minmov: 1., ..LibrarySymbolInfo::default() });
        c.format_price = create_price_formatter(c.symbol_info.as_ref());
        c.visible_range = IndexRange { from: 0., to: 200. };
        let mut world = World::new(c, 800., 400., 0., 400.);
        world.scale.pct_base = 0.;
        world.css_width = 860.;
        world.css_height = 440.;
        world.price_axis_w = 60.;
        world
    }

    fn input(
        id: &str,
        kind: &str,
        points: Vec<ShapePoint>,
        overrides: serde_json::Value,
        text: &str,
        z: Option<f64>,
    ) -> ShapeRestoreInput {
        ShapeRestoreInput {
            id: id.into(),
            shape: kind.into(),
            points,
            text: text.into(),
            lock: false,
            disable_selection: false,
            disable_save: false,
            disable_undo: false,
            show_in_objects_tree: true,
            hidden: false,
            z,
            z_order: ShapeZOrder::Top,
            overrides: overrides.as_object().cloned().unwrap_or_default(),
        }
    }

    fn points(anchors: &[(f64, f64)]) -> Vec<ShapePoint> {
        anchors.iter().map(|(i, price)| ShapePoint { time: time_of(*i), price: Some(*price) }).collect()
    }

    /// Add a drawing on top of the stack.
    fn add(world: &mut World, id: &str, kind: &str, anchors: &[(f64, f64)], overrides: serde_json::Value) -> String {
        world.shapes.restore(&mut world.context, input(id, kind, points(anchors), overrides, "", None), None, None);
        id.to_string()
    }

    fn paint(world: &mut World) -> (Em, Vec<AxisTag>) {
        let mut em = Em::new();
        let tags = {
            let mut ctx = Canvas::new(&mut em);
            let mut v = world.view();
            draw_shapes(&mut ctx, &mut v);
            v.axis_tags
        };
        (em, tags)
    }

    fn hit_at(world: &mut World, id: &str, x: f64, y: f64) -> Option<DrawingHit> {
        let shape = world.shapes.get(id).expect("a drawing").clone();
        hit_drawing(&world.view(), &shape, x, y, 1.)
    }

    /// The handles painted: filled circles in the opaque handle fill.
    fn handles(em: &Em, fill: Rgba) -> Vec<Rect> {
        em.fills()
            .into_iter()
            .filter(|(_, c)| same_rgb(*c, fill) && c.a == 1.)
            .filter_map(|(path, _)| path.bounds())
            .collect()
    }

    fn radius(r: &Rect) -> f64 {
        r.w.max(r.h) / 2.
    }

    #[test]
    fn an_api_drawing_without_a_colour_paints_with_the_theme_default() {
        let mut world = world(ThemeName::Dark);
        add(&mut world, "t", "trend_line", &[(10., 100.), (20., 150.)], serde_json::json!({}));
        let (em, _) = paint(&mut world);
        assert!(same_rgb(em.strokes()[0].2, rgb(DEFAULT_DRAWING_COLOR)));
    }

    #[test]
    fn rays_and_extended_lines_are_painted_and_hit_along_their_extension() {
        let mut world = world(ThemeName::Dark);
        let ray = add(&mut world, "ray", "ray", &[(10., 100.), (20., 100.)], serde_json::json!({}));
        let trend = add(&mut world, "trend", "trend_line", &[(10., 200.), (20., 200.)], serde_json::json!({}));
        let extended = add(&mut world, "ext", "extended_line", &[(100., 250.), (110., 250.)], serde_json::json!({}));
        let (em, _) = paint(&mut world);
        let p2 = x_of(20.);
        assert!(
            hit_at(&mut world, &ray, p2 + 500., y_of(100.)).is_some(),
            "a point on a ray 500px past its second anchor hits"
        );
        assert!(
            hit_at(&mut world, &trend, p2 + 500., y_of(200.)).is_none(),
            "a plain trend line does not hit past its anchors"
        );
        assert!(
            hit_at(&mut world, &extended, 5., y_of(250.)).is_some()
                && hit_at(&mut world, &extended, 795., y_of(250.)).is_some(),
            "an extended line hits at both plot edges"
        );
        let ray_line = em
            .strokes()
            .into_iter()
            .flat_map(|(path, _, _)| path.subpaths.iter().flat_map(|s| s.points.iter().copied()).collect::<Vec<_>>())
            .find(|p| p.1 == y_of(100.) && p.0 > p2);
        assert!(
            ray_line.is_some_and(|p| (p.0 - 800.).abs() < 1e-6),
            "the ray is painted exactly to the plot's right edge"
        );
        let shape = world.shapes.get(&ray).unwrap().clone();
        assert!(
            !hit_complex_shape(&world.view(), &shape, p2 + 500., y_of(100.) + 20., 1.),
            "points well off the line miss"
        );
    }

    #[test]
    fn a_ray_anchored_far_off_the_plot_still_crosses_it() {
        let mut world = world(ThemeName::Dark);
        let index = |x: f64| x / 4. - 0.5;
        let far = add(&mut world, "far", "ray", &[(index(-9000.), 200.), (index(-8000.), 200.)], serde_json::json!({}));
        let (em, _) = paint(&mut world);
        let strokes = em.strokes();
        assert_eq!(strokes.len(), 1);
        let segment = &strokes[0].0.subpaths;
        assert!(
            segment.len() == 1 && segment[0].points[0].0.abs() < 1e-6 && (segment[0].points[1].0 - 800.).abs() < 1e-6,
            "a ray anchored 9,000px off-plot is painted from x=0 to the plot's right edge"
        );
        assert!(hit_at(&mut world, &far, 400., y_of(200.)).is_some(), "and is hit in the middle of the plot");
    }

    #[test]
    fn handles_show_only_when_hovered_or_selected() {
        let mut world = world(ThemeName::Light);
        let pane = rgb(&world.context.theme.pane_background);
        let trend = add(
            &mut world,
            "t",
            "trend_line",
            &[(10., 100.), (20., 150.)],
            serde_json::json!({ "linecolor": "#e91e63" }),
        );
        assert!(handles(&paint(&mut world).0, pane).is_empty(), "an unselected, unhovered drawing paints no handles");
        world.hover_shape_id = Some(trend.clone());
        world.crosshair = Crosshair { x: x_of(15.), y: y_of(125.), active: true };
        let (em, _) = paint(&mut world);
        let rings = handles(&em, pane);
        assert!(
            rings.len() == 2 && rings.iter().all(|r| (radius(r) - 4.).abs() < 0.2),
            "hover shows the anchor handles: {rings:?}"
        );
        assert_eq!(
            world.context.theme.handle_fill.as_deref().unwrap_or(&world.context.theme.pane_background),
            world.context.theme.pane_background,
            "light theme: the handle fill equals paneBackground"
        );
        let strokes = em.strokes();
        assert!(
            strokes[strokes.len() - 2..].iter().all(|(_, _, c)| same_rgb(*c, rgb("#e91e63"))),
            "handles ring in the drawing's colour"
        );
        // Leaving the canvas clears the crosshair but not hover_shape_id (gestures keep the last hit).
        world.crosshair.active = false;
        assert!(
            handles(&paint(&mut world).0, pane).is_empty(),
            "a hover left behind when the pointer leaves the canvas shows no handles"
        );
        world.hover_shape_id = None;
        world.selected_shape_id = Some(trend);
        let rings = handles(&paint(&mut world).0, pane);
        assert!(
            rings.len() == 2 && rings.iter().all(|r| (radius(r) - 4.5).abs() < 0.2),
            "selection shows larger handles: {rings:?}"
        );
    }

    #[test]
    fn z_order_hit_seams_and_axis_tags() {
        let mut world = world(ThemeName::Dark);
        let top = add(
            &mut world,
            "top",
            "trend_line",
            &[(10., 100.), (20., 150.)],
            serde_json::json!({ "linecolor": "#0000ff" }),
        );
        // Added later, but at the bottom of the store's integer z order.
        let limit = |overrides: serde_json::Value| {
            input("bottom", "horizontal_line", points(&[(5., 125.)]), overrides, "Limit", Some(-5.))
        };
        world.shapes.restore(&mut world.context, limit(serde_json::json!({ "linecolor": "#ff0000" })), None, None);
        let (em, tags) = paint(&mut world);
        let order: Vec<Rgba> = em.strokes().into_iter().map(|(_, _, c)| c).collect();
        let red = order.iter().position(|c| same_rgb(*c, rgb("#ff0000"))).unwrap();
        let blue = order.iter().position(|c| same_rgb(*c, rgb("#0000ff"))).unwrap();
        assert!(red < blue, "a bottom horizontal line paints before a top trend line (store z order for every kind)");
        let hits = &world.shape_screen;
        assert!(
            hits.len() == 2
                && hits.iter().enumerate().all(|(i, hit)| hit.z == Some(i as f64) && hit.hit_test.is_some()),
            "every painted drawing publishes its z and an exact hit test"
        );
        assert_eq!(
            hits.iter().find(|h| h.shape.id == "bottom").unwrap().y,
            y_of(125.),
            "horizontal lines keep their line y for proximity matching"
        );
        let published = hits.iter().find(|h| h.shape.id == top).unwrap().hit_test.as_ref().unwrap();
        assert_eq!(
            published(ScreenPoint { x: x_of(15.), y: y_of(125.) }, 5.).map(|h| h.kind()),
            Some("body"),
            "the published hit test matches the painted geometry"
        );

        assert!(
            tags.len() == 1
                && tags[0].axis == TagAxis::Price
                && tags[0].coord == y_of(125.)
                && tags[0].text == "125.00",
            "a horizontal line queues its price tag on view.axis_tags: {tags:?}"
        );
        assert!(
            tags[0].background == "#ff0000"
                && tags[0].color == "#ffffff"
                && tags[0].source.kind == AxisTagSourceKind::Drawing
                && tags[0].source.id.as_deref() == Some("bottom"),
            "the tag carries the line colour, a readable text colour and its source"
        );
        world.shapes.restore(
            &mut world.context,
            limit(serde_json::json!({ "linecolor": "#ff0000", "showPrice": false })),
            None,
            None,
        );
        let (em, tags) = paint(&mut world);
        assert!(tags.is_empty(), "showPrice:false hides the tag");
        assert!(em.texts().iter().any(|t| t.0 == "Limit"), "the horizontal line label is painted");
        assert_eq!(hit_at(&mut world, "bottom", 700., y_of(125.)).map(|h| h.kind()), Some("body"));
        assert_eq!(
            hit_at(&mut world, "bottom", 795. - 6., y_of(125.) - 8.).map(|h| h.kind()),
            Some("label"),
            "horizontal lines hit on the line and on their label"
        );
    }

    #[test]
    fn a_horizontal_line_without_a_price_publishes_no_target() {
        // Gestures match horizontal lines by y alone, so publishing one (at a
        // fallback y) would hover and select an invisible line near the
        // bottom of the plot. Such points arrive through restore().
        let mut world = world(ThemeName::Dark);
        let priceless = vec![ShapePoint { time: time_of(50.), price: None }];
        let nan = vec![ShapePoint { time: time_of(60.), price: Some(f64::NAN) }];
        world.shapes.restore(
            &mut world.context,
            input("none", "horizontal_line", priceless, serde_json::json!({}), "", None),
            None,
            None,
        );
        world.shapes.restore(
            &mut world.context,
            input("nan", "horizontal_line", nan, serde_json::json!({}), "", None),
            None,
            None,
        );
        let (em, tags) = paint(&mut world);
        assert!(em.strokes().is_empty() && tags.is_empty(), "a horizontal line without a finite price paints nothing");
        assert!(world.shape_screen.is_empty(), "and publishes no hit target");
        assert!(
            hit_at(&mut world, "none", 400., 400.).is_none() && hit_at(&mut world, "nan", 400., 400.).is_none(),
            "and cannot be hit at the plot bottom"
        );
    }

    #[test]
    fn stacked_labels_are_pushed_apart() {
        let mut world = world(ThemeName::Dark);
        for (id, price) in [("a", 125.), ("b", 128.), ("c", 300.)] {
            world.shapes.restore(
                &mut world.context,
                input(id, "horizontal_line", points(&[(5., price)]), serde_json::json!({}), id, None),
                None,
                None,
            );
        }
        let slots = {
            let v = world.view();
            let shapes = v.shapes.list();
            label_slots(&env_of(&v), &shapes)
        };
        assert_eq!(slots["b"], y_of(128.), "the topmost label keeps its line");
        assert_eq!(slots["a"], y_of(128.) + 14., "a label closer than 14px is pushed down");
        assert_eq!(slots["c"], y_of(300.), "a label far away keeps its line");
        let (em, _) = paint(&mut world);
        let backdrop = rgb(&drawing_theme_of(&world.view()).label_background);
        assert_eq!(
            em.rects().iter().filter(|(_, c, _)| same_rgb(*c, backdrop)).count(),
            1,
            "a pushed label gets a backdrop"
        );
    }

    #[test]
    fn the_draft_ghost_is_painted_by_its_tool() {
        let mut world = world(ThemeName::Dark);
        world.draft = Some(DraftShape { tool: DrawingTool::Measure, points: points(&[(10., 100.)]) });
        world.crosshair = Crosshair { x: x_of(20.), y: y_of(120.), active: true };
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_draft(&mut ctx, &mut world.view());
        }
        assert_eq!(em.strokes()[0].1.dash, vec![5., 4.], "the draft ghost is painted by its tool with its line style");
        let pane = rgb(&world.context.theme.pane_background);
        assert!(
            em.texts().len() == 2 && handles(&em, pane).len() == 2,
            "the draft shows live measurements and its anchors"
        );
        assert!(world.shape_screen.is_empty(), "a draft is never hit-testable");
    }

    // ── Host tools ─────────────────────────────────────────────────────────

    const TRIANGLE_ICON: &str = r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M9 3L15 15H3Z" stroke="currentColor"/></svg>"#;

    fn miss(_: ScreenPoint, _: &DrawingState, _: &DrawingGeometry, _: &DrawingEnv, _: f64) -> Option<DrawingHit> {
        None
    }

    fn boom(_: &mut Canvas<'_>, _: &DrawingState, _: &DrawingGeometry, _: &mut DrawingPaintEnv<'_>) {
        panic!("boom");
    }

    fn probe(id: &str, anchors: usize, paint: DrawingPaintFn) -> DrawingToolDefinition {
        DrawingToolDefinition {
            id: id.into(),
            title: "Probe".into(),
            icon: TRIANGLE_ICON.into(),
            group: None,
            aliases: Vec::new(),
            anchors: DrawingAnchorSpec::Count(anchors),
            props: Vec::new(),
            text: false,
            paint,
            hit_test: Rc::new(miss),
            handles: None,
            constrain: None,
            validate_props: None,
            describe: None,
        }
    }

    #[test]
    fn unknown_kinds_and_failing_tools_never_break_the_frame() {
        let mut world = world(ThemeName::Dark);
        // A saved layout's unknown kind is kept through restore().
        world.shapes.restore(
            &mut world.context,
            input("arrow", "arrow_up", points(&[(10., 100.)]), serde_json::json!({}), "", None),
            None,
            None,
        );
        add(&mut world, "trend", "trend_line", &[(10., 100.), (20., 150.)], serde_json::json!({}));
        let broken =
            define_drawing_tool(probe("probe_broken", 2, Rc::new(boom)), DefineDrawingToolOptions::default()).unwrap();
        add(&mut world, "broken", "probe_broken", &[(10., 100.), (20., 150.)], serde_json::json!({}));
        let (em, warnings) = console::capture(|| {
            paint(&mut world);
            paint(&mut world).0
        });
        assert!(
            em.strokes().len() == 1 && world.shape_screen.len() == 2,
            "other drawings still paint around unknown or throwing kinds"
        );
        assert_eq!(
            warnings
                .iter()
                .filter(|w| w.contains("\"arrow_up\" is not registered") && w.contains("defineDrawingTool"))
                .count(),
            1,
            "an unknown kind warns once, naming defineDrawingTool and the supported kinds: {warnings:?}"
        );
        assert_eq!(
            warnings.iter().filter(|w| w.contains("\"probe_broken\" threw while painting")).count(),
            1,
            "a throwing tool warns once"
        );
        remove_drawing_tool(&broken.id).unwrap();
        let constrained = constrain_drawing_point(
            "horizontal_line",
            &[ShapePoint { time: 5., price: Some(1.) }],
            0,
            ShapePoint { time: 9., price: Some(2.) },
            false,
        );
        assert_eq!(constrained.time, 5., "constrain keeps a horizontal line's time");
        assert_eq!(
            (needed_points("trend_line"), needed_points("text"), needed_points("cursor")),
            (2, 1, 0),
            "anchor counts come from each tool's anchors spec"
        );
    }

    #[test]
    fn unbalanced_save_and_restore_in_a_host_tool_never_leaks_into_the_frame() {
        fn one_save(ctx: &mut Canvas<'_>, _: &DrawingState, _: &DrawingGeometry, _: &mut DrawingPaintEnv<'_>) {
            ctx.save();
            ctx.set_global_alpha(0.2);
            ctx.set_line_width(9.);
            panic!("boom");
        }
        fn two_saves(ctx: &mut Canvas<'_>, _: &DrawingState, _: &DrawingGeometry, _: &mut DrawingPaintEnv<'_>) {
            ctx.save();
            ctx.save();
            ctx.set_global_alpha(0.2);
            panic!("boom");
        }
        fn no_restore(ctx: &mut Canvas<'_>, _: &DrawingState, _: &DrawingGeometry, _: &mut DrawingPaintEnv<'_>) {
            ctx.save();
            ctx.set_global_alpha(0.2);
        }
        fn one_restore_too_many(
            ctx: &mut Canvas<'_>,
            _: &DrawingState,
            _: &DrawingGeometry,
            _: &mut DrawingPaintEnv<'_>,
        ) {
            ctx.restore();
            ctx.set_global_alpha(0.2);
        }
        fn two_restores_too_many(
            ctx: &mut Canvas<'_>,
            _: &DrawingState,
            _: &DrawingGeometry,
            _: &mut DrawingPaintEnv<'_>,
        ) {
            ctx.restore();
            ctx.restore();
            ctx.set_global_alpha(0.2);
        }
        let cases: Vec<(&str, DrawingPaintFn)> = vec![
            ("panics inside one save()", Rc::new(one_save)),
            ("panics inside two nested save()s", Rc::new(two_saves)),
            ("returns without its restore()", Rc::new(no_restore)),
            ("restores once more than it saved", Rc::new(one_restore_too_many)),
            ("restores twice more than it saved", Rc::new(two_restores_too_many)),
        ];
        for (i, (label, body)) in cases.into_iter().enumerate() {
            let id = format!("probe_unbalanced_{i}");
            define_drawing_tool(probe(&id, 2, body), DefineDrawingToolOptions::default()).unwrap();
            let mut world = world(ThemeName::Dark);
            add(&mut world, "odd", &id, &[(10., 100.), (20., 150.)], serde_json::json!({}));
            add(&mut world, "trend", "trend_line", &[(30., 100.), (40., 150.)], serde_json::json!({}));
            world.selected_shape_id = Some("odd".into());
            let mut em = Em::new();
            let (alpha, font, saved, after) = console::capture(|| {
                let mut ctx = Canvas::new(&mut em);
                ctx.set_fill_style("#123456");
                ctx.set_font("13px caller");
                ctx.save(); // the scene's own state, which a drawing must never pop
                draw_shapes(&mut ctx, &mut world.view());
                let (alpha, font) = (ctx.global_alpha(), ctx.font().to_string());
                ctx.set_fill_style("#000001");
                ctx.restore();
                let saved = ctx.fill_style().to_string();
                ctx.set_fill_style("#000002");
                ctx.restore();
                (alpha, font, saved, ctx.fill_style().to_string())
            })
            .0;
            let trend = *em.strokes().last().unwrap();
            assert!(
                alpha == 1.
                    && font == "13px caller"
                    && saved == "#123456"
                    && after == "#000002"
                    && trend.2.a == 1.
                    && trend.1.width == 1.,
                "a tool that {label} leaves the caller's save stack and the next drawing untouched \
                 (alpha {alpha}, font {font}, saved {saved}, after {after}, trend {trend:?})"
            );
            remove_drawing_tool(&id).unwrap();
        }
    }

    #[test]
    fn an_external_three_anchor_tool_paints_and_hits_through_the_runtime() {
        fn in_triangle(p: ScreenPoint, t: [ScreenPoint; 3]) -> bool {
            let s = |p1: ScreenPoint, p2: ScreenPoint, p3: ScreenPoint| {
                (p1.x - p3.x) * (p2.y - p3.y) - (p2.x - p3.x) * (p1.y - p3.y)
            };
            let (d1, d2, d3) = (s(p, t[0], t[1]), s(p, t[1], t[2]), s(p, t[2], t[0]));
            !((d1 < 0. || d2 < 0. || d3 < 0.) && (d1 > 0. || d2 > 0. || d3 > 0.))
        }
        fn paint_triangle(
            ctx: &mut Canvas<'_>,
            drawing: &DrawingState,
            geometry: &DrawingGeometry,
            _: &mut DrawingPaintEnv<'_>,
        ) {
            let points: Vec<ScreenPoint> = geometry.anchors.iter().flatten().copied().collect();
            if points.len() < 2 {
                return;
            }
            ctx.set_stroke_style(drawing.props.get("linecolor").and_then(|c| c.as_str()).unwrap_or("#ff9800"));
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
        }
        fn hit_triangle(
            point: ScreenPoint,
            _: &DrawingState,
            geometry: &DrawingGeometry,
            _: &DrawingEnv,
            tolerance: f64,
        ) -> Option<DrawingHit> {
            let near =
                |a: &Option<ScreenPoint>| a.is_some_and(|a| (a.x - point.x).hypot(a.y - point.y) <= tolerance + 2.);
            if let Some(index) = geometry.anchors.iter().position(near) {
                return Some(DrawingHit::Anchor { index, cursor: None });
            }
            let anchors: Vec<ScreenPoint> = geometry.anchors.iter().flatten().copied().collect();
            (anchors.len() == 3 && in_triangle(point, [anchors[0], anchors[1], anchors[2]]))
                .then_some(DrawingHit::Body { cursor: None })
        }
        let mut triangle = probe("acme_triangle", 3, Rc::new(paint_triangle));
        triangle.props = vec![("linecolor".into(), DrawingPropField::color("Line color", "#ff9800"))];
        triangle.hit_test = Rc::new(hit_triangle);
        let tool = define_drawing_tool(triangle, DefineDrawingToolOptions::default()).unwrap();
        assert_eq!(needed_points("acme_triangle"), 3, "an external tool registers with its anchor count");
        let mut world = world(ThemeName::Dark);
        add(&mut world, "tri", "acme_triangle", &[(10., 100.), (30., 200.), (50., 100.)], serde_json::json!({}));
        let (em, _) = paint(&mut world);
        let strokes = em.strokes();
        assert!(
            strokes.len() == 1 && strokes[0].0.subpaths[0].points.len() == 3 && strokes[0].0.subpaths[0].closed,
            "the triangle paints through the shared runtime"
        );
        assert!(same_rgb(strokes[0].2, rgb("#ff9800")), "with its schema default colour");
        let shape = world.shapes.get("tri").unwrap().clone();
        assert!(
            hit_complex_shape(&world.view(), &shape, x_of(30.), y_of(140.), 1.),
            "the triangle is selectable through its own hit test"
        );
        assert_eq!(
            hit_drawing(&world.view(), &shape, x_of(50.), y_of(100.), 1.).and_then(|h| h.anchor_index()),
            Some(2),
            "its third handle hits that anchor"
        );
        remove_drawing_tool(&tool.id).unwrap();
    }

    #[test]
    fn hit_drawing_maps_an_unpainted_drawing_afresh() {
        let mut world = world(ThemeName::Dark);
        add(&mut world, "t", "trend_line", &[(10., 100.), (20., 150.)], serde_json::json!({}));
        assert!(world.shape_screen.is_empty());
        assert_eq!(hit_at(&mut world, "t", x_of(15.), y_of(125.)).map(|h| h.kind()), Some("body"));
        assert_eq!(hit_at(&mut world, "t", x_of(15.), y_of(125.) + 30.), None);
        let p = point_xy(&world.view(), &ShapePoint { time: time_of(10.), price: None }).unwrap();
        assert_eq!((p.x, p.y), (x_of(10.), 400.), "a point without a price sits at the bottom of the scale");
    }
}
