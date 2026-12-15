//! The order panel of a token's desk, on the local engine, for every wallet
//! the sidebar ticked; laid out as the old web app's trading panel
//! (`order.rs`). The amount is each wallet's: `0.5` for each of them, or
//! `50%` of what each can spend; turned over, it is what each one gets (a
//! buy of an exact number of tokens, a sell for an exact amount). Every
//! 150 ms each wallet's swap is quoted on the book the streams keep, and the
//! panel drawn again when a quote changed. The click routes again and builds
//! one swap per wallet on one blockhash; the device shows them in one review,
//! and once it is approved they are sent together, each followed on its own.
//! A quick amount is such an order at once, at its amount. No more wallets
//! than the plan's trading wallets are in an order: those ticked past the
//! cap are left out, said why, whatever `desktop.json` holds. Under the button,
//! what the wallets bought and sold of the token, what they hold, and the
//! difference, from their trades on it.

use std::collections::HashSet;
use std::time::Duration;

use dad_desktop_engine::api::{Answer, Trade as Fill};
use dad_desktop_engine::{Address, Ask, Direction, Lane, NoRoute, Progress, Query, Route, SwapWatch, USDC, USDT, WSOL};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::assets;
use crate::order::{self, PresetTarget};
use crate::prefs;
use crate::shell::{pick, Desk};
use crate::theme::{Pal, Palette};
use crate::ui::{self, TipExt as _};
use crate::fmt;
use crate::zoom::px;

/// SOL kept back for fees when the trader pays with everything.
const SOL_RESERVE: u64 = 10_000_000;
/// The panel refuses past this price impact, or past the slippage when that
/// is set higher.
const MAX_IMPACT: f64 = 0.5;
/// A sell's presets: shares of what each wallet holds.
pub const SELL_PRESETS: [&str; 4] = ["25%", "50%", "75%", "100%"];
/// The trades of a wallet on the token its figures are added up from.
const PNL_TRADES: u32 = 200;

/// A buy's presets: amounts of what it is paid with.
pub fn buy_presets(counter: &Address) -> [&'static str; 4] {
    if *counter == WSOL {
        ["0.1", "0.5", "1", "5"]
    } else {
        ["10", "50", "100", "500"]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

/// What the amount field counts: what each wallet spends (exact in), or
/// what it gets (exact out).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counts {
    Spent,
    Got,
}

/// What the amount field says, for each wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amount {
    /// Atoms of what it counts.
    Each(u64),
    /// Of what the wallet can spend, in basis points.
    Share(u64),
}

/// `"0.5"` in atoms of `decimals`, or `"50%"`.
pub fn read_amount(text: &str, decimals: u8) -> Option<Amount> {
    let t = text.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v: f64 = pct.trim().replace(',', ".").parse().ok()?;
        return (v > 0. && v <= 100.).then(|| Amount::Share((v * 100.).round() as u64));
    }
    fmt::parse_amount(t, decimals).map(Amount::Each)
}

/// Why a wallet ticked is left out of the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// It has none of what the order spends.
    Empty,
    /// Less than the amount.
    Short,
    /// Its balance is not known yet, and the amount is a share of it.
    Unknown,
    /// Ticked past the plan's trading wallets.
    OverCap,
}

/// The wallets an order goes from, and those it leaves out for the plan's
/// cap: the ticks of `desktop.json`, whatever they are, held to `cap`.
pub fn order_wallets(vault: &[String], ticked: &[String], cap: usize) -> (Vec<String>, Vec<(String, Skip)>) {
    let (trading, over) = crate::sidebar::picked(vault, ticked, cap);
    (trading, over.into_iter().map(|w| (w, Skip::OverCap)).collect())
}

/// A wallet's part of the order: its swap as asked, and its quote.
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub wallet: String,
    pub ask: Ask,
    pub quote: Result<Route, NoRoute>,
}

/// A wallet's swap on its way.
pub struct Sending {
    pub wallet: String,
    rx: SwapWatch,
    pub progress: Progress,
}

pub struct Trade {
    pub side: Side,
    /// What the token is bought with or sold for: wSOL, USDC or USDT.
    pub counter: Address,
    pub slippage_bps: u32,
    /// What the amount counts, a side each.
    pub buy_counts: Counts,
    pub sell_counts: Counts,
    /// The side's changes, for its pill to slide.
    pub flips: u32,
    /// The figures under the button in dollars, else in SOL.
    pub pnl_usd: bool,
    /// The order as typed: one leg per wallet that can pay it.
    pub legs: Vec<Leg>,
    /// The wallets ticked that cannot, and why.
    pub skipped: Vec<(String, Skip)>,
    /// Every leg as one swap: the price impact they make together, since
    /// they land one after the other.
    pub together: Option<Result<Route, NoRoute>>,
    /// What the amount typed would get, in whole units of the other side,
    /// when no wallet can pay it: quoted all the same, so the panel says it
    /// before a wallet is funded.
    pub preview: Option<f64>,
    /// The last order sent, a swap per wallet.
    pub swaps: Vec<Sending>,
    /// Its outcome already told in a toast.
    told: bool,
    /// The wallets and quote box's menu is open.
    picker: bool,
    /// The pointer is over the box: a press there is the box's, not one
    /// outside the open menu.
    picker_hot: bool,
}

impl Trade {
    pub fn new() -> Trade {
        Trade {
            side: Side::Buy,
            counter: WSOL,
            slippage_bps: 1_000,
            buy_counts: Counts::Spent,
            sell_counts: Counts::Spent,
            flips: 0,
            pnl_usd: false,
            legs: Vec::new(),
            skipped: Vec::new(),
            together: None,
            preview: None,
            swaps: Vec::new(),
            told: true,
            picker: false,
            picker_hot: false,
        }
    }

    /// Another token: what was typed goes; the slippage, the counter and
    /// what the amount counts stay.
    pub fn reset(&mut self) {
        let busy = self.busy();
        let (swaps, told) = (std::mem::take(&mut self.swaps), self.told);
        let kept = Trade {
            slippage_bps: self.slippage_bps,
            counter: self.counter,
            buy_counts: self.buy_counts,
            sell_counts: self.sell_counts,
            pnl_usd: self.pnl_usd,
            ..Trade::new()
        };
        *self = kept;
        // Swaps on their way keep being followed.
        if busy {
            self.swaps = swaps;
            self.told = told;
        }
    }

