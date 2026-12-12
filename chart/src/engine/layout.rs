//! Port of raze-charts `src/engine/layout.ts`.
//!
//! Plot layout constants and pane geometry. Numbers are part of the frozen
//! widget look — do not change them without updating visual goldens.
//!
//! Vertical budget, top to bottom: main price plot, optional volume pane,
//! study sub-panes (each preceded by SUB_PANE_GAP), then the TIME_AXIS_H time
//! axis. Stacked panes get their preferred height while the main plot keeps at
//! least main_plot_floor(); past that they shrink proportionally down to
//! SUB_PANE_MIN_H, and past that they collapse to equal header strips. No pane
//! ever runs past the time axis.

use std::rc::Rc;

use crate::studies::types::StudyDefinition;
use crate::types::VolumeMode;

pub const PRICE_AXIS_W_DEFAULT: f64 = 64.;
pub const PRICE_AXIS_W_MIN: f64 = 56.;
pub const PRICE_AXIS_W_MAX: f64 = 128.;
pub const TIME_AXIS_H: f64 = 22.;
pub const MIN_BAR_SPACING: f64 = 1.5;
pub const MAX_BAR_SPACING: f64 = 64.;
/// Bottom 16% of the main plot reserved for volume bars.
pub const VOLUME_FRACTION: f64 = 0.16;
/// Of full canvas height per study sub-pane (RSI, custom panes).
pub const SUB_PANE_FRACTION: f64 = 0.22;
/// Preferred cap for all sub-panes together (the hard floor is MAIN_PLOT_MIN_*).
pub const SUB_PANES_MAX_FRACTION: f64 = 0.45;
pub const SUB_PANE_GAP: f64 = 3.;
/// Cap so few-bar charts don't render giant blocks.
pub const CANDLE_MAX_WIDTH: f64 = 18.;
/// Preferred minimum of a study sub-pane when the chart has room for it.
pub const SUB_PANE_PREFERRED_MIN_H: f64 = 48.;
/// Preferred minimum of the dedicated volume pane (`volume_mode: pane`).
pub const VOLUME_PANE_PREFERRED_MIN_H: f64 = 36.;
/// Smallest pane that still plots values; below it panes collapse to header strips.
pub const SUB_PANE_MIN_H: f64 = 24.;
/// The main plot always keeps at least this many CSS px of the content height...
pub const MAIN_PLOT_MIN_PX: f64 = 120.;
/// ...and at least this fraction of it (content height = canvas height − time axis).
pub const MAIN_PLOT_MIN_FRACTION: f64 = 0.4;

/// A study sub-pane's place, and the value range it shows.
#[derive(Clone)]
pub struct SubPaneGeom {
    pub def: Rc<StudyDefinition>,
    pub top: f64,
    pub h: f64,
    pub min: f64,
    pub max: f64,
}

impl std::fmt::Debug for SubPaneGeom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubPaneGeom")
            .field("top", &self.top)
            .field("h", &self.h)
            .field("min", &self.min)
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

/// The dedicated volume pane's place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumePane {
    pub top: f64,
    pub h: f64,
}

#[derive(Debug, Clone)]
pub struct PlotLayout {
    pub plot_l: f64,
    pub plot_t: f64,
    pub plot_w: f64,
    pub plot_h: f64,
    pub sub_panes: Vec<SubPaneGeom>,
    pub volume_pane: Option<VolumePane>,
}

/// Height the main plot is guaranteed for a canvas of `css_height`:
/// max(MAIN_PLOT_MIN_PX, MAIN_PLOT_MIN_FRACTION of the content height), never
/// more than the content height itself.
pub fn main_plot_floor(css_height: f64) -> f64 {
    let content = (css_height - TIME_AXIS_H).max(0.);
    content.min(MAIN_PLOT_MIN_PX.max((content * MAIN_PLOT_MIN_FRACTION).ceil()))
}

/// Whether a stacked pane was squeezed below SUB_PANE_MIN_H. Collapsed panes
/// paint their header only; there is no room to plot values legibly.
pub fn is_collapsed_pane(h: f64) -> bool {
    h < SUB_PANE_MIN_H
}

