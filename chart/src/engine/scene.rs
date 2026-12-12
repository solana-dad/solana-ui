//! Port of raze-charts `src/engine/scene.ts`.
//!
//! Finance scene: named marks in a frozen paint order, split across the two
//! layers the widget painted on two canvases. The host paints both in one
//! frame, main then overlay, so a layer paints exactly the pixels the
//! single-canvas frame did.

use crate::canvas::Canvas;
use crate::engine::paint::axes::{draw_price_axis, draw_time_axis};
use crate::engine::paint::axis_tags::draw_axis_tags;
use crate::engine::paint::candles::draw_price_series;
use crate::engine::paint::chrome::{draw_axis_chrome, draw_compare, draw_time_navigator, draw_timescale_marks};
use crate::engine::paint::crosshair::draw_crosshair;
use crate::engine::paint::grid::{draw_grid, draw_separators};
use crate::engine::paint::last_price::draw_last_price;
use crate::engine::paint::legend::draw_legend;
use crate::engine::paint::marks::{draw_mark_tooltip, draw_marks};
use crate::engine::paint::session::draw_session_breaks;
use crate::engine::paint::shapes::{draw_draft, draw_shapes};
use crate::engine::paint::studies::{draw_overlay_studies, draw_sub_panes};
use crate::engine::paint::trading::draw_trading;
use crate::engine::paint::view::FinanceView;
use crate::engine::paint::volume::draw_volume;
use crate::engine::paint::legend::LegendModel;
use crate::engine::plot_scale::TimeTick;
use crate::engine::time_axis::TimeAxisTick;

/// The two layers the widget painted on separate canvases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinanceLayerId {
    /// The scene: everything a gesture does not move.
    Main,
    /// Crosshair, legend values, hover, countdown, draft.
    Overlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinanceMarkKind {
    Grid,
    Volume,
    Series,
    OverlayStudies,
    Shapes,
    Draft,
    BarMarks,
    PriceAxis,
    SubPanes,
    TimeAxis,
    AxisChrome,
    LastPrice,
    Trading,
    AxisTags,
    Crosshair,
    Legend,
    MarkTooltip,
    Separators,
}

/// Marks of the main layer, in paint order. It ends with the axis-tag pass
/// so queued pills sit above both axes.
pub const MAIN_ORDER: &[FinanceMarkKind] = &[
    FinanceMarkKind::Grid,
    FinanceMarkKind::Volume,
    FinanceMarkKind::Series,
    FinanceMarkKind::OverlayStudies,
    FinanceMarkKind::Shapes,
    FinanceMarkKind::BarMarks,
    FinanceMarkKind::PriceAxis,
    FinanceMarkKind::SubPanes,
    FinanceMarkKind::TimeAxis,
    FinanceMarkKind::LastPrice,
    FinanceMarkKind::Trading,
    FinanceMarkKind::AxisTags,
    FinanceMarkKind::Separators,
];

/// Marks of the overlay layer, in paint order; it repeats the axis-tag pass
/// for the tags its own painters queue (the crosshair's).
pub const OVERLAY_ORDER: &[FinanceMarkKind] = &[
    FinanceMarkKind::Draft,
    FinanceMarkKind::AxisChrome,
    FinanceMarkKind::Crosshair,
    FinanceMarkKind::AxisTags,
    FinanceMarkKind::Legend,
    FinanceMarkKind::MarkTooltip,
];

pub fn layer_order(layer: FinanceLayerId) -> &'static [FinanceMarkKind] {
    match layer {
        FinanceLayerId::Main => MAIN_ORDER,
        FinanceLayerId::Overlay => OVERLAY_ORDER,
    }
}

/// The layer a mark paints on (the axis-tag pass runs on both).
pub fn finance_mark_layer(kind: FinanceMarkKind) -> FinanceLayerId {
    if MAIN_ORDER.contains(&kind) {
        FinanceLayerId::Main
    } else {
        FinanceLayerId::Overlay
    }
}

