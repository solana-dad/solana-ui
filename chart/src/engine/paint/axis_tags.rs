//! Port of raze-charts `src/engine/paint/axisTags.ts`.
//!
//! Axis-overlay pass: paints the label pills painters queued on
//! [`FinanceView::axis_tags`] after the axes, so an axis background can never
//! hide them (the hidden horizontal-line price tag bug). Tags are de-collided
//! per axis: higher-priority tags keep their exact position and paint last,
//! lower ones slide to the nearest free slot inside their band.

use std::collections::HashMap;

use crate::canvas::{Canvas, TextAlign, TextBaseline};
use crate::engine::layout::TIME_AXIS_H;
use crate::engine::paint::primitives::{draw_axis_tag, round_rect, time_axis_top_of};
use crate::engine::paint::view::{self, AxisBand, AxisTag, FinanceView, TagAxis};

/// Height of a price-axis pill (matches `draw_axis_tag`).
pub const PRICE_TAG_HEIGHT: f64 = 16.;
/// Minimum gap between two de-collided pills, CSS px.
pub const AXIS_TAG_GAP: f64 = 1.;

/// Where the pass placed a tag: `start` is the top (price) or left (time)
/// edge, CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedAxisTag<'a> {
    pub tag: &'a AxisTag,
    pub priority: f64,
    pub start: f64,
    pub size: f64,
}

/// The tag's de-collision priority: its own when finite, else its source's
/// default ([`view::axis_tag_priority`]).
pub fn axis_tag_priority(tag: &AxisTag) -> f64 {
    match tag.priority {
        Some(p) if p.is_finite() => p,
        _ => view::axis_tag_priority(tag.source.kind),
    }
}

/// De-collide one axis. `size(tag)` is the pill extent along the axis and
/// `band(tag)` the interval it must stay inside. Returns the placements in
/// paint order (lowest priority first, so the most important pill is on top).
pub fn layout_axis_tags<'a>(
    tags: impl IntoIterator<Item = &'a AxisTag>,
    size: impl Fn(&AxisTag) -> f64,
    band: impl Fn(&AxisTag) -> AxisBand,
) -> Vec<PlacedAxisTag<'a>> {
    let mut ranked: Vec<(&AxisTag, usize, f64)> =
        tags.into_iter().enumerate().map(|(order, tag)| (tag, order, axis_tag_priority(tag))).collect();
    // Highest priority first; equal priorities keep their queue order.
    ranked.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    let mut placed: Vec<PlacedAxisTag<'a>> = Vec::with_capacity(ranked.len());
    for (tag, _, priority) in ranked {
        let extent = size(tag);
        let AxisBand { start: lo, end: hi } = band(tag);
        let clamp_start = |value: f64| lo.max((hi - extent).min(value));
        let desired = clamp_start(tag.coord - extent / 2.);
        let fits = |start: f64, placed: &[PlacedAxisTag<'_>]| {
            start >= lo - 1e-6
                && start + extent <= hi + 1e-6
                && placed
                    .iter()
                    .all(|p| start + extent + AXIS_TAG_GAP <= p.start || start >= p.start + p.size + AXIS_TAG_GAP)
        };
        let mut best = desired;
        if !fits(desired, &placed) {
            let mut best_distance = f64::INFINITY;
            for p in &placed {
                for candidate in [p.start - extent - AXIS_TAG_GAP, p.start + p.size + AXIS_TAG_GAP] {
                    let distance = (candidate - desired).abs();
                    if distance < best_distance && fits(candidate, &placed) {
                        best = candidate;
                        best_distance = distance;
                    }
                }
            }
            // No free slot: keep the exact position and let the higher-priority
            // pill paint over it rather than hiding the lower one entirely.
        }
        placed.push(PlacedAxisTag { tag, priority, start: best, size: extent });
    }
    placed.reverse();
    placed
}

/// Paint every tag queued on `v` on the price and time axes.
pub fn draw_axis_tags(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    let v: &FinanceView<'_> = v;
    draw_axis_tags_from(ctx, v, &v.axis_tags);
}