/// Fit preferred pane heights into `space` CSS px (gaps excluded). Heights are
/// kept when they fit, shrink in proportion (never below SUB_PANE_MIN_H) when
/// they do not, and fall back to equal header strips when even the minimum
/// does not fit. Every result is a non-negative integer and the sum never
/// exceeds `space`.
pub fn fit_pane_heights(preferred: &[f64], space: f64) -> Vec<f64> {
    let n = preferred.len();
    if n == 0 {
        return Vec::new();
    }
    let room = space.floor().max(0.);
    let total: f64 = preferred.iter().sum();
    if total <= room {
        return preferred.to_vec();
    }
    if n as f64 * SUB_PANE_MIN_H > room {
        let each = (room / n as f64).floor();
        return vec![each; n];
    }
    // Water-fill: panes whose proportional share falls under the minimum are
    // pinned to it and the rest share what remains, until the shares settle.
    let mut pinned = vec![false; n];
    loop {
        let mut free = room;
        let mut weight = 0.;
        for i in 0..n {
            if pinned[i] {
                free -= SUB_PANE_MIN_H;
            } else {
                weight += preferred[i].max(1.);
            }
        }
        let mut changed = false;
        let out: Vec<f64> = preferred
            .iter()
            .enumerate()
            .map(|(i, h)| {
                if pinned[i] {
                    return SUB_PANE_MIN_H;
                }
                let share = ((h.max(1.) * free) / weight.max(1.)).floor();
                if share < SUB_PANE_MIN_H {
                    pinned[i] = true;
                    changed = true;
                    return SUB_PANE_MIN_H;
                }
                share
            })
            .collect();
        if !changed {
            return out;
        }
    }
}

pub fn compute_plot_layout(
    css_width: f64,
    css_height: f64,
    price_axis_w: f64,
    pane_defs: &[Rc<StudyDefinition>],
    volume_mode: VolumeMode,
) -> PlotLayout {
    let n_panes = pane_defs.len();
    let pane_frac = if n_panes > 0 { SUB_PANE_FRACTION.min(SUB_PANES_MAX_FRACTION / n_panes as f64) } else { 0. };
    let pane_h = if n_panes > 0 { SUB_PANE_PREFERRED_MIN_H.max((css_height * pane_frac).floor()) } else { 0. };
    let has_volume_pane = volume_mode == VolumeMode::Pane;
    let volume_h =
        if has_volume_pane { VOLUME_PANE_PREFERRED_MIN_H.max((css_height * VOLUME_FRACTION).floor()) } else { 0. };

    // Preferred heights of every stacked pane, volume first.
    let mut preferred: Vec<f64> = Vec::new();
    if has_volume_pane {
        preferred.push(volume_h);
    }
    preferred.extend(std::iter::repeat_n(pane_h, n_panes));

    let content = (css_height - TIME_AXIS_H).max(0.);
    let gaps = preferred.len() as f64 * SUB_PANE_GAP;
    let main_floor = main_plot_floor(css_height).min((content - gaps).max(0.));
    let heights = fit_pane_heights(&preferred, content - main_floor - gaps);
    let stacked = gaps + heights.iter().sum::<f64>();

    let plot_l = 0.;
    let plot_t = 0.;
    let plot_w = (css_width - price_axis_w).max(1.);
    let plot_h = (content - stacked).max(1.);

    let mut cursor = plot_t + plot_h;
    let mut next = 0;
    let mut volume_pane = None;
    if has_volume_pane {
        let h = heights[next];
        next += 1;
        let pane = VolumePane { top: cursor + SUB_PANE_GAP, h };
        cursor = pane.top + h;
        volume_pane = Some(pane);
    }
    let sub_panes = pane_defs
        .iter()
        .map(|def| {
            let h = heights[next];
            next += 1;
            let top = cursor + SUB_PANE_GAP;
            cursor = top + h;
            SubPaneGeom { def: Rc::clone(def), top, h, min: 0., max: 1. }
        })
        .collect();
    PlotLayout { plot_l, plot_t, plot_w, plot_h, sub_panes, volume_pane }
}

pub fn time_axis_top(plot_t: f64, plot_h: f64, sub_panes: &[SubPaneGeom], volume_pane: Option<VolumePane>) -> f64 {
    if let Some(last) = sub_panes.last() {
        return last.top + last.h;
    }
    if let Some(v) = volume_pane {
        return v.top + v.h;
    }
    plot_t + plot_h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_fit_shrink_and_collapse() {
        assert_eq!(fit_pane_heights(&[48., 48.], 200.), vec![48., 48.]);
        let shrunk = fit_pane_heights(&[100., 100.], 120.);
        assert!(shrunk.iter().sum::<f64>() <= 120. && shrunk.iter().all(|h| *h >= SUB_PANE_MIN_H));
        assert_eq!(fit_pane_heights(&[100., 100., 100.], 30.), vec![10., 10., 10.]);
    }

    #[test]
    fn the_main_plot_keeps_its_floor() {
        let l = compute_plot_layout(800., 600., 64., &[], VolumeMode::Pane);
        let v = l.volume_pane.unwrap();
        assert!(l.plot_h >= main_plot_floor(600.));
        assert_eq!(v.top, l.plot_h + SUB_PANE_GAP);
        assert_eq!(time_axis_top(l.plot_t, l.plot_h, &l.sub_panes, l.volume_pane), v.top + v.h);
        assert!(v.top + v.h <= 600. - TIME_AXIS_H);
        assert_eq!(l.plot_w, 736.);
    }
}
