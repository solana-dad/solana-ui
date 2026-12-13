//! **A wallet**, any of them: one of the vault's, or a trader met on a desk.
//! Its worth, its holdings priced by `getMarkets`, its day (`getWallet`) and
//! its trades, in a dialog over the page. Every address the window shows
//! opens here ([`Desk::wallet_link`]); Solscan is one click further, from its
//! head.
//!
//! The Portfolio (`portfolio.rs`) sums the vault's wallets with the same
//! pieces. A wallet of the vault sends, receives and burns from its head and
//! its holdings' rows (`transfer.rs`).

use std::collections::HashSet;
use std::time::Duration;

use dad_desktop_engine::api::{Answer, Holding, Row, Trade, WalletPage};
use dad_desktop_engine::{Lane, Query, WSOL};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::nav::Page;
use crate::pages::monitor::{launchpad_flag, place};
use crate::pages::portfolio::Tab;
use crate::shell::{pick, Desk};
use crate::theme::{Pal, Palette};
use crate::transfer::{Holder, Mode};
use crate::ui::{self, Size, TipExt as _, Tone};
use crate::{assets, fmt};
use crate::zoom::px;

/// A holding with what the market says of it.
pub struct Priced {
    pub h: Holding,
    pub name: String,
    pub symbol: String,
    pub price_usd: Option<f64>,
    pub supply: Option<f64>,
    /// The launchpad it was deployed on, as the tape names it; empty if unknown.
    pub platform: String,
    /// How many of the wallets summed hold it.
    pub wallets: usize,
    /// Which wallet holds how much of it, when several are summed.
    pub holders: Vec<(String, f64)>,
}

impl Priced {
    pub fn value(&self) -> Option<f64> {
        self.price_usd.map(|p| p * self.h.amount)
    }
}

/// The cells of a holdings row, already worded.
struct HoldingCells {
    name: String,
    sub: String,
    wallets: Option<usize>,
    /// Who holds how much, one per line: the tooltip of `wallets`.
    holders: String,
    price: String,
    balance: String,
    mc: String,
    value: String,
    /// Its part of what is priced.
    share: Option<String>,
}

/// What a wallet, or the vault's together, is worth and did today.
#[derive(Default)]
pub struct Worth {
    pub sol: Option<f64>,
    /// The tokens priced, and how many there are.
    pub tokens_usd: Option<f64>,
    pub tokens: Option<usize>,
    pub vol_usd: Option<f64>,
    pub trades: Option<u64>,
    /// The perps' realized PnL of the day.
    pub pnl_usd: Option<f64>,
    /// The perps' volume of the day.
    pub perp_vol_usd: Option<f64>,
    /// The day's spot trades marked to market, from the wallet's own trades:
    /// `getWallet` has no spot PnL.
    pub spot_pnl_usd: Option<f64>,
}

/// The spot trades of a day marked to market, in SOL: what the sells took in,
/// less what the buys paid, plus the net tokens at the last price each mint
/// traded at. The same measure as a desk's top traders.
pub fn spot_pnl_sol(trades: &[Trade], since_ms: i64) -> f64 {
    let mut last: std::collections::HashMap<&str, (i64, f64)> = std::collections::HashMap::new();
    let mut net: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
    let mut cash = 0.;
    for t in trades.iter().filter(|t| t.time >= since_ms) {
        let Some(s) = &t.spot else { continue };
        let sign = if t.is_buy() { -1. } else { 1. };
        cash += sign * s.sol;
        *net.entry(t.market.as_str()).or_default() -= sign * s.tokens;
        if last.get(t.market.as_str()).is_none_or(|(at, _)| t.time >= *at) {
            last.insert(t.market.as_str(), (t.time, t.price));
        }
    }
    cash + net.iter().map(|(m, n)| n * last.get(m).map_or(0., |(_, p)| *p)).sum::<f64>()
}

impl Worth {
    pub fn sol_usd(&self, sol_usd: Option<f64>) -> Option<f64> {
        self.sol.zip(sol_usd).map(|(s, u)| s * u)
    }

    pub fn total(&self, sol_usd: Option<f64>) -> Option<f64> {
        match (self.sol_usd(sol_usd), self.tokens_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            _ => None,
        }
    }
}

/// Some of the values that are known, summed; none when none is.
pub fn sum_known<T: std::iter::Sum<T>>(values: impl IntoIterator<Item = Option<T>>) -> Option<T> {
    let mut known = values.into_iter().flatten().peekable();
    known.peek().is_some().then(|| known.sum())
}

impl Desk {
    /// One of the vault's wallets: its name, else "Wallet n" in the vault's
    /// order. `None` for anyone else's, and while the vault is locked.
    pub fn own_label(&self, address: &str) -> Option<String> {
        let (i, w) = self.dev.wallets.iter().enumerate().find(|(_, w)| w.address == address)?;
        Some(if w.label.is_empty() { format!("Wallet {}", i + 1) } else { w.label.clone() })
    }