    pub fn busy(&self) -> bool {
        self.swaps.iter().any(|s| on_its_way(&s.progress))
    }

    /// What the amount counts on the side on screen.
    pub fn counts(&self) -> Counts {
        match self.side {
            Side::Buy => self.buy_counts,
            Side::Sell => self.sell_counts,
        }
    }

    /// The figure every leg asks, if they all ask the same.
    fn each(&self) -> Option<u64> {
        let first = self.legs.first()?.ask.amount;
        self.legs.iter().all(|l| l.ask.amount == first).then_some(first)
    }
}

pub fn on_its_way(p: &Progress) -> bool {
    matches!(p, Progress::Building | Progress::Review | Progress::Sent { .. })
}

pub fn counter_label(m: &Address) -> &'static str {
    if *m == USDC {
        "USDC"
    } else if *m == USDT {
        "USDT"
    } else {
        "SOL"
    }
}

/// What the token can be bought with and sold for.
const COUNTERS: [Address; 3] = [WSOL, USDC, USDT];

/// What the wallets did on the token, from their trades on it, and what
/// they hold of it now.
struct Pnl {
    bought_sol: f64,
    bought_usd: f64,
    sold_sol: f64,
    sold_usd: f64,
    held: f64,
    /// The token's last price, in SOL and in dollars.
    price_sol: Option<f64>,
    price_usd: Option<f64>,
}

impl Desk {
    /// A wallet's atoms of `mint`, `Some(0)` when it has none.
    pub fn atoms_of(&self, wallet: &str, mint: &str) -> Option<u64> {
        self.holdings_of(wallet)
            .map(|h| h.iter().find(|h| h.mint == mint).map_or(0, |h| h.atoms))
    }

    /// What a wallet has of the side it spends.
    pub fn spendable(&self, wallet: &str, mint: &Address) -> Option<u64> {
        if *mint == WSOL {
            self.lamports_of(wallet).map(|l| l.saturating_sub(SOL_RESERVE))
        } else {
            self.atoms_of(wallet, &mint.to_string())
        }
    }

    /// A mint's face, `size` wide: SOL's own logo, else the mint's.
    pub fn mint_face(&self, mint: &Address, name: &str, size: f32, p: &Palette) -> AnyElement {
        if *mint == WSOL {
            img(assets::solana()).size(px(size)).flex_none().into_any_element()
        } else {
            self.token_logo(&mint.to_string(), name, size, p)
        }
    }

    /// The legs of an order of `text` for each wallet, counting `counts`:
    /// one per wallet that can pay it, the others left out with why.
    fn order_legs(&self, side: Side, token: Address, text: &str, counts: Counts) -> (Vec<Leg>, Vec<(String, Skip)>) {
        let counter = self.trade.counter;
        let (input, output) = match side {
            Side::Buy => (counter, token),
            Side::Sell => (token, counter),
        };
        let (mode, counted) = match counts {
            Counts::Spent => (Direction::ExactIn, input),
            Counts::Got => (Direction::ExactOut, output),
        };
        let mut legs: Vec<Leg> = Vec::new();
        let mut skipped = Vec::new();
        let Some(amount) = self.engine.decimals(&counted).and_then(|d| read_amount(text, d)) else {
            return (legs, skipped);
        };
        // A share is of what is spent.
        if counts == Counts::Got && matches!(amount, Amount::Share(_)) {
            return (legs, skipped);
        }
        let (trading, over) = order_wallets(&self.own_wallets(), &self.prefs.trading, self.trading_cap());
        skipped.extend(over);
        for wallet in trading {
            let have = self.spendable(&wallet, &input);
            if have == Some(0) {
                skipped.push((wallet, Skip::Empty));
                continue;
            }
            let atoms = match (amount, have) {
                (Amount::Each(a), Some(h)) if counts == Counts::Spent && a > h => {
                    skipped.push((wallet, Skip::Short));
                    continue;
                }
                // Not known yet: the device and the chain say.
                (Amount::Each(a), _) => a,
                (Amount::Share(bps), Some(h)) => (h as u128 * bps as u128 / 10_000) as u64,
                (Amount::Share(_), None) => {
                    skipped.push((wallet, Skip::Unknown));
                    continue;
                }
            };
            if atoms == 0 {
                skipped.push((wallet, Skip::Empty));
                continue;
            }
            let ask = Ask {
                input,
                output,
                amount: atoms,
                mode,
                slippage_bps: self.trade.slippage_bps,
                only_direct: false,
            };
            // The same amount is the same route: quoted once.
            let quote = match legs.iter().find(|l| l.ask == ask) {
                Some(l) => l.quote.clone(),
                None => self.engine.quote(&ask),
            };
            // What it gets is known; what it pays, once quoted.
            if let (Counts::Got, Ok(r), Some(h)) = (counts, &quote, have) {
                if r.in_amount > h {
                    skipped.push((wallet, Skip::Short));
                    continue;
                }
            }
            legs.push(Leg { wallet, ask, quote });
        }
        (legs, skipped)
    }

    /// What `text` would get when no wallet can pay it, in whole units of
    /// the side it does not count: the amount quoted as if one could.
    fn order_preview(&self, side: Side, token: Address, text: &str, counts: Counts) -> Option<f64> {
        let counter = self.trade.counter;
        let (input, output) = match side {
            Side::Buy => (counter, token),
            Side::Sell => (token, counter),
        };
        let (mode, counted, other) = match counts {
            Counts::Spent => (Direction::ExactIn, input, output),
            Counts::Got => (Direction::ExactOut, output, input),
        };
        let Amount::Each(amount) = self.engine.decimals(&counted).and_then(|d| read_amount(text, d))? else {
            return None;
        };
        if amount == 0 {
            return None;
        }
        let ask = Ask { input, output, amount, mode, slippage_bps: self.trade.slippage_bps, only_direct: false };
        let r = self.engine.quote(&ask).ok()?;
        let atoms = match counts {
            Counts::Spent => r.out_amount,
            Counts::Got => r.in_amount,
        };
        Some(atoms as f64 / 10f64.powi(self.engine.decimals(&other)? as i32))
    }

