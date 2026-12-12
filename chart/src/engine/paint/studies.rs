//! Port of raze-charts `src/engine/paint/studies.ts`.
//!
//! Study painters: overlay studies on the price pane (on the price scale, or
//! on their own scale for a forced overlay), and the stacked sub-panes with
//! their guide levels, grid, plots and title.

use std::rc::Rc;

use crate::canvas::{Canvas, LineJoin, TextAlign, TextBaseline};
use crate::engine::layout::is_collapsed_pane;
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{x_for_index, y_for_price, TimeTick};
use crate::studies::study_store::StudyInstance;
use crate::studies::types::{StudyDefinition, StudyPane, StudyRange, StudySeries, StudySeriesStyle};
use crate::util::format::{js_number_to_string, js_round};

/// Painted shape of one study instance (the parts the painters read).
#[derive(Debug, Clone, Copy)]
pub struct PaintableStudy<'a> {
    pub def: &'a StudyDefinition,
    pub color: &'a str,
    pub values: &'a [Option<f64>],
    /// Empty when the study paints `values` as one line.
    pub series: &'a [StudySeries],
    pub force_overlay: bool,
}

impl<'a> From<&'a StudyInstance> for PaintableStudy<'a> {
    fn from(s: &'a StudyInstance) -> PaintableStudy<'a> {
        PaintableStudy {
            def: &s.def,
            color: &s.color,
            values: &s.values,
            series: &s.series,
            force_overlay: s.force_overlay,
        }
    }
}

/// One series as the painters read it: a study's own [`StudySeries`], or the
/// single line a study without series paints from its `values`.
#[derive(Debug, Clone, Copy)]
struct SeriesView<'a> {
    values: &'a [Option<f64>],
    style: Option<StudySeriesStyle>,
    color: Option<&'a str>,
    line_width: Option<f64>,
    visible: Option<bool>,
}

impl<'a> From<&'a StudySeries> for SeriesView<'a> {
    fn from(s: &'a StudySeries) -> SeriesView<'a> {
        SeriesView {
            values: &s.values,
            style: s.style,
            color: s.color.as_deref(),
            line_width: s.line_width,
            visible: s.visible,
        }
    }
}

/// `s.series?.length ? s.series : [{ values: s.values, style: "line", color }]`.
fn series_of<'a>(s: &PaintableStudy<'a>, color: Option<&'a str>) -> Vec<SeriesView<'a>> {
    if !s.series.is_empty() {
        return s.series.iter().map(SeriesView::from).collect();
    }
    vec![SeriesView { values: s.values, style: Some(StudySeriesStyle::Line), color, line_width: None, visible: None }]
}

/// `color || fallback`: an empty colour falls back.
fn or_color<'a>(color: Option<&'a str>, fallback: &'a str) -> &'a str {
    match color {
        Some(c) if !c.is_empty() => c,
        _ => fallback,
    }
}

/// A finite value at `i`, or `None` for a gap (`null`, NaN, past the end).
fn finite_at(values: &[Option<f64>], i: i64) -> Option<f64> {
    if i < 0 {
        return None;
    }
    values.get(i as usize).copied().flatten().filter(|v| v.is_finite())
}

/// The bar indices a visible-range loop walks: one bar past each edge,
/// clamped to the series (`end` may be below `start`: nothing to walk).
fn visible_span(v: &FinanceView<'_>) -> (i64, i64) {
    let bars = v.context.bars.len() as i64;
    let from = v.scale.visible_range.from;
    let to = v.scale.visible_range.to;
    let start = 0i64.max(from.floor() as i64 - 1);
    let end = (bars - 1).min(to.ceil() as i64 + 1);
    (start, end)
}

/// Fraction of the price pane left empty above and below a forced overlay's
/// own scale, so a study that touches its range (RSI at 0 or 100) never sits
/// on the pane edge.
pub const FORCED_OVERLAY_MARGIN: f64 = 0.1;