    /// The vault's wallets, while it is unlocked.
    pub fn own_wallets(&self) -> Vec<String> {
        self.dev.wallets.iter().map(|w| w.address.clone()).collect()
    }

    /// A wallet as the window names it: the vault's name for it, else its
    /// address cut short. And whether it is one of the vault's.
    pub fn trader_name(&self, address: &str) -> (String, bool) {
        match self.own_label(address) {
            Some(label) => (label, true),
            None => (fmt::short_key(address, 4, 4), false),
        }
    }

    /// An address that opens its wallet ([`Desk::wallet_dialog`]).
    pub fn wallet_link(&self, id: impl Into<ElementId>, address: &str, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (name, own) = self.trader_name(address);
        let target = address.to_string();
        let text = p.text;
        div()
            .id(id)
            .min_w_0()
            .truncate()
            .when(!own, |d| d.font_family(assets::MONO).text_size(px(11.5)))
            .text_color(if own { p.text } else { p.muted })
            .cursor_pointer()
            .hover(move |s| s.text_color(text))
            .tip(format!("{address}\nclick: open the wallet"))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_wallet(target.clone(), cx);
            }))
            .child(name)
    }

    /// A wallet's lamports, `Some(0)` for an account that is not there: the
    /// vault's from the sidebar's query, which the socket streams; anyone
    /// else's asked every 30 s.
    pub fn lamports_of(&self, address: &str) -> Option<u64> {
        if let Some(i) = self.dev.wallets.iter().position(|w| w.address == address) {
            return self.wallet_balances().get(i).map(|l| l.unwrap_or(0));
        }
        match self
            .engine
            .query(&Query::Lamports(vec![address.to_string()]), Duration::from_secs(30))
            .value
            .as_deref()
        {
            Some(Answer::Lamports(l)) => l.first().map(|l| l.unwrap_or(0)),
            _ => None,
        }
    }

    /// A wallet's tokens: streamed for the vault's, asked every 30 s for
    /// anyone else's.
    pub fn holdings_of(&self, address: &str) -> Option<Vec<Holding>> {
        let own = self.dev.wallets.iter().any(|w| w.address == address);
        let every = if own { self.engine.balances_every(Duration::from_secs(30)) } else { Duration::from_secs(30) };
        match self.engine.query(&Query::Holdings(address.to_string()), every).value.as_deref() {
            Some(Answer::Holdings(h)) => Some(h.clone()),
            _ => None,
        }
    }

    /// Why the tokens of these wallets are not there, when their fetch failed
    /// and nothing older is held.
    pub fn holdings_failure<'a>(&self, addresses: impl IntoIterator<Item = &'a str>) -> Option<String> {
        addresses.into_iter().find_map(|a| {
            let s = self.engine.query(&Query::Holdings(a.to_string()), Duration::MAX);
            s.value.is_none().then_some(s.error).flatten()
        })
    }

    /// `getMarkets` of the mints held: their names and prices.
    pub fn names_of(&self, mut mints: Vec<String>) -> Vec<Row> {
        let wsol = WSOL.to_string();
        mints.retain(|m| *m != wsol);
        mints.sort();
        mints.dedup();
        if mints.is_empty() {
            return Vec::new();
        }
        match self.engine.query(&Query::Names(mints), Duration::from_secs(20)).value.as_deref() {
            Some(Answer::Markets(r)) => r.clone(),
            _ => Vec::new(),
        }
    }

    /// Holdings priced by `rows`, each with how many wallets hold it. wSOL
    /// is left out: the SOL row is the wallet's lamports.
    pub fn priced(&self, held: Vec<(Holding, usize)>, rows: &[Row]) -> Vec<Priced> {
        let wsol = WSOL.to_string();
        held.into_iter()
            .filter(|(h, _)| h.mint != wsol)
            .map(|(h, wallets)| {
                let r = rows.iter().find(|r| r.id == h.mint);
                let facts = self.facts(&h.mint, r.and_then(|r| r.token.as_ref()));
                Priced {
                    name: facts.name,
                    symbol: facts.symbol,
                    price_usd: r.and_then(|r| r.price_usd()),
                    supply: facts.supply,
                    platform: r.and_then(|r| r.deploy()).map(|d| d.platform.clone()).unwrap_or_default(),
                    wallets,
                    holders: Vec::new(),
                    h,
                }
            })
            .collect()
    }

    /// A holding's logo, with its launchpad's badge over the bottom corner
    /// (the launchpad in the tooltip).
    fn token_face(&self, i: usize, x: &Priced, p: &Palette) -> AnyElement {
        const FACE: f32 = 32.;
        const BADGE: f32 = 14.;
        let flag = launchpad_flag(&x.platform, BADGE, p);
        let place = (!x.platform.is_empty()).then(|| place(&x.platform).to_string());
        div()
            .id(("holding-face", i))
            .relative()
            .flex_none()
            .size(px(FACE))
            .when_some(place, |d, place| d.tip(place))
            .child(self.token_logo(&x.h.mint, &x.name, FACE, p))
            .when_some(flag, |d, flag| {
                d.child(div().absolute().right(px(-3.)).bottom(px(-3.)).size(px(BADGE)).child(flag))
            })
            .into_any_element()
    }

    /// `getWallet`'s day of a wallet.
    pub fn day_of(&self, address: &str) -> Option<WalletPage> {
        match self
            .engine
            .query(&Query::Wallet(address.to_string()), Duration::from_secs(60))
            .value
            .as_deref()
        {
            Some(Answer::Wallet(w)) => Some(w.clone()),
            _ => None,
        }
    }

    /// A wallet's spot PnL of the day in USD, from its spot trades of the
    /// last 24 hours (the latest 500 at most).
    pub fn spot_pnl_of(&self, address: &str, sol_usd: Option<f64>) -> Option<f64> {
        let q = Query::Trades { market: None, wallet: Some(address.to_string()), kind: Some("spot"), limit: 500 };
        let snap = self.engine.query(&q, Duration::from_secs(60));
        let Some(Answer::Trades(t)) = snap.value.as_deref() else { return None };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        Some(spot_pnl_sol(&t.trades, now - 86_400_000) * sol_usd?)
    }

    /// A wallet over the page, as a dialog: one of the vault's, or a trader
    /// met on a desk. Escape, the scrim or the cross closes it; a page
    /// opened from it does too.
    pub fn open_wallet(&mut self, address: String, cx: &mut Context<Self>) {
        self.wallet = Some(address);
        cx.notify();
    }

    pub fn close_wallet(&mut self, cx: &mut Context<Self>) {
        if self.wallet.take().is_some() {
            cx.notify();
        }
    }

    pub fn wallet_dialog(&mut self, address: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let own = self.own_label(address);
        let sol_usd = self.engine.sol_usd();
        let held = self.holdings_of(address);
        let rows = held.as_ref().map_or_else(Vec::new, |h| self.names_of(h.iter().map(|h| h.mint.clone()).collect()));
        let priced = held.map(|h| self.priced(h.into_iter().map(|h| (h, 1)).collect(), &rows));
        let day = self.day_of(address);
        let worth = Worth {
            sol: self.lamports_of(address).map(|l| l as f64 / 1e9),
            tokens_usd: priced.as_ref().map(|v| v.iter().filter_map(Priced::value).sum()),
            tokens: priced.as_ref().map(Vec::len),
            vol_usd: day.as_ref().and_then(|d| d.totals.as_ref()).map(|t| t.vol_usd),
            trades: day.as_ref().and_then(|d| d.totals.as_ref()).map(|t| t.trades),
            pnl_usd: day.as_ref().and_then(|d| d.perp.as_ref()).and_then(|p| p.realized_pnl_usd),
            perp_vol_usd: day.as_ref().and_then(|d| d.perp.as_ref()).and_then(|p| p.vol_usd),
            spot_pnl_usd: None,
        };
        let split = allocation(worth.sol_usd(sol_usd), priced.as_deref());

        let tab = if self.portfolio.wallet_tab == Tab::Activity { Tab::Activity } else { Tab::Holdings };
        let tabs = ui::tabs(
            "wallet-tabs",
            vec![
                // The tokens and SOL.
                (Tab::Holdings, "Holdings".into(), worth.tokens.map(|n| (n + 1).to_string().into())),
                (Tab::Activity, "Activity".into(), None),
            ],
            &tab,
            &p,
            pick(cx, |this, t: &Tab, _, cx| {
                this.portfolio.wallet_tab = *t;
                cx.notify();
            }),
        );
        let body = match tab {
            Tab::Activity => self.activity_table(&[address.to_string()], &p, cx).into_any_element(),
            _ => {
                // The same dialog for any wallet: no Send or Burn on its rows.
                self.holdings_table(priced, worth.sol, None, sol_usd, self.holdings_failure([address]), &Holder::Nobody, &p, cx)
                    .into_any_element()
            }
        };

        let sheet = v_flex()
            .id("wallet-sheet")
            .w(px(880.))
            .max_w(relative(0.94))
            .h(relative(0.88))
            .max_h(px(820.))
            .rounded(px(12.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(dialog_shadow(&p))
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.wallet_head(address, own.as_deref(), &p, cx))
            .child(
                v_flex()
                    .flex_none()
                    .px(px(24.))
                    .pb(px(20.))
                    .gap(px(16.))
                    .child(worth_cards(&worth, sol_usd, &p))
                    .when(!split.is_empty(), |d| d.child(allocation_view(&split, &p))),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(24.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(tabs),
            )
            .child(
                div()
                    .id("wallet-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(12.))
                    .pt(px(4.))
                    .pb(px(16.))
                    .child(body),
            );

        // Pinned to the window's corner, as the review is: the desk is not a
        // flex box.
        div()
            .id("wallet-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(hsla(0., 0., 0., if p.dark { 0.45 } else { 0.24 }))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_wallet(cx)))
            .child(sheet)
    }

    /// Track the wallet in the Tracker, or stop: its actions told from now
    /// on, wherever the trader is.
    fn track_button(&self, address: &str, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let tracked = self.is_tracked(address);
        let target = address.to_string();
        let label = if tracked { "Tracked: click to stop" } else { "Track its trades, perps and launches" };
        let tone = if tracked { Tone::Filled } else { Tone::Outlined };
        ui::button_icon("wallet-track", if tracked { "check" } else { "crosshair" }, if tracked { "Tracked" } else { "Track" }, tone, Size::Sm, p, true)
            .tip(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.is_tracked(&target) {
                    this.untrack(&target);
                } else if let Err(why) = this.track(&target, "") {
                    let color = cx.pal().danger;
                    this.toast(why, color, None);
                }
                cx.notify();
            }))
    }

    fn wallet_head(&self, address: &str, own: Option<&str>, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let title = own.map_or_else(|| fmt::short_key(address, 6, 6), str::to_string);
        let url = format!("https://solscan.io/account/{address}");
        h_flex()
            .flex_none()
            .px(px(24.))
            .pt(px(20.))
            .pb(px(18.))
            .gap(px(14.))
            .items_center()
            .child(ui::avatar(address, &title, 48., p))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(20.))
                                    .line_height(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(own.is_none(), |d| d.font_family(assets::MONO).text_size(px(17.)))
                                    .child(title.clone()),
                            ),
                    )
                    .child(h_flex().child(ui::copy_key("wallet-key", address, 10, p))),
            )
            .child(
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .child(self.track_button(address, p, cx))
                    .child(
                        ui::tool("wallet-solscan", "external-link", "Open on Solscan", p, true)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .child(
                        ui::tool("wallet-close", "x", "Close (Esc)", p, true)
                            .on_click(cx.listener(|this, _, _, cx| this.close_wallet(cx))),
                    ),
            )
    }

    /// The holdings, SOL first. `sol_wallets`: how many wallets hold SOL,
    /// when the table sums several (it then counts each token's too).
    /// `holder`: whom each row's Send and Burn take from.
    #[allow(clippy::too_many_arguments)]
    pub fn holdings_table(
        &self,
        priced: Option<Vec<Priced>>,
        sol: Option<f64>,
        sol_wallets: Option<usize>,
        sol_usd: Option<f64>,
        failure: Option<String>,
        holder: &Holder,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let many = sol_wallets.is_some();
        let acts = *holder != Holder::Nobody;
        // A row's Send and Burn (SOL is not burned), from `holder`.
        let actions = |i: usize, mint: Option<String>, cx: &mut Context<Self>| {
            let from = self.transfer_from(holder, mint.as_deref());
            let (send_from, send_mint) = (from.clone(), mint.clone());
            h_flex()
                .w(px(52.))
                .flex_none()
                .justify_end()
                .gap(px(2.))
                .child(ui::tool(("holding-send", i), "send", "Send", p, true).on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_transfer(Mode::Send, send_from.clone(), send_mint.clone(), window, cx);
                })))
                .when_some(mint, |d, mint| {
                    d.child(ui::tool(("holding-burn", i), "flame", "Burn", p, true).on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_transfer(Mode::Burn, from.clone(), Some(mint.clone()), window, cx);
                    })))
                })
        };
        let head = h_flex()
            .h(px(34.))
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .mb(px(4.))
            .child(div().flex_1().child(ui::th("Asset", p)))
            .when(many, |d| d.child(div().w(px(70.)).flex().justify_end().child(ui::th("Wallets", p))))
            .child(div().w(px(90.)).flex().justify_end().child(ui::th("Price", p)))
            .child(div().w(px(120.)).flex().justify_end().child(ui::th("Balance", p)))
            .child(div().w(px(100.)).flex().justify_end().child(ui::th("Mkt cap", p)))
            .child(div().w(px(110.)).flex().justify_end().child(ui::th("Value", p)))
            .when(acts, |d| d.child(div().w(px(52.))));
        let row = |i: usize, face: AnyElement, cells: HoldingCells| {
            let HoldingCells { name, sub, wallets, holders, price, balance, mc, value, share } = cells;
            h_flex()
                .id(("holding", i))
                .h(px(52.))
                .px(px(12.))
                .gap(px(12.))
                .items_center()
                .rounded(px(6.))
                .text_size(px(13.))
                .font_features(ui::tabular())
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(10.))
                        .child(face)
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                                .child(div().truncate().text_size(px(12.)).text_color(p.muted).child(sub)),
                        ),
                )
                .when(many, |d| {
                    d.child(
                        div()
                            .id(("holding-wallets", i))
                            .w(px(70.))
                            .flex()
                            .justify_end()
                            .text_color(p.muted)
                            .when(!holders.is_empty(), |d| d.tip_list(holders.clone()))
                            .child(wallets.map_or_else(|| fmt::NONE.to_string(), |n| n.to_string())),
                    )
                })
                .child(div().w(px(90.)).flex().justify_end().text_color(p.muted).child(price))
                .child(div().w(px(120.)).flex().justify_end().child(balance))
                .child(div().w(px(100.)).flex().justify_end().text_color(p.muted).child(mc))
                .child(
                    v_flex()
                        .w(px(110.))
                        .items_end()
                        .child(div().font_weight(FontWeight::MEDIUM).child(value))
                        .when_some(share, |d, s| d.child(div().text_size(px(12.)).text_color(p.faint).child(s))),
                )
        };
        let mut list = v_flex().child(head);
        let sol_value = sol.zip(sol_usd).map(|(s, u)| s * u);
        // The share of what is priced: SOL and the tokens.
        let worth = sol_value.unwrap_or(0.)
            + priced.as_ref().map_or(0., |v| v.iter().filter_map(Priced::value).sum::<f64>());
        let share = |v: Option<f64>| {
            v.filter(|_| worth > 0.).map(|v| {
                let s = v / worth * 100.;
                if s < 1. { "<1%".to_string() } else { format!("{s:.0}%") }
            })
        };
        let Some(mut priced) = priced else {
            if let Some(why) = self.locked_by(&[Lane::Heavy]) {
                return list.child(ui::empty("lock", "Tokens not on your plan", why, p));
            }
            if let Some(e) = failure {
                return list.child(ui::empty("lock", "Tokens could not be read", fmt::first_line(&e), p));
            }
            return list.child(skeleton_rows("holding-skeleton", 4, p));
        };
        // The mint breaks a tie: the portfolio sums them in a map, whose order changes at every frame.
        priced.sort_by(|a, b| b.value().unwrap_or(-1.).total_cmp(&a.value().unwrap_or(-1.)).then_with(|| a.h.mint.cmp(&b.h.mint)));
        let small = priced.iter().filter(|x| x.value().is_none_or(|v| v < 1.)).count();
        for (i, x) in priced.iter().enumerate() {
            if !self.portfolio.small && x.value().is_none_or(|v| v < 1.) {
                continue;
            }
            let mint = x.h.mint.clone();
            let holders = x
                .holders
                .iter()
                .map(|(name, amount)| format!("{name}: {}", fmt::num(*amount)))
                .collect::<Vec<_>>()
                .join("\n");
            let line = row(
                i + 1,
                self.token_face(i + 1, x, p),
                HoldingCells {
                    name: x.name.clone(),
                    sub: if x.symbol.is_empty() { fmt::short_key(&x.h.mint, 4, 4) } else { x.symbol.clone() },
                    wallets: Some(x.wallets),
                    holders,
                    price: x.price_usd.map_or_else(|| fmt::NONE.into(), fmt::price_usd),
                    balance: fmt::num(x.h.amount),
                    mc: fmt::opt_usd(fmt::mcap(x.price_usd, x.supply)),
                    value: fmt::opt_usd(x.value()),
                    share: share(x.value()),
                },
            );
            let hover = p.hover;
            let line = line.when(acts, |d| d.child(actions(i + 1, Some(x.h.mint.clone()), cx)));
            list = list.child(
                line.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.go(Page::Token(mint.clone()), window, cx))),
            );
        }
        if small > 0 {
            let show = self.portfolio.small;
            list = list.child(
                ui::button_icon(
                    "small",
                    if show { "chevron-up" } else { "chevron-down" },
                    if show { "Hide small balances".to_string() } else { format!("Show {small} small balance{}", if small == 1 { "" } else { "s" }) },
                    Tone::Quiet,
                    Size::Sm,
                    p,
                    true,
                )
                .mt(px(4.))
                .tip("Under $1, or without a price")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.portfolio.small = !this.portfolio.small;
                    cx.notify();
                })),
            );
        }
        list
    }

    /// The trades of `wallets`, newest first, in one list: with the wallet
    /// of each when there are several.
    pub fn activity_table(&self, wallets: &[String], p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(why) = self.locked_by(&[Lane::Dad]) {
            return v_flex().child(ui::empty("lock", "Trades not on your plan", why, p));
        }
        let many = wallets.len() > 1;
        let mut trades: Vec<Trade> = Vec::new();
        let mut loading = false;
        let mut seen: HashSet<String> = HashSet::new();
        for w in wallets {
            let q = Query::Trades {
                market: None,
                wallet: Some(w.clone()),
                kind: None,
                limit: 50,
            };
            match self.engine.query(&q, Duration::from_secs(60)).value.as_deref() {
                Some(Answer::Trades(t)) => trades.extend(
                    t.trades
                        .iter()
                        .filter(|t| seen.insert(t.signature.clone()))
                        .map(|t| Trade {
                            signer: if t.signer.is_empty() { w.clone() } else { t.signer.clone() },
                            ..t.clone()
                        }),
                ),
                _ => loading = true,
            }
        }
        trades.sort_by_key(|t| std::cmp::Reverse(t.time));
        trades.truncate(100);
        let head = h_flex()
            .h(px(34.))
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .mb(px(4.))
            .child(div().flex_1().child(ui::th("Market", p)))
            .when(many, |d| d.child(div().w(px(110.)).child(ui::th("Wallet", p))))
            .child(div().w(px(80.)).child(ui::th("Side", p)))
            .child(div().w(px(90.)).flex().justify_end().child(ui::th("Price", p)))
            .child(div().w(px(110.)).flex().justify_end().child(ui::th("Amount", p)))
            .child(div().w(px(110.)).flex().justify_end().child(ui::th("Value", p)))
            .child(div().w(px(24.)));
        let mut list = v_flex().child(head);
        if trades.is_empty() {
            return list.child(if loading {
                skeleton_rows("act-skeleton", 5, p)
            } else {
                ui::empty("activity", "No trades yet", "Swaps and perp fills show here once there are some.", p)
            });
        }
        let mut mints: Vec<String> = trades.iter().filter(|t| t.spot.is_some()).map(|t| t.market.clone()).collect();
        mints.sort();
        mints.dedup();
        mints.truncate(50);
        let names: Vec<Row> = match self
            .engine
            .query(&Query::Names(mints), Duration::from_secs(120))
            .value
            .as_deref()
        {
            Some(Answer::Markets(r)) => r.clone(),
            _ => Vec::new(),
        };
        for (i, t) in trades.into_iter().enumerate() {
            let r = names.iter().find(|r| r.id == t.market);
            let name = if t.spot.is_some() {
                self.facts(&t.market, r.and_then(|r| r.token.as_ref())).name
            } else {
                r.and_then(|r| r.market.as_ref()).and_then(|m| m.symbol.clone()).unwrap_or_else(|| fmt::short_key(&t.market, 4, 4))
            };
            let buy = t.is_buy();
            let tone = if buy { p.up() } else { p.down() };
            let (amount, sol) = match &t.spot {
                Some(s) => (fmt::num(s.tokens), Some(s.sol)),
                None => (t.perp.as_ref().and_then(|x| x.size_e6).map_or_else(|| fmt::NONE.into(), |s| fmt::usd(s / 1e6)), None),
            };
            // What the fill did to a perp position; the marks the tape put on a spot trade.
            let action = t.perp.as_ref().and_then(|x| x.action.as_deref()).map(fmt::capitalize);
            let flags = t.spot.as_ref().map(|s| s.flags).unwrap_or_default();
            let detail = [(flags.bundle, "Bundle"), (flags.mev, "MEV"), (flags.pro, "Pro"), (flags.sniper, "Sniper")]
                .into_iter()
                .filter_map(|(on, label)| on.then_some(label))
                .fold(
                    if t.venue.is_empty() { fmt::ago(t.time) } else { format!("{} · {}", fmt::ago(t.time), place(&t.venue)) },
                    |s, l| format!("{s} · {l}"),
                );
            let url = format!("https://solscan.io/tx/{}", t.signature);
            let market = t.market.clone();
            let perp = t.spot.is_none();
            let hover = p.hover;
            list = list.child(
                h_flex()
                    .id(("act", i))
                    .h(px(52.))
                    .px(px(12.))
                    .gap(px(12.))
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .font_features(ui::tabular())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let page = if perp { Page::Perp(market.clone()) } else { Page::Token(market.clone()) };
                        this.go(page, window, cx);
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(10.))
                            .child(if perp { self.perp_logo(&t.market, &name, 32., p) } else { self.token_logo(&t.market, &name, 32., p) })
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(p.muted)
                                            .child(detail),
                                    ),
                            ),
                    )
                    .when(many, |d| d.child(div().w(px(110.)).flex().child(self.wallet_link(("act-wallet", i), &t.signer, p, cx))))
                    .child(
                        v_flex()
                            .w(px(80.))
                            .child(div().text_color(tone).child(fmt::capitalize(&t.side)))
                            .when_some(action, |d, a| d.child(div().text_size(px(12.)).text_color(p.muted).child(a))),
                    )
                    .child(div().w(px(90.)).flex().justify_end().text_color(p.muted).child(fmt::price_usd(t.price_usd)))
                    .child(div().w(px(110.)).flex().justify_end().child(amount))
                    .child(
                        v_flex()
                            .w(px(110.))
                            .items_end()
                            .child(div().child(fmt::usd(t.value_usd)))
                            .when_some(sol, |d, s| d.child(div().text_size(px(12.)).text_color(p.muted).child(fmt::sol(s)))),
                    )
                    .child(
                        ui::tool(("act-tx", i), "external-link", "Open the transaction on Solscan", p, true)
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.open_url(&url)
                            }),
                    ),
            );
        }
        list
    }
}

