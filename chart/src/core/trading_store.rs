//! Port of raze-charts `src/core/TradingStore.ts`, with the trading types of
//! `src/types/tv/trading.d.ts`.
//!
//! Trading primitives live outside ShapeStore: they are ephemeral broker state,
//! not chart drawings. The store owns callbacks, linked bracket orders, and
//! the mutable prices used by paint + gesture layers.
//!
//! The TypeScript handed out fluent adapters (`ITradingLineAdapter`,
//! `IBracketOrderAdapter`) closing over the store. Here their methods are
//! store methods taking the line or bracket id (`set_price`, `set_text`,
//! `on_move`, `set_bracket_stop_loss_price`, ...), and the methods that fire
//! events take the chart's context: `tradingEvent.fire(line, type)` is
//! `ctx.emit(ChartEvent::Trading { id, event })`. Errors the TypeScript threw
//! are `Err(message)`; a consumer callback that panics is caught and reported
//! ([`TradingStore::take_errors`]), as the TypeScript caught and logged a
//! throwing callback.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::core::context::{ChartContext, ChartEvent};
use crate::core::ids::{IdNamespace, NextIdOptions};
use crate::drawings::types::string_enum;
use crate::util::format::{js_number_to_string, js_round};
use crate::util::intl::shortest_decimal;

// ── Trading primitives (trading.d.ts) ───────────────────────────────────────

string_enum! {
    TradingSide {
        Buy = "buy",
        Sell = "sell",
    }
}

string_enum! {
    TradingLineKind {
        Order = "order",
        Position = "position",
        StopLoss = "stop-loss",
        TakeProfit = "take-profit",
    }
}

string_enum! {
    TradingLineStatus {
        Working = "working",
        Filled = "filled",
        Cancelled = "cancelled",
    }
}

/// 0 solid, 1 dotted, 2 dashed.
pub type TradingLineStyle = u8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingLineSnapshot {
    pub id: String,
    pub kind: TradingLineKind,
    pub side: TradingSide,
    pub price: f64,
    pub quantity: String,
    pub text: String,
    pub status: TradingLineStatus,
    pub editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

string_enum! {
    /// A [`TradingLineEvent`]'s `type`.
    TradingLineEventType {
        Moving = "moving",
        Moved = "moved",
        Modified = "modified",
        Cancelled = "cancelled",
        Removed = "removed",
    }
}

string_enum! {
    /// A [`TradingLineEvent`]'s `reason`.
    TradingLineEventReason {
        Drag = "drag",
        Keyboard = "keyboard",
        Api = "api",
        Cancel = "cancel",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradingLineEvent {
    #[serde(rename = "type")]
    pub event_type: TradingLineEventType,
    pub reason: TradingLineEventReason,
    pub line: TradingLineSnapshot,
}

/// A quantity as the host passes it (`string | number`); stored as its text.
#[derive(Debug, Clone, PartialEq)]
pub enum TradingQuantity {
    Text(String),
    Number(f64),
}

impl From<&str> for TradingQuantity {
    fn from(s: &str) -> TradingQuantity {
        TradingQuantity::Text(s.to_string())
    }
}

impl From<String> for TradingQuantity {
    fn from(s: String) -> TradingQuantity {
        TradingQuantity::Text(s)
    }
}

impl From<f64> for TradingQuantity {
    fn from(n: f64) -> TradingQuantity {
        TradingQuantity::Number(n)
    }
}

impl From<i64> for TradingQuantity {
    fn from(n: i64) -> TradingQuantity {
        TradingQuantity::Number(n as f64)
    }
}

/// `onChange` of a line.
pub type TradingLineChangeFn = Rc<dyn Fn(&TradingLineEvent)>;

/// An adapter callback (`onMoving`, `onMove`, `onModify`, `onCancel`). The
/// TypeScript hands it the line's adapter (or, in TradingView's
/// `(data, callback)` form, the registered data); here it receives the
/// line's snapshot, and a closure carries its own data.
pub type TradingLineCallback = Rc<dyn Fn(&TradingLineSnapshot)>;

/// Bracket `onChange`.
pub type BracketChangeFn = Rc<dyn Fn(&BracketOrderSnapshot, &TradingLineEvent)>;
/// Bracket `onCancel`.
pub type BracketCancelFn = Rc<dyn Fn(&BracketOrderSnapshot)>;

#[derive(Clone, Default)]
pub struct TradingLineOptions {
    pub id: Option<String>,
    pub kind: Option<TradingLineKind>,
    pub side: Option<TradingSide>,
    /// Defaults to the latest close, allowing TradingView-style create-then-configure usage.
    pub price: Option<f64>,
    /// Price grid for drag and keyboard moves, for example `0.25` for a futures
    /// contract or `1e-10` for a sub-cent token. Defaults to the symbol tick
    /// (`minmov / pricescale`). Must be a positive decimal (at most 22 decimal
    /// places) or a simple fraction such as `1 / 3`; a value carrying
    /// floating-point noise (`0.1 + 0.2`) is an error naming the intended
    /// step. Prices set through the API are never rounded.
    pub price_step: Option<f64>,
    pub quantity: Option<TradingQuantity>,
    pub text: Option<String>,
    pub status: Option<TradingLineStatus>,
    pub editable: Option<bool>,
    pub include_in_auto_scale: Option<bool>,
    pub line_color: Option<String>,
    pub line_style: Option<TradingLineStyle>,
    pub line_width: Option<f64>,
    pub body_background_color: Option<String>,
    pub body_text_color: Option<String>,
    pub quantity_background_color: Option<String>,
    pub quantity_text_color: Option<String>,
    pub cancel_button_background_color: Option<String>,
    pub cancel_button_icon_color: Option<String>,
    pub tooltip: Option<String>,
    pub modify_tooltip: Option<String>,
    pub cancel_tooltip: Option<String>,
    pub on_change: Option<TradingLineChangeFn>,
}

impl std::fmt::Debug for TradingLineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TradingLineOptions")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("side", &self.side)
            .field("price", &self.price)
            .field("price_step", &self.price_step)
            .field("quantity", &self.quantity)
            .field("text", &self.text)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct BracketOrderOptions {
    pub id: Option<String>,
    pub side: TradingSide,
    pub entry_price: f64,
    pub stop_loss_price: Option<f64>,
    pub take_profit_price: Option<f64>,
    pub quantity: Option<TradingQuantity>,
    pub currency: Option<String>,
    pub editable: Option<bool>,
    pub include_in_auto_scale: Option<bool>,
    /// Price grid for dragging or nudging every leg; defaults to the symbol
    /// tick. Same rules as [`TradingLineOptions::price_step`].
    pub price_step: Option<f64>,
    pub entry_text: Option<String>,
    pub stop_loss_text: Option<String>,
    pub take_profit_text: Option<String>,
    pub on_change: Option<BracketChangeFn>,
    pub on_cancel: Option<BracketCancelFn>,
}

impl BracketOrderOptions {
    /// A bracket with only its required fields set.
    pub fn new(side: TradingSide, entry_price: f64) -> BracketOrderOptions {
        BracketOrderOptions {
            id: None,
            side,
            entry_price,
            stop_loss_price: None,
            take_profit_price: None,
            quantity: None,
            currency: None,
            editable: None,
            include_in_auto_scale: None,
            price_step: None,
            entry_text: None,
            stop_loss_text: None,
            take_profit_text: None,
            on_change: None,
            on_cancel: None,
        }
    }
}

impl std::fmt::Debug for BracketOrderOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BracketOrderOptions")
            .field("id", &self.id)
            .field("side", &self.side)
            .field("entry_price", &self.entry_price)
            .field("stop_loss_price", &self.stop_loss_price)
            .field("take_profit_price", &self.take_profit_price)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BracketOrderSnapshot {
    pub id: String,
    pub side: TradingSide,
    pub quantity: String,
    pub currency: String,
    pub entry_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reward: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_reward_ratio: Option<f64>,
}

// ── The store's records ─────────────────────────────────────────────────────

string_enum! {
    /// The adapter callbacks a trading line can carry.
    TradingCallbackSlot {
        Moving = "moving",
        Move = "move",
        Modify = "modify",
        Cancel = "cancel",
    }
}

/// A registered adapter callback. The TypeScript's two forms (the adapter as
/// `this` and argument, or TradingView's registered `data`) are one here: the
/// callback gets the line's snapshot and closes over any data of its own.
#[derive(Clone)]
pub struct TradingCallbackBinding {
    pub callback: TradingLineCallback,
}

#[derive(Clone)]
pub struct StoredTradingLine {
    pub id: String,
    pub kind: TradingLineKind,
    pub side: TradingSide,
    pub price: f64,
    pub quantity: String,
    pub text: String,
    pub status: TradingLineStatus,
    pub editable: bool,
    pub include_in_auto_scale: bool,
    pub group_id: Option<String>,
    pub line_color: String,
    pub line_style: TradingLineStyle,
    pub line_width: f64,
    pub body_background_color: String,
    pub body_text_color: String,
    pub quantity_background_color: String,
    pub quantity_text_color: String,
    pub cancel_button_background_color: String,
    pub cancel_button_icon_color: String,
    pub tooltip: String,
    pub modify_tooltip: String,
    pub cancel_tooltip: String,
    /// Host price grid for drag/keyboard moves; the symbol tick when absent.
    pub price_step: Option<f64>,
    pub on_change: Option<TradingLineChangeFn>,
    pub callbacks: HashMap<TradingCallbackSlot, TradingCallbackBinding>,
}

impl std::fmt::Debug for StoredTradingLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTradingLine")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("side", &self.side)
            .field("price", &self.price)
            .field("quantity", &self.quantity)
            .field("text", &self.text)
            .field("status", &self.status)
            .field("editable", &self.editable)
            .field("include_in_auto_scale", &self.include_in_auto_scale)
            .field("group_id", &self.group_id)
            .field("line_color", &self.line_color)
            .field("line_style", &self.line_style)
            .field("line_width", &self.line_width)
            .field("price_step", &self.price_step)
            .finish_non_exhaustive()
    }
}

/// An exact price grid: on-grid prices are integer multiples of `numerator / denominator`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceGrid {
    pub numerator: f64,
    pub denominator: f64,
}