/// Paint `tags` (the TypeScript's optional `tags` argument of
/// `drawAxisTags`) on the price and time axes of `v`.
pub fn draw_axis_tags_from(ctx: &mut Canvas<'_>, v: &FinanceView<'_>, tags: &[AxisTag]) {
    if tags.is_empty() {
        return;
    }
    let price: Vec<&AxisTag> = tags.iter().filter(|tag| tag.axis == TagAxis::Price).collect();
    let time: Vec<&AxisTag> = tags.iter().filter(|tag| tag.axis == TagAxis::Time).collect();
    let s = &v.scale;
    if !price.is_empty() {
        let default_band = AxisBand { start: s.plot_t, end: s.plot_t + s.plot_h };
        for placed in layout_axis_tags(price, |_| PRICE_TAG_HEIGHT, |tag| tag.clamp.unwrap_or(default_band)) {
            let PlacedAxisTag { tag, start, .. } = placed;
            draw_axis_tag(
                ctx,
                v,
                start + PRICE_TAG_HEIGHT / 2.,
                &tag.text,
                &tag.background,
                &tag.color,
                tag.bold,
                Some(start),
                Some(start + PRICE_TAG_HEIGHT),
            );
        }
    }
    if !time.is_empty() {
        let default_band = AxisBand { start: s.plot_l, end: s.plot_l + s.plot_w };
        ctx.save();
        ctx.set_font(&format!("11px {}", v.font_family));
        // Keyed by the tag itself (its address), like the TypeScript's Map.
        let widths: HashMap<*const AxisTag, f64> =
            time.iter().map(|tag| (*tag as *const AxisTag, ctx.measure_text(&tag.text).width + 14.)).collect();
        let axis_top = time_axis_top_of(v);
        let placements = layout_axis_tags(
            time,
            |tag| widths.get(&(tag as *const AxisTag)).copied().unwrap_or(0.),
            |tag| tag.clamp.unwrap_or(default_band),
        );
        for PlacedAxisTag { tag, start, size, .. } in placements {
            ctx.set_fill_style(&tag.background);
            round_rect(ctx, start, axis_top + 2., size, TIME_AXIS_H - 4., 3.);
            ctx.fill();
            ctx.set_font(&format!("{}11px {}", if tag.bold { "600 " } else { "" }, v.font_family));
            ctx.set_fill_style(&tag.color);
            ctx.set_text_align(TextAlign::Center);
            ctx.set_text_baseline(TextBaseline::Middle);
            ctx.fill_text(&tag.text, start + size / 2., axis_top + TIME_AXIS_H / 2. + 0.5);
        }
        ctx.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::paint::view::{AxisTagSource, AxisTagSourceKind};

    fn tag(coord: f64, kind: AxisTagSourceKind, text: &str) -> AxisTag {
        AxisTag {
            axis: TagAxis::Price,
            coord,
            text: text.to_string(),
            background: "#000".into(),
            color: "#fff".into(),
            bold: false,
            clamp: None,
            priority: None,
            source: AxisTagSource { kind, id: None },
        }
    }

    fn band(start: f64, end: f64) -> impl Fn(&AxisTag) -> AxisBand {
        move |_| AxisBand { start, end }
    }

    // render-loop.mjs: "Axis-tag pass: de-collision and painting".
    #[test]
    fn tags_de_collide_by_priority() {
        use AxisTagSourceKind::*;
        let tags = [tag(100., Drawing, "drawing"), tag(104., Series, "series"), tag(98., Custom, "custom")];
        let placed = layout_axis_tags(&tags, |_| 16., band(0., 300.));
        let kinds: Vec<&str> = placed.iter().map(|p| p.tag.source.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["custom", "drawing", "series"],
            "tags paint in ascending priority so the most important pill is on top"
        );
        let series = placed.iter().find(|p| p.tag.source.kind == Series).unwrap();
        assert_eq!(series.start, 104. - 8., "the highest-priority tag keeps its exact position");
        let mut sorted = placed.clone();
        sorted.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
        assert!(
            sorted.windows(2).all(|w| w[1].start >= w[0].start + w[0].size),
            "lower-priority tags slide to the nearest free slot instead of overlapping"
        );

        let one = [tag(2., Trading, "trading")];
        let clamped = layout_axis_tags(&one, |_| 16., band(10., 200.));
        assert_eq!(clamped[0].start, 10., "a tag is clamped into its band");

        let explicit_tags = [AxisTag { priority: Some(500.), ..tag(50., Custom, "a") }, tag(52., Series, "series")];
        let explicit = layout_axis_tags(&explicit_tags, |_| 16., band(0., 300.));
        let last = explicit.last().unwrap();
        assert!(last.tag.text == "a" && last.start == 42., "an explicit priority outranks the source default");
    }

    // render-loop.mjs: "the pass paints every queued price and time tag".
    #[test]
    fn the_pass_paints_every_tag() {
        use crate::canvas::Op;
        use crate::engine::paint::axes::testing::{context, fixture, record, ViewOptions};
        use AxisTagSourceKind::*;
        let mut fx = fixture(
            context(Vec::new(), "1", None),
            ViewOptions { plot_w: 500., plot_h: 300., ..ViewOptions::default() },
        );
        let mut tags = vec![tag(100., Drawing, "drawing"), tag(104., Series, "series"), tag(98., Custom, "custom")];
        tags.push(AxisTag { axis: TagAxis::Time, ..tag(250., Study, "study") });
        let rec = record(6., 1., |ctx| {
            let mut v = fx.view();
            v.axis_tags = tags.clone();
            draw_axis_tags(ctx, &mut v);
        });
        let fills = rec.ops.iter().filter(|op| matches!(op, Op::FillPath { .. })).count();
        assert!(rec.texts().len() == 4 && fills == 4, "the pass paints every queued price and time tag");
        // The time pill is centred on its coordinate, 14 px wider than its text, on the time axis.
        let Some(Op::FillPath { path, .. }) = rec.ops.iter().rfind(|op| matches!(op, Op::FillPath { .. })) else {
            panic!()
        };
        let b = path.bounds().unwrap();
        assert!(
            (b.w - (5. * 6. + 14.)).abs() < 1e-6 && (b.x + b.w / 2. - 250.).abs() < 1e-6 && (b.y - 302.).abs() < 1e-6,
            "{b:?}"
        );
        assert_eq!(rec.texts()[..3], ["custom", "drawing", "series"], "price tags paint lowest priority first");
    }

    #[test]
    fn a_non_finite_priority_falls_back_to_the_source() {
        let t = AxisTag { priority: Some(f64::INFINITY), ..tag(0., AxisTagSourceKind::Study, "s") };
        assert_eq!(axis_tag_priority(&t), 20.);
        assert_eq!(axis_tag_priority(&tag(0., AxisTagSourceKind::Crosshair, "c")), 100.);
    }
}