/// What the vault's wallets are worth together: the sum in large, where it
/// sits, then SOL, tokens, and the day's volume and PnL, each the spot and the
/// perps' together with the two parts under it, in four equal columns.
/// `actions` sit opposite the label.
pub fn worth_view(actions: impl IntoElement, w: &Worth, sol_usd: Option<f64>, split: &[Slice], p: &Palette) -> Div {
    let column = |label: &'static str, value: String, color: Hsla, sub: String| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(p.muted).child(label))
            .child(
                div()
                    .truncate()
                    .text_size(px(15.))
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(ui::tabular())
                    .text_color(color)
                    .child(value),
            )
            .child(div().truncate().h(px(16.)).text_size(px(12.)).text_color(p.faint).child(sub))
    };
    let usd = |v: Option<f64>| v.map_or_else(|| fmt::NONE.into(), fmt::usd);
    let signed = |v: Option<f64>| v.map_or_else(|| fmt::NONE.into(), |v| fmt::usd_signed(v, true));
    let volume = sum_known([w.vol_usd, w.perp_vol_usd]);
    let pnl = sum_known([w.spot_pnl_usd, w.pnl_usd]);
    v_flex()
        .gap(px(16.))
        .px(px(8.))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(36.))
                        .line_height(px(44.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_features(ui::tabular())
                        .child(fmt::opt_usd(w.total(sol_usd))),
                )
                .child(actions),
        )
        .when(!split.is_empty(), |d| d.child(allocation_view(split, p)))
        .child(
            h_flex()
                .gap(px(24.))
                .pt(px(16.))
                .border_t_1()
                .border_color(p.border)
                .child(column(
                    "SOL",
                    w.sol.map_or_else(|| fmt::NONE.into(), fmt::sol_bare),
                    p.text,
                    fmt::opt_usd(w.sol_usd(sol_usd)),
                ))
                .child(column(
                    "Tokens",
                    fmt::opt_usd(w.tokens_usd),
                    p.text,
                    w.tokens.map_or_else(String::new, |n| format!("{n} held")),
                ))
                .child(column(
                    "Volume 24h",
                    usd(volume),
                    p.text,
                    format!("Spot {} · Perp {}", usd(w.vol_usd), usd(w.perp_vol_usd)),
                ))
                .child(column(
                    "PnL 24h",
                    signed(pnl),
                    pnl.map_or(p.text, |v| p.tone(v)),
                    format!("Spot {} · Perp {}", signed(w.spot_pnl_usd), signed(w.pnl_usd)),
                )),
        )
}

