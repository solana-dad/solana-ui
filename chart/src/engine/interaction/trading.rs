//! Port of raze-charts `src/engine/interaction/trading.ts`.
//!
//! Trading-line interactions: select, drag or modify an order/position line,
//! cancel it from its cancel button or Delete, and nudge it by tick with arrows.
//! The announcements ("… cancelled.", "… moved to …") are dropped.

use crate::chart::Chart;
use crate::core::trading_store::{TradingMovePhase, TradingMoveReason};
use crate::engine::paint::view::TradingHitKind;

use super::coords::time_price_at;
use super::types::{DragSession, InteractionHandler, KeyEvent, PointerDownResult, PointerInput};

fn pointer_down(h: &mut Chart, _input: &PointerInput) -> PointerDownResult {
    let Some(id) = h.renderer.hover_trading_line_id.clone() else { return PointerDownResult::Unhandled };
    if h.renderer.hover_trading_hit == Some(TradingHitKind::Cancel) {
        h.trading.cancel(&mut h.context, &id);
        return PointerDownResult::Handled;
    }
    let line = h.trading.get(&id).map(|line| (line.id.clone(), line.price, line.editable));
    h.context.selected_shape_id = None;
    h.context.selected_trading_line_id = Some(id.clone());
    let session = match line {
        Some((line_id, price, true)) => PointerDownResult::Session(Box::new(TradingDrag { id: line_id, start_price: price })),
        _ => {
            h.trading.modify(&h.context, &id);
            PointerDownResult::Handled
        }
    };
    h.request_paint();
    session
}

fn dbl_click(h: &mut Chart, _input: &PointerInput) -> bool {
    let Some(id) = h.renderer.hover_trading_line_id.clone() else { return false };
    if h.renderer.hover_trading_hit != Some(TradingHitKind::Body) {
        return false;
    }
    h.trading.modify(&h.context, &id);
    true
}

fn key_down(h: &mut Chart, e: &KeyEvent) -> bool {
    let Some(id) = h.context.selected_trading_line_id.clone() else { return false };
    if e.key == "Delete" || e.key == "Backspace" {
        h.trading.cancel(&mut h.context, &id);
        return true;
    }
    if e.key != "ArrowUp" && e.key != "ArrowDown" {
        return false;
    }
    if let Some((line_id, price)) = h.trading.get(&id).filter(|line| line.editable).map(|line| (line.id.clone(), line.price)) {
        let info = h.context.symbol_info.as_ref();
        let tick = info.map_or(1., |info| info.minmov) / info.map_or(100., |info| info.pricescale);
        let direction = if e.key == "ArrowUp" { 1. } else { -1. };
        let next = price + direction * tick * if e.shift { 10. } else { 1. };
        let _ = h.trading.move_line(&h.context, &line_id, next, TradingMovePhase::Moved, TradingMoveReason::Keyboard);
    }
    true
}

pub const TRADING_HANDLER: InteractionHandler = InteractionHandler {
    pointer_down: Some(pointer_down),
    dbl_click: Some(dbl_click),
    key_down: Some(key_down),
    ..InteractionHandler::new("trading", 200)
};

/// Drag of an editable order line.
struct TradingDrag {
    id: String,
    start_price: f64,
}

impl DragSession for TradingDrag {
    fn kind(&self) -> &'static str {
        "trading"
    }

    fn move_to(&mut self, h: &mut Chart, x: f64, y: f64) {
        if h.trading.get(&self.id).is_some_and(|line| line.editable) {
            let price = time_price_at(h, x, y).price;
            let _ = h.trading.move_line(&h.context, &self.id, price, TradingMovePhase::Moving, TradingMoveReason::Drag);
        }
    }

    fn commit(&mut self, h: &mut Chart) {
        if let Some(price) = h.trading.get(&self.id).map(|line| line.price) {
            let _ = h.trading.move_line(&h.context, &self.id, price, TradingMovePhase::Moved, TradingMoveReason::Drag);
        }
    }

    fn cancel(&mut self, h: &mut Chart) -> bool {
        if h.trading.get(&self.id).is_some() {
            let _ = h.trading.move_line(
                &h.context,
                &self.id,
                self.start_price,
                TradingMovePhase::Moved,
                TradingMoveReason::Drag,
            );
        }
        true
    }
}