    /// Every leg as one swap, when there are several.
    fn order_together(&self, legs: &[Leg]) -> Option<Result<Route, NoRoute>> {
        (legs.len() > 1).then(|| {
            let total = legs.iter().map(|l| l.ask.amount).fold(0u64, u64::saturating_add);
            self.engine.quote(&Ask { amount: total, ..legs[0].ask })
        })
    }

    /// The order quoted again on the book, a leg per wallet; whether it
    /// changed.
    pub fn trade_tick(&mut self, mint: &str, cx: &mut Context<Self>) -> bool {
        let Ok(token) = mint.parse::<Address>() else {
            self.engine.watch(&[]);
            return false;
        };
        self.engine.watch(&[token, self.trade.counter]);
        let text = self.amount.read(cx).value();
        let (legs, skipped) = self.order_legs(self.trade.side, token, &text, self.trade.counts());
        let together = self.order_together(&legs);
        let preview = if legs.is_empty() { self.order_preview(self.trade.side, token, &text, self.trade.counts()) } else { None };
        let changed = legs != self.trade.legs
            || skipped != self.trade.skipped
            || together != self.trade.together
            || preview != self.trade.preview;
        self.trade.legs = legs;
        self.trade.skipped = skipped;
        self.trade.together = together;
        self.trade.preview = preview;
        changed
    }

    /// Follow the swaps on their way, and tell their end once, all
    /// together; whether one moved.
    pub fn trade_progress(&mut self) -> bool {
        let mut moved = false;
        let mut dropped = false;
        for s in &mut self.trade.swaps {
            let now = s.rx.borrow().clone();
            if s.progress == now {
                continue;
            }
            // Its slot lost: back on its way, and its landing told again.
            if matches!(s.progress, Progress::Landed { .. }) && matches!(now, Progress::Sent { .. }) {
                dropped = true;
            }
            s.progress = now;
            moved = true;
        }
        if !moved {
            return false;
        }
        let p = if self.dark == Some(false) { Palette::light() } else { Palette::dark() };
        if dropped {
            self.trade.told = false;
            self.toast("A slot was dropped: sending again", p.warning, None);
        }
        if self.trade.told || self.trade.busy() {
            return true;
        }
        self.trade.told = true;
        let landed: Vec<String> = self
            .trade
            .swaps
            .iter()
            .filter_map(|s| match &s.progress {
                Progress::Landed { signature, .. } => Some(signature.clone()),
                _ => None,
            })
            .collect();
        let failed: Vec<(Option<String>, String)> = self
            .trade
            .swaps
            .iter()
            .filter_map(|s| match &s.progress {
                Progress::Failed { signature, why } => Some((signature.clone(), why.clone())),
                _ => None,
            })
            .collect();
        let tx = |s: &str| format!("https://solscan.io/tx/{s}");
        match (landed.as_slice(), failed.as_slice()) {
            ([one], []) => self.toast("Swap landed", p.success, Some(tx(one))),
            (_, []) => self.toast(format!("{} swaps landed", landed.len()), p.success, None),
            ([], [(signature, why)]) => self.toast(fmt::first_line(why), p.danger, signature.as_deref().map(tx)),
            ([], [(_, why), ..]) => {
                self.toast(format!("{} swaps failed: {}", failed.len(), fmt::first_line(why)), p.danger, None)
            }
            (_, [(signature, why), ..]) => self.toast(
                format!("{} landed, {} failed: {}", landed.len(), failed.len(), fmt::first_line(why)),
                p.warning,
                signature.as_deref().map(tx),
            ),
        }
        // Streamed, the balances move on their own.
        if !landed.is_empty() && !self.engine.balances_streamed() {
            let all: Vec<String> = self.dev.wallets.iter().map(|w| w.address.clone()).collect();
            self.engine.queries().refresh(&Query::Lamports(all));
            for s in &self.trade.swaps {
                self.engine.queries().refresh(&Query::Holdings(s.wallet.clone()));
            }
        }
        true
    }

    fn do_swap(&mut self, cx: &mut Context<Self>) {
        let legs: Vec<(Address, Ask)> = self
            .trade
            .legs
            .iter()
            .filter_map(|l| Some((l.wallet.parse().ok()?, l.ask)))
            .collect();
        self.send_swaps(legs, cx);
    }

    /// One swap per `(wallet, ask)`, followed as the panel's order: its
    /// progress on the big button, its outcome in a toast. A wallet past the
    /// plan's cap is left out, said in a toast: whatever asked for it.
    pub fn send_swaps(&mut self, legs: Vec<(Address, Ask)>, cx: &mut Context<Self>) {
        let wallets: Vec<String> = legs.iter().map(|(w, _)| w.to_string()).collect();
        let fits = crate::sidebar::within_cap(&self.trading(), self.trading_cap(), &wallets);
        let n = legs.len();
        let legs: Vec<(Address, Ask)> = legs.into_iter().zip(fits).filter_map(|(l, ok)| ok.then_some(l)).collect();
        if legs.len() < n {
            let p = cx.pal();
            self.toast(self.cap_hint(), p.warning, None);
            cx.notify();
        }
        // A second click before the button greys out is not a second order.
        if legs.is_empty() || self.trade.busy() {
            return;
        }
        let rxs = self.engine.swap(legs.clone());
        self.trade.swaps = legs
            .iter()
            .zip(rxs)
            .map(|((wallet, _), rx)| {
                let progress = rx.borrow().clone();
                Sending {
                    wallet: wallet.to_string(),
                    rx,
                    progress,
                }
            })
            .collect();
        self.trade.told = false;
        cx.notify();
    }