/// A wallet's figures in cards: its worth in large, then its SOL, its
/// tokens, its day's volume and its perps' PnL.
fn worth_cards(w: &Worth, sol_usd: Option<f64>, p: &Palette) -> Div {
    let card = |label: &'static str| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .px(px(14.))
            .py(px(12.))
            .rounded(px(8.))
            .bg(p.wash(0.03))
            .border_1()
            .border_color(p.border)
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(p.muted).child(label))
    };
    let value = |text: String, color: Hsla| {
        div()
            .truncate()
            .text_size(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .font_features(ui::tabular())
            .text_color(color)
            .child(text)
    };
    let sub = |text: String| div().truncate().text_size(px(12.)).text_color(p.faint).child(text);
    h_flex()
        .gap(px(10.))
        .items_stretch()
        .child(
            card("Net worth").flex_grow(1.6).child(
                div()
                    .truncate()
                    .text_size(px(28.))
                    .line_height(px(34.))
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(ui::tabular())
                    .child(fmt::opt_usd(w.total(sol_usd))),
            ),
        )
        .child(
            card("SOL")
                .child(value(w.sol.map_or_else(|| fmt::NONE.into(), fmt::sol_bare), p.text))
                .child(sub(fmt::opt_usd(w.sol_usd(sol_usd)))),
        )
        .child(
            card("Tokens")
                .child(value(fmt::opt_usd(w.tokens_usd), p.text))
                .child(sub(w.tokens.map_or_else(|| fmt::NONE.into(), |n| format!("{n} held")))),
        )
        .child(
            card("Volume 24h")
                .child(value(w.vol_usd.map_or_else(|| fmt::NONE.into(), fmt::usd), p.text))
                .child(sub(w.trades.map_or_else(|| fmt::NONE.into(), |n| format!("{} trades", fmt::count(n))))),
        )
        .child(
            card("Perp PnL")
                .child(value(
                    w.pnl_usd.map_or_else(|| fmt::NONE.into(), |v| fmt::usd_signed(v, true)),
                    w.pnl_usd.map_or(p.text, |v| p.tone(v)),
                ))
                .child(sub("Realized, 24h".into())),
        )
}

