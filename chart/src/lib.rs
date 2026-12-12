//! **dad-chart**: the desktop's financial chart, a Rust port of the
//! financial widget of raze-charts (MIT, `LICENSE-raze-charts`).
//!
//! The tree mirrors raze-charts' `src/`: each module ports the TypeScript
//! file its first line names, with the same functions in snake_case. What
//! the widget did through the DOM (the header, the left toolbar, dialogs,
//! the legend's buttons, the canvas layers, pointer listeners) is the host's:
//! the crate paints through [`canvas::Canvas`], a Canvas 2D-shaped trait the
//! window implements, and takes its input as plain pointer, wheel and key
//! events ([`engine::gestures`]).
//!
//! - [`core`]: the chart's state ([`core::context`]), the drawings and
//!   trading lines, the command history, the theme;
//! - [`engine`]: layout, scales, the paint layers, interaction;
//! - [`studies`]: the indicators and their math;
//! - [`drawings`]: the drawing tools;
//! - [`data`], [`util`]: bar indexing, formats, resolutions, time zones.
//!
//! Not ported: the TradingView-compatible API surface (widget, datafeed,
//! `createShape` and friends), React, the dashboard chart grammar, i18n.

// The TypeScript's `!(a > b)` is kept as written: it is true for a NaN, which
// `a <= b` is not, and the widget relies on it to reject unset values.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

pub mod canvas;
pub mod chart;
pub mod core;
pub mod data;
pub mod drawings;
pub mod engine;
pub mod studies;
pub mod types;
pub mod util;