string_enum! {
    /// The `phase` of a [`TradingStore::move_line`]: a drag step or a committed move.
    TradingMovePhase {
        Moving = "moving",
        Moved = "moved",
    }
}

string_enum! {
    /// Why a line moves.
    TradingMoveReason {
        Drag = "drag",
        Keyboard = "keyboard",
        Api = "api",
    }
}

impl TradingMovePhase {
    fn event_type(self) -> TradingLineEventType {
        match self {
            TradingMovePhase::Moving => TradingLineEventType::Moving,
            TradingMovePhase::Moved => TradingLineEventType::Moved,
        }
    }
}

impl TradingMoveReason {
    fn event_reason(self) -> TradingLineEventReason {
        match self {
            TradingMoveReason::Drag => TradingLineEventReason::Drag,
            TradingMoveReason::Keyboard => TradingLineEventReason::Keyboard,
            TradingMoveReason::Api => TradingLineEventReason::Api,
        }
    }
}

#[derive(Clone)]
struct BracketRecord {
    id: String,
    side: TradingSide,
    quantity: String,
    currency: String,
    entry_id: String,
    stop_loss_id: Option<String>,
    take_profit_id: Option<String>,
    on_change: Option<BracketChangeFn>,
    on_cancel: Option<BracketCancelFn>,
    // What the TypeScript adapter closed over to add a leg later.
    common: TradingLineOptions,
    exit_side: TradingSide,
    stop_loss_text: Option<String>,
    take_profit_text: Option<String>,
}

fn quantity_text(value: Option<&TradingQuantity>) -> String {
    match value {
        None => String::new(),
        Some(TradingQuantity::Text(s)) => s.clone(),
        Some(TradingQuantity::Number(n)) => js_number_to_string(*n),
    }
}

/// Run a consumer callback without letting it break chart state, but never hide the failure.
fn safely(errors: &mut Vec<String>, label: &str, callback: impl FnOnce()) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(callback)) {
        let reason = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        errors.push(format!("[raze-charts] trading line {label} callback threw: {reason}"));
    }
}

/// Tolerance, in grid units, for floating-point noise when flooring or ceiling onto the grid.
const GRID_EPSILON: f64 = 1e-7;
/// Significant digits a double always round-trips: a step written as a decimal literal has at most this many.
const MAX_DECIMAL_DIGITS: usize = 15;
/// Largest power of ten a double holds exactly, so a decimal grid's division stays correctly rounded.
const MAX_GRID_DECIMALS: i64 = 22;
/// Largest denominator tried when a step is a fraction such as 1 / 3 rather than a decimal.
const MAX_FRACTION_DENOMINATOR: f64 = 1_000_000.;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.;

fn is_safe_integer(x: f64) -> bool {
    x.is_finite() && x.fract() == 0. && x.abs() <= MAX_SAFE_INTEGER
}

/// `Number("1e<n>")`: an exact power of ten for `n <= 22`.
fn power_of_ten(n: i64) -> f64 {
    format!("1e{n}").parse().unwrap_or(f64::INFINITY)
}

/// Validate a host price step and express it as an exact fraction of integers,
/// so on-grid prices are built from integers and one correctly rounded
/// division instead of accumulating float error. A decimal step is read from
/// its shortest round-trip form, which is the literal the host wrote, at any
/// magnitude (`0.25` -> 25/100, `1.5e-9` -> 15/10^10). A step that is exactly
/// the double nearest a small fraction becomes that fraction (`1 / 3` -> 1/3).
/// Anything else carries floating-point noise (`0.1 + 0.2`) and is rejected
/// with the intended value suggested, never silently rounded.
pub fn price_grid_from_step(step: f64, source: &str) -> Result<PriceGrid, String> {
    if !step.is_finite() || step <= 0. {
        return Err(format!(
            "[raze-charts] {source} must be a positive finite number (got {}), for example 0.25",
            js_number_to_string(step)
        ));
    }
    if step > MAX_SAFE_INTEGER {
        return Err(format!(
            "[raze-charts] {source} {} is too large (max {})",
            js_number_to_string(step),
            js_number_to_string(MAX_SAFE_INTEGER)
        ));
    }
    if let Some(grid) = decimal_grid(step, source)?.or_else(|| fraction_grid(step)) {
        return Ok(grid);
    }
    // Number(step.toPrecision(12)).
    let intended: f64 = format!("{step:.11e}").parse().unwrap_or(step);
    Err(format!(
        "[raze-charts] {source} {} looks like floating-point noise; pass the intended step, for example {}",
        js_number_to_string(step),
        js_number_to_string(intended)
    ))
}

/// `step` as digits / 10^decimals when its shortest decimal form has at most 15 significant digits.
fn decimal_grid(step: f64, source: &str) -> Result<Option<PriceGrid>, String> {
    // The shortest decimal that round-trips (what String(step) prints):
    // digits "25" with the point before them for 0.25, "15" for 1.5e-9,
    // "5" with the point three places after it for 500.
    let (digits, point) = shortest_decimal(step);
    let unpadded = digits.trim_start_matches('0');
    let leading = digits.len() - unpadded.len();
    let significant = unpadded.trim_end_matches('0');
    if significant.len() > MAX_DECIMAL_DIGITS {
        return Ok(None);
    }
    // step = significant × 10^exponent.
    let exponent = point - leading as i64 - significant.len() as i64;
    let decimals = (-exponent).max(0);
    if decimals > MAX_GRID_DECIMALS {
        return Err(format!(
            "[raze-charts] {source} {} has more than {MAX_GRID_DECIMALS} decimal places",
            js_number_to_string(step)
        ));
    }
    // Number("1e22") parses exactly, where 10 ** n may not in every engine.
    let numerator = significant.parse::<f64>().unwrap_or(f64::NAN) * power_of_ten(exponent.max(0));
    Ok(Some(PriceGrid { numerator, denominator: power_of_ten(decimals) }))
}

/// `step` as p/q (q <= 10^6) when `p / q` is exactly `step`, found through its continued fraction.
fn fraction_grid(step: f64) -> Option<PriceGrid> {
    let (mut p0, mut q0, mut p1, mut q1) = (0., 1., 1., 0.);
    let mut x = step;
    for _ in 0..64 {
        let a = x.floor();
        let p = a * p1 + p0;
        let q = a * q1 + q0;
        if q > MAX_FRACTION_DENOMINATOR || !is_safe_integer(p) {
            return None;
        }
        if p > 0. && p / q == step {
            return Some(PriceGrid { numerator: p, denominator: q });
        }
        (p0, q0, p1, q1) = (p1, q1, p, q);
        if x == a {
            return None;
        }
        x = 1. / (x - a);
    }
    None
}

fn to_grid_units(price: f64, grid: PriceGrid) -> f64 {
    price * grid.denominator / grid.numerator
}

/// Integer * integer / integer: one correctly rounded division, so 10157 * 1 / 100 is exactly 101.57
/// (exact while units * numerator is a safe integer, i.e. for any price a double resolves on this grid).
fn from_grid_units(units: f64, grid: PriceGrid) -> f64 {
    units * grid.numerator / grid.denominator
}

