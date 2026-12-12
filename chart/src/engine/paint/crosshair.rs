//! Port of raze-charts `src/engine/paint/crosshair.ts`.
//!
//! The crosshair: the dashed lines, the value pill on the price axis (a
//! price in the main pane, a volume in the volume pane, a study value in a
//! sub-pane) and the time pill on the time axis.

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::data::time_index::TimeIndex;
use crate::engine::layout::TIME_AXIS_H;
use crate::engine::paint::axes::format_crosshair_time_label;
use crate::engine::paint::primitives::{draw_axis_tag, neutral_pill, round_rect, time_axis_top_of};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::{format_axis_price, index_for_x, price_for_y, x_for_index, y_for_price};
use crate::types::VolumeMode;
use crate::util::format::{format_compact, js_round, js_to_fixed};
use crate::util::intl::{format_number, NumberFormatOptions};
use crate::util::resolution::resolution_to_ms;

/// Where the crosshair is: `y` is `None` when only the vertical (time) line applies.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CrosshairPoint {
    x: f64,
    y: Option<f64>,
}

/// The pane band a y coordinate falls in, with its value readout.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Band {
    Main,
    Volume {
        top: f64,
        h: f64,
    },
    /// A study sub-pane: `pane` indexes `v.sub_panes`.
    Sub {
        top: f64,
        h: f64,
        pane: usize,
    },
}

/// The local pointer crosshair, or the one mirrored from another layout pane.
///
/// A synced crosshair always keeps its vertical line and time label (time is
/// shared by every pane). Its horizontal line and price label only make sense
/// on the same instrument: they show when the source pane's symbol matches
/// (or, for a relay that does not say, when the price is in range).
fn crosshair_point(v: &FinanceView<'_>) -> Option<CrosshairPoint> {
    if v.crosshair.active {
        return Some(CrosshairPoint { x: v.crosshair.x, y: Some(v.crosshair.y) });
    }
    let synced = v.context.synced_crosshair.as_ref().filter(|synced| synced.active)?;
    let bars = &v.context.bars;
    if bars.is_empty() {
        return None;
    }
    let index = TimeIndex::new(bars, resolution_to_ms(&v.context.resolution)).index_at(synced.unix_time * 1000.)?;
    let s = &v.scale;
    let mut y = None;
    if synced.symbol.as_deref().is_none_or(|symbol| symbol == v.context.symbol) {
        let py = y_for_price(s, synced.price);
        if py >= s.plot_t && py <= s.plot_t + s.plot_h {
            y = Some(py);
        }
    }
    Some(CrosshairPoint { x: x_for_index(s, index), y })
}

fn band_at(v: &FinanceView<'_>, y: f64) -> Option<Band> {
    let s = &v.scale;
    if y >= s.plot_t && y <= s.plot_t + s.plot_h {
        return Some(Band::Main);
    }
    if let Some(volume) = v.volume_pane {
        if v.context.volume_mode == VolumeMode::Pane && y >= volume.top && y <= volume.top + volume.h {
            return Some(Band::Volume { top: volume.top, h: volume.h });
        }
    }
    let pane = v.sub_panes.iter().position(|p| y >= p.top && y <= p.top + p.h)?;
    let p = &v.sub_panes[pane];
    Some(Band::Sub { top: p.top, h: p.h, pane })
}

/// The value at `y` in sub-pane `pane`, as its study formats it.
fn sub_pane_value(v: &FinanceView<'_>, pane: usize, py: f64) -> String {
    let pane = &v.sub_panes[pane];
    let val = pane.max - ((py - pane.top) / pane.h.max(1.)) * (pane.max - pane.min);
    match &pane.def.format_value {
        Some(format) => format(val),
        None if val.abs() >= 1000. => format_compact(val),
        None => js_to_fixed(val, 1),
    }
}