pub fn paint_finance_mark(
    kind: FinanceMarkKind,
    ctx: &mut Canvas<'_>,
    v: &mut FinanceView<'_>,
    price_ticks: &[f64],
    time_ticks: &[TimeAxisTick],
) -> Option<LegendModel> {
    match kind {
        FinanceMarkKind::Grid => {
            draw_grid(ctx, v, price_ticks, time_ticks);
            draw_session_breaks(ctx, v);
        }
        FinanceMarkKind::Volume => draw_volume(ctx, v),
        FinanceMarkKind::Series => {
            draw_price_series(ctx, v);
            draw_compare(ctx, v);
        }
        FinanceMarkKind::OverlayStudies => draw_overlay_studies(ctx, v),
        FinanceMarkKind::Shapes => draw_shapes(ctx, v),
        // The overlay paints above the axes; draw_draft() clips the ghost (and
        // its handles) to the main plot itself, like every drawing, so no part
        // of it paints over the axis labels.
        FinanceMarkKind::Draft => draw_draft(ctx, v),
        FinanceMarkKind::BarMarks => draw_marks(ctx, v),
        FinanceMarkKind::PriceAxis => draw_price_axis(ctx, v, price_ticks),
        FinanceMarkKind::SubPanes => {
            let ticks: Vec<TimeTick> = time_ticks.iter().map(|t| TimeTick { index: t.index, time: t.time }).collect();
            draw_sub_panes(ctx, v, &ticks);
        }
        FinanceMarkKind::TimeAxis => {
            draw_time_axis(ctx, v, time_ticks);
            draw_timescale_marks(ctx, v);
            draw_time_navigator(ctx, v);
        }
        FinanceMarkKind::AxisChrome => draw_axis_chrome(ctx, v),
        FinanceMarkKind::LastPrice => draw_last_price(ctx, v),
        FinanceMarkKind::Trading => draw_trading(ctx, v),
        FinanceMarkKind::AxisTags => draw_axis_tags(ctx, v),
        FinanceMarkKind::Crosshair => draw_crosshair(ctx, v),
        FinanceMarkKind::Legend => return draw_legend(ctx, v),
        FinanceMarkKind::MarkTooltip => draw_mark_tooltip(ctx, v),
        FinanceMarkKind::Separators => draw_separators(ctx, v),
    }
    None
}

/// Paint one layer's marks; the legend's model when the layer painted one.
pub fn paint_finance_layer(
    layer: FinanceLayerId,
    ctx: &mut Canvas<'_>,
    v: &mut FinanceView<'_>,
    price_ticks: &[f64],
    time_ticks: &[TimeAxisTick],
) -> Option<LegendModel> {
    let mut legend = None;
    for &kind in layer_order(layer) {
        if let Some(model) = paint_finance_mark(kind, ctx, v, price_ticks, time_ticks) {
            legend = Some(model);
        }
    }
    legend
}

/// Paint the whole scene: the main layer, then the overlay with its own
/// axis-tag queue. The overlay may read the hit lists the main pass filled
/// but never adds to them (the draft ghost is not a drawing): its shape hits
/// go to a scratch list.
///
/// Returns the legend's model, for the host's buttons over its rows.
pub fn paint_finance_scene(
    ctx: &mut Canvas<'_>,
    v: &mut FinanceView<'_>,
    price_ticks: &[f64],
    time_ticks: &[TimeAxisTick],
) -> Option<LegendModel> {
    paint_finance_layer(FinanceLayerId::Main, ctx, v, price_ticks, time_ticks);
    v.axis_tags.clear();
    let kept = std::mem::take(v.shape_screen);
    let legend = paint_finance_layer(FinanceLayerId::Overlay, ctx, v, price_ticks, time_ticks);
    *v.shape_screen = kept;
    legend
}