/// Opacity of a forced overlay's guide levels (RSI 30/70) over the candles.
const FORCED_OVERLAY_LEVEL_ALPHA: f64 = 0.45;

/// Stroke one study line over the visible bars (one past each edge), clipped
/// to the plot's width between `clip_top` and `clip_bot`. A gap (`None` or a
/// non-finite value) breaks the line. `line_width` defaults to 1.25.
#[allow(clippy::too_many_arguments)]
pub fn stroke_study_line(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    values: &[Option<f64>],
    color: &str,
    y_for: &dyn Fn(f64) -> f64,
    clip_top: f64,
    clip_bot: f64,
    line_width: Option<f64>,
) {
    let line_width = line_width.unwrap_or(1.25);
    if v.context.bars.is_empty() || values.is_empty() {
        return;
    }
    let (start, end) = visible_span(v);

    ctx.save();
    ctx.begin_path();
    ctx.rect(v.scale.plot_l, clip_top, v.scale.plot_w, (clip_bot - clip_top).max(1.));
    ctx.clip();
    ctx.set_stroke_style(color);
    ctx.set_line_width(line_width);
    ctx.set_line_join(LineJoin::Round);
    ctx.begin_path();
    let mut drawing = false;
    for i in start..=end {
        let Some(val) = finite_at(values, i) else {
            drawing = false;
            continue;
        };
        let x = x_for_index(&v.scale, i as f64);
        let y = y_for(val);
        if !drawing {
            ctx.move_to(x, y);
            drawing = true;
        } else {
            ctx.line_to(x, y);
        }
    }
    ctx.stroke();
    ctx.restore();
}

/// Whether a study paints on the price pane with its own scale
/// (`createStudy(name, true)` on a pane study).
pub fn is_forced_overlay(s: &PaintableStudy<'_>) -> bool {
    s.def.pane == StudyPane::Pane && s.force_overlay
}

/// Value range of a forced overlay: the definition's fixed range (RSI 0–100)
/// or the study's own visible values. It never borrows the price scale.
pub fn forced_overlay_range(v: &FinanceView<'_>, s: &PaintableStudy<'_>) -> StudyRange {
    if let Some(range) = s.def.range {
        return range;
    }
    let Some(fitted) = visible_value_range(v, std::slice::from_ref(s)) else {
        return StudyRange { min: 0., max: 1. };
    };
    if fitted.min == fitted.max {
        return StudyRange { min: fitted.min - 1., max: fitted.max + 1. };
    }
    fitted
}

/// Maps a forced overlay's values onto the price pane: its range spans the
/// plot height minus FORCED_OVERLAY_MARGIN at each edge.
pub fn forced_overlay_y(v: &FinanceView<'_>, range: StudyRange) -> impl Fn(f64) -> f64 {
    let margin = v.scale.plot_h * FORCED_OVERLAY_MARGIN;
    let top = v.scale.plot_t + margin;
    let h = (v.scale.plot_h - 2. * margin).max(1.);
    let span = (range.max - range.min).max(1e-12);
    move |val| top + ((range.max - val) / span) * h
}

/// Overlay studies: on the price scale, or (forced overlays) on their own
/// scale with their guide levels, clipped to the main plot.
pub fn draw_overlay_studies(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    let clip_top = v.scale.plot_t;
    let clip_bot = v.scale.plot_t + v.scale.plot_h;
    for instance in v.studies.list() {
        let s = PaintableStudy::from(instance);
        if s.def.pane == StudyPane::Overlay {
            paint_study_series(ctx, v, &s, &|val| y_for_price(&v.scale, val), clip_top, clip_bot);
        } else if is_forced_overlay(&s) {
            let y_for = forced_overlay_y(v, forced_overlay_range(v, &s));
            draw_forced_overlay_levels(ctx, v, &s, &y_for);
            paint_study_series(ctx, v, &s, &y_for, clip_top, clip_bot);
        }
    }
}