/// A part of a wallet's worth: its name, the seed of its hue, its dollars.
pub struct Slice {
    name: String,
    seed: Option<String>,
    usd: f64,
}

/// How many holdings the bar names; the rest is "Other".
const SLICES: usize = 5;

/// Where a wallet's worth sits, largest first: its SOL and its priced
/// tokens. Empty while it is worth nothing known.
pub fn allocation(sol_usd: Option<f64>, priced: Option<&[Priced]>) -> Vec<Slice> {
    let mut all: Vec<Slice> = sol_usd
        .filter(|v| *v > 0.)
        .map(|usd| Slice { name: "SOL".into(), seed: Some("SOL".into()), usd })
        .into_iter()
        .chain(priced.unwrap_or_default().iter().filter_map(|x| {
            let usd = x.value().filter(|v| *v > 0.)?;
            let name = if x.symbol.is_empty() { x.name.clone() } else { x.symbol.clone() };
            Some(Slice { name, seed: Some(x.h.mint.clone()), usd })
        }))
        .collect();
    all.sort_by(|a, b| b.usd.total_cmp(&a.usd));
    if all.len() > SLICES + 1 {
        let usd = all.drain(SLICES..).map(|s| s.usd).sum();
        all.push(Slice { name: "Other".into(), seed: None, usd });
    }
    all
}

