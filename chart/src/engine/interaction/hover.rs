//! Port of raze-charts `src/engine/interaction/hover.ts`.
//!
//! Mouse hover feedback without a drag: hit-testing, the pointer cursor and
//! the trading-line / timescale-mark tooltip, plus the reset when the pointer
//! leaves. The cursor is the gesture controller's `cursor` (the TypeScript's
//! `canvas.style.cursor`).

use crate::chart::Chart;
use crate::core::context::{ChartEvent, DrawingTool};
use crate::core::trading_store::StoredTradingLine;
use crate::engine::paint::view::{Crosshair, TradingHitKind};

use super::coords::time_price_at;
use super::hit_test::{hit_test_at, hovered_shape_part};
use super::registry::HANDLERS;
use super::tooltip::{hide_canvas_tooltip, show_canvas_tooltip};
use super::types::{Cursor, PointerInput};

/// Move the mouse crosshair and publish it (layout sync and consumers).
pub fn track_crosshair(host: &mut Chart, input: &PointerInput) {
    let PointerInput { x, y, zone, .. } = *input;
    let r = &host.renderer;
    let active = x >= r.plot_l && x <= r.plot_l + r.plot_w && y >= r.plot_t && y <= zone.content_bottom;
    host.renderer.crosshair = Crosshair { x, y, active };
    let tp = time_price_at(host, x, y);
    host.context.emit(ChartEvent::CrosshairMoved { unix_time: tp.unix_time, price: tp.price, active });
}

pub fn update_hover(host: &mut Chart, input: &PointerInput) {
    let PointerInput { x, y, zone, .. } = *input;
    let previous_mark = host.renderer.hover_timescale_mark.clone();
    hit_test_at(host, x, y, zone, 1.);
    let trading_line = host.renderer.hover_trading_line_id.as_deref().and_then(|id| host.trading.get(id)).cloned();
    let mark = host.renderer.hover_timescale_mark.clone();
    if let Some(mark) = &mark {
        let hit = host.renderer.timescale_mark_screen.iter().find(|candidate| candidate.mark == *mark);
        let lines: Vec<&str> = mark.tooltip.iter().map(String::as_str).filter(|line| !line.is_empty()).collect();
        let text = if lines.is_empty() { mark.label.clone() } else { lines.join("\n") };
        let (tx, ty) = hit.map_or((x, y), |hit| (hit.x, hit.y - hit.r));
        show_canvas_tooltip(host, &text, tx, ty);
    } else if let Some(line) = &trading_line {
        let text = if host.renderer.hover_trading_hit == Some(TradingHitKind::Cancel) {
            line.cancel_tooltip.clone()
        } else {
            [line.tooltip.as_str(), line.modify_tooltip.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(". ")
        };
        show_canvas_tooltip(host, &text, x, y);
    } else {
        hide_canvas_tooltip(host);
    }
    if mark != previous_mark {
        host.request_paint();
    }
    let mut cursor = None;
    for handler in HANDLERS.iter() {
        cursor = handler.cursor.and_then(|hook| hook(host, input));
        if cursor.is_some() {
            break;
        }
    }
    host.gestures.cursor = cursor.unwrap_or_else(|| builtin_cursor(host, input, trading_line.as_ref()));
}

fn builtin_cursor(host: &Chart, input: &PointerInput, trading_line: Option<&StoredTradingLine>) -> Cursor {
    let r = &host.renderer;
    if r.hover_timescale_mark.is_some() {
        return Cursor::Pointer;
    }
    if input.zone.in_price_axis {
        return Cursor::NsResize;
    }
    if input.zone.in_time_axis {
        return Cursor::EwResize;
    }
    if r.hover_trading_hit == Some(TradingHitKind::Cancel) {
        return Cursor::Pointer;
    }
    if let Some(line) = trading_line {
        return if line.editable { Cursor::NsResize } else { Cursor::Pointer };
    }
    if let Some(id) = &r.hover_shape_id {
        let part = hovered_shape_part(host);
        if let Some(cursor) = part.and_then(|part| part.cursor()) {
            return cursor.into();
        }
        if host.shapes.get(id).is_some_and(|shape| shape.shape == "horizontal_line") {
            return Cursor::NsResize;
        }
        return if part.is_some_and(|part| part.anchor_index().is_some()) { Cursor::Pointer } else { Cursor::Move };
    }
    if host.context.drawing_tool != DrawingTool::Cursor {
        return Cursor::Crosshair;
    }
    if r.hover_mark.is_some() {
        Cursor::Pointer
    } else {
        Cursor::Crosshair
    }
}

/// Clear hover state when the mouse leaves the canvas.
pub fn leave_hover(host: &mut Chart, dragging: bool) {
    let r = &mut host.renderer;
    r.crosshair.active = false;
    r.hover_mark = None;
    r.hover_timescale_mark = None;
    r.hover_trading_line_id = None;
    r.hover_trading_hit = None;
    hide_canvas_tooltip(host);
    host.context.emit(ChartEvent::CrosshairMoved { unix_time: 0., price: 0., active: false });
    if !dragging {
        host.gestures.cursor = Cursor::Default;
    }
    host.request_paint();
}