    /// A quick amount, at once: `value` of the counter for each wallet on a
    /// buy, that share of what each holds on a sell. What would refuse the
    /// big button refuses it, in a toast.
    fn quick_order(&mut self, mint: &str, symbol: &str, value: &str, cx: &mut Context<Self>) {
        let Ok(token) = mint.parse::<Address>() else { return };
        let Some(v) = order::draw(value) else { return };
        let side = self.trade.side;
        let text = match side {
            Side::Buy => v,
            Side::Sell => format!("{v}%"),
        };
        let p = cx.pal();
        let spent = match side {
            Side::Buy => self.trade.counter,
            Side::Sell => token,
        };
        if self.engine.decimals(&spent).is_none() {
            self.toast("The market is still loading", p.warning, None);
            return cx.notify();
        }
        let (legs, skipped) = self.order_legs(side, token, &text, Counts::Spent);
        let together = self.order_together(&legs);
        if let Err(why) = self.trade_blocked().map_or(Ok(()), Err).and_then(|_| {
            self.order_check(side, Counts::Spent, symbol, &legs, &skipped, together.as_ref())
        }) {
            self.toast(why, p.warning, None);
            return cx.notify();
        }
        let legs = legs.iter().filter_map(|l| Some((l.wallet.parse().ok()?, l.ask))).collect();
        self.send_swaps(legs, cx);
    }

    fn set_amount(&mut self, s: String, window: &mut Window, cx: &mut Context<Self>) {
        self.amount.update(cx, |st, cx| st.set_value(s, window, cx));
    }