/// The worth as one bar, a hue per holding, and its legend.
pub fn allocation_view(slices: &[Slice], p: &Palette) -> Div {
    let total: f64 = slices.iter().map(|s| s.usd).sum();
    let color = |s: &Slice| match &s.seed {
        Some(seed) => hsla(fmt::hue(seed), 0.55, if p.dark { 0.62 } else { 0.48 }, 1.),
        None => p.faint,
    };
    let mut bar = h_flex().h(px(6.)).w_full().gap(px(2.)).rounded(px(3.)).overflow_hidden();
    let mut legend = h_flex().flex_wrap().gap_x(px(16.)).gap_y(px(6.)).text_size(px(12.));
    for s in slices {
        let share = s.usd / total;
        let c = color(s);
        bar = bar.child(div().h_full().flex_basis(relative(share as f32)).min_w(px(2.)).bg(c));
        legend = legend.child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(ui::dot(c))
                .child(div().text_color(p.text).child(s.name.clone()))
                .child(
                    div()
                        .text_color(p.muted)
                        .font_features(ui::tabular())
                        .child(if share < 0.01 { "<1%".into() } else { format!("{:.0}%", share * 100.) }),
                ),
        );
    }
    v_flex().gap(px(10.)).child(bar).child(legend)
}

/// A dialog's shadow: the one floating layer that casts one, and weakly.
fn dialog_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.50 } else { 0.14 }),
        offset: point(px(0.), px(16.)),
        blur_radius: px(48.),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// Rows still coming: the shape of a table's row (a face, two lines, the