/// The on-grid price nearest to `price`.
pub fn round_to_price_grid(price: f64, grid: PriceGrid) -> f64 {
    from_grid_units(js_round(to_grid_units(price, grid)), grid)
}

fn kind_label(kind: TradingLineKind) -> &'static str {
    match kind {
        TradingLineKind::Order => "Order",
        TradingLineKind::Position => "Position",
        TradingLineKind::StopLoss => "SL",
        TradingLineKind::TakeProfit => "TP",
    }
}

fn emit_trading(ctx: &ChartContext, id: &str, event: &str) {
    ctx.emit(ChartEvent::Trading { id: id.to_string(), event: event.to_string() });
}

#[derive(Default)]
pub struct TradingStore {
    /// In insertion order (the TypeScript's Map).
    lines: Vec<StoredTradingLine>,
    brackets: HashMap<String, BracketRecord>,
    /// Price each line had when its current drag started, so a cancelled drag restores it exactly.
    drag_origins: HashMap<String, f64>,
    /// What the TypeScript logged with console.error (a throwing callback).
    errors: Vec<String>,
}

impl std::fmt::Debug for TradingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TradingStore")
            .field("lines", &self.lines)
            .field("brackets", &self.brackets.keys().collect::<Vec<_>>())
            .field("drag_origins", &self.drag_origins)
            .finish_non_exhaustive()
    }
}

impl TradingStore {
    pub fn new() -> TradingStore {
        TradingStore::default()
    }

    /// The callback failures since the last call (the TypeScript's console.error).
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    fn line_mut(&mut self, id: &str) -> Option<&mut StoredTradingLine> {
        self.lines.iter_mut().find(|l| l.id == id)
    }

    fn has(&self, id: &str) -> bool {
        self.lines.iter().any(|l| l.id == id)
    }

    /// Add an order or position line; its id (the adapter's `id`).
    pub fn create(&mut self, ctx: &mut ChartContext, options: TradingLineOptions) -> Result<String, String> {
        self.create_line(ctx, options, None, None)
    }

    fn create_line(
        &mut self,
        ctx: &mut ChartContext,
        options: TradingLineOptions,
        forced_kind: Option<TradingLineKind>,
        group_id: Option<&str>,
    ) -> Result<String, String> {
        let kind = forced_kind.or(options.kind).unwrap_or(TradingLineKind::Order);
        let side = options.side.unwrap_or(TradingSide::Buy);
        if let Some(id) = options.id.as_deref().filter(|id| self.has(id)) {
            return Err(format!("[raze-charts] duplicate trading line id: {id}"));
        }
        let latest = ctx.bars.last().map_or(0., |b| b.close);
        let price = options.price.unwrap_or(latest);
        if !price.is_finite() {
            return Err("[raze-charts] trading line price must be finite".to_string());
        }
        if let Some(step) = options.price_step {
            price_grid_from_step(step, "trading line priceStep")?;
        }
        let id = match &options.id {
            Some(id) => {
                ctx.ids.reserve(IdNamespace::Trading, id);
                id.clone()
            }
            None => self.next_id(ctx, &kind.as_str().replacen('-', "_", 1))?,
        };
        let semantic_color = match (kind, side) {
            (TradingLineKind::StopLoss, _) => "#ef5350",
            (TradingLineKind::TakeProfit, _) => "#26a69a",
            (_, TradingSide::Buy) => "#2962ff",
            (_, TradingSide::Sell) => "#f23645",
        };
        let label = kind_label(kind);
        let line = StoredTradingLine {
            id: id.clone(),
            kind,
            side,
            price,
            quantity: quantity_text(options.quantity.as_ref()),
            text: options.text.unwrap_or_else(|| label.to_string()),
            status: options.status.unwrap_or(TradingLineStatus::Working),
            editable: options.editable != Some(false),
            include_in_auto_scale: options.include_in_auto_scale != Some(false),
            group_id: group_id.map(str::to_string),
            line_color: options.line_color.unwrap_or_else(|| semantic_color.to_string()),
            line_style: options.line_style.unwrap_or(if kind == TradingLineKind::Position { 0 } else { 2 }),
            line_width: options.line_width.filter(|w| w.is_finite()).map_or(1., |w| w.max(1.)),
            body_background_color: options.body_background_color.unwrap_or_else(|| semantic_color.to_string()),
            body_text_color: options.body_text_color.unwrap_or_else(|| "#ffffff".to_string()),
            quantity_background_color: options
                .quantity_background_color
                .unwrap_or_else(|| ctx.theme.pane_background.clone()),
            quantity_text_color: options.quantity_text_color.unwrap_or_else(|| ctx.theme.scale_text.clone()),
            cancel_button_background_color: options
                .cancel_button_background_color
                .unwrap_or_else(|| semantic_color.to_string()),
            cancel_button_icon_color: options.cancel_button_icon_color.unwrap_or_else(|| "#ffffff".to_string()),
            tooltip: options.tooltip.unwrap_or_else(|| format!("{label} at price")),
            modify_tooltip: options.modify_tooltip.unwrap_or_else(|| format!("Modify {}", label.to_lowercase())),
            cancel_tooltip: options.cancel_tooltip.unwrap_or_else(|| format!("Cancel {}", label.to_lowercase())),
            price_step: options.price_step,
            on_change: options.on_change,
            callbacks: HashMap::new(),
        };
        self.lines.push(line);
        emit_trading(ctx, &id, "create");
        ctx.request_paint();
        Ok(id)
    }

    /// Add a position with linked stop-loss and take-profit legs; the bracket's id.
    pub fn create_bracket(&mut self, ctx: &mut ChartContext, options: BracketOrderOptions) -> Result<String, String> {
        if !options.entry_price.is_finite() {
            return Err("[raze-charts] bracket entry price must be finite".to_string());
        }
        if options.stop_loss_price.is_some_and(|p| !p.is_finite()) {
            return Err("[raze-charts] bracket stop-loss price must be finite".to_string());
        }
        if options.take_profit_price.is_some_and(|p| !p.is_finite()) {
            return Err("[raze-charts] bracket take-profit price must be finite".to_string());
        }
        if let Some(step) = options.price_step {
            price_grid_from_step(step, "bracket priceStep")?;
        }
        if let Some(id) = options.id.as_deref().filter(|id| self.brackets.contains_key(*id)) {
            return Err(format!("[raze-charts] duplicate bracket id: {id}"));
        }
        let id = match &options.id {
            Some(id) => id.clone(),
            None => self.next_id(ctx, "bracket")?,
        };
        let entry_id = format!("{id}:entry");
        let stop_loss_id = format!("{id}:sl");
        let take_profit_id = format!("{id}:tp");
        let requested = [
            Some(&entry_id),
            options.stop_loss_price.map(|_| &stop_loss_id),
            options.take_profit_price.map(|_| &take_profit_id),
        ];
        if let Some(duplicate) = requested.into_iter().flatten().find(|line_id| self.has(line_id)) {
            return Err(format!("[raze-charts] duplicate trading line id: {duplicate}"));
        }
        if options.id.is_some() {
            ctx.ids.reserve(IdNamespace::Trading, &id);
        }
        let common = TradingLineOptions {
            side: Some(options.side),
            quantity: options.quantity.clone(),
            editable: options.editable,
            include_in_auto_scale: options.include_in_auto_scale,
            price_step: options.price_step,
            ..TradingLineOptions::default()
        };
        let exit_side = if options.side == TradingSide::Buy { TradingSide::Sell } else { TradingSide::Buy };
        let entry_text = options
            .entry_text
            .clone()
            .unwrap_or_else(|| if options.side == TradingSide::Buy { "Long" } else { "Short" }.to_string());
        let entry = self.create_line(
            ctx,
            TradingLineOptions {
                id: Some(entry_id),
                price: Some(options.entry_price),
                text: Some(entry_text),
                ..common.clone()
            },
            Some(TradingLineKind::Position),
            Some(&id),
        )?;
        let stop_loss = match options.stop_loss_price {
            None => None,
            Some(price) => Some(self.create_line(
                ctx,
                TradingLineOptions {
                    side: Some(exit_side),
                    id: Some(stop_loss_id),
                    price: Some(price),
                    text: Some(options.stop_loss_text.clone().unwrap_or_else(|| "Stop loss".to_string())),
                    ..common.clone()
                },
                Some(TradingLineKind::StopLoss),
                Some(&id),
            )?),
        };
        let take_profit = match options.take_profit_price {
            None => None,
            Some(price) => Some(self.create_line(
                ctx,
                TradingLineOptions {
                    side: Some(exit_side),
                    id: Some(take_profit_id),
                    price: Some(price),
                    text: Some(options.take_profit_text.clone().unwrap_or_else(|| "Take profit".to_string())),
                    ..common.clone()
                },
                Some(TradingLineKind::TakeProfit),
                Some(&id),
            )?),
        };
        let record = BracketRecord {
            id: id.clone(),
            side: options.side,
            quantity: quantity_text(options.quantity.as_ref()),
            currency: options.currency.unwrap_or_default(),
            entry_id: entry,
            stop_loss_id: stop_loss,
            take_profit_id: take_profit,
            on_change: options.on_change,
            on_cancel: options.on_cancel,
            common,
            exit_side,
            stop_loss_text: options.stop_loss_text,
            take_profit_text: options.take_profit_text,
        };
        self.brackets.insert(id.clone(), record);
        ctx.request_paint();
        Ok(id)
    }