fn draw_forced_overlay_levels(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    s: &PaintableStudy<'_>,
    y_for: &dyn Fn(f64) -> f64,
) {
    let levels = &s.def.levels;
    if levels.is_empty() {
        return;
    }
    ctx.save();
    ctx.begin_path();
    ctx.rect(v.scale.plot_l, v.scale.plot_t, v.scale.plot_w, v.scale.plot_h.max(1.));
    ctx.clip();
    ctx.set_global_alpha(FORCED_OVERLAY_LEVEL_ALPHA);
    ctx.set_stroke_style(s.color);
    ctx.set_line_width(1.);
    ctx.set_line_dash(&[3., 3.]);
    for level in levels {
        let y = js_round(y_for(level.value)) + 0.5;
        ctx.begin_path();
        ctx.move_to(v.scale.plot_l, y);
        ctx.line_to(v.scale.plot_l + v.scale.plot_w, y);
        ctx.stroke();
    }
    ctx.restore();
}

fn paint_study_series(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    s: &PaintableStudy<'_>,
    y_for: &dyn Fn(f64) -> f64,
    clip_top: f64,
    clip_bot: f64,
) {
    // `visible: false` (a createStudy / studies_overrides plot override) skips the plot.
    let series: Vec<SeriesView<'_>> =
        series_of(s, Some(s.color)).into_iter().filter(|item| item.visible != Some(false)).collect();
    let bands: Vec<&SeriesView<'_>> = series.iter().filter(|item| item.style == Some(StudySeriesStyle::Band)).collect();
    if bands.len() >= 2 {
        fill_band(
            ctx,
            v,
            bands[0].values,
            bands[1].values,
            or_color(bands[0].color, s.color),
            y_for,
            clip_top,
            clip_bot,
        );
    }
    for item in &series {
        let color = or_color(item.color, s.color);
        if item.style == Some(StudySeriesStyle::Histogram) {
            fill_histogram(ctx, v, item.values, color, y_for, clip_top, clip_bot);
        } else if item.style != Some(StudySeriesStyle::Band) || bands.len() < 2 {
            stroke_study_line(ctx, v, item.values, color, y_for, clip_top, clip_bot, item.line_width);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_band(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    upper: &[Option<f64>],
    lower: &[Option<f64>],
    color: &str,
    y_for: &dyn Fn(f64) -> f64,
    clip_top: f64,
    clip_bot: f64,
) {
    let (start, end) = visible_span(v);
    ctx.save();
    ctx.begin_path();
    ctx.rect(v.scale.plot_l, clip_top, v.scale.plot_w, (clip_bot - clip_top).max(1.));
    ctx.clip();
    ctx.begin_path();
    let mut started = false;
    for i in start..=end {
        let Some(val) = finite_at(upper, i) else {
            started = false;
            continue;
        };
        let x = x_for_index(&v.scale, i as f64);
        let y = y_for(val);
        if !started {
            ctx.move_to(x, y);
            started = true;
        } else {
            ctx.line_to(x, y);
        }
    }
    // Back along the lower edge, joined to the upper one: the TypeScript
    // tracks `started` here too, but both of its branches call lineTo.
    for i in (start..=end).rev() {
        let Some(val) = finite_at(lower, i) else {
            continue;
        };
        ctx.line_to(x_for_index(&v.scale, i as f64), y_for(val));
    }
    ctx.close_path();
    let fill = if color.len() == 7 { format!("{color}33") } else { color.to_string() };
    ctx.set_fill_style(&fill);
    ctx.fill();
    ctx.restore();
}

fn fill_histogram(
    ctx: &mut Canvas<'_>,
    v: &FinanceView<'_>,
    values: &[Option<f64>],
    color: &str,
    y_for: &dyn Fn(f64) -> f64,
    clip_top: f64,
    clip_bot: f64,
) {
    let (start, end) = visible_span(v);
    let from = v.scale.visible_range.from;
    let to = v.scale.visible_range.to;
    let zero = y_for(0.);
    let w = ((v.scale.plot_w / (to - from).max(1.)) * 0.6).max(1.);
    ctx.save();
    ctx.begin_path();
    ctx.rect(v.scale.plot_l, clip_top, v.scale.plot_w, (clip_bot - clip_top).max(1.));
    ctx.clip();
    for i in start..=end {
        let Some(val) = finite_at(values, i) else {
            continue;
        };
        let x = x_for_index(&v.scale, i as f64);
        let y = y_for(val);
        ctx.set_fill_style(if val >= 0. { color } else { "#e57359" });
        let top = y.min(zero);
        ctx.fill_rect(x - w / 2., top, w, (y - zero).abs().max(1.));
    }
    ctx.restore();
}

/// Min/max of the visible values of `studies`. A histogram plot pulls zero
/// into the range so its bars grow from a visible baseline. `None` when
/// nothing is visible.
fn visible_value_range(v: &FinanceView<'_>, studies: &[PaintableStudy<'_>]) -> Option<StudyRange> {
    let from = v.scale.visible_range.from;
    let to = v.scale.visible_range.to;
    let start = 0i64.max(from.floor() as i64 - 1);
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for s in studies {
        for item in series_of(s, None) {
            // A hidden plot (a `visible: false` plot override) does not fit the scale.
            if item.visible == Some(false) {
                continue;
            }
            let end = (item.values.len() as i64 - 1).min(to.ceil() as i64 + 1);
            let mut any = false;
            for i in start..=end {
                let Some(val) = finite_at(item.values, i) else {
                    continue;
                };
                any = true;
                lo = lo.min(val);
                hi = hi.max(val);
            }
            if any && item.style == Some(StudySeriesStyle::Histogram) {
                if lo > 0. {
                    lo = 0.;
                }
                if hi < 0. {
                    hi = 0.;
                }
            }
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    Some(StudyRange { min: lo, max: hi })
}

/// Instances plotted inside the sub-pane of `def` (forced overlays live on
/// the price pane).
fn sub_pane_studies<'a>(v: &FinanceView<'a>, def: &Rc<StudyDefinition>) -> Vec<PaintableStudy<'a>> {
    let studies = v.studies;
    studies.pane_studies(def).into_iter().filter(|s| !s.force_overlay).map(PaintableStudy::from).collect()
}

/// The value range a sub-pane shows: the definition's fixed range, else its
/// visible values padded by 10 % (±1 around a flat line; 0–1 when nothing is
/// visible).
pub fn sub_pane_range(v: &FinanceView<'_>, def: &Rc<StudyDefinition>) -> StudyRange {
    if let Some(range) = def.range {
        return range;
    }
    let Some(fitted) = visible_value_range(v, &sub_pane_studies(v, def)) else {
        return StudyRange { min: 0., max: 1. };
    };
    let StudyRange { min: lo, max: hi } = fitted;
    if lo == hi {
        return StudyRange { min: lo - 1., max: hi + 1. };
    }
    let pad = (hi - lo) * 0.1;
    StudyRange { min: lo - pad, max: hi + pad }
}

/// Paint every study sub-pane: background, guide levels, the vertical grid
/// at `time_ticks`, the plots, level labels on the pane's axis and the
/// title. Writes each pane's value range to `v.sub_panes[i].min` / `.max`.
pub fn draw_sub_panes(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>, time_ticks: &[TimeTick]) {
    for index in 0..v.sub_panes.len() {
        let def = Rc::clone(&v.sub_panes[index].def);
        let range = sub_pane_range(v, &def);
        v.sub_panes[index].min = range.min;
        v.sub_panes[index].max = range.max;
        let (pane_top, pane_h) = (v.sub_panes[index].top, v.sub_panes[index].h);
        let v: &FinanceView<'_> = v;
        let t = &v.context.theme;
        let span = (range.max - range.min).max(1e-12);
        let y_for = |val: f64| -> f64 {
            let clamped = range.min.max(range.max.min(val));
            pane_top + ((range.max - clamped) / span) * pane_h
        };

        ctx.set_fill_style(&t.pane_background);
        ctx.fill_rect(v.scale.plot_l, pane_top, v.scale.plot_w, pane_h);

        if is_collapsed_pane(pane_h) {
            // Too short to plot legibly: keep the pane visible as a titled strip.
            draw_collapsed_pane_header(ctx, v, &def, pane_top, pane_h);
            continue;
        }

        let levels = &def.levels;
        ctx.set_stroke_style(&t.horz_grid);
        ctx.set_line_width(1.);
        for level in levels {
            let y = js_round(y_for(level.value)) + 0.5;
            ctx.begin_path();
            ctx.set_line_dash(if level.dashed { &[3., 3.] } else { &[] });
            ctx.move_to(v.scale.plot_l, y);
            ctx.line_to(v.scale.plot_l + v.scale.plot_w, y);
            ctx.stroke();
            ctx.set_line_dash(&[]);
        }
        ctx.set_stroke_style(&t.vert_grid);
        ctx.begin_path();
        for tk in time_ticks {
            let x = js_round(x_for_index(&v.scale, tk.index as f64)) + 0.5;
            if x < v.scale.plot_l || x > v.scale.plot_l + v.scale.plot_w {
                continue;
            }
            ctx.move_to(x, pane_top);
            ctx.line_to(x, pane_top + pane_h);
        }
        ctx.stroke();

        for s in sub_pane_studies(v, &def) {
            paint_study_series(ctx, v, &s, &y_for, pane_top, pane_top + pane_h);
        }

        ctx.set_fill_style(&t.scale_text);
        ctx.set_font(&format!("10px {}", v.font_family));
        ctx.set_text_align(TextAlign::Left);
        ctx.set_text_baseline(TextBaseline::Middle);
        for level in levels {
            if !level.axis_label {
                continue;
            }
            ctx.fill_text(&js_number_to_string(level.value), v.scale.plot_l + v.scale.plot_w + 6., y_for(level.value));
        }
        ctx.set_text_baseline(TextBaseline::Top);
        ctx.fill_text(def.label.as_deref().unwrap_or(&def.name), v.scale.plot_l + 6., pane_top + 4.);
    }
}

fn draw_collapsed_pane_header(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, def: &StudyDefinition, top: f64, h: f64) {
    if h < 8. {
        return;
    }
    let t = &v.context.theme;
    ctx.save();
    ctx.begin_path();
    ctx.rect(v.scale.plot_l, top, v.scale.plot_w, h);
    ctx.clip();
    ctx.set_fill_style(&t.scale_text);
    ctx.set_font(&format!("10px {}", v.font_family));
    ctx.set_text_align(TextAlign::Left);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(def.label.as_deref().unwrap_or(&def.name), v.scale.plot_l + 6., top + h / 2.);
    ctx.restore();
}

#[cfg(test)]
mod tests {
    //! The forced-overlay and sub-pane cases of the upstream
    //! `tests/pane-layout.mjs`.

    use super::*;
    use crate::canvas::Canvas;
    use crate::core::context::ChartOptions;
    use crate::engine::layout::SubPaneGeom;
    use crate::engine::paint::chrome::fixture::{context, rgb, same_rgb, Em, World};
    use crate::engine::plot_scale::price_for_y;
    use crate::studies::registry::StudyRegistry;
    use crate::studies::study_store::{StudySpec, StudyStore};
    use crate::studies::types::{StudyComputeResult, StudyPaneLevel, StudyRange};
    use crate::types::Bar;

    const RSI_COLOR: &str = "#7E57C2";
    const N: usize = 200;

    fn rsi_values() -> Vec<Option<f64>> {
        (0..N).map(|i| if i < 14 { None } else { Some(50. + 25. * (i as f64 / 9.).sin()) }).collect()
    }

    fn rsi_def() -> StudyDefinition {
        let mut def =
            StudyDefinition::new("RSI", StudyPane::Pane, |_, _, _| Ok(StudyComputeResult::Values(rsi_values())));
        def.range = Some(StudyRange { min: 0., max: 100. });
        def.levels = vec![
            StudyPaneLevel { value: 30., dashed: false, axis_label: true },
            StudyPaneLevel { value: 50., dashed: true, axis_label: false },
            StudyPaneLevel { value: 70., dashed: false, axis_label: true },
        ];
        def
    }

    fn macd_def() -> StudyDefinition {
        StudyDefinition::new("MACD", StudyPane::Pane, |_, _, _| {
            let line: Vec<Option<f64>> = (0..N).map(|i| Some(30. + 20. * (i as f64 / 11.).sin())).collect();
            let hist: Vec<Option<f64>> = (0..N).map(|i| Some(5. + 4. * (i as f64 / 7.).cos())).collect();
            Ok(StudyComputeResult::Series(vec![
                StudySeries {
                    values: line,
                    style: Some(StudySeriesStyle::Line),
                    color: Some("#2962ff".into()),
                    ..Default::default()
                },
                StudySeries {
                    values: hist,
                    style: Some(StudySeriesStyle::Histogram),
                    color: Some("#66d89e".into()),
                    ..Default::default()
                },
            ]))
        })
    }

    /// A pane definition whose values depend on its length: [1, 2, 3] at 1,
    /// [500, 900, 700] otherwise.
    fn fitted_def() -> StudyDefinition {
        StudyDefinition::new("X", StudyPane::Pane, |_, inputs, _| {
            let length = inputs.get("length").and_then(|v| v.as_f64()).unwrap_or(1.);
            let values = if length == 1. { [1., 2., 3.] } else { [500., 900., 700.] };
            Ok(StudyComputeResult::Values(values.iter().copied().map(Some).collect()))
        })
    }

    fn ema_def() -> StudyDefinition {
        StudyDefinition::new("EMA2", StudyPane::Overlay, |bars, _, _| {
            Ok(StudyComputeResult::Values(bars.iter().map(|b| Some(b.close)).collect()))
        })
    }

    /// The upstream `makeView`: 200 rising bars, a 936 × 500 plot on a
    /// 6550–7250 price scale, the studies of `defs` added by `specs`.
    fn world(defs: Vec<StudyDefinition>, specs: Vec<StudySpec>) -> World {
        let mut c = context(ChartOptions::default(), "1", 0.);
        c.bars = (0..N)
            .map(|i| {
                let i = i as f64;
                Bar {
                    time: i * 60.,
                    open: 6600. + i * 3.,
                    high: 6610. + i * 3.,
                    low: 6590. + i * 3.,
                    close: 6605. + i * 3.,
                    volume: None,
                }
            })
            .collect();
        c.theme.pane_background = "#181615".into();
        c.theme.horz_grid = "#222".into();
        c.theme.vert_grid = "#222".into();
        c.theme.scale_text = "#888".into();
        let mut world = World::new(c, 936., 500., 6550., 7250.);
        world.scale.pct_base = 0.;
        world.show(0., (N - 1) as f64);
        let registry = StudyRegistry::new(defs.into_iter().map(Rc::new).collect());
        world.studies = StudyStore::with_registry(&world.context, registry);
        for spec in specs {
            world.studies.add(&mut world.context, None, spec).expect("valid inputs").expect("a study");
        }
        world
    }

    fn spec(name: &str, color: &str, force_overlay: bool) -> StudySpec {
        StudySpec { color: Some(color.into()), force_overlay: Some(force_overlay), ..StudySpec::named(name) }
    }

    /// Every stroked point of `color` (any alpha).
    fn points(em: &Em, color: &str) -> Vec<(f64, f64)> {
        em.strokes()
            .into_iter()
            .filter(|(_, _, c)| same_rgb(*c, rgb(color)))
            .flat_map(|(path, _, _)| path.subpaths.iter().flat_map(|s| s.points.iter().copied()).collect::<Vec<_>>())
            .collect()
    }

    fn paint_overlays(world: &mut World) -> Em {
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_overlay_studies(&mut ctx, &mut world.view());
        }
        em
    }

    fn paint_panes(world: &mut World, ticks: &[TimeTick]) -> Em {
        let mut em = Em::new();
        {
            let mut ctx = Canvas::new(&mut em);
            draw_sub_panes(&mut ctx, &mut world.view(), ticks);
        }
        em
    }

    #[test]
    fn a_forced_rsi_paints_across_the_price_pane_on_its_own_scale() {
        let mut world = world(vec![rsi_def()], vec![spec("RSI", RSI_COLOR, true)]);
        let em = paint_overlays(&mut world);
        let line: Vec<(f64, f64)> = points(&em, RSI_COLOR).into_iter().filter(|p| p.0 > 0.).collect();
        assert!(line.len() >= N - 14, "the RSI line has a point per visible bar (got {})", line.len());
        let top = line.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let bottom = line.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        assert!(top >= 0. && bottom <= 500., "inside the plot: {top}..{bottom}");
        assert!(bottom - top > 500. * 0.3, "RSI 25..75 spans a visible share of the pane");
        // RSI 50 sits on the middle of its own scale.
        let v = world.view();
        let forced = PaintableStudy::from(&v.studies.list()[0]);
        assert_eq!(forced_overlay_range(&v, &forced).max, 100.);
        // The price scale itself is untouched: the crosshair still reads prices.
        assert_eq!(js_round(price_for_y(&v.scale, y_for_price(&v.scale, 6900.))), 6900.);
    }

    #[test]
    fn the_pre_fix_mapping_would_have_been_off_screen() {
        let mut world = world(Vec::new(), Vec::new());
        let v = world.view();
        assert!(y_for_price(&v.scale, 75.) > 500. * 10., "RSI values on the price scale are far below the pane");
    }

    #[test]
    fn forced_overlays_draw_their_guide_levels_on_the_price_pane() {
        let mut world = world(vec![rsi_def()], vec![spec("RSI", RSI_COLOR, true)]);
        let em = paint_overlays(&mut world);
        let mut level_ys: Vec<f64> = points(&em, RSI_COLOR).into_iter().filter(|p| p.0 == 0.).map(|p| p.1).collect();
        level_ys.dedup();
        assert!(level_ys.len() >= 3, "30/50/70 guide lines");
        assert!(level_ys.iter().all(|y| *y > 0. && *y < 500.));
        let levels = em.strokes().into_iter().filter(|(_, _, c)| same_rgb(*c, rgb(RSI_COLOR)) && c.a < 0.5).count();
        assert_eq!(levels, 3, "the guides are translucent");
    }

    #[test]
    fn a_forced_overlay_without_a_fixed_range_fits_its_own_values_with_zero_for_histograms() {
        let mut world = world(vec![macd_def()], vec![spec("MACD", "#2962ff", true)]);
        {
            let v = world.view();
            let range = forced_overlay_range(&v, &PaintableStudy::from(&v.studies.list()[0]));
            assert_eq!(range.min, 0., "histogram pulls zero into the range");
            assert!(range.max > 49. && range.max <= 50.);
        }
        let em = paint_overlays(&mut world);
        let line = points(&em, "#2962ff");
        assert!(line.len() > 100);
        assert!(line.iter().all(|p| p.1 >= 0. && p.1 <= 500.));
        let rects = em.rects();
        assert!(rects.len() > 100, "histogram bars paint");
        assert!(rects.iter().all(|(r, _, _)| r.y >= 0. && r.y + r.h <= 500. + 1.));
    }

    #[test]
    fn native_overlays_still_use_the_price_scale() {
        let mut world = world(vec![ema_def()], vec![spec("EMA2", "#f5a623", false)]);
        let em = paint_overlays(&mut world);
        let first = points(&em, "#f5a623")[0];
        assert_eq!(first.1, y_for_price(&world.scale, world.context.bars[0].close));
    }

    #[test]
    fn a_forced_overlay_never_also_paints_in_a_sub_pane_of_the_same_definition() {
        let mut world = world(vec![rsi_def()], vec![spec("RSI", "#111111", false), spec("RSI", RSI_COLOR, true)]);
        let def = Rc::clone(&world.studies.list()[0].def);
        world.sub_panes = vec![SubPaneGeom { def, top: 400., h: 120., min: 0., max: 1. }];
        let em = paint_panes(&mut world, &[]);
        assert!(!points(&em, "#111111").is_empty(), "pane instance paints");
        assert!(points(&em, RSI_COLOR).is_empty(), "forced instance stays out of the pane");
        assert_eq!((world.sub_panes[0].min, world.sub_panes[0].max), (0., 100.), "the pane's range is written back");

        let mut fitted = world_with_fitted();
        let v = fitted.view();
        let def = Rc::clone(&v.studies.list()[0].def);
        let range = sub_pane_range(&v, &def);
        assert!(range.max < 10., "pane range ignores the forced overlay (max {})", range.max);
    }

    fn world_with_fitted() -> World {
        let a = StudySpec { length: Some(1.), ..spec("X", "#aaaaaa", false) };
        let b = StudySpec { length: Some(2.), ..spec("X", "#bbbbbb", true) };
        world(vec![fitted_def()], vec![a, b])
    }

    #[test]
    fn collapsed_panes_paint_a_header_strip_only() {
        let mut world = world(vec![rsi_def()], vec![spec("RSI", RSI_COLOR, false)]);
        let def = Rc::clone(&world.studies.list()[0].def);
        world.sub_panes = vec![SubPaneGeom { def, top: 400., h: 14., min: 0., max: 1. }];
        assert!(is_collapsed_pane(14.));
        let em = paint_panes(&mut world, &[TimeTick { index: 10, time: 600. }]);
        assert!(em.strokes().is_empty(), "no values or grid in a collapsed strip");
        let texts = em.texts();
        assert_eq!(texts.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), vec!["RSI"]);
        // Baseline middle at 407: the recorded alphabetic baseline sits 0.3 em lower.
        assert_eq!(texts[0].2, 407. + 3., "title centred in the strip");
    }

    #[test]
    fn a_sub_pane_paints_its_levels_grid_plots_labels_and_title() {
        let mut world = world(vec![rsi_def()], vec![spec("RSI", RSI_COLOR, false)]);
        let def = Rc::clone(&world.studies.list()[0].def);
        world.sub_panes = vec![SubPaneGeom { def, top: 400., h: 120., min: 0., max: 1. }];
        let em = paint_panes(&mut world, &[TimeTick { index: 10, time: 600. }]);
        let texts: Vec<String> = em.texts().into_iter().map(|t| t.0).collect();
        assert_eq!(texts, vec!["30", "70", "RSI"], "axis labels for the levels that ask for one, then the title");
        let dashed = em.strokes().into_iter().filter(|(_, stroke, _)| stroke.dash == vec![3., 3.]).count();
        assert_eq!(dashed, 1, "the 50 midline is dashed");
        let grid = em.strokes().into_iter().find(|(path, _, _)| {
            path.subpaths.iter().any(|s| s.points[0] == (js_round(x_for_index(&world.scale, 10.)) + 0.5, 400.))
        });
        assert!(grid.is_some(), "a grid line at the time tick");
        assert!(!points(&em, RSI_COLOR).is_empty(), "the study line");
    }
}