/// figures at the right) in gray bars.
fn skeleton_rows(id: &'static str, n: usize, p: &Palette) -> Div {
    v_flex().children((0..n).map(|k| {
        h_flex()
            .id((id, k))
            .h(px(52.))
            .px(px(12.))
            .gap(px(12.))
            .items_center()
            .child(ui::skeleton(32., 32., p).rounded(px(32. * 0.26)))
            .child(v_flex().flex_1().gap(px(7.)).child(ui::skeleton(120., 10., p)).child(ui::skeleton(72., 8., p)))
            .child(ui::skeleton(64., 10., p))
            .child(ui::skeleton(80., 10., p))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dad_desktop_engine::api::SpotLeg;

    fn spot(market: &str, side: &str, time: i64, price: f64, sol: f64, tokens: f64) -> Trade {
        Trade {
            market: market.into(),
            side: side.into(),
            time,
            price,
            spot: Some(SpotLeg { tokens, sol, ..Default::default() }),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn spot_pnl_marks_the_net_tokens_at_the_last_price() {
        let trades = [
            // Bought 100 tokens for 1 SOL, sold 50 for 1 SOL, the price now 0.03.
            spot("A", "sell", 30, 0.02, 1., 50.),
            spot("A", "buy", 20, 0.01, 1., 100.),
            // Before the day: left out.
            spot("A", "buy", 5, 0.01, 9., 900.),
            // Bought 10 tokens for 1 SOL, now worth 0.5.
            spot("B", "buy", 25, 0.1, 1., 10.),
        ];
        // A: +1 - 1 + 50 * 0.02 = 1; B: -1 + 10 * 0.1 = 0 (the last A price is the sell's, 0.02).
        assert!((spot_pnl_sol(&trades, 10) - 1.).abs() < 1e-9);
        assert_eq!(spot_pnl_sol(&[], 10), 0.);
    }
}