    pub fn get(&self, id: &str) -> Option<&StoredTradingLine> {
        self.lines.iter().find(|l| l.id == id)
    }

    /// Every line, in creation order.
    pub fn list(&self) -> &[StoredTradingLine] {
        &self.lines
    }

    pub fn auto_scale_prices(&self) -> Vec<f64> {
        self.lines.iter().filter(|line| line.include_in_auto_scale && line.price > 0.).map(|line| line.price).collect()
    }

    /// Move a line and publish the change. User moves land on the line's price
    /// grid (`price_step`, else the symbol's `minmov / pricescale`): a drag snaps
    /// to the nearest step, and a keyboard nudge steps from the current price to
    /// the next on-grid price in its direction (at least one step, so a coarse
    /// `price_step` never swallows a nudge). A release with no drag steps (a
    /// click) or on the start price (a cancelled drag) keeps the price exactly,
    /// and API prices are never rounded: the host is authoritative. Returns the
    /// committed price, or NaN when the line no longer exists. (The
    /// TypeScript's `move`, a Rust keyword.)
    pub fn move_line(
        &mut self,
        ctx: &ChartContext,
        id: &str,
        price: f64,
        phase: TradingMovePhase,
        reason: TradingMoveReason,
    ) -> Result<f64, String> {
        let Some(line) = self.get(id) else { return Ok(f64::NAN) };
        if !price.is_finite() {
            return Err("[raze-charts] trading line price must be finite".to_string());
        }
        let current = line.price;
        let grid = price_grid(line, ctx)?;
        let next = match reason {
            TradingMoveReason::Keyboard => nudge_target(current, price, grid),
            TradingMoveReason::Drag => {
                let origin = self.drag_origins.get(id).copied();
                if phase == TradingMovePhase::Moving {
                    if origin.is_none() {
                        self.drag_origins.insert(id.to_string(), current);
                    }
                    round_to_price_grid(price, grid)
                } else {
                    // A release without drag steps (a click) or on the start price (a
                    // cancelled drag) keeps the price exactly; only a real drag snaps.
                    self.drag_origins.remove(id);
                    if origin.is_none_or(|origin| price == origin) {
                        price
                    } else {
                        round_to_price_grid(price, grid)
                    }
                }
            }
            TradingMoveReason::Api => price,
        };
        let line = self.line_mut(id).expect("checked above");
        line.price = next;
        let line = line.clone();
        self.emit(ctx, &line, phase.event_type(), reason.event_reason());
        ctx.request_paint();
        Ok(next)
    }

    /// Size of one step on the grid drag and keyboard moves of `id` land on (NaN for unknown ids).
    pub fn price_step(&self, ctx: &ChartContext, id: &str) -> f64 {
        match self.get(id).map(|line| price_grid(line, ctx)) {
            Some(Ok(grid)) => grid.numerator / grid.denominator,
            _ => f64::NAN,
        }
    }

    pub fn modify(&mut self, ctx: &ChartContext, id: &str) {
        let Some(line) = self.get(id).cloned() else { return };
        self.invoke(&line, TradingCallbackSlot::Modify);
        self.emit(ctx, &line, TradingLineEventType::Modified, TradingLineEventReason::Api);
    }

    /// Trigger the same cancellation lifecycle as the on-chart × control.
    pub fn cancel(&mut self, ctx: &mut ChartContext, id: &str) {
        let Some(line) = self.get(id).cloned() else { return };
        self.invoke(&line, TradingCallbackSlot::Cancel);
        let line = {
            let live = self.line_mut(id).expect("checked above");
            live.status = TradingLineStatus::Cancelled;
            live.clone()
        };
        self.emit(ctx, &line, TradingLineEventType::Cancelled, TradingLineEventReason::Cancel);
        let group = line.group_id.as_deref().and_then(|group| self.brackets.get(group)).cloned();
        match group {
            Some(record) => {
                if let Some(on_cancel) = &record.on_cancel {
                    let snapshot = self.snapshot_bracket(&record);
                    safely(&mut self.errors, "bracket onCancel", || on_cancel(&snapshot));
                }
                self.remove_bracket(ctx, &record.id);
            }
            None => self.remove(ctx, id),
        }
    }

    pub fn remove(&mut self, ctx: &mut ChartContext, id: &str) {
        let Some(at) = self.lines.iter().position(|l| l.id == id) else { return };
        let line = self.lines.remove(at);
        self.drag_origins.remove(id);
        if ctx.selected_trading_line_id.as_deref() == Some(id) {
            ctx.selected_trading_line_id = None;
        }
        if let Some(bracket) = line.group_id.as_deref().and_then(|group| self.brackets.get_mut(group)) {
            if bracket.stop_loss_id.as_deref() == Some(id) {
                bracket.stop_loss_id = None;
            }
            if bracket.take_profit_id.as_deref() == Some(id) {
                bracket.take_profit_id = None;
            }
        }
        self.emit(ctx, &line, TradingLineEventType::Removed, TradingLineEventReason::Api);
        ctx.request_paint();
    }

    pub fn remove_all(&mut self, ctx: &mut ChartContext) {
        let ids: Vec<String> = self.lines.iter().map(|l| l.id.clone()).collect();
        for id in ids {
            self.remove(ctx, &id);
        }
        self.brackets.clear();
    }

    /// Remove a bracket and every leg it still has (the bracket adapter's `remove()`).
    pub fn remove_bracket(&mut self, ctx: &mut ChartContext, id: &str) {
        let Some(record) = self.brackets.remove(id) else { return };
        for line_id in [Some(record.entry_id), record.stop_loss_id, record.take_profit_id].into_iter().flatten() {
            self.remove(ctx, &line_id);
        }
    }

    fn emit(
        &mut self,
        ctx: &ChartContext,
        line: &StoredTradingLine,
        event_type: TradingLineEventType,
        reason: TradingLineEventReason,
    ) {
        let snapshot = snapshot_line(line);
        let event = TradingLineEvent { event_type, reason, line: snapshot.clone() };
        if let Some(on_change) = &line.on_change {
            safely(&mut self.errors, "onChange", || on_change(&event));
        }
        if event_type == TradingLineEventType::Moving {
            self.invoke(line, TradingCallbackSlot::Moving);
        }
        if event_type == TradingLineEventType::Moved {
            self.invoke(line, TradingCallbackSlot::Move);
        }
        emit_trading(ctx, &snapshot.id, event_type.as_str());
        let record = line.group_id.as_deref().and_then(|group| self.brackets.get(group)).cloned();
        if let Some(record) = record {
            if let Some(on_change) = &record.on_change {
                let bracket = self.snapshot_bracket(&record);
                safely(&mut self.errors, "bracket onChange", || on_change(&bracket, &event));
            }
        }
    }

    /// Run one adapter callback (while the line has its adapter, i.e. is in the store).
    fn invoke(&mut self, line: &StoredTradingLine, slot: TradingCallbackSlot) {
        let Some(binding) = line.callbacks.get(&slot).cloned() else { return };
        if !self.has(&line.id) {
            return;
        }
        let name = slot.as_str();
        let label = format!("on{}{}", name[..1].to_uppercase(), &name[1..]);
        let snapshot = snapshot_line(line);
        safely(&mut self.errors, &label, || (binding.callback)(&snapshot));
    }

    fn next_id(&self, ctx: &mut ChartContext, label: &str) -> Result<String, String> {
        let is_taken = |candidate: &str| self.has(candidate) || self.brackets.contains_key(candidate);
        ctx.ids.next(IdNamespace::Trading, NextIdOptions { label: Some(label), is_taken: Some(&is_taken) })
    }