/// Volume at `y` in the dedicated volume pane, on the scale the volume
/// painter uses (the tallest visible bar fills the pane). `None` without volume.
fn volume_at(v: &FinanceView<'_>, y: f64, top: f64, h: f64) -> Option<f64> {
    let bars = &v.context.bars;
    let range = v.scale.visible_range;
    let start = (range.from.floor() - 1.).max(0.);
    let end = (bars.len() as f64 - 1.).min(range.to.ceil() + 1.);
    let mut max_vol: f64 = 0.;
    let mut i = start;
    while i <= end {
        let vol = bars.get(i as usize).and_then(|b| b.volume).unwrap_or(0.);
        if vol > max_vol {
            max_vol = vol;
        }
        i += 1.;
    }
    if max_vol <= 0. || h.is_nan() || h <= 0. {
        return None;
    }
    Some((((top + h - y) / h) * max_vol).max(0.))
}

/// "35.1K" from a thousand up; plain digits below (decimals only for fractional volumes).
pub fn format_volume_label(value: f64) -> String {
    let abs = value.abs();
    if abs >= 1000. {
        return format_compact(value);
    }
    let digits = if abs >= 100. {
        0
    } else if abs >= 1. {
        2
    } else {
        4
    };
    format_number(
        value,
        NumberFormatOptions { maximum_fraction_digits: Some(digits), ..NumberFormatOptions::default() },
    )
}

pub fn draw_crosshair(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    let Some(point) = crosshair_point(v) else {
        return;
    };
    let t = &v.context.theme;
    let s = &v.scale;
    let x = point.x;
    let content_bottom = time_axis_top_of(v);
    if !(x >= s.plot_l && x <= s.plot_l + s.plot_w) {
        return;
    }
    // The local pointer over the time axis (or above the plot) shows nothing.
    if let Some(py) = point.y {
        if v.crosshair.active && (py < s.plot_t || py > content_bottom) {
            return;
        }
    }

    let band = point.y.and_then(|py| band_at(v, py));
    let y = point.y.unwrap_or(0.);
    ctx.save();
    ctx.set_stroke_style(&t.crosshair);
    ctx.set_line_width(1.);
    ctx.set_line_dash(&[4., 4.]);
    ctx.begin_path();
    ctx.move_to(js_round(x) + 0.5, s.plot_t);
    ctx.line_to(js_round(x) + 0.5, content_bottom);
    if band.is_some() {
        ctx.move_to(s.plot_l, js_round(y) + 0.5);
        ctx.line_to(s.plot_l + s.plot_w, js_round(y) + 0.5);
    }
    ctx.stroke();
    ctx.set_line_dash(&[]);
    ctx.restore();

    let pill = neutral_pill(v);
    if let Some(band) = band.filter(|_| t.show_price_scale_crosshair_label) {
        match band {
            Band::Main => {
                let pricescale = v.context.symbol_info.as_ref().map_or(100., |info| info.pricescale);
                let label = format_axis_price(s, price_for_y(s, y), pricescale);
                draw_axis_tag(ctx, v, y, &label, pill.bg, pill.fg, false, None, None);
            }
            Band::Volume { top, h } => {
                if let Some(volume) = volume_at(v, y, top, h) {
                    let label = format_volume_label(volume);
                    draw_axis_tag(ctx, v, y, &label, pill.bg, pill.fg, false, Some(top), Some(top + h));
                }
            }
            Band::Sub { top, h, pane } => {
                let label = sub_pane_value(v, pane, y);
                draw_axis_tag(ctx, v, y, &label, pill.bg, pill.fg, false, Some(top), Some(top + h));
            }
        }
    }
    if t.show_time_scale_crosshair_label {
        draw_time_label(ctx, v, x, pill.bg, pill.fg);
    }
}

