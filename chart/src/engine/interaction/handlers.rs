//! Port of raze-charts `src/engine/interaction/handlers.ts`.
//!
//! Registered interaction handlers (union-merged, append-only).
//!
//! Add a handler by creating a module in this directory that exports an
//! InteractionHandler and appending it below. List order does not matter: the
//! coordinator (`../gestures.rs`) runs handlers by ascending `priority` and
//! rejects duplicate ids. See `./types.rs` for the contract.

use super::axes::{PRICE_AXIS_HANDLER, TIME_AXIS_HANDLER};
use super::drawing::{DRAWING_DRAFT_HANDLER, DRAWING_EDIT_HANDLER};
use super::trading::TRADING_HANDLER;
use super::types::InteractionHandler;
use super::viewport::VIEWPORT_HANDLER;

pub const INTERACTION_HANDLERS: &[InteractionHandler] = &[
    DRAWING_DRAFT_HANDLER,
    TRADING_HANDLER,
    DRAWING_EDIT_HANDLER,
    PRICE_AXIS_HANDLER,
    TIME_AXIS_HANDLER,
    VIEWPORT_HANDLER,
];