    fn snapshot_bracket(&self, record: &BracketRecord) -> BracketOrderSnapshot {
        let price = |id: &Option<String>| id.as_deref().and_then(|id| self.get(id)).map(|l| l.price);
        let entry_price = self.get(&record.entry_id).map_or(0., |l| l.price);
        let stop_loss_price = price(&record.stop_loss_id);
        let take_profit_price = price(&record.take_profit_id);
        let risk = stop_loss_price.map(|sl| (entry_price - sl).abs());
        let reward = take_profit_price.map(|tp| (tp - entry_price).abs());
        // `risk && reward != null`: a zero (or NaN) risk has no ratio.
        let risk_reward_ratio = match (risk, reward) {
            (Some(risk), Some(reward)) if risk != 0. && !risk.is_nan() => Some(reward / risk),
            _ => None,
        };
        BracketOrderSnapshot {
            id: record.id.clone(),
            side: record.side,
            quantity: record.quantity.clone(),
            currency: record.currency.clone(),
            entry_price,
            stop_loss_price,
            take_profit_price,
            risk,
            reward,
            risk_reward_ratio,
        }
    }

    // ── The line adapter (ITradingLineAdapter), by id ─────────────────────────

    /// Apply `f` to the line when it exists, and repaint.
    fn mutate(&mut self, ctx: &ChartContext, id: &str, f: impl FnOnce(&mut StoredTradingLine)) {
        if let Some(line) = self.line_mut(id) {
            f(line);
            ctx.request_paint();
        }
    }

    /// NaN once the line is gone.
    pub fn get_price(&self, id: &str) -> f64 {
        self.get(id).map_or(f64::NAN, |l| l.price)
    }

    /// An API move: never rounded.
    pub fn set_price(&mut self, ctx: &ChartContext, id: &str, price: f64) -> Result<(), String> {
        self.move_line(ctx, id, price, TradingMovePhase::Moved, TradingMoveReason::Api).map(|_| ())
    }

    pub fn get_text(&self, id: &str) -> String {
        self.get(id).map(|l| l.text.clone()).unwrap_or_default()
    }

    pub fn set_text(&mut self, ctx: &ChartContext, id: &str, text: &str) {
        self.mutate(ctx, id, |line| line.text = text.to_string());
    }

    pub fn get_quantity(&self, id: &str) -> String {
        self.get(id).map(|l| l.quantity.clone()).unwrap_or_default()
    }

    pub fn set_quantity(&mut self, ctx: &ChartContext, id: &str, quantity: impl Into<TradingQuantity>) {
        let text = quantity_text(Some(&quantity.into()));
        self.mutate(ctx, id, |line| line.quantity = text);
    }

    pub fn set_editable(&mut self, ctx: &ChartContext, id: &str, editable: bool) {
        self.mutate(ctx, id, |line| line.editable = editable);
    }

    pub fn set_line_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.line_color = color.to_string());
    }

    pub fn set_line_style(&mut self, ctx: &ChartContext, id: &str, style: TradingLineStyle) {
        self.mutate(ctx, id, |line| line.line_style = style);
    }

    pub fn set_line_width(&mut self, ctx: &ChartContext, id: &str, width: f64) {
        self.mutate(ctx, id, |line| {
            if width.is_finite() {
                line.line_width = width.max(1.);
            }
        });
    }

    pub fn set_body_background_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.body_background_color = color.to_string());
    }

    pub fn set_body_text_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.body_text_color = color.to_string());
    }

    pub fn set_quantity_background_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.quantity_background_color = color.to_string());
    }

    pub fn set_quantity_text_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.quantity_text_color = color.to_string());
    }

    pub fn set_cancel_button_background_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.cancel_button_background_color = color.to_string());
    }

    pub fn set_cancel_button_icon_color(&mut self, ctx: &ChartContext, id: &str, color: &str) {
        self.mutate(ctx, id, |line| line.cancel_button_icon_color = color.to_string());
    }

    pub fn set_tooltip(&mut self, ctx: &ChartContext, id: &str, text: &str) {
        self.mutate(ctx, id, |line| line.tooltip = text.to_string());
    }

    pub fn set_modify_tooltip(&mut self, ctx: &ChartContext, id: &str, text: &str) {
        self.mutate(ctx, id, |line| line.modify_tooltip = text.to_string());
    }

    pub fn set_cancel_tooltip(&mut self, ctx: &ChartContext, id: &str, text: &str) {
        self.mutate(ctx, id, |line| line.cancel_tooltip = text.to_string());
    }

    fn register(&mut self, ctx: &ChartContext, id: &str, slot: TradingCallbackSlot, callback: TradingLineCallback) {
        self.mutate(ctx, id, |line| {
            line.callbacks.insert(slot, TradingCallbackBinding { callback });
        });
    }

    /// Runs on every drag step.
    pub fn on_moving(&mut self, ctx: &ChartContext, id: &str, callback: impl Fn(&TradingLineSnapshot) + 'static) {
        self.register(ctx, id, TradingCallbackSlot::Moving, Rc::new(callback));
    }

    /// Runs when a move is committed (drag release, keyboard nudge, set_price).
    pub fn on_move(&mut self, ctx: &ChartContext, id: &str, callback: impl Fn(&TradingLineSnapshot) + 'static) {
        self.register(ctx, id, TradingCallbackSlot::Move, Rc::new(callback));
    }

    /// Runs when the line is clicked (read-only lines) or double-clicked.
    pub fn on_modify(&mut self, ctx: &ChartContext, id: &str, callback: impl Fn(&TradingLineSnapshot) + 'static) {
        self.register(ctx, id, TradingCallbackSlot::Modify, Rc::new(callback));
    }

    /// Runs before the line is cancelled from its × control, Delete, or cancel().
    pub fn on_cancel(&mut self, ctx: &ChartContext, id: &str, callback: impl Fn(&TradingLineSnapshot) + 'static) {
        self.register(ctx, id, TradingCallbackSlot::Cancel, Rc::new(callback));
    }

    // ── The bracket adapter (IBracketOrderAdapter), by id ─────────────────────

    /// The entry line's id while the bracket exists.
    pub fn bracket_entry_id(&self, id: &str) -> Option<String> {
        self.brackets.get(id).map(|r| r.entry_id.clone())
    }

    /// The stop-loss leg's id while the bracket has one.
    pub fn bracket_stop_loss_id(&self, id: &str) -> Option<String> {
        self.brackets.get(id).and_then(|r| r.stop_loss_id.clone())
    }

    /// The take-profit leg's id while the bracket has one.
    pub fn bracket_take_profit_id(&self, id: &str) -> Option<String> {
        self.brackets.get(id).and_then(|r| r.take_profit_id.clone())
    }

    pub fn set_bracket_entry_price(&mut self, ctx: &ChartContext, id: &str, price: f64) -> Result<(), String> {
        let Some(entry) = self.bracket_entry_id(id) else { return Ok(()) };
        self.set_price(ctx, &entry, price)
    }

    /// Move the stop-loss leg, or add one when the bracket has none.
    pub fn set_bracket_stop_loss_price(&mut self, ctx: &mut ChartContext, id: &str, price: f64) -> Result<(), String> {
        self.set_bracket_exit(ctx, id, price, TradingLineKind::StopLoss)
    }

    /// Move the take-profit leg, or add one when the bracket has none.
    pub fn set_bracket_take_profit_price(
        &mut self,
        ctx: &mut ChartContext,
        id: &str,
        price: f64,
    ) -> Result<(), String> {
        self.set_bracket_exit(ctx, id, price, TradingLineKind::TakeProfit)
    }

    fn set_bracket_exit(
        &mut self,
        ctx: &mut ChartContext,
        id: &str,
        price: f64,
        kind: TradingLineKind,
    ) -> Result<(), String> {
        let Some(record) = self.brackets.get(id).cloned() else { return Ok(()) };
        let stop = kind == TradingLineKind::StopLoss;
        let leg_id = format!("{id}:{}", if stop { "sl" } else { "tp" });
        if self.has(&leg_id) {
            return self.set_price(ctx, &leg_id, price);
        }
        let text = if stop {
            record.stop_loss_text.clone().unwrap_or_else(|| "Stop loss".to_string())
        } else {
            record.take_profit_text.clone().unwrap_or_else(|| "Take profit".to_string())
        };
        let options = TradingLineOptions {
            side: Some(record.exit_side),
            id: Some(leg_id),
            price: Some(price),
            text: Some(text),
            ..record.common.clone()
        };
        let created = self.create_line(ctx, options, Some(kind), Some(id))?;
        if let Some(record) = self.brackets.get_mut(id) {
            if stop {
                record.stop_loss_id = Some(created.clone());
            } else {
                record.take_profit_id = Some(created.clone());
            }
        }
        if let Some(line) = self.get(&created).cloned() {
            self.emit(ctx, &line, TradingLineEventType::Moved, TradingLineEventReason::Api);
        }
        Ok(())
    }

    pub fn set_bracket_quantity(&mut self, ctx: &ChartContext, id: &str, quantity: impl Into<TradingQuantity>) {
        let Some(record) = self.brackets.get_mut(id) else { return };
        let quantity = quantity.into();
        record.quantity = quantity_text(Some(&quantity));
        for leg in ["entry", "sl", "tp"] {
            self.set_quantity(ctx, &format!("{id}:{leg}"), quantity.clone());
        }
    }

    pub fn bracket_snapshot(&self, id: &str) -> Option<BracketOrderSnapshot> {
        self.brackets.get(id).map(|record| self.snapshot_bracket(record))
    }
}