    fn set_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if self.trade.side != side {
            self.trade.side = side;
            self.trade.flips += 1;
            self.set_amount(String::new(), window, cx);
            self.retarget_presets(window, cx);
        }
        cx.notify();
    }

    /// The amount turned over: what is spent, or what is got. What was typed
    /// meant the other, and goes.
    fn flip_counts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = match self.trade.side {
            Side::Buy => &mut self.trade.buy_counts,
            Side::Sell => &mut self.trade.sell_counts,
        };
        *c = if *c == Counts::Spent { Counts::Got } else { Counts::Spent };
        self.set_amount(String::new(), window, cx);
        cx.notify();
    }

    fn set_counter(&mut self, m: Address, window: &mut Window, cx: &mut Context<Self>) {
        if m == self.trade.counter {
            return;
        }
        self.trade.counter = m;
        // The figure typed was of the other counter.
        let counted_counter = match self.trade.side {
            Side::Buy => self.trade.counts() == Counts::Spent,
            Side::Sell => self.trade.counts() == Counts::Got,
        };
        if counted_counter {
            self.set_amount(String::new(), window, cx);
        }
        self.retarget_presets(window, cx);
        cx.notify();
    }

    fn toggle_token_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editing = self.preset_edit.is_some_and(|t| t.token());
        self.edit_presets((!editing).then(|| self.token_target()), window, cx);
    }

    /// The order's slippage, kept: held within the signer's cap (Settings ›
    /// Signing), since a swap past it would only be refused. The field shows
    /// what was kept.
    fn set_slippage(&mut self, bps: u32, window: &mut Window, cx: &mut Context<Self>) {
        let bps = bps.clamp(prefs::SLIPPAGE_CAP_FLOOR, self.prefs.max_slippage_bps as u32);
        if bps != self.trade.slippage_bps {
            self.trade.slippage_bps = bps;
            self.prefs.slippage_bps = bps;
            self.prefs.save();
        }
        self.show_settings(window, cx);
        cx.notify();
    }

    /// The slippage field, kept on Enter or on leaving it; one that does not
    /// read goes back to the slippage in force.
    pub fn save_slippage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = prefs::parse_percent_bps(&self.slippage.read(cx).value());
        self.set_slippage(typed.unwrap_or(self.trade.slippage_bps), window, cx);
    }

    /// Why no wallet trades: none in the vault, or none ticked.
    pub fn no_trading(&self) -> Option<String> {
        if !self.trading().is_empty() {
            return None;
        }
        Some(if self.dev.wallets.is_empty() {
            "Add a wallet".into()
        } else {
            "Tick a wallet to trade".into()
        })
    }

    /// Why no order goes now, whatever is typed: no wallet, the plan, an
    /// order on its way.
    fn trade_blocked(&self) -> Option<String> {
        if let Some(why) = self.no_trading() {
            return Some(why);
        }
        // The plan's word, once the server said it.
        if !self.plan.open(Lane::Send) {
            return Some("Sending is not on your plan".into());
        }
        let states = || self.trade.swaps.iter().map(|s| &s.progress);
        if states().any(|p| matches!(p, Progress::Review)) {
            return Some("Approve in the review".into());
        }
        if states().any(|p| matches!(p, Progress::Building)) {
            return Some("Building…".into());
        }
        if states().any(|p| matches!(p, Progress::Sent { .. })) {
            return Some("Confirming…".into());
        }
        None
    }

    /// Why these legs do not go: none can pay, a leg has no route, the
    /// price impact is too high.
    fn order_check(
        &self,
        side: Side,
        counts: Counts,
        symbol: &str,
        legs: &[Leg],
        skipped: &[(String, Skip)],
        together: Option<&Result<Route, NoRoute>>,
    ) -> Result<(), String> {
        let spend = match side {
            Side::Buy => counter_label(&self.trade.counter).to_string(),
            Side::Sell => symbol.to_string(),
        };
        let Some(first) = legs.first() else {
            // Past the cap is no reason of the wallets that trade.
            let skipped: Vec<&(String, Skip)> = skipped.iter().filter(|(_, s)| *s != Skip::OverCap).collect();
            if skipped.is_empty() {
                return Err(if counts == Counts::Got { "Enter what each wallet gets".into() } else { "Enter an amount".into() });
            }
            let empty = skipped.iter().all(|(_, s)| *s == Skip::Empty);
            let unknown = skipped.iter().all(|(_, s)| *s == Skip::Unknown);
            let anywhere = if self.trading().len() > 1 { " in any wallet" } else { "" };
            return Err(if unknown {
                "Reading the balances…".into()
            } else if empty && side == Side::Sell {
                format!("No {symbol} to sell{anywhere}")
            } else if empty {
                format!("No {spend} to spend{anywhere}")
            } else {
                format!("Not enough {spend}{anywhere}")
            });
        };
        for leg in legs {
            if let Err(e) = &leg.quote {
                let words = fmt::no_route(e);
                return Err(if words.is_empty() { "Enter an amount".into() } else { words });
            }
        }
        let impact = match together {
            Some(Ok(r)) => r.impact,
            _ => first.quote.as_ref().map_or(0., |r| r.impact),
        };
        // The trader's own slippage widens the limit: one set past it says
        // a thin pool is wanted, and the bound of the slippage still holds.
        let limit = MAX_IMPACT.max(self.trade.slippage_bps as f64 / 10_000.);
        if impact >= limit {
            return Err(format!("Price impact too high ({:.0}%)", impact * 100.));
        }
        Ok(())
    }

    /// What the big button says, and whether it swaps.
    fn trade_action(&self, symbol: &str) -> (String, bool) {
        let t = &self.trade;
        if let Some(why) = self.trade_blocked() {
            return (why, false);
        }
        let counts = t.counts();
        if let Err(why) = self.order_check(t.side, counts, symbol, &t.legs, &t.skipped, t.together.as_ref()) {
            // No wallet can pay: what the amount would get, all the same.
            let counter = counter_label(&t.counter);
            let other = match (t.side, counts) {
                (Side::Buy, Counts::Spent) | (Side::Sell, Counts::Got) => symbol,
                (Side::Sell, Counts::Spent) | (Side::Buy, Counts::Got) => counter,
            };
            return match t.preview {
                Some(v) => (format!("{why} · ≈ {} {other}", fmt::num(v)), false),
                None => (why, false),
            };
        }
        let first = &t.legs[0];
        let counter = counter_label(&t.counter);
        let (verb, named) = match (t.side, counts) {
            (Side::Buy, Counts::Spent) => ("Buy", counter),
            (Side::Buy, Counts::Got) => ("Buy", symbol),
            (Side::Sell, Counts::Spent) => ("Sell", symbol),
            (Side::Sell, Counts::Got) => ("Sell for", counter),
        };
        let counted = match counts {
            Counts::Spent => first.ask.input,
            Counts::Got => first.ask.output,
        };
        let figure = |a: u64| self.engine.decimals(&counted).map_or_else(|| a.to_string(), |d| fmt::atoms(a, d));
        let legs = t.legs.len();
        // Buying an amount of the counter: the button shows the tokens
        // the quotes expect to deliver, not the amount spent.
        if (t.side, counts) == (Side::Buy, Counts::Spent) {
            let routes: Option<Vec<&Route>> = t.legs.iter().map(|l| l.quote.as_ref().ok()).collect();
            let expected = routes
                .map(|r| r.iter().map(|r| r.out_amount).fold(0u64, u64::saturating_add))
                .zip(self.engine.decimals(&first.ask.output));
            if let Some((out, d)) = expected {
                let label = format!("Buy {} {symbol}", fmt::num(out as f64 / 10f64.powi(d as i32)));
                return (if legs > 1 { format!("{label} · {legs} wallets") } else { label }, true);
            }
        }
        (
            match t.each() {
                Some(a) if legs == 1 => format!("{verb} {} {named}", figure(a)),
                Some(a) => format!("{verb} {} {named} × {legs}", figure(a)),
                None => {
                    let total = t.legs.iter().map(|l| l.ask.amount).fold(0u64, u64::saturating_add);
                    format!("{verb} {} {named} · {legs} wallets", figure(total))
                }
            },
            true,
        )
    }

    pub fn trade_panel(&mut self, mint: &str, symbol: &str, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let side = self.trade.side;
        let token: Option<Address> = mint.parse().ok();
        let counter = self.trade.counter;
        let counter_name = counter_label(&counter);
        let counts = self.trade.counts();
        let wallets = self.trading();
        let many = wallets.len() > 1;
        let tone = match side {
            Side::Buy => p.up(),
            Side::Sell => p.down(),
        };

        let sides = order::side_switch(
            "side",
            [(Side::Buy, "Buy", p.up()), (Side::Sell, "Sell", p.down())],
            &side,
            self.trade.flips,
            &p,
            pick(cx, |this, s: &Side, window, cx| this.set_side(*s, window, cx)),
        );

        // What the wallets hold of what the order spends.
        let spend_mint = match side {
            Side::Buy => Some(counter),
            Side::Sell => token,
        };
        let spend_name = match side {
            Side::Buy => counter_name.to_string(),
            Side::Sell => symbol.to_string(),
        };
        let spend_dec = spend_mint.and_then(|m| self.engine.decimals(&m));
        let haves: Vec<Option<u64>> = wallets.iter().map(|w| spend_mint.and_then(|m| self.spendable(w, &m))).collect();
        let have: Option<u64> = haves.iter().try_fold(0u64, |sum, h| h.map(|h| sum.saturating_add(h)));
        let figure = match (have, spend_dec) {
            (Some(h), Some(d)) => fmt::two(h as f64 / 10f64.powi(d as i32), false),
            _ => fmt::NONE.to_string(),
        };
        let mut lines: Vec<String> = wallets
            .iter()
            .zip(&haves)
            .map(|(w, h)| {
                let v = match (h, spend_dec) {
                    (Some(h), Some(d)) => format!("{} {spend_name}", fmt::atoms(*h, d)),
                    _ => "reading…".into(),
                };
                format!("{}: {v}", self.own_label(w).unwrap_or_default())
            })
            .collect();
        lines.push(format!("Bought with and sold for {counter_name}"));
        lines.push("click: the wallets and the quote".into());
        // The amount, and what it counts.
        let (unit_mint, unit_name) = match (side, counts) {
            (Side::Buy, Counts::Spent) | (Side::Sell, Counts::Got) => (Some(counter), counter_name.to_string()),
            (Side::Buy, Counts::Got) | (Side::Sell, Counts::Spent) => (token, symbol.to_string()),
        };
        let unit_face = match unit_mint {
            Some(m) => self.mint_face(&m, &unit_name, 14., &p),
            None => Empty.into_any_element(),
        };
        let flip_tip = match (side, counts) {
            (Side::Buy, Counts::Spent) => format!("Spending {counter_name}\nclick: buy an exact amount of {symbol}"),
            (Side::Buy, Counts::Got) => format!("Buying an exact amount of {symbol}\nclick: spend {counter_name}"),
            (Side::Sell, Counts::Spent) => format!("Selling {symbol}\nclick: sell for an exact amount of {counter_name}"),
            (Side::Sell, Counts::Got) => format!("Selling for an exact amount of {counter_name}\nclick: sell {symbol}"),
        };
        let unit = order::unit_chip("trade-counts", unit_face, &p)
            .tip(flip_tip)
            .on_click(cx.listener(|this, _, window, cx| this.flip_counts(window, cx)));
        let focused = self.amount.read(cx).focus_handle(cx).is_focused(window);
        let field = order::amount_field("amount-field", "Amount", Input::new(&self.amount), unit, focused, &p).when(many, |d| {
            d.tip(match counts {
                Counts::Spent => "For each wallet: an amount, or a share of what each holds (50%)",
                Counts::Got => "What each wallet gets",
            })
        });

        // The quick amounts: a click is an order, at once.
        let target = self.token_target();
        let editing = self.preset_edit.is_some_and(|t| t.token());
        let head = order::quick_head(
            Some(self.prefs.preset.min(order::SETS - 1)),
            "",
            editing,
            &p,
            pick(cx, |this, i: &usize, window, cx| this.pick_set(*i, window, cx)),
            cx.listener(|this, _, window, cx| this.toggle_token_presets(window, cx)),
        );
        let ready = token.is_some() && self.trade_blocked().is_none();
        let cells: Vec<AnyElement> = if editing {
            self.preset_fields.iter().map(|f| order::quick_field(f, tone, &p).into_any_element()).collect()
        } else {
            let sell = matches!(target, PresetTarget::Sell { .. });
            let each = if many { "each wallet" } else { "the wallet" };
            self.quick_values(target)
                .into_iter()
                .enumerate()
                .map(|(i, v)| {
                    let label = order::label(&v, sell);
                    let tip = if sell {
                        format!("Sell {label} of what {each} holds, at once")
                    } else {
                        format!("Buy with {label} {counter_name} from {each}, at once")
                    };
                    let (m, s) = (mint.to_string(), symbol.to_string());
                    order::quick_button(("quick", i), label, tone, ready, &p)
                        .tip(tip)
                        .when(ready, |d| d.on_click(cx.listener(move |this, _, _, cx| this.quick_order(&m, &s, &v, cx))))
                        .into_any_element()
                })
                .collect()
        };
        let quick = v_flex().gap(px(6.)).child(head).child(order::quick_grid(cells));

        // The slippage, the priority fee (the one of Settings, up to the cap
        // of Settings › Signing), the counter.
        let cap = self.prefs.max_slippage_bps;
        let slippage = order::setting_chip("slippage", "flame", Input::new(&self.slippage), 20., order::unit_word("%", &p), &p).tip(format!(
            "Slippage\nwhat is got may be this much under the quote, at most {}%: the cap of Settings › Signing",
            cap as f64 / 100.
        ));
        let fee_cap = self.prefs.max_fee_lamports;
        let swaps = self.trade.legs.len().max(1);
        let fee_each = fmt::sol(self.engine.config().priority_lamports as f64 / 1e9 + 5e-6);
        let fee = order::setting_chip("priority-fee", "fuel", Input::new(&self.fee), 44., img(assets::solana()).size(px(12.)).flex_none().into_any_element(), &p).tip(format!(
            "Priority fee\nwhat each swap bids to land sooner, the same as in Settings, at most {}\n{}",
            fmt::sol(fee_cap as f64 / 1e9),
            if swaps > 1 { format!("{fee_each} a swap with the network's, × {swaps}") } else { format!("{fee_each} with the network's") }
        ));
        // The wallets that trade, what they hold of what the order spends and
        // what it is bought with, in one box: a click opens the menu that
        // picks them.
        let open = self.trade.picker;
        let hover = p.wash(0.11);
        let spend_face = match spend_mint {
            Some(m) => self.mint_face(&m, &spend_name, 14., &p),
            None => Empty.into_any_element(),
        };
        let faces = h_flex().flex_none().items_center().child(spend_face);
        let chip = h_flex()
            .id("trade-wallets")
            .h(px(28.))
            .min_w_0()
            .px(px(6.))
            .gap(px(4.))
            .items_center()
            .rounded(px(6.))
            .border_1()
            .text_size(px(12.))
            .font_features(ui::tabular())
            .cursor_pointer()
            .when(open, |d| d.bg(p.selected).border_color(p.border_strong))
            .when(!open, |d| d.bg(p.wash(0.04)).border_color(p.border).hover(move |s| s.bg(hover)))
            .on_hover(cx.listener(|this, hot: &bool, _, _| this.trade.picker_hot = *hot))
            .on_click(cx.listener(|this, _, _, cx| {
                this.trade.picker = !this.trade.picker;
                cx.notify();
            }))
            .child(ui::icon("wallet").size(px(12.)).text_color(p.faint))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(p.text).child(wallets.len().to_string()))
            // The count, then what they hold: a hairline between the two figures.
            .child(ui::vseparator(12., &p))
            .child(div().min_w_0().truncate().text_color(if have.is_some() { p.text } else { p.faint }).child(figure))
            .child(faces);
        let picker = div()
            .id("trade-wallets-tip")
            .relative()
            .min_w_0()
            .flex()
            .h(px(28.))
            .when(!open, |d| d.tip_list(lines.join("\n")))
            .child(chip)
            .when(open, |d| {
                let menu = self.trade_picker(spend_mint, &p, cx);
                d.child(
                    div().absolute().top(relative(1.)).right_0().child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopRight)
                                .offset(point(px(0.), px(4.)))
                                .snap_to_window_with_margin(px(8.))
                                .child(menu),
                        )
                        .with_priority(1),
                    ),
                )
            });
        let settings = h_flex().gap(px(6.)).items_center().child(fee).child(slippage).child(div().flex_1().min_w(px(0.))).child(picker);

        let (label, ready) = self.trade_action(symbol);
        let action = order::submit("swap", label, ready.then_some(tone), &p)
            .when(ready, |d| d.on_click(cx.listener(|this, _, _, cx| this.do_swap(cx))));

        v_flex()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .bg(p.wash(0.015))
            .overflow_hidden()
            .child(sides)
            .child(field)
            .child(settings)
            .child(quick)
            .child(action)
            .child(self.pnl_strip(mint, &p, cx))
    }

    /// The box's menu: what the token is bought with and sold for, and the
    /// wallets of the vault ticked or not, each with what it holds of what
    /// the order spends. A press outside it closes it.
    fn trade_picker(
        &self,
        spend_mint: Option<Address>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = |text: &'static str| div().text_size(px(11.5)).text_color(p.muted).child(text);

        // The quotes as one track, the one in use raised.
        let mut quotes = h_flex()
            .h(px(32.))
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(6.))
            .bg(p.wash(0.04))
            .border_1()
            .border_color(p.border);
        for (i, m) in COUNTERS.into_iter().enumerate() {
            let on = m == self.trade.counter;
            let name = counter_label(&m);
            let (hover, text) = (p.hover, p.text);
            quotes = quotes.child(
                h_flex()
                    .id(("trade-quote", i))
                    .flex_1()
                    .h_full()
                    .gap(px(6.))
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .border_1()
                    .when(on, |d| d.bg(ui::segment_plate(p)).border_color(p.border).text_color(p.text))
                    .when(!on, |d| d.border_color(p.wash(0.)).text_color(p.muted).hover(move |s| s.bg(hover).text_color(text)))
                    .on_click(cx.listener(move |this, _, window, cx| this.set_counter(m, window, cx)))
                    .child(self.mint_face(&m, name, 14., p))
                    .child(name),
            );
        }

        let trading = self.trading();
        let all: Vec<String> = self.dev.wallets.iter().map(|w| w.address.clone()).collect();
        let cap_hint = self.cap_hint();
        let dec = spend_mint.and_then(|m| self.engine.decimals(&m));
        let mut rows = v_flex().id("trade-picker-wallets").max_h(px(240.)).overflow_y_scroll().gap(px(2.));
        for (i, address) in all.iter().enumerate() {
            let on = trading.contains(address);
            let name = self.own_label(address).unwrap_or_default();
            let have = match (spend_mint.and_then(|m| self.spendable(address, &m)), dec) {
                (Some(h), Some(d)) => fmt::two(h as f64 / 10f64.powi(d as i32), false),
                _ => fmt::NONE.to_string(),
            };
            let held_out = self.held_out(&trading, address);
            let hint = if on && trading.len() == 1 {
                "the only wallet that trades"
            } else if on {
                "click: leave it out of the trades"
            } else if held_out {
                cap_hint.as_str()
            } else {
                "click: trade with it too"
            };
            let toggle = address.clone();
            let hover = p.hover;
            rows = rows.child(
                h_flex()
                    .id(("trade-picker-wallet", i))
                    .flex_none()
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .font_features(ui::tabular())
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.wash(0.05)))
                    .when(held_out, |d| d.opacity(0.5))
                    .hover(move |s| s.bg(hover))
                    .tip(format!("{address}\n{hint}\n{}: trade with it alone", crate::sidebar::ALONE_KEYS))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if ev.modifiers().secondary() {
                            this.set_trading(vec![toggle.clone()]);
                        } else {
                            this.toggle_trading(&toggle);
                        }
                        cx.notify();
                    }))
                    .child(ui::check(on, p))
                    .child(ui::avatar(address, &name, 18., p))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if on { p.text } else { p.muted })
                            .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(name),
                    )
                    .child(div().flex_none().text_color(if on { p.text } else { p.muted }).child(have)),
            );
        }
        if all.is_empty() {
            rows = rows.child(
                h_flex()
                    .px(px(8.))
                    .py(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .text_size(px(12.))
                    .text_color(p.muted)
                    .child(ui::icon("wallet").size(px(13.)).text_color(p.faint))
                    .child("No wallet yet: add one in the portfolio"),
            );
        }
        if all.iter().any(|a| self.held_out(&trading, a)) {
            rows = rows.child(div().px(px(8.)).py(px(6.)).text_size(px(11.5)).text_color(p.muted).child(cap_hint));
        }

        let hover = p.text;
        // Every wallet, if the plan's cap holds them all.
        let every = (!all.is_empty() && trading.len() < all.len() && all.len() <= self.trading_cap()).then(|| {
            div()
                .id("trade-picker-all")
                .text_size(px(11.5))
                .text_color(p.muted)
                .cursor_pointer()
                .hover(move |s| s.text_color(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_trading(all.clone());
                    cx.notify();
                }))
                .child("Select all")
        });
        let view = cx.entity();
        v_flex()
            .id("trade-picker")
            .w(px(260.))
            .p(px(8.))
            .gap(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(menu_shadow(p))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    if !this.trade.picker_hot {
                        this.trade.picker = false;
                        cx.notify();
                    }
                })
            })
            .child(quotes)
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(h_flex().justify_between().items_center().px(px(8.)).pb(px(2.)).child(label("Wallets")).children(every))
                    .child(rows),
            )
    }

    /// What the wallets that trade did on the token: their trades on it,
    /// the fetched and those the tape brought since, and what they hold.
    fn token_pnl(&self, mint: &str) -> Option<Pnl> {
        let wallets = self.trading();
        if wallets.is_empty() {
            return None;
        }
        let snaps: Vec<_> = wallets
            .iter()
            .map(|w| {
                let q = Query::Trades { market: Some(mint.to_string()), wallet: Some(w.clone()), kind: None, limit: PNL_TRADES };
                self.engine.query(&q, Duration::from_secs(30)).value
            })
            .collect();
        let mut fills: Vec<&Fill> = Vec::new();
        let mut heard: HashSet<&str> = HashSet::new();
        let live: &[Fill] = if self.token.mint == mint { &self.token.live } else { &[] };
        for t in live.iter().filter(|t| wallets.contains(&t.signer)) {
            if heard.insert(t.signature.as_str()) {
                fills.push(t);
            }
        }
        if snaps.iter().all(|s| s.is_none()) && fills.is_empty() {
            return None;
        }
        for snap in &snaps {
            if let Some(Answer::Trades(t)) = snap.as_deref() {
                for f in &t.trades {
                    if heard.insert(f.signature.as_str()) {
                        fills.push(f);
                    }
                }
            }
        }
        let mut pnl = Pnl {
            bought_sol: 0.,
            bought_usd: 0.,
            sold_sol: 0.,
            sold_usd: 0.,
            held: 0.,
            price_sol: None,
            price_usd: None,
        };
        for f in &fills {
            let Some(leg) = &f.spot else { continue };
            if f.is_buy() {
                pnl.bought_sol += leg.sol.abs();
                pnl.bought_usd += f.value_usd.abs();
            } else {
                pnl.sold_sol += leg.sol.abs();
                pnl.sold_usd += f.value_usd.abs();
            }
        }
        for w in &wallets {
            if let Some(h) = self.holdings_of(w) {
                pnl.held += h.iter().find(|h| h.mint == mint).map_or(0., |h| h.amount);
            }
        }
        // The last price heard on the token, else the wallets' own last.
        let newest = live.first().or_else(|| fills.iter().copied().max_by_key(|f| f.time));
        if let Some(t) = newest {
            pnl.price_usd = (t.price_usd > 0.).then_some(t.price_usd);
            pnl.price_sol = t.spot.as_ref().filter(|s| s.tokens.abs() > 0.).map(|s| s.sol.abs() / s.tokens.abs());
        }
        Some(pnl)
    }

    /// Bought, sold, held and the difference, in SOL or in dollars: a
    /// click turns them over.
    fn pnl_strip(&self, mint: &str, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let usd = self.trade.pnl_usd;
        let pnl = self.token_pnl(mint);
        let money = |v: f64| if usd { fmt::usd(v) } else { fmt::two(v, false) };
        let (bought, sold, holding, diff, pct) = match &pnl {
            Some(x) => {
                let (b, s, price) = if usd {
                    (x.bought_usd, x.sold_usd, x.price_usd)
                } else {
                    (x.bought_sol, x.sold_sol, x.price_sol)
                };
                let held = price.map(|pr| x.held * pr);
                let diff = held.map(|h| s + h - b);
                let pct = diff.filter(|_| b > 0.).map(|d| d / b * 100.);
                (Some(b), Some(s), held, diff, pct)
            }
            None => (None, None, None, None, None),
        };
        let shown = |v: Option<f64>| v.map_or_else(|| fmt::NONE.to_string(), money);
        // SOL's mark only by a figure: a dash stands alone.
        let cell = |k: &'static str, v: String, color: Hsla, last: bool| {
            let known = v != fmt::NONE;
            v_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(3.))
                .py(px(9.))
                .when(!last, |d| d.border_r_1().border_color(p.border))
                .child(div().text_size(px(11.)).text_color(p.muted).child(k))
                .child(
                    h_flex()
                        .gap(px(3.))
                        .items_center()
                        .max_w_full()
                        .when(!usd && known, |d| d.child(img(assets::solana()).size(px(10.)).flex_none()))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if known { color } else { p.faint })
                                .child(v),
                        ),
                )
        };
        let diff_text = diff.map_or_else(
            || fmt::NONE.to_string(),
            |d| if usd { fmt::usd_signed(d, true) } else { fmt::two(d, true) },
        );
        let held_amount = pnl.as_ref().map_or(0., |x| x.held);
        let strip_hover = p.wash(0.03);
        let tip = format!(
            "{}\nfrom the trades of the wallets that trade on it, and the {} they hold ({})\nclick: in {}",
            match pct {
                Some(v) => format!("PnL {}", fmt::pct(v)),
                None => "PnL".into(),
            },
            self.token_symbol(mint),
            fmt::num(held_amount),
            if usd { "SOL" } else { "dollars" }
        );
        h_flex()
            .id("pnl")
            .mx(px(-12.))
            .mb(px(-12.))
            .mt(px(2.))
            .border_t_1()
            .border_color(p.border)
            .font_features(ui::tabular())
            .cursor_pointer()
            .hover(move |s| s.bg(strip_hover))
            .tip(tip)
            .on_click(cx.listener(|this, _, _, cx| {
                this.trade.pnl_usd = !this.trade.pnl_usd;
                cx.notify();
            }))
            .child(cell("Bought", shown(bought), p.text, false))
            .child(cell("Sold", shown(sold), p.text, false))
            .child(cell("Holding", shown(holding), p.text, false))
            .child(cell("PnL", diff_text, diff.map_or(p.muted, |d| p.tone(d)), true))
    }
}

