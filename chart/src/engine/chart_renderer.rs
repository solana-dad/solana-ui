//! Port of raze-charts `src/engine/ChartRenderer.ts`.
//!
//! Finance renderer: plot layout, the layered scene paint, the default, reset
//! and fit views. Draw code lives in `paint::*`; interaction in
//! `engine::gestures`; paint order and layer split in `engine::scene`. The
//! renderer's state is the [`Renderer`] struct, its frame and views are
//! methods of [`crate::chart::Chart`], which owns the stores the TypeScript
//! renderer was handed.
//!
//! Not ported: the canvas layers and their invalidation (`ChartEngine`,
//! `mainStateKey`): the host repaints the whole chart in one frame.
//! Screenshots (`snapshot`, `takeScreenshot`) are the host's.

use std::rc::Rc;

use crate::core::context::{IndexRange, DEFAULT_BAR_SPACING};
use crate::engine::interaction::types::PointerType;
use crate::engine::layout::{SubPaneGeom, VolumePane, MAX_BAR_SPACING, PRICE_AXIS_W_DEFAULT};
use crate::engine::paint::view::{
    Crosshair, DraftShape, MarkHit, ShapeHit, TimescaleMarkHit, TradingHit, TradingHitKind,
};
use crate::engine::paint::legend::LegendModel;
use crate::engine::time_axis::TimeAxisTick;
use crate::engine::series_transform::SeriesTransformCache;
use crate::types::{Mark, TimescaleMark};
use crate::util::format::js_round;

/// Right-edge padding, in bars, of the default, reset and fit views.
pub fn default_right_pad_bars(visible_bars: f64) -> f64 {
    js_round(visible_bars * 0.06).clamp(1., 8.)
}

/// Bars the default view shows so that, together with its right padding, it
/// spans `plot_width` at `spacing` CSS px per bar. `None` while the width is
/// unknown.
pub fn default_visible_bars_for(plot_width: f64, spacing: f64) -> Option<f64> {
    if !(plot_width > 0.) || !(spacing > 0.) {
        return None;
    }
    let span = plot_width / spacing;
    Some(js_round(span + 1. - default_right_pad_bars(span)).max(2.))
}

/// [`default_visible_bars_for`] at [`DEFAULT_BAR_SPACING`].
pub fn default_visible_bars_at(plot_width: f64) -> Option<f64> {
    default_visible_bars_for(plot_width, DEFAULT_BAR_SPACING)
}

/// The default and reset view over `n` bars: the latest `count` bars plus the right padding.
pub fn default_view_range(n: f64, count: f64) -> IndexRange {
    IndexRange { from: n - count, to: n - 1. + default_right_pad_bars(count) }
}

/// Every loaded bar in view: the first candle fully inside the left edge and
/// the latest one followed by the right padding. Few bars never spread wider
/// than MAX_BAR_SPACING; the view then stays anchored to the latest bar.
pub fn fit_all_range(n: f64, plot_width: f64) -> IndexRange {
    let to = n - 1. + default_right_pad_bars(n);
    let from = if plot_width > 0. { (-0.5f64).min(to - plot_width / MAX_BAR_SPACING) } else { -0.5 };
    IndexRange { from, to }
}

/// The renderer's state: what the TypeScript ChartRenderer kept in fields,
/// read by the painters (through the view) and the interaction layer.
pub struct Renderer {
    pub css_width: f64,
    pub css_height: f64,
    pub dpr: f64,
    pub plot_l: f64,
    pub plot_t: f64,
    pub plot_w: f64,
    pub plot_h: f64,
    pub sub_panes: Vec<SubPaneGeom>,
    pub volume_pane: Option<VolumePane>,
    pub price_axis_w: f64,
    pub price_min: f64,
    pub price_max: f64,
    pub crosshair: Crosshair,
    pub hover_shape_id: Option<String>,
    pub hover_trading_line_id: Option<String>,
    pub hover_trading_hit: Option<TradingHitKind>,
    pub hover_mark: Option<Mark>,
    pub hover_timescale_mark: Option<TimescaleMark>,
    pub last_pointer_type: PointerType,
    pub draft: Option<DraftShape>,
    pub mark_screen: Vec<MarkHit>,
    pub shape_screen: Vec<ShapeHit>,
    pub trading_screen: Vec<TradingHit>,
    pub timescale_mark_screen: Vec<TimescaleMarkHit>,

    pub(crate) pct_base: f64,
    /// Log scale requested but the visible data reaches <= 0.
    pub(crate) log_fallback: bool,
    pub(crate) series: SeriesTransformCache,
    pub(crate) price_ticks: Vec<f64>,
    pub(crate) time_ticks: Rc<[TimeAxisTick]>,
    /// The legend painted last frame, for the host's buttons over its rows.
    pub legend: Option<LegendModel>,
    /// Price-axis width measured on a frame that painted bars; `None` before
    /// the first one. The default view must not read `price_axis_w` until
    /// bars painted (see `default_plot_width()`).
    pub(crate) data_axis_w: Option<f64>,
    /// The default view fell back to DEFAULT_VISIBLE_BARS because the plot had no width yet.
    pub(crate) default_view_fallback: bool,
}

impl Default for Renderer {
    fn default() -> Renderer {
        Renderer {
            css_width: 0.,
            css_height: 0.,
            dpr: 1.,
            plot_l: 0.,
            plot_t: 0.,
            plot_w: 0.,
            plot_h: 0.,
            sub_panes: Vec::new(),
            volume_pane: None,
            price_axis_w: PRICE_AXIS_W_DEFAULT,
            price_min: 0.,
            price_max: 1.,
            crosshair: Crosshair::default(),
            hover_shape_id: None,
            hover_trading_line_id: None,
            hover_trading_hit: None,
            hover_mark: None,
            hover_timescale_mark: None,
            last_pointer_type: PointerType::default(),
            draft: None,
            mark_screen: Vec::new(),
            shape_screen: Vec::new(),
            trading_screen: Vec::new(),
            timescale_mark_screen: Vec::new(),
            pct_base: 1.,
            log_fallback: false,
            series: SeriesTransformCache::new(),
            price_ticks: Vec::new(),
            time_ticks: Rc::from(Vec::new()),
            legend: None,
            data_axis_w: None,
            default_view_fallback: false,
        }
    }
}

impl Renderer {
    pub fn new() -> Renderer {
        Renderer::default()
    }

    /// The price ticks of the last frame.
    pub fn price_ticks(&self) -> &[f64] {
        &self.price_ticks
    }

    /// The time ticks of the last frame.
    pub fn time_ticks(&self) -> &[TimeAxisTick] {
        &self.time_ticks
    }

    /// Drop the transformed series: a data event changed the bars in place.
    pub fn invalidate_series(&mut self) {
        self.series.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_view_keeps_six_px_a_bar_and_a_right_pad() {
        let count = default_visible_bars_at(600.).unwrap();
        let pad = default_right_pad_bars(count);
        assert!(((count - 1. + pad) * DEFAULT_BAR_SPACING - 600.).abs() <= DEFAULT_BAR_SPACING);
        let r = default_view_range(500., count);
        assert_eq!(r.to, 499. + pad);
        assert_eq!(default_visible_bars_for(0., 6.), None);
    }

    #[test]
    fn fit_all_never_spreads_past_the_widest_spacing() {
        let r = fit_all_range(3., 640.);
        assert!(640. / (r.to - r.from) <= MAX_BAR_SPACING + 1e-9);
        assert_eq!(fit_all_range(1000., 640.).from, -0.5);
    }
}