/// Time pill under the crosshair: the snapped bar's time in the display zone.
/// In the whitespace before the first or after the last bar it shows the
/// time that bar slot would have, like the axis the user is pointing at.
fn draw_time_label(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, x: f64, bg: &str, fg: &str) {
    let bars = &v.context.bars;
    if bars.is_empty() {
        return;
    }
    let s = &v.scale;
    let idx = js_round(index_for_x(s, x));
    let time = if idx >= 0. && (idx as usize) < bars.len() {
        Some(bars[idx as usize].time)
    } else {
        TimeIndex::new(bars, resolution_to_ms(&v.context.resolution)).time_at(idx)
    };
    let Some(time) = time else {
        return;
    };
    let label = format_crosshair_time_label(v.context, time);
    if label.is_empty() {
        return;
    }
    ctx.set_font(&format!("11px {}", v.font_family));
    let w = ctx.measure_text(&label).width + 14.;
    let tx = s.plot_l.max((s.plot_l + s.plot_w - w).min(x - w / 2.));
    let axis_top = time_axis_top_of(v);
    ctx.set_fill_style(bg);
    round_rect(ctx, tx, axis_top + 2., w, TIME_AXIS_H - 4., 3.);
    ctx.fill();
    ctx.set_fill_style(fg);
    ctx.set_text_align(TextAlign::Center);
    ctx.set_text_baseline(TextBaseline::Middle);
    ctx.fill_text(&label, tx + w / 2., axis_top + TIME_AXIS_H / 2. + 0.5);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{Op, Recording};
    use crate::core::context::SyncedCrosshair;
    use crate::engine::layout::VolumePane;
    use crate::engine::paint::axes::testing::{context, fixture, record, series, utc, Fixture, ViewOptions, MIN};
    use crate::engine::paint::view::Crosshair;

    const CHAR_W: f64 = 6.2;

    /// The tests' `xOf`: the x of bar `index` (plot_l 0, bar centres at +0.5).
    fn x_of(fx: &Fixture, index: f64) -> f64 {
        let r = fx.context.visible_range;
        (index - r.from + 0.5) * (fx.scale.plot_w / (r.to - r.from))
    }

    struct Lines {
        vertical: Vec<(f64, f64, f64, f64)>,
        horizontal: Vec<(f64, f64, f64, f64)>,
    }

    /// Vertical and horizontal dashed crosshair segments painted by draw_crosshair.
    fn crosshair_lines(rec: &Recording) -> Lines {
        let mut lines = Vec::new();
        for op in &rec.ops {
            if let Op::StrokePath { path, .. } = op {
                for sub in &path.subpaths {
                    if let [(x0, y0), (x1, y1)] = sub.points[..] {
                        lines.push((x0, y0, x1, y1));
                    }
                }
            }
        }
        Lines {
            vertical: lines.iter().copied().filter(|l| l.0 == l.2).collect(),
            horizontal: lines.iter().copied().filter(|l| l.1 == l.3).collect(),
        }
    }

    fn draw(fx: &mut Fixture) -> Recording {
        record(CHAR_W, 1., |ctx| draw_crosshair(ctx, &mut fx.view()))
    }

    // time-axis.mjs: "Layout sync: the vertical line and time label always
    // follow the source time; the horizontal line only when the symbol matches
    // (or an unnamed price is in range)".
    #[test]
    fn a_synced_crosshair_keeps_its_time_and_maybe_its_price() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 15, 4, 0), MIN, false);
        let target = bars[120].time;
        let cases: [(&str, Option<&str>, f64, bool); 5] = [
            ("another symbol far out of range", Some("BTC"), 60_000., false),
            ("another symbol whose price happens to be in range", Some("BTC"), 120., false),
            ("the same symbol", Some("ETH"), 120., true),
            ("an unnamed source in range", None, 120., true),
            ("an unnamed source out of range", None, 60_000., false),
        ];
        for (name, symbol, price, horizontal) in cases {
            let mut c = context(bars.clone(), "1", Some("America/New_York"));
            c.symbol = "ETH".into();
            c.synced_crosshair = Some(SyncedCrosshair {
                unix_time: target / 1000.,
                price,
                active: true,
                symbol: symbol.map(str::to_string),
            });
            let mut fx = fixture(c, ViewOptions::default());
            let rec = draw(&mut fx);
            let lines = crosshair_lines(&rec);
            assert_eq!(lines.vertical.len(), 1, "{name}: the vertical line is drawn");
            assert!(
                (lines.vertical[0].0 - (js_round(x_of(&fx, 120.)) + 0.5)).abs() < 1e-9,
                "{name}: at the source time"
            );
            assert_eq!(lines.horizontal.len(), usize::from(horizontal), "{name}: horizontal line shown: {horizontal}");
            assert!(
                rec.texts().contains(&"14 Jan '24 21:00"),
                "{name}: the time label is drawn in the display zone ({:?})",
                rec.texts()
            );
        }
        // A time outside the visible range draws nothing.
        let mut c = context(bars.clone(), "1", None);
        c.symbol = "ETH".into();
        c.synced_crosshair = Some(SyncedCrosshair {
            unix_time: bars[200].time / 1000.,
            price: 100.,
            active: true,
            symbol: Some("BTC".into()),
        });
        let mut fx = fixture(c, ViewOptions { from: 0., to: Some(100.), ..ViewOptions::default() });
        assert!(draw(&mut fx).ops.is_empty(), "a synced time off screen draws nothing");
    }

    // time-axis.mjs: "The dedicated volume pane gets a horizontal line and a compact volume label".
    // (3.14159 is the upstream case, not π.)
    #[test]
    #[allow(clippy::approx_constant)]
    fn the_volume_pane_reads_volume() {
        let mut bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 15, 2, 0), MIN, false);
        for (i, b) in bars.iter_mut().enumerate() {
            b.volume = Some(if i == 40 { 70_200. } else { 1_000. + i as f64 });
        }
        let mut c = context(bars.clone(), "1", None);
        c.volume_mode = VolumeMode::Pane;
        let mut fx =
            fixture(c, ViewOptions { volume_pane: Some(VolumePane { top: 410., h: 100. }), ..ViewOptions::default() });
        fx.crosshair = Crosshair { x: x_of(&fx, 30.), y: 460., active: true };
        let rec = draw(&mut fx);
        let lines = crosshair_lines(&rec);
        assert_eq!(lines.horizontal.len(), 1, "a horizontal line crosses the volume pane");
        assert_eq!(lines.horizontal[0].1, 460.5);
        assert!(rec.texts().contains(&"35.1K"), "the axis shows the volume at the pointer ({:?})", rec.texts());
        assert_eq!(format_volume_label(812.4), "812");
        assert_eq!(format_volume_label(3.14159), "3.14");
        assert_eq!(format_volume_label(0.012345), "0.0123");
        assert_eq!(format_volume_label(1_250_000.), "1.25M");
        // Overlay volume keeps the main-pane price readout.
        let mut fx = fixture(context(bars, "1", None), ViewOptions::default());
        fx.crosshair = Crosshair { x: x_of(&fx, 30.), y: 380., active: true };
        let rec = draw(&mut fx);
        assert!(
            !rec.texts().iter().any(|t| t.ends_with('K')),
            "overlay volume shows the price, not a volume ({:?})",
            rec.texts()
        );
    }

    // time-axis.mjs: "In the whitespace after the last bar the time label shows that future bar slot".
    #[test]
    fn the_whitespace_shows_the_future_slot() {
        let bars = series(utc(2024, 0, 15, 14, 0), utc(2024, 0, 15, 15, 0), MIN, false);
        let n = bars.len() as f64;
        let mut fx = fixture(
            context(bars, "1", Some("America/New_York")),
            ViewOptions { to: Some(n + 20.), ..ViewOptions::default() },
        );
        fx.crosshair = Crosshair { x: x_of(&fx, n + 4.), y: 100., active: true };
        let rec = draw(&mut fx);
        assert!(rec.texts().contains(&"15 Jan '24 10:04"), "future slot label ({:?})", rec.texts());
    }

    #[test]
    fn the_pointer_over_the_time_axis_shows_nothing() {
        let bars = series(utc(2024, 0, 15, 14, 0), utc(2024, 0, 15, 15, 0), MIN, false);
        let mut fx = fixture(context(bars, "1", None), ViewOptions::default());
        fx.crosshair = Crosshair { x: 100., y: 410., active: true };
        assert!(draw(&mut fx).ops.is_empty());
        // Labels follow the theme switches.
        fx.crosshair = Crosshair { x: 100., y: 100., active: true };
        fx.context.theme.show_price_scale_crosshair_label = false;
        fx.context.theme.show_time_scale_crosshair_label = false;
        let rec = draw(&mut fx);
        assert!(rec.texts().is_empty() && crosshair_lines(&rec).horizontal.len() == 1);
    }
}
