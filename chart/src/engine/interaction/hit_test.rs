//! Port of raze-charts `src/engine/interaction/hitTest.ts`.
//!
//! Hover hit-testing: resolves which timescale mark, trading line, mark or
//! drawing sits under a canvas point and records it on the host for handlers
//! and painters. Drawings are tested topmost-first (the one the user sees on
//! top wins) and report which part was hit: an anchor, the body or a label.

use std::cmp::Ordering;

use crate::chart::Chart;
use crate::drawings::types::DrawingHit;
use crate::engine::paint::shapes::{hit_complex_shape, point_xy};
use crate::engine::paint::view::{FinanceView, ScreenPoint, ShapeHit};

use super::types::PointerZone;

const BODY: DrawingHit = DrawingHit::Body { cursor: None };
const LABEL: DrawingHit = DrawingHit::Label { cursor: None };

/// The part of `host.renderer.hover_shape_id` found by the last hit test.
pub fn hovered_shape_part(host: &Chart) -> Option<DrawingHit> {
    host.renderer.hover_shape_id.as_ref().and(host.gestures.hover_part)
}

/// Positions of painted drawings with these `z`s, topmost first: larger
/// `z`, then later paint order.
pub fn topmost_order(zs: &[Option<f64>]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..zs.len()).collect();
    order.sort_by(|&a, &b| {
        let za = zs[a].unwrap_or(0.);
        let zb = zs[b].unwrap_or(0.);
        zb.partial_cmp(&za).unwrap_or(Ordering::Equal).then(b.cmp(&a))
    });
    order
}

/// Painted drawings ordered topmost first: larger `z`, then later paint order.
pub fn topmost_first(list: &[ShapeHit]) -> Vec<&ShapeHit> {
    let zs: Vec<Option<f64>> = list.iter().map(|hit| hit.z).collect();
    topmost_order(&zs).into_iter().map(|i| &list[i]).collect()
}

/// Built-in geometry test used until a painter supplies `ShapeHit::hit_test`.
fn fallback_hit(view: &FinanceView<'_>, hit: &ShapeHit, x: f64, y: f64, tol_mul: f64) -> Option<DrawingHit> {
    let shape = &hit.shape;
    if shape.shape == "horizontal_line" {
        return ((hit.y - y).abs() <= 4. * tol_mul && x <= view.scale.plot_l + view.scale.plot_w).then_some(BODY);
    }
    if !hit_complex_shape(view, shape, x, y, tol_mul) {
        return None;
    }
    let mut index = None;
    let mut best = 6. * tol_mul;
    for (i, point) in shape.points.iter().enumerate() {
        let d = point_xy(view, point).map_or(f64::INFINITY, |p| (p.x - x).hypot(p.y - y));
        if d <= best {
            best = d;
            index = Some(i);
        }
    }
    if let Some(index) = index {
        if shape.shape != "vertical_line" {
            return Some(DrawingHit::Anchor { index, cursor: None });
        }
    }
    Some(if shape.shape == "text" { LABEL } else { BODY })
}

/// `tol_mul` widens every tolerance (2 for touch, 1 for mouse).
pub fn hit_test_at(host: &mut Chart, x: f64, y: f64, zone: PointerZone, tol_mul: f64) {
    let r = &mut host.renderer;
    r.hover_shape_id = None;
    r.hover_trading_line_id = None;
    r.hover_trading_hit = None;
    r.hover_mark = None;
    r.hover_timescale_mark = None;
    if let Some(m) = r.timescale_mark_screen.iter().find(|m| (x - m.x).hypot(y - m.y) <= m.r + 2. * tol_mul) {
        r.hover_timescale_mark = Some(m.mark.clone());
        return;
    }
    if zone.in_price_axis || zone.in_time_axis || y > r.plot_t + r.plot_h {
        return;
    }
    if let Some(hit) = r.trading_screen.iter().find(|hit| x >= hit.x1 && x <= hit.x2 && (hit.y - y).abs() <= 7. * tol_mul) {
        r.hover_trading_line_id = Some(hit.line.id.clone());
        r.hover_trading_hit = Some(hit.hit);
    }
    let mark = r.mark_screen.iter().find(|m| {
        let dx = x - m.x;
        let dy = y - m.y;
        let radius = m.r + 2. * tol_mul;
        dx * dx + dy * dy <= radius * radius
    });
    if let Some(m) = mark {
        r.hover_mark = Some(m.mark.clone());
    }
    if r.hover_mark.is_some() || r.hover_trading_line_id.is_some() {
        return;
    }
    let found = {
        let view = host.finance_view();
        let mut found = None;
        for hit in topmost_first(&view.shape_screen[..]) {
            let shape = &hit.shape;
            if shape.lock || shape.disable_selection {
                continue;
            }
            let part = match &hit.hit_test {
                Some(test) => test(ScreenPoint { x, y }, 5. * tol_mul),
                None => fallback_hit(&view, hit, x, y, tol_mul),
            };
            if let Some(part) = part {
                found = Some((shape.id.clone(), part));
                break;
            }
        }
        found
    };
    if let Some((id, part)) = found {
        host.renderer.hover_shape_id = Some(id);
        host.gestures.hover_part = Some(part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painter_z_order_wins_then_later_paint_order() {
        // [{ z: 5, id: "a" }, { z: 1, id: "b" }, { z: 5, id: "c" }] -> c, a, b
        let ids = ["a", "b", "c"];
        let order = topmost_order(&[Some(5.), Some(1.), Some(5.)]);
        assert_eq!(order.iter().map(|&i| ids[i]).collect::<Vec<_>>().join(","), "c,a,b");
        assert_eq!(topmost_order(&[None, Some(-1.), None]), vec![2, 0, 1], "a missing z is 0");
    }
}