/// A floating layer's shadow: weak, close, never a glow.
fn menu_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
        offset: point(px(0.), px(6.)),
        blur_radius: px(16.),
        spread_radius: px(-2.),
        inset: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::{order_wallets, read_amount, Amount, Skip};

    #[test]
    fn an_order_leaves_out_the_wallets_past_the_plans_cap() {
        let vault: Vec<String> = (1..=4).map(|i| format!("W{i}")).collect();
        // An older desktop.json ticked them all; the plan has two.
        let (on, out) = order_wallets(&vault, &vault, 2);
        assert_eq!(on, ["W1", "W2"]);
        assert_eq!(out, [("W3".to_string(), Skip::OverCap), ("W4".to_string(), Skip::OverCap)]);
        let (on, out) = order_wallets(&vault, &vault, 10);
        assert_eq!((on.len(), out.len()), (4, 0));
        // Signed out, or no active plan: nothing goes.
        let (on, out) = order_wallets(&vault, &["W2".to_string()], 0);
        assert!(on.is_empty());
        assert_eq!(out, [("W2".to_string(), Skip::OverCap)]);
    }

    #[test]
    fn an_amount_is_a_figure_or_a_share() {
        assert_eq!(read_amount("0.5", 9), Some(Amount::Each(500_000_000)));
        assert_eq!(read_amount(" 50% ", 9), Some(Amount::Share(5_000)));
        assert_eq!(read_amount("12.5%", 6), Some(Amount::Share(1_250)));
        assert_eq!(read_amount("100%", 6), Some(Amount::Share(10_000)));
        assert_eq!(read_amount("0%", 6), None);
        assert_eq!(read_amount("150%", 6), None);
        assert_eq!(read_amount("", 6), None);
    }
}
