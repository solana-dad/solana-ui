//! Port of raze-charts `src/engine/paint/session.ts`.
//!
//! Session breaks: a dotted vertical line between the last bar of a session
//! and the first bar of the next (the `session_breaks` featureset), at the
//! sessions of the zone the bars are read in.

use crate::canvas::Canvas;
use crate::data::time_index::{SessionBreakOptions, TimeIndex};
use crate::engine::paint::axes::{resolution_kind_of, time_axis_of};
use crate::engine::paint::view::FinanceView;
use crate::engine::plot_scale::x_for_index;
use crate::util::format::js_round;
use crate::util::resolution::resolution_to_ms;

pub fn draw_session_breaks(ctx: &mut Canvas<'_>, v: &mut FinanceView<'_>) {
    if !v.context.features.contains("session_breaks") {
        return;
    }
    let bars = &v.context.bars;
    if bars.len() < 2 {
        return;
    }
    let s = &v.scale;
    let zone = time_axis_of(v.context).borrow().calendar_zone(resolution_kind_of(v.context));
    // The visible range is always finite (set_viewport refuses anything
    // else), so the session walk cannot refuse it.
    let breaks = TimeIndex::new(bars, resolution_to_ms(&v.context.resolution))
        .session_breaks(&SessionBreakOptions {
            time_zone: Some(zone),
            from: Some(s.visible_range.from - 1.),
            to: Some(s.visible_range.to + 1.),
        })
        .unwrap_or_default();
    if breaks.is_empty() {
        return;
    }
    ctx.save();
    ctx.set_stroke_style(&v.context.theme.vert_grid);
    ctx.set_global_alpha(0.9);
    ctx.set_line_width(1.);
    ctx.set_line_dash(&[2., 3.]);
    ctx.begin_path();
    for index in breaks {
        let x = js_round(x_for_index(s, index as f64 - 0.5)) + 0.5;
        if x < s.plot_l || x > s.plot_l + s.plot_w {
            continue;
        }
        ctx.move_to(x, s.plot_t);
        ctx.line_to(x, s.plot_t + s.plot_h);
    }
    ctx.stroke();
    ctx.restore();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Op;
    use crate::engine::paint::axes::testing::{context, fixture, record, series, utc, ViewOptions, MIN};
    use crate::util::time::zone::get_time_zone;

    // time-axis.mjs: "Session breaks in the display zone": the painter uses
    // the chart's display zone.
    #[test]
    fn breaks_sit_at_the_display_zone_midnights() {
        let bars = series(utc(2024, 0, 15, 0, 0), utc(2024, 0, 18, 0, 0), 5. * MIN, false);
        let tokyo = get_time_zone("Asia/Tokyo").unwrap();
        let breaks = TimeIndex::new(&bars, 5. * MIN)
            .session_breaks(&SessionBreakOptions { time_zone: Some(tokyo), from: None, to: None })
            .unwrap();
        assert_eq!(breaks.len(), 3, "Tokyo midnights");
        let mut c = context(bars, "5", Some("Asia/Tokyo"));
        c.features.insert("session_breaks".into());
        let mut fx = fixture(c, ViewOptions::default());
        let rec = record(6., 1., |ctx| draw_session_breaks(ctx, &mut fx.view()));
        let Some(Op::StrokePath { path, stroke, .. }) = rec.ops.first() else { panic!("one dotted path") };
        let xs: Vec<f64> = path.subpaths.iter().map(|sub| sub.points[0].0).collect();
        let r = fx.context.visible_range;
        let want: Vec<f64> = breaks
            .iter()
            .map(|&i| js_round((i as f64 - 0.5 - r.from + 0.5) * (fx.scale.plot_w / (r.to - r.from))) + 0.5)
            .collect();
        assert_eq!(xs, want, "session break lines at Tokyo midnights");
        assert_eq!(stroke.dash, [2., 3.]);
        // Off unless the featureset is on.
        fx.context.features.remove("session_breaks");
        assert!(record(6., 1., |ctx| draw_session_breaks(ctx, &mut fx.view())).ops.is_empty());
    }
}