fn snapshot_line(line: &StoredTradingLine) -> TradingLineSnapshot {
    TradingLineSnapshot {
        id: line.id.clone(),
        kind: line.kind,
        side: line.side,
        price: line.price,
        quantity: line.quantity.clone(),
        text: line.text.clone(),
        status: line.status,
        editable: line.editable,
        group_id: line.group_id.clone(),
    }
}

fn price_grid(line: &StoredTradingLine, ctx: &ChartContext) -> Result<PriceGrid, String> {
    if let Some(step) = line.price_step {
        return price_grid_from_step(step, "trading line priceStep");
    }
    let minmov = ctx.symbol_info.as_ref().map(|i| i.minmov);
    let pricescale = ctx.symbol_info.as_ref().map(|i| i.pricescale);
    Ok(PriceGrid {
        numerator: minmov.filter(|m| is_safe_integer(*m) && *m > 0.).unwrap_or(1.),
        denominator: pricescale.filter(|p| is_safe_integer(*p) && *p > 0.).unwrap_or(100.),
    })
}

/// Next on-grid price from the line's current price toward `requested`, by at least one step.
fn nudge_target(current_price: f64, requested: f64, grid: PriceGrid) -> f64 {
    let delta = requested - current_price;
    if delta == 0. {
        return current_price;
    }
    let direction = if delta > 0. { 1. } else { -1. };
    let steps = js_round(delta.abs() * grid.denominator / grid.numerator).max(1.);
    let current = to_grid_units(current_price, grid);
    let nearest = js_round(current);
    // An on-grid price steps from its own grid unit, exactly at any magnitude
    // (BTC-scale unit counts carry more float noise than GRID_EPSILON); an
    // off-grid price steps from the next grid price in the direction of travel.
    let base = if from_grid_units(nearest, grid) == current_price {
        nearest
    } else if direction > 0. {
        (current + GRID_EPSILON).floor()
    } else {
        (current - GRID_EPSILON).ceil()
    };
    from_grid_units(base + direction * steps, grid)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::core::context::tests::context;
    use crate::types::{Bar, LibrarySymbolInfo};

    const NOW_SECONDS: f64 = 1_700_000_000.;

    fn make_context(minmov: f64, pricescale: f64) -> ChartContext {
        let mut ctx = context();
        ctx.symbol_info = Some(LibrarySymbolInfo { minmov, pricescale, ..LibrarySymbolInfo::default() });
        ctx.bars = (0..10)
            .map(|i| Bar {
                time: (NOW_SECONDS + i as f64 * 60.) * 1000.,
                open: 100.,
                high: 102.,
                low: 99.,
                close: 101.,
                volume: Some(10.),
            })
            .collect();
        ctx
    }

    fn at(price: f64) -> TradingLineOptions {
        TradingLineOptions { price: Some(price), ..TradingLineOptions::default() }
    }

    fn stepped(price: f64, step: f64) -> TradingLineOptions {
        TradingLineOptions { price_step: Some(step), ..at(price) }
    }

    use TradingMovePhase::{Moved, Moving};
    use TradingMoveReason::{Api, Drag, Keyboard};

    // tests/stores-contract.mjs, "Trading: tick rounding".
    #[test]
    fn moves_land_on_the_symbol_tick() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        let events: Rc<RefCell<Vec<TradingLineEvent>>> = Rc::default();
        let sink = Rc::clone(&events);
        let order = store
            .create(
                &mut ctx,
                TradingLineOptions {
                    side: Some(TradingSide::Buy),
                    on_change: Some(Rc::new(move |e: &TradingLineEvent| sink.borrow_mut().push(e.clone()))),
                    ..at(101.5)
                },
            )
            .unwrap();
        let tick = 1. / 100.;
        let mut naive = 101.5;
        for _ in 0..7 {
            naive += tick;
        }
        assert_ne!(naive, 101.57, "naive tick accumulation drifts, so the next check is meaningful");
        for _ in 0..7 {
            let price = store.get(&order).unwrap().price;
            store.move_line(&ctx, &order, price + tick, Moved, Keyboard).unwrap();
        }
        assert_eq!(store.get_price(&order), 101.57, "7 keyboard nudges from 101.5 give exactly 101.57");
        let last = events.borrow().last().cloned().unwrap();
        assert!(last.line.price == 101.57 && last.reason == TradingLineEventReason::Keyboard);
        store.move_line(&ctx, &order, store.get_price(&order) - tick * 10., Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&order), 101.47, "a Shift nudge moves ten ticks exactly");

        events.borrow_mut().clear();
        store.move_line(&ctx, &order, 101.23456789, Moving, Drag).unwrap();
        assert!(store.get_price(&order) == 101.23 && events.borrow().last().unwrap().line.price == 101.23);
        store.move_line(&ctx, &order, store.get_price(&order), Moved, Drag).unwrap();
        assert!(store.get_price(&order) == 101.23 && events.borrow().last().unwrap().event_type == TradingLineEventType::Moved);

        store.set_price(&ctx, &order, 101.503).unwrap();
        assert_eq!(store.get_price(&order), 101.503, "API prices are never rounded");
        store.move_line(&ctx, &order, 101.503, Moved, Drag).unwrap();
        assert_eq!(store.get_price(&order), 101.503, "a click never snaps an off-tick API price");
        store.move_line(&ctx, &order, 102.3456, Moving, Drag).unwrap();
        assert_eq!(store.get_price(&order), 102.35, "dragging an off-tick line snaps it onto the grid");
        store.move_line(&ctx, &order, 101.503, Moved, Drag).unwrap();
        assert_eq!(store.get_price(&order), 101.503, "a cancelled drag restores the original off-tick price exactly");
        store.move_line(&ctx, &order, 101.503 + tick, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&order), 101.51, "an up nudge from an off-tick price lands on the next tick above");
        store.set_price(&ctx, &order, 101.503).unwrap();
        store.move_line(&ctx, &order, 101.503 - tick, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&order), 101.5, "a down nudge lands on the next tick below");

        let mut nickel_ctx = make_context(5., 100.);
        let mut nickel = TradingStore::new();
        let line = nickel.create(&mut nickel_ctx, at(100.)).unwrap();
        nickel.move_line(&nickel_ctx, &line, 101.23, Moving, Drag).unwrap();
        assert!(nickel.get_price(&line) == 101.25 && nickel.price_step(&nickel_ctx, &line) == 0.05, "minmov / pricescale is the tick");
        let mut bond_ctx = make_context(1., 32.);
        let mut bond = TradingStore::new();
        let line = bond.create(&mut bond_ctx, at(100.)).unwrap();
        bond.move_line(&bond_ctx, &line, 101.1, Moving, Drag).unwrap();
        assert_eq!(bond.get_price(&line), 101.09375, "fractional pricescales (1/32) round onto their grid");
    }

    // tests/stores-contract.mjs, "Trading: priceStep override".
    #[test]
    fn a_price_step_overrides_the_tick() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        let line = store.create(&mut ctx, stepped(101., 0.25)).unwrap();
        assert_eq!(store.price_step(&ctx, &line), 0.25, "priceStep overrides the symbol tick per line");
        store.move_line(&ctx, &line, 101.3, Moving, Drag).unwrap();
        assert_eq!(store.get_price(&line), 101.25, "drags land on the line's priceStep");
        store.move_line(&ctx, &line, store.get_price(&line) + 0.01, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&line), 101.5, "a one-tick nudge still moves one full priceStep");
        store.move_line(&ctx, &line, store.get_price(&line) - 0.1, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&line), 101.25, "a Shift nudge smaller than priceStep moves one step down");
        store.set_price(&ctx, &line, 101.1).unwrap();
        store.move_line(&ctx, &line, 101.11, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&line), 101.25, "nudging up from off-grid lands on the next step above");
        store.set_price(&ctx, &line, 101.1).unwrap();
        store.move_line(&ctx, &line, 101.09, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&line), 101., "nudging down from off-grid lands on the next step below");
        let tenth = store.create(&mut ctx, stepped(1., 0.1)).unwrap();
        for _ in 0..3 {
            store.move_line(&ctx, &tenth, store.get_price(&tenth) + 0.1, Moved, Keyboard).unwrap();
        }
        assert_eq!(store.get_price(&tenth), 1.3, "decimal steps build prices from integers (1 + 3 x 0.1 === 1.3)");
        for bad in [0., -1., f64::NAN, f64::INFINITY] {
            let error = store.create(&mut ctx, stepped(1., bad)).unwrap_err();
            assert!(error.contains("priceStep must be a positive finite number"), "{error}");
        }
        let bracket = BracketOrderOptions { price_step: Some(-2.), ..BracketOrderOptions::new(TradingSide::Buy, 1.) };
        assert!(store.create_bracket(&mut ctx, bracket).unwrap_err().contains("bracket priceStep"));
        assert_eq!(store.list().len(), 2, "rejected creations leave no partial lines behind");
        let options = BracketOrderOptions {
            stop_loss_price: Some(99.),
            price_step: Some(0.5),
            ..BracketOrderOptions::new(TradingSide::Buy, 100.)
        };
        let bracket = store.create_bracket(&mut ctx, options).unwrap();
        let entry = store.bracket_entry_id(&bracket).unwrap();
        let stop = store.bracket_stop_loss_id(&bracket).unwrap();
        assert!(store.price_step(&ctx, &entry) == 0.5 && store.price_step(&ctx, &stop) == 0.5, "bracket priceStep reaches every leg");
        let grid = price_grid_from_step(0.25, "priceStep").unwrap();
        assert!(grid.numerator == 25. && grid.denominator == 100. && round_to_price_grid(3.38, grid) == 3.5);
    }

    // tests/stores-contract.mjs, "Trading: tiny, fractional and noisy price steps".
    #[test]
    fn tiny_fractional_and_noisy_steps() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        let tiny = store.create(&mut ctx, stepped(1.23e-8, 1e-10)).unwrap();
        assert_eq!(store.price_step(&ctx, &tiny), 1e-10, "a sub-cent priceStep (1e-10) is kept exactly");
        store.move_line(&ctx, &tiny, 1.2401e-8, Moving, Drag).unwrap();
        store.move_line(&ctx, &tiny, store.get_price(&tiny), Moved, Drag).unwrap();
        assert_eq!(store.get_price(&tiny), 1.24e-8, "a drag from 1.23e-8 lands on 1.24e-8, never 0");
        store.move_line(&ctx, &tiny, store.get_price(&tiny) + 1e-10, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&tiny), 1.25e-8, "a nudge on a 1e-10 grid moves one step");
        let odd = store.create(&mut ctx, stepped(3e-9, 1.5e-9)).unwrap();
        assert_eq!(store.price_step(&ctx, &odd), 1.5e-9, "priceStep 1.5e-9 is kept exactly, not widened to 2e-9");
        store.move_line(&ctx, &odd, 5.9e-9, Moving, Drag).unwrap();
        assert_eq!(store.get_price(&odd), 6e-9, "drags land on multiples of 1.5e-9");
        let wei = price_grid_from_step(1e-18, "priceStep").unwrap();
        assert!(wei.numerator == 1. && wei.denominator == 1e18 && round_to_price_grid(2.0000000000000004e-15, wei) == 2e-15);
        let whole = price_grid_from_step(500., "priceStep").unwrap();
        assert!(whole.numerator == 500. && whole.denominator == 1., "whole-number steps are exact grids");

        let third = store.create(&mut ctx, stepped(1., 1. / 3.)).unwrap();
        let grid = price_grid_from_step(1. / 3., "priceStep").unwrap();
        assert!(grid.numerator == 1. && grid.denominator == 3. && store.price_step(&ctx, &third) == 1. / 3.);
        assert!(round_to_price_grid(1., grid) == 1. && round_to_price_grid(10., grid) == 10., "1 and 10 stay exactly on a 1/3 grid");
        store.move_line(&ctx, &third, 1.1, Moving, Drag).unwrap();
        store.move_line(&ctx, &third, 1.1, Moved, Drag).unwrap();
        assert_eq!(store.get_price(&third), 1., "a drag near 1 on a 1/3 grid commits exactly 1");
        store.move_line(&ctx, &third, 1.01, Moved, Keyboard).unwrap();
        store.move_line(&ctx, &third, store.get_price(&third) + 0.01, Moved, Keyboard).unwrap();
        store.move_line(&ctx, &third, store.get_price(&third) + 0.01, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&third), 2., "three nudges on a 1/3 grid from 1 reach exactly 2");

        let noise = store.create(&mut ctx, stepped(1., 0.1 + 0.2)).unwrap_err();
        assert!(noise.contains("looks like floating-point noise") && noise.ends_with("for example 0.3"), "{noise}");
        assert!(store.create(&mut ctx, stepped(1., 1e-23)).unwrap_err().contains("more than 22 decimal places"));
        assert!(store.create(&mut ctx, stepped(1., 1e21)).unwrap_err().contains("too large"));
        let bracket = BracketOrderOptions { price_step: Some(0.1 * 3.), ..BracketOrderOptions::new(TradingSide::Buy, 1.) };
        assert!(store.create_bracket(&mut ctx, bracket).unwrap_err().contains("bracket priceStep"));
    }

    // tests/stores-contract.mjs, "Trading: nudges at BTC scale (pricescale 1e8)".
    #[test]
    fn nudges_are_exact_at_btc_scale() {
        let mut ctx = make_context(1., 1e8);
        let mut store = TradingStore::new();
        // Found by a randomized probe: with a fixed epsilon these on-grid prices
        // floor to the unit below, so a nudge up (or down) did not move at all.
        let up = store.create(&mut ctx, at(39276.48831068)).unwrap();
        store.move_line(&ctx, &up, store.get_price(&up) + 1e-8, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&up), 39276.48831069, "a nudge up moves one satoshi");
        let down = store.create(&mut ctx, at(43149.46306888)).unwrap();
        store.move_line(&ctx, &down, store.get_price(&down) - 1e-8, Moved, Keyboard).unwrap();
        assert_eq!(store.get_price(&down), 43149.46306887, "a nudge down moves one satoshi");
        for start in [65000.12345678, 98765.43210987, 12345678.12345678, 0.00001234] {
            let line = store.create(&mut ctx, at(start)).unwrap();
            let units = js_round(start * 1e8);
            for i in 1..=25 {
                store.move_line(&ctx, &line, store.get_price(&line) + 1e-8, Moved, Keyboard).unwrap();
                assert_eq!(store.get_price(&line), (units + i as f64) / 1e8, "{start} +{i}");
            }
            for i in (0..=24).rev() {
                store.move_line(&ctx, &line, store.get_price(&line) - 1e-8, Moved, Keyboard).unwrap();
                assert_eq!(store.get_price(&line), (units + i as f64) / 1e8, "{start} back to +{i}");
            }
        }
    }

    // tests/stores-contract.mjs, "Trading: callback overloads" (one form here:
    // a closure carries its data and receives the line's snapshot).
    #[test]
    fn adapter_callbacks_fire_in_their_lifecycle() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        let line = store.create(&mut ctx, TradingLineOptions { editable: Some(true), ..at(100.) }).unwrap();
        let calls: Rc<RefCell<Vec<(&str, f64)>>> = Rc::default();
        let data = 7;
        for (slot, name) in [("moving", "moving"), ("move", "move"), ("modify", "modify")] {
            let sink = Rc::clone(&calls);
            let callback = move |line: &TradingLineSnapshot| {
                assert_eq!(data, 7, "the callback carries its data");
                sink.borrow_mut().push((name, line.price));
            };
            match slot {
                "moving" => store.on_moving(&ctx, &line, callback),
                "move" => store.on_move(&ctx, &line, callback),
                _ => store.on_modify(&ctx, &line, callback),
            }
        }
        store.move_line(&ctx, &line, 100.5, Moving, Drag).unwrap();
        store.move_line(&ctx, &line, 100.5, Moved, Drag).unwrap();
        store.modify(&ctx, &line);
        assert_eq!(*calls.borrow(), vec![("moving", 100.5), ("move", 100.5), ("modify", 100.5)], "onMoving/onMove/onModify all fire");

        let cancelled: Rc<RefCell<Option<TradingLineStatus>>> = Rc::default();
        let sink = Rc::clone(&cancelled);
        store.on_cancel(&ctx, &line, move |line| *sink.borrow_mut() = Some(line.status));
        ctx.take_events();
        store.cancel(&mut ctx, &line);
        assert_eq!(*cancelled.borrow(), Some(TradingLineStatus::Working), "onCancel runs before the line is cancelled");
        let events: Vec<String> = ctx
            .take_events()
            .into_iter()
            .filter_map(|e| match e {
                ChartEvent::Trading { event, .. } => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(events, vec!["cancelled", "removed"], "programmatic cancel matches the on-chart cancel lifecycle");
        assert!(store.get(&line).is_none());

        let single = store.create(&mut ctx, at(100.)).unwrap();
        store.on_move(&ctx, &single, |_| panic!("broker offline"));
        store.set_price(&ctx, &single, 102.).unwrap();
        let errors = store.take_errors();
        assert!(
            store.get_price(&single) == 102. && errors.len() == 1 && errors[0].contains("onMove callback threw: broker offline"),
            "a panicking callback is reported and cannot corrupt state: {errors:?}"
        );
    }

    // tests/stores-contract.mjs, "Trading: per-instance ids".
    #[test]
    fn trading_ids_come_from_the_chart() {
        let (mut first_ctx, mut second_ctx) = (make_context(1., 100.), make_context(1., 100.));
        let (mut first, mut second) = (TradingStore::new(), TradingStore::new());
        first.create(&mut first_ctx, TradingLineOptions { kind: Some(TradingLineKind::Position), ..Default::default() }).unwrap();
        assert_eq!(first.create(&mut first_ctx, TradingLineOptions::default()).unwrap(), "order_2");
        assert_eq!(second.create(&mut second_ctx, TradingLineOptions::default()).unwrap(), "order_1");
        first.create(&mut first_ctx, TradingLineOptions { id: Some("order_40".into()), ..Default::default() }).unwrap();
        assert_eq!(first.create(&mut first_ctx, TradingLineOptions::default()).unwrap(), "order_41", "host ids are reserved");
        let bracket = second.create_bracket(&mut second_ctx, BracketOrderOptions::new(TradingSide::Sell, 10.)).unwrap();
        assert!(bracket == "bracket_2" && second.bracket_entry_id(&bracket).unwrap() == "bracket_2:entry");
        let duplicate = first.create(&mut first_ctx, TradingLineOptions { id: Some("order_40".into()), ..Default::default() });
        assert!(duplicate.unwrap_err().contains("duplicate trading line id: order_40"));
        let line = first.get("order_2").unwrap();
        assert!(line.price == 101. && line.text == "Order" && line.line_style == 2, "defaults: latest close, kind label, dashed");
        assert_eq!((line.tooltip.as_str(), line.cancel_tooltip.as_str()), ("Order at price", "Cancel order"));
    }

    // tests/financial-runtime.mjs: bracket orders.
    #[test]
    fn brackets_link_their_legs() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        type Changes = Vec<(String, Option<String>)>;
        let changes: Rc<RefCell<Changes>> = Rc::default();
        let sink = Rc::clone(&changes);
        let options = BracketOrderOptions {
            stop_loss_price: Some(98.),
            take_profit_price: Some(104.),
            quantity: Some(2.into()),
            currency: Some("USD".into()),
            on_change: Some(Rc::new(move |snapshot: &BracketOrderSnapshot, event: &TradingLineEvent| {
                sink.borrow_mut().push((snapshot.id.clone(), event.line.group_id.clone()));
            })),
            ..BracketOrderOptions::new(TradingSide::Buy, 100.)
        };
        let bracket = store.create_bracket(&mut ctx, options).unwrap();
        let stop = store.bracket_stop_loss_id(&bracket).unwrap();
        assert_eq!(store.get(&stop).unwrap().side, TradingSide::Sell, "long bracket exits use the opposite side");
        let snapshot = store.bracket_snapshot(&bracket).unwrap();
        assert_eq!(snapshot.risk_reward_ratio, Some(2.), "risk/reward from the linked SL and TP lines");
        assert_eq!((snapshot.quantity.as_str(), snapshot.currency.as_str()), ("2", "USD"));
        store.set_bracket_stop_loss_price(&mut ctx, &bracket, 99.).unwrap();
        assert_eq!(store.bracket_snapshot(&bracket).unwrap().risk_reward_ratio, Some(4.), "fluent updates recalculate risk/reward");
        assert_eq!(*changes.borrow(), vec![(bracket.clone(), Some(bracket.clone()))], "and notify once, naming the bracket");
        assert_eq!(store.get(&stop).unwrap().text, "Stop loss");
        let entry = store.bracket_entry_id(&bracket).unwrap();
        assert_eq!((store.get(&entry).unwrap().text.as_str(), store.get(&entry).unwrap().kind), ("Long", TradingLineKind::Position));
        store.set_bracket_quantity(&ctx, &bracket, "3");
        assert!(store.get(&stop).unwrap().quantity == "3" && store.bracket_snapshot(&bracket).unwrap().quantity == "3");

        store.remove_bracket(&mut ctx, &bracket);
        assert!(store.get(&entry).is_none() && store.list().is_empty(), "removing a bracket clears every linked line");

        let expandable = store.create_bracket(&mut ctx, BracketOrderOptions::new(TradingSide::Sell, 101.)).unwrap();
        store.set_bracket_stop_loss_price(&mut ctx, &expandable, 103.).unwrap();
        store.set_bracket_take_profit_price(&mut ctx, &expandable, 97.).unwrap();
        let stop = store.bracket_stop_loss_id(&expandable).unwrap();
        assert!(store.get_price(&stop) == 103. && store.bracket_snapshot(&expandable).unwrap().risk_reward_ratio == Some(2.));
        store.remove_bracket(&mut ctx, &expandable);
        store.set_bracket_stop_loss_price(&mut ctx, &expandable, 105.).unwrap();
        store.set_bracket_take_profit_price(&mut ctx, &expandable, 95.).unwrap();
        assert!(store.get(&stop).is_none() && store.list().is_empty(), "a removed bracket cannot resurrect orphaned exits");

        let invalid = BracketOrderOptions {
            id: Some("invalid-bracket".into()),
            stop_loss_price: Some(f64::NAN),
            ..BracketOrderOptions::new(TradingSide::Buy, 100.)
        };
        assert!(store.create_bracket(&mut ctx, invalid).is_err());
        assert!(store.get("invalid-bracket:entry").is_none(), "invalid bracket input leaves no partial entry");

        // Cancelling a leg cancels the bracket.
        let cancelled: Rc<RefCell<u32>> = Rc::default();
        let sink = Rc::clone(&cancelled);
        let options = BracketOrderOptions {
            take_profit_price: Some(110.),
            on_cancel: Some(Rc::new(move |_: &BracketOrderSnapshot| *sink.borrow_mut() += 1)),
            ..BracketOrderOptions::new(TradingSide::Buy, 100.)
        };
        let bracket = store.create_bracket(&mut ctx, options).unwrap();
        let take_profit = store.bracket_take_profit_id(&bracket).unwrap();
        ctx.selected_trading_line_id = Some(take_profit.clone());
        store.cancel(&mut ctx, &take_profit);
        assert!(*cancelled.borrow() == 1 && store.list().is_empty() && store.bracket_snapshot(&bracket).is_none());
        assert!(ctx.selected_trading_line_id.is_none(), "removing the selected line clears the selection");
    }

    #[test]
    fn auto_scale_takes_positive_included_prices() {
        let mut ctx = make_context(1., 100.);
        let mut store = TradingStore::new();
        store.create(&mut ctx, at(100.)).unwrap();
        store.create(&mut ctx, TradingLineOptions { include_in_auto_scale: Some(false), ..at(200.) }).unwrap();
        store.create(&mut ctx, at(-5.)).unwrap();
        assert_eq!(store.auto_scale_prices(), vec![100.]);
        let line = store.create(&mut ctx, TradingLineOptions { line_width: Some(0.2), ..at(1.) }).unwrap();
        assert_eq!(store.get(&line).unwrap().line_width, 1., "widths are at least one pixel");
        store.set_line_width(&ctx, &line, f64::NAN);
        store.set_line_width(&ctx, &line, 3.);
        assert_eq!(store.get(&line).unwrap().line_width, 3.);
        assert!(store.move_line(&ctx, &line, f64::NAN, Moved, Api).unwrap_err().contains("must be finite"));
        assert!(store.move_line(&ctx, "gone", 1., Moved, Api).unwrap().is_nan(), "a gone line moves to NaN");
    }
}
