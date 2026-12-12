//! The sidebar, as the web app's (`trade-ui`'s `Sidebar.tsx`): two tabs over
//! the vault's wallets, the one picked kept between runs.
//!
//! - **Holdings**: every token the wallets hold, summed by mint and priced by
//!   `getMarkets`, the most worth first; their total and how many there are
//!   on the line above. A click opens the token's desk (a Ctrl-click or the
//!   middle button, in a tab behind).
//! - **Wallets**: each wallet's balance in what the order panel pays with
//!   (SOL, USDC or USDT) and, on a token's desk, how much of the token it
//!   holds; their sums above. The rows ticked are the wallets that trade: a
//!   click ticks one or leaves it out, Ctrl-click (⌘ on a Mac) keeps it
//!   alone; one always stays. No more than the plan's trading wallets are
//!   ticked ([`picked`]): once they are, the other rows are held out, dimmed
//!   and saying so, and so are those an older file ticked past the cap. On
//!   a token's desk each row has a quick buy at
//!   its left and a quick sell at its right: the bolt is the order panel's
//!   first preset (all of it, for a sell), and under the pointer the next
//!   three fan out of it. A quick trade is that wallet's alone, followed as
//!   the panel's order is (`trade.rs`).
//!
//! A right click on a wallet opens its menu: open it, copy its address,
//! trade with it alone or with all, rename it, back up its key, remove it.
//! The window only passes words to the device: keys stay on its thread, and
//! the one that comes out (a backup) asks for the password first.
//!
//! It draws only once the vault is open: shut, the window is its door
//! (`lock.rs`).

use std::collections::HashMap;
use std::time::Duration;

use dad_desktop_engine::api::Holding;
use dad_desktop_engine::api::Answer;
use dad_desktop_engine::dad_vault::WalletInfo;
use dad_desktop_engine::{Address, Ask, Direction, Lane, Query, WSOL};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::nav::Page;
use crate::pages::wallet::Priced;
use crate::shell::{Desk, Opens as _};
use crate::theme::{Pal, Palette};
use crate::trade::{self, Amount, Side};
use crate::ui::{self, Tone, TipExt as _};
use crate::zoom::px;
use crate::{assets, fmt};

/// The sidebar's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarPage {
    #[default]
    Holdings,
    Wallets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    Rename,
    Backup,
    Remove,
}

#[derive(Debug, Default)]
pub struct SidebarState {
    /// The wallet whose form is open under its row, and the form.
    pub open: Option<String>,
    pub action: Option<RowAction>,
    /// The wallet right-clicked, and where its menu opens.
    pub menu: Option<(String, Point<Pixels>)>,
    /// The bolt whose presets are fanned out: its wallet and its side.
    pub fan: Option<(String, Side)>,
    /// The pointer on that bolt, or over its fan: while either holds, the
    /// fan stays.
    bolt_hot: bool,
    fan_hot: bool,
}

/// The line of sums under the tabs, and a row of each list.
const HEAD_H: f32 = 28.;
const ROW_H: f32 = 32.;
const HOLDING_H: f32 = 40.;
/// A bolt's side, and a preset's pill.
const BOLT: f32 = 20.;
const PILL_W: f32 = 36.;
const PILL_H: f32 = 20.;
/// Where each of the three presets settles, from the bolt's center: up and
/// out, out, down and out. A buy's open to the right, into the row; a
/// sell's to the left.
const FAN: [(f32, f32); 3] = [(28., -16.), (36., 0.), (28., 16.)];
/// The fan's area, from 2px behind the bolt's back edge and `FAN_TOP` above
/// it: the bolt and every pill, the hover that keeps the fan open.
const FAN_W: f32 = 68.;
const FAN_H: f32 = 56.;
const FAN_TOP: f32 = 18.;
/// The pointer may cross from the bolt to a pill in this long.
const FAN_GRACE: Duration = Duration::from_millis(80);
const FAN_OPEN: Duration = Duration::from_millis(200);
/// A refresh's arrows turn once in this long.
const SPIN_REFRESH: Duration = Duration::from_millis(900);
/// What keeps a wallet alone, as the menu says it.
pub const ALONE_KEYS: &str = if cfg!(target_os = "macos") { "⌘ click" } else { "Ctrl click" };

/// Read an input and clear it; the value is zeroed when dropped.
pub fn take(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> Zeroizing<String> {
    let v = Zeroizing::new(input.read(cx).value().to_string());
    input.update(cx, |s, cx| s.set_value("", window, cx));
    v
}

/// A text field, 30 tall: [`ui::field_frame`]'s face (with no window to
/// ask, no focus outline: see `ui::has_focus` for one that has it).
pub fn field(input: &Entity<InputState>, p: &Palette) -> Div {
    ui::field_frame(false, p)
        .h(px(30.))
        .px(px(8.))
        .child(div().flex_1().min_w_0().child(Input::new(input).appearance(false).small()))
}

/// A balance in what the panel pays with, as short as a row has room for.
fn quote_figure(amount: f64, sol: bool) -> String {
    if amount.is_nan() || amount < 0.001 {
        return "0".into();
    }
    if sol {
        return if amount >= 1. { format!("{amount:.2}") } else { format!("{amount:.3}") };
    }
    if amount >= 1000. {
        format!("{amount:.0}")
    } else if amount >= 0.01 {
        format!("{amount:.2}")
    } else {
        format!("{amount:.4}")
    }
}

/// CSS's back-out: a little past the end, then back to it.
fn back_out(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.;
    let u = t - 1.;
    1. + C3 * u * u * u + C1 * u * u
}

/// An icon turning round, once every `period`.
fn spinning(icon: Svg, id: impl Into<ElementId>, period: Duration) -> AnyElement {
    icon.with_animation(id, Animation::new(period).repeat(), |svg, t| {
        svg.with_transformation(Transformation::rotate(percentage(t)))
    })
    .into_any_element()
}

/// A tab's line of sums, lined up with the rows' words under it.
fn page_head(p: &Palette) -> Div {
    h_flex()
        .flex_none()
        .h(px(HEAD_H))
        .pl(px(16.))
        .pr(px(12.))
        .gap(px(8.))
        .items_center()
        .justify_between()
        .font_features(ui::tabular())
        .text_size(px(12.5))
        .text_color(p.text)
}

/// A sum's label and its figure.
fn sum(label: impl Into<SharedString>, figure: impl Into<SharedString>, p: &Palette) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .child(div().flex_none().text_size(px(12.)).text_color(p.muted).child(label.into()))
        .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(figure.into()))
}

fn empty_note(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .mx(px(8.))
        .mt(px(4.))
        .px(px(10.))
        .py(px(9.))
        .rounded(px(6.))
        .border_1()
        .border_color(p.border)
        .bg(p.wash(0.02))
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(p.muted)
        .child(text.into())
}

/// No wallet in the vault yet: what to do, and the two ways to do it.
fn no_wallet(p: &Palette, cx: &mut Context<Desk>) -> Div {
    v_flex()
        .mx(px(8.))
        .mt(px(4.))
        .p(px(12.))
        .gap(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(p.border)
        .bg(p.wash(0.02))
        .child(
            h_flex()
                .gap(px(10.))
                .items_start()
                .child(
                    div()
                        .size(px(28.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(p.wash(0.05))
                        .border_1()
                        .border_color(p.border)
                        .child(ui::icon("wallet").size(px(14.)).text_color(p.muted)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("No wallet yet"))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child("Keys stay on this computer, encrypted in the vault."),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap(px(6.))
                .child(
                    ui::button_sized("sidebar-new-wallet", "New wallet", Tone::Filled, ui::Size::Sm, p, true)
                        .flex_1()
                        .on_click(cx.listener(|this, _, window, cx| this.open_add(crate::add_wallet::AddKind::New, window, cx))),
                )
                .child(
                    ui::button_sized("sidebar-import-wallet", "Import", Tone::Quiet, ui::Size::Sm, p, true)
                        .flex_1()
                        .on_click(cx.listener(|this, _, window, cx| this.open_add(crate::add_wallet::AddKind::Import, window, cx))),
                ),
        )
}

/// A list under its sums: rows 8px in, 2px apart.
fn list_body(id: &'static str, rows: Div) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(8.))
        .pb(px(8.))
        .child(rows.gap(px(2.)))
}

/// The wallets that trade under a plan of `cap` trading wallets, and those
/// ticked past it: the ticked ones in the vault's order (the first wallet
/// when none is), the first `cap` of them trading. Unknown plan, no plan: a
/// cap of 0, and none trades.
pub fn picked(vault: &[String], ticked: &[String], cap: usize) -> (Vec<String>, Vec<String>) {
    let mut on: Vec<String> = vault.iter().filter(|a| ticked.contains(a)).cloned().collect();
    if on.is_empty() {
        on.extend(vault.first().cloned());
    }
    let over = on.split_off(cap.min(on.len()));
    (on, over)
}

/// The wallets that trade once `address` is clicked: ticked if the cap has
/// room, else left out unless it is the last. None when nothing changes.
pub fn toggled(vault: &[String], ticked: &[String], cap: usize, address: &str) -> Option<Vec<String>> {
    let (mut on, _) = picked(vault, ticked, cap);
    match on.iter().position(|a| a == address) {
        Some(_) if on.len() == 1 => None,
        Some(i) => {
            on.remove(i);
            Some(on)
        }
        None if on.len() >= cap || !vault.iter().any(|a| a == address) => None,
        None => {
            on.push(address.to_string());
            Some(on)
        }
    }
}

/// Which of `asked` may trade now: those that trade, and others while the
/// cap has room (a quick trade of a wallet not ticked), the first come.
pub fn within_cap(trading: &[String], cap: usize, asked: &[String]) -> Vec<bool> {
    let mut room = cap.saturating_sub(trading.len());
    let mut extra: Vec<&str> = Vec::new();
    asked
        .iter()
        .map(|w| {
            if trading.contains(w) || extra.contains(&w.as_str()) {
                true
            } else if room > 0 {
                room -= 1;
                extra.push(w);
                true
            } else {
                false
            }
        })
        .collect()
}

/// What a tab's wallet rows share.
struct Rows<'a> {
    /// What the order panel pays with, and its name.
    counter: Address,
    quote: &'static str,
    /// The token on screen, on a token's desk.
    mint: Option<&'a str>,
    /// Quick trades can go: on a token's desk, sending on the plan.
    can_trade: bool,
    /// An order on its way: the next waits for it.
    busy: bool,
    /// The plan's trading wallets.
    cap: usize,
}

/// A wallet row's figures: none while not known.
struct Figures {
    selected: bool,
    /// Not trading, and the plan's cap is full: it cannot be ticked.
    held_out: bool,
    /// The only wallet that trades.
    last: bool,
    quote: Option<f64>,
    token: Option<f64>,
}

impl Desk {
    /// The wallets that may trade at once: every one. The app is free; the
    /// rules of what holds a wallet out stay, with no cap to hold it.
    pub fn trading_cap(&self) -> usize {
        usize::MAX
    }

    /// The wallets that trade, in the vault's order, and those ticked past
    /// the plan's cap ([`picked`]). None while locked.
    pub fn picked(&self) -> (Vec<String>, Vec<String>) {
        picked(&self.own_wallets(), &self.prefs.trading, self.trading_cap())
    }

    /// The wallets that trade: those the sidebar ticked, as many as the
    /// plan allows, or the first when none of them is left.
    pub fn trading(&self) -> Vec<String> {
        self.picked().0
    }

    /// Not trading, and the plan's cap is full.
    pub fn held_out(&self, trading: &[String], address: &str) -> bool {
        !trading.iter().any(|a| a == address) && trading.len() >= self.trading_cap()
    }

    /// What a wallet held out is told.
    pub fn cap_hint(&self) -> String {
        "Tick the wallets that trade in the sidebar".into()
    }

    /// A wallet in or out of those that trade; the last one stays, and none
    /// goes in past the plan's cap.
    pub fn toggle_trading(&mut self, address: &str) {
        if let Some(on) = toggled(&self.own_wallets(), &self.prefs.trading, self.trading_cap(), address) {
            self.set_trading(on);
        }
    }

    /// The wallets that trade from now on, as many as the plan allows.
    pub fn set_trading(&mut self, mut on: Vec<String>) {
        on.truncate(self.trading_cap());
        if !on.is_empty() && on != self.prefs.trading {
            self.prefs.trading = on;
            self.prefs.save();
        }
    }

    /// Each wallet's lamports, in the vault's order; empty until fetched.
    pub fn wallet_balances(&self) -> Vec<Option<u64>> {
        let addresses: Vec<String> = self.dev.wallets.iter().map(|w| w.address.clone()).collect();
        if addresses.is_empty() {
            return Vec::new();
        }
        match self
            .engine
            .query(
                &Query::Lamports(addresses),
                self.engine.balances_every(Duration::from_secs(20)),
            )
            .value
            .as_deref()
        {
            Some(Answer::Lamports(l)) => l.clone(),
            _ => Vec::new(),
        }
    }

    /// Every wallet's lamports and tokens fetched again.
    pub fn refresh_balances(&mut self, cx: &mut Context<Self>) {
        let all = self.own_wallets();
        if all.is_empty() {
            return;
        }
        let q = self.engine.queries();
        q.refresh(&Query::Lamports(all.clone()));
        for a in all {
            q.refresh(&Query::Holdings(a));
        }
        cx.notify();
    }

    /// Whether a fetch of the wallets' balances is on its way.
    fn balances_loading(&self) -> bool {
        let all = self.own_wallets();
        if all.is_empty() {
            return false;
        }
        let lamports = self.engine.balances_every(Duration::from_secs(20));
        let tokens = self.engine.balances_every(Duration::from_secs(30));
        self.engine.query(&Query::Lamports(all.clone()), lamports).loading
            || all.into_iter().any(|a| self.engine.query(&Query::Holdings(a), tokens).loading)
    }

    /// The sidebar as a part of its own (`section.rs`).
    pub fn sidebar_section(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let w = self.sidebar_width();
        self.sidebar_view(w, cx).into_any_element()
    }

    pub fn sidebar_view(&mut self, w: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let page = self.prefs.sidebar_page;
        let body = match page {
            SidebarPage::Holdings => self.holdings_page(&p, cx),
            SidebarPage::Wallets => self.wallets_page(&p, cx),
        };
        v_flex()
            .w(px(w))
            .h_full()
            .flex_none()
            .pt(px(crate::shell::TITLEBAR))
            .bg(p.l1)
            .border_r_1()
            .border_color(p.border)
            .child(self.sidebar_tabs(page, &p, cx))
            .child(body)
            .child(self.sidebar_footer(cx))
            .children(self.wallet_menu(cx))
    }

    fn sidebar_tabs(&self, page: SidebarPage, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: &'static str, to: SidebarPage| {
            let on = page == to;
            let (hover, text) = (p.hover, p.text);
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(on, |d| d.bg(ui::segment_plate(p)).border_color(p.border).text_color(p.text))
                .when(!on, |d| {
                    d.border_color(p.wash(0.))
                        .text_color(p.muted)
                        .hover(move |s| s.bg(hover).text_color(text))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.prefs.sidebar_page != to {
                        this.prefs.sidebar_page = to;
                        this.prefs.save();
                        this.sidebar.fan = None;
                        cx.notify();
                    }
                }))
                .child(label)
        };
        div().flex_none().px(px(8.)).pt(px(6.)).pb(px(4.)).child(
            h_flex()
                .h(px(28.))
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(6.))
                .bg(p.wash(0.035))
                .border_1()
                .border_color(p.border)
                .child(tab("sidebar-holdings", "Holdings", SidebarPage::Holdings))
                .child(tab("sidebar-wallets", "Wallets", SidebarPage::Wallets)),
        )
    }

    fn refresh_button(&self, busy: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !busy && !self.dev.wallets.is_empty();
        let hover = p.hover;
        let text = p.text;
        let glyph = ui::icon("refresh-cw").size(px(13.)).text_color(p.muted).group_hover("sidebar-refresh", move |s| s.text_color(text));
        div()
            .id("sidebar-refresh")
            .group("sidebar-refresh")
            .size(px(22.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .tip(if busy { "Reading the balances…" } else { "Refresh balances" })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_balances(cx)))
            })
            .when(!enabled, |d| d.opacity(0.45))
            .child(if busy { spinning(glyph, "sidebar-refresh-spin", SPIN_REFRESH) } else { glyph.into_any_element() })
    }

    // ------------------------------------------------------------ holdings

    fn holdings_page(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let wallets = self.dev.wallets.clone();
        let held: Vec<Option<Vec<Holding>>> = wallets.iter().map(|w| self.holdings_of(&w.address)).collect();
        // Each mint summed over the wallets, and who holds how much of it.
        let mut summed: HashMap<String, Holding> = HashMap::new();
        let mut holders: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        for (w, held) in wallets.iter().zip(&held) {
            let Some(held) = held else { continue };
            let name = self.own_label(&w.address).unwrap_or_default();
            for h in held.iter().filter(|h| h.atoms > 0) {
                let sum = summed
                    .entry(h.mint.clone())
                    .or_insert_with(|| Holding { mint: h.mint.clone(), decimals: h.decimals, ..Holding::default() });
                sum.atoms = sum.atoms.saturating_add(h.atoms);
                sum.amount += h.amount;
                holders.entry(h.mint.clone()).or_default().push((name.clone(), h.amount));
            }
        }
        let rows = self.names_of(summed.keys().cloned().collect());
        let summed: Vec<(Holding, usize)> = summed
            .into_values()
            .map(|h| {
                let n = holders.get(&h.mint).map_or(0, Vec::len);
                (h, n)
            })
            .collect();
        let mut priced = self.priced(summed, &rows);
        for x in &mut priced {
            if let Some(mut h) = holders.remove(&x.h.mint) {
                h.sort_by(|a, b| b.1.total_cmp(&a.1));
                x.holders = h;
            }
        }
        priced.sort_by(|a, b| {
            b.value()
                .unwrap_or(0.)
                .total_cmp(&a.value().unwrap_or(0.))
                .then_with(|| b.h.amount.total_cmp(&a.h.amount))
        });
        let total: f64 = priced.iter().filter_map(Priced::value).sum();
        let n = priced.len();
        let busy = self.balances_loading();

        let head = page_head(p).child(sum("Total", fmt::usd(total), p)).child(
            h_flex()
                .flex_none()
                .gap(px(6.))
                .items_center()
                .child(div().text_color(p.muted).child(format!("{n} token{}", if n == 1 { "" } else { "s" })))
                .child(self.refresh_button(busy, p, cx)),
        );

        let on_screen = match self.page() {
            Page::Token(m) => Some(m.clone()),
            _ => None,
        };
        let mut list = v_flex();
        if priced.is_empty() {
            let failure = self.holdings_failure(wallets.iter().map(|w| w.address.as_str()));
            if wallets.is_empty() {
                list = list.child(no_wallet(p, cx));
            } else if let Some(e) = failure {
                list = list.child(empty_note(fmt::first_line(&e), p).text_color(p.danger));
            } else if held.iter().any(Option::is_some) {
                list = list.child(empty_note("No tokens in your wallets yet. What you buy shows here.", p));
            } else {
                // The balances are on their way: the rows' shapes.
                for k in 0..3 {
                    list = list.child(
                        h_flex()
                            .h(px(HOLDING_H))
                            .px(px(8.))
                            .gap(px(10.))
                            .items_center()
                            .opacity(1. - k as f32 * 0.25)
                            .child(ui::skeleton(24., 24., p).rounded(px(6.)))
                            .child(v_flex().flex_1().gap(px(5.)).child(ui::skeleton(54., 10., p)).child(ui::skeleton(84., 8., p)))
                            .child(v_flex().items_end().gap(px(5.)).child(ui::skeleton(40., 10., p)).child(ui::skeleton(28., 8., p))),
                    );
                }
            }
        }
        for (i, x) in priced.iter().enumerate() {
            let current = on_screen.as_deref() == Some(x.h.mint.as_str());
            list = list.child(self.holding_row(i, x, current, p, cx));
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .child(head)
            .child(list_body("sidebar-holdings-list", list))
            .into_any_element()
    }

    fn holding_row(&self, i: usize, x: &Priced, current: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mint = x.h.mint.clone();
        let short = fmt::short_key(&mint, 4, 4);
        let symbol = if x.symbol.is_empty() { short.clone() } else { x.symbol.clone() };
        let sub = if x.name.is_empty() || x.name == symbol { short } else { x.name.clone() };
        let held_by: Vec<String> = x.holders.iter().map(|(w, a)| format!("{w}: {}", fmt::num(*a))).collect();
        let hover = p.hover;
        h_flex()
            .id(("sidebar-holding", i))
            .flex_none()
            .h(px(HOLDING_H))
            .px(px(8.))
            .gap(px(10.))
            .items_center()
            .rounded(px(6.))
            .font_features(ui::tabular())
            .cursor_pointer()
            .when(current, |d| d.bg(p.selected))
            .hover(move |s| s.bg(hover))
            .when(held_by.len() > 1, |d| d.tip_list(held_by.join("\n")))
            .opens(cx, move |this, behind, window, cx| this.go_to(Page::Token(mint.clone()), behind, window, cx))
            .child(self.token_logo(&x.h.mint, &x.name, 24., p))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(symbol),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(p.faint)
                            .child(sub),
                    ),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if x.value().is_some() { p.text } else { p.faint })
                            .child(x.value().map_or_else(|| fmt::NONE.to_string(), fmt::usd)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(p.faint)
                            .child(fmt::num(x.h.amount)),
                    ),
            )
    }

    // ------------------------------------------------------------ wallets

    fn wallets_page(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let counter = self.trade.counter;
        let sol = counter == WSOL;
        let counter_mint = counter.to_string();
        let quote = trade::counter_label(&counter);
        let mint = match self.page() {
            Page::Token(m) => Some(m.clone()),
            _ => None,
        };
        let wallets = self.dev.wallets.clone();
        let lamports = self.wallet_balances();
        let held: Vec<Option<Vec<Holding>>> = wallets.iter().map(|w| self.holdings_of(&w.address)).collect();
        let amount_in = |h: &Option<Vec<Holding>>, m: &str| {
            h.as_ref().map(|h| h.iter().find(|x| x.mint == m).map_or(0., |x| x.amount))
        };
        let quotes: Vec<Option<f64>> = (0..wallets.len())
            .map(|i| {
                if sol {
                    lamports.get(i).map(|l| l.unwrap_or(0) as f64 / 1e9)
                } else {
                    amount_in(&held[i], &counter_mint)
                }
            })
            .collect();
        let tokens: Vec<Option<f64>> = held.iter().map(|h| mint.as_deref().and_then(|m| amount_in(h, m))).collect();
        let busy = self.balances_loading();

        // Each side takes an equal share, so the refresh sits at the middle.
        let mut right = h_flex().flex_1().min_w_0().gap(px(6.)).items_center().justify_end();
        if let Some(m) = &mint {
            let symbol = self.token_symbol(m);
            let face = match m.parse::<Address>() {
                Ok(a) if a == WSOL => self.sol_logo(14.),
                _ => self.token_logo(m, &symbol, 14., p),
            };
            let total: f64 = tokens.iter().flatten().sum();
            right = right.child(
                h_flex()
                    .id("sidebar-token-total")
                    .min_w_0()
                    .gap(px(6.))
                    .items_center()
                    .tip(format!("{symbol}\nheld across the wallets"))
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(fmt::num(total)))
                    .child(face),
            );
        }
        let total_quote: f64 = quotes.iter().flatten().sum();
        let head = page_head(p)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .items_center()
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(quote_figure(total_quote, sol)))
                    .child(self.quote_face(&counter, quote, p)),
            )
            .child(self.refresh_button(busy, p, cx))
            .child(right);

        let rows = Rows {
            counter,
            quote,
            mint: mint.as_deref(),
            can_trade: mint.as_deref().is_some_and(|m| m.parse::<Address>().is_ok()) && self.plan.open(Lane::Send),
            busy: self.trade.busy(),
            cap: self.trading_cap(),
        };
        let trading = self.trading();
        let mut list = v_flex();
        if wallets.is_empty() {
            list = list.child(no_wallet(p, cx));
        }
        for (i, w) in wallets.iter().enumerate() {
            let selected = trading.contains(&w.address);
            let figures = Figures {
                selected,
                held_out: self.held_out(&trading, &w.address),
                last: selected && trading.len() == 1,
                quote: quotes[i],
                token: tokens[i],
            };
            list = list.child(self.wallet_row(i, w, &figures, &rows, p, cx));
            if self.sidebar.open.as_deref() == Some(w.address.as_str()) {
                if let Some(action) = self.sidebar.action {
                    list = list.child(self.row_form(w, action, p, cx));
                }
            }
        }
        list = list.children(self.error_line(p));
        v_flex()
            .flex_1()
            .min_h_0()
            .child(head)
            .child(list_body("sidebar-wallets-list", list))
            .into_any_element()
    }

    /// What the order panel pays with: SOL's own logo, else the mint's.
    fn quote_face(&self, counter: &Address, label: &'static str, p: &Palette) -> impl IntoElement {
        let face = if *counter == WSOL {
            img(assets::solana()).size(px(14.)).flex_none().into_any_element()
        } else {
            self.token_logo(&counter.to_string(), label, 14., p)
        };
        div()
            .id("sidebar-quote")
            .flex_none()
            .tip(format!("{label}\nwhat the order panel pays with"))
            .child(face)
    }

    fn error_line(&self, p: &Palette) -> Option<Div> {
        let e = (!self.dev.busy).then(|| self.dev.error.clone()).flatten()?;
        Some(
            h_flex()
                .px(px(8.))
                .py(px(8.))
                .gap(px(6.))
                .items_start()
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(p.danger)
                .child(ui::icon("circle-alert").size(px(13.)).mt(px(1.5)).text_color(p.danger))
                .child(div().flex_1().min_w_0().child(fmt::first_line(&e))),
        )
    }

    fn wallet_row(&self, i: usize, w: &WalletInfo, f: &Figures, r: &Rows, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.own_label(&w.address).unwrap_or_default();
        let cap = self.cap_hint();
        let hint = if f.last {
            "the only wallet that trades"
        } else if f.selected {
            "click: leave it out of the trades"
        } else if f.held_out {
            cap.as_str()
        } else {
            "click: trade with it too"
        };
        let (toggle, menu_for) = (w.address.clone(), w.address.clone());
        let (hover, text) = (if f.selected { p.selected } else { p.hover }, p.text);
        let rest = if f.selected { p.text } else { p.body };
        let quote_tip = match f.quote {
            Some(q) => format!("{q:.4} {}", r.quote),
            None => "Waiting for the balance…".to_string(),
        };
        let held = f.token.unwrap_or(0.);
        h_flex()
            .id(("sidebar-wallet", i))
            .flex_none()
            .h(px(ROW_H))
            .px(px(if r.can_trade { 6. } else { 8. }))
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .text_size(px(13.))
            .font_features(ui::tabular())
            .text_color(rest)
            .cursor_pointer()
            .when(f.selected, |d| d.bg(p.selected))
            .when(f.held_out, |d| d.opacity(0.5))
            .hover(move |s| s.bg(hover).text_color(text))
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if ev.modifiers().secondary() {
                    this.set_trading(vec![toggle.clone()]);
                } else {
                    this.toggle_trading(&toggle);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.menu = Some((menu_for.clone(), ev.position));
                    this.sidebar.fan = None;
                    cx.notify();
                }),
            )
            .when(r.can_trade, |d| d.child(self.bolt(i, &w.address, Side::Buy, f, r, p, cx)))
            .child(
                div()
                    .id(("sidebar-wallet-quote", i))
                    .flex_none()
                    .min_w(px(40.))
                    .text_size(px(12.))
                    .text_right()
                    .when(f.quote.is_none(), |d| d.opacity(0.5))
                    .tip(quote_tip)
                    .child(quote_figure(f.quote.unwrap_or(0.), r.counter == WSOL)),
            )
            .child(
                div()
                    .id(("sidebar-wallet-name", i))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(f.selected, |d| d.font_weight(FontWeight::MEDIUM))
                    .tip(if r.cap == 0 {
                        format!("{}\n{hint}\nright click: more", w.address)
                    } else {
                        format!("{}\n{hint}\n{ALONE_KEYS}: trade with it alone\nright click: more", w.address)
                    })
                    .child(name),
            )
            .when(r.mint.is_some(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(if held > 0. { p.muted } else { p.faint })
                        .when(f.token.is_none(), |d| d.opacity(0.5))
                        .child(fmt::num(held)),
                )
            })
            .when(r.can_trade, |d| d.child(self.bolt(i, &w.address, Side::Sell, f, r, p, cx)))
    }

    /// A row's quick buy or sell: the first preset on a click, the next
    /// three fanned out under the pointer.
    #[allow(clippy::too_many_arguments)]
    fn bolt(&self, i: usize, wallet: &str, side: Side, f: &Figures, r: &Rows, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let buy = side == Side::Buy;
        let key = if buy { "buy" } else { "sell" };
        let color = if buy { p.up() } else { p.down() };
        // A wallet the plan's cap holds out does not trade, quickly or not.
        let enabled = !r.busy && !f.held_out && (buy || f.token.is_some_and(|t| t > 0.));
        let (first, rest): (String, Vec<String>) = if buy {
            let set = trade::buy_presets(&r.counter);
            (set[0].to_string(), set[1..].iter().map(|s| s.to_string()).collect())
        } else {
            let set = trade::SELL_PRESETS;
            (set[3].to_string(), set[..3].iter().map(|s| s.to_string()).collect())
        };
        let open = enabled && self.sidebar.fan.as_ref().is_some_and(|(w, s)| w == wallet && *s == side);
        let mint = r.mint.unwrap_or_default().to_string();
        let (on_click, on_hover, fan_mint) = (wallet.to_string(), wallet.to_string(), mint.clone());
        let glyph = ui::icon("zap").size(px(12.)).text_color(if enabled { color } else { p.faint.opacity(0.6) });
        let button = div()
            .id(SharedString::from(format!("bolt-{key}-{i}")))
            .size(px(BOLT))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .when(enabled, |d| d.cursor_pointer().bg(color.opacity(if open { 0.2 } else { 0.1 })))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if enabled {
                    this.quick_trade(&on_click, &mint, side, &first, cx);
                }
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.bolt_hover(&on_hover, side, enabled, *hovered, cx)
            }))
            .child(glyph);
        div()
            .relative()
            .flex_none()
            .size(px(BOLT))
            .child(button)
            .when(open, |d| {
                d.child(deferred(self.fan(i, wallet, side, rest, &fan_mint, color, p, cx)).with_priority(1))
            })
            .into_any_element()
    }

    /// The three presets after the bolt's, sprung out of it.
    #[allow(clippy::too_many_arguments)]
    fn fan(
        &self,
        i: usize,
        wallet: &str,
        side: Side,
        presets: Vec<String>,
        mint: &str,
        color: Hsla,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let buy = side == Side::Buy;
        let key = if buy { "buy" } else { "sell" };
        let left = if buy { -2. } else { BOLT + 2. - FAN_W };
        // Every pill starts under the bolt, at its center.
        let from = (BOLT / 2. - left - PILL_W / 2., BOLT / 2. + FAN_TOP - PILL_H / 2.);
        let hover = p.l3;
        let mut area = div()
            .id(SharedString::from(format!("fan-{key}-{i}")))
            .absolute()
            .left(px(left))
            .top(px(-FAN_TOP))
            .w(px(FAN_W))
            .h(px(FAN_H))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.fan_hover(*hovered, cx)));
        for (k, preset) in presets.into_iter().enumerate() {
            let (dx, dy) = FAN[k];
            let to = (from.0 + if buy { dx } else { -dx }, from.1 + dy);
            let (wallet, mint, label) = (wallet.to_string(), mint.to_string(), preset.clone());
            let pill = div()
                .id(SharedString::from(format!("fan-{key}-{i}-{k}")))
                .absolute()
                .w(px(PILL_W))
                .h(px(PILL_H))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.overlay)
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., if p.dark { 0.4 } else { 0.1 }),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(6.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(ui::tabular())
                .text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.fan = None;
                    this.quick_trade(&wallet, &mint, side, &preset, cx);
                }))
                .child(label)
                .with_animation(
                    SharedString::from(format!("fan-in-{key}-{i}-{k}")),
                    Animation::new(FAN_OPEN).with_easing(back_out),
                    move |el, t| {
                        el.left(px(from.0 + (to.0 - from.0) * t))
                            .top(px(from.1 + (to.1 - from.1) * t))
                            .opacity(t.clamp(0., 1.))
                    },
                );
            area = area.child(pill);
        }
        area
    }

    fn bolt_hover(&mut self, wallet: &str, side: Side, enabled: bool, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            self.sidebar.bolt_hot = false;
            self.close_fan_soon(cx);
            return;
        }
        if !enabled {
            return;
        }
        self.sidebar.bolt_hot = true;
        let same = self.sidebar.fan.as_ref().is_some_and(|(w, s)| w == wallet && *s == side);
        if !same {
            self.sidebar.fan = Some((wallet.to_string(), side));
            self.sidebar.fan_hot = false;
            cx.notify();
        }
    }

    fn fan_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.sidebar.fan_hot = hovered;
        if !hovered {
            self.close_fan_soon(cx);
        }
    }

    /// The fan put away, unless the pointer is back on its bolt or over it
    /// in a moment.
    fn close_fan_soon(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FAN_GRACE).await;
            let _ = this.update(cx, |d, cx| {
                if d.sidebar.fan.is_some() && !d.sidebar.bolt_hot && !d.sidebar.fan_hot {
                    d.sidebar.fan = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn warn(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let p = cx.pal();
        self.toast(text, p.warning, None);
        cx.notify();
    }

    /// One wallet's swap of the token on screen: `preset` of the panel's
    /// counter for a buy (`0.5`), a share of what it holds for a sell
    /// (`50%`), at the panel's slippage.
    fn quick_trade(&mut self, wallet: &str, mint: &str, side: Side, preset: &str, cx: &mut Context<Self>) {
        let (Ok(token), Ok(owner)) = (mint.parse::<Address>(), wallet.parse::<Address>()) else { return };
        if self.held_out(&self.trading(), wallet) {
            let hint = self.cap_hint();
            return self.warn(hint, cx);
        }
        let counter = self.trade.counter;
        let (input, output) = match side {
            Side::Buy => (counter, token),
            Side::Sell => (token, counter),
        };
        let name = self.own_label(wallet).unwrap_or_default();
        let spend = match side {
            Side::Buy => trade::counter_label(&counter).to_string(),
            Side::Sell => self.token_symbol(mint),
        };
        let Some(decimals) = self.engine.decimals(&input) else {
            return self.warn("The market is still loading", cx);
        };
        let have = self.spendable(wallet, &input);
        let atoms = match (trade::read_amount(preset, decimals), have) {
            (None, _) => return,
            (Some(Amount::Each(a)), Some(h)) if a > h => {
                return self.warn(format!("Not enough {spend} in {name}"), cx);
            }
            (Some(Amount::Each(a)), _) => a,
            (Some(Amount::Share(bps)), Some(h)) => (h as u128 * bps as u128 / 10_000) as u64,
            (Some(Amount::Share(_)), None) => return self.warn("Reading the balances…", cx),
        };
        if atoms == 0 {
            return self.warn(format!("No {spend} in {name}"), cx);
        }
        let ask = Ask {
            input,
            output,
            amount: atoms,
            mode: Direction::ExactIn,
            slippage_bps: self.trade.slippage_bps,
            only_direct: false,
        };
        if let Err(e) = self.engine.quote(&ask) {
            let words = fmt::no_route(&e);
            return self.warn(if words.is_empty() { "No route for this amount".to_string() } else { words }, cx);
        }
        self.send_swaps(vec![(owner, ask)], cx);
    }

    // ------------------------------------------------------------ a wallet's menu

    /// The menu of the wallet right-clicked, drawn over everything.
    fn wallet_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (address, at) = self.sidebar.menu.clone()?;
        let name = self.own_label(&address)?;
        let p = cx.pal();
        let trading = self.trading();
        let cap = self.trading_cap();
        let alone = cap == 0 || (trading.len() == 1 && trading[0] == address);
        // Every wallet, if the plan's cap holds them all.
        let all = trading.len() == self.dev.wallets.len() || self.dev.wallets.len() > cap;
        let view = cx.entity().downgrade();
        type Do = fn(&mut Desk, String, &mut Window, &mut Context<Desk>);
        let item = |key: &'static str, label: &'static str, keys: Option<&'static str>, on: bool, danger: bool, act: Do| {
            let hover = p.hover;
            let address = address.clone();
            h_flex()
                .id(key)
                .flex_none()
                .gap(px(16.))
                .justify_between()
                .h(px(28.))
                .px(px(8.))
                .items_center()
                .rounded(px(4.))
                .text_color(if !on {
                    p.faint
                } else if danger {
                    p.danger
                } else {
                    p.text
                })
                .when(on, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _, window, cx| {
                        this.sidebar.menu = None;
                        act(this, address.clone(), window, cx);
                        cx.notify();
                    }))
                })
                .child(label)
                .when_some(keys, |d, keys| d.child(div().text_color(p.faint).text_size(px(11.5)).child(keys)))
        };
        let rule = || div().flex_none().h(px(1.)).mx(px(-4.)).my(px(4.)).bg(p.border);
        let menu = v_flex()
            .id("wallet-menu")
            .min_w(px(220.))
            .p(px(4.))
            .gap(px(1.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
                offset: point(px(0.), px(6.)),
                blur_radius: px(16.),
                spread_radius: px(-2.),
                inset: false,
            }])
            .font_family(assets::SANS)
            .text_size(px(12.5))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(move |_, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.sidebar.menu.take().is_some() {
                        cx.notify();
                    }
                });
            })
            .child(
                v_flex()
                    .px(px(8.))
                    .pt(px(4.))
                    .pb(px(5.))
                    .gap(px(1.))
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(p.text).child(name))
                    .child(
                        div()
                            .font_family(assets::MONO)
                            .text_size(px(11.))
                            .text_color(p.faint)
                            .child(fmt::short_key(&address, 6, 6)),
                    ),
            )
            .child(rule())
            .child(item("wm-open", "Open wallet", None, true, false, |d, a, _, cx| d.open_wallet(a, cx)))
            .child(item("wm-copy", "Copy address", None, true, false, |_, a, window, cx| {
                ui::copy(format!("copy-address:{a}"), a, window, cx)
            }))
            .child(rule())
            .child(item("wm-alone", "Trade with it alone", Some(ALONE_KEYS), !alone, false, |d, a, _, _| {
                d.set_trading(vec![a])
            }))
            .child(item("wm-all", "Trade with every wallet", None, !all, false, |d, _, _, _| {
                let every = d.own_wallets();
                d.set_trading(every)
            }))
            .child(rule())
            .child(item("wm-rename", "Rename…", None, true, false, |d, a, window, cx| {
                d.open_form(a, RowAction::Rename, window, cx)
            }))
            .child(item("wm-backup", "Back up key…", None, true, false, |d, a, window, cx| {
                d.open_form(a, RowAction::Backup, window, cx)
            }))
            .child(item("wm-remove", "Remove…", None, true, true, |d, a, window, cx| {
                d.open_form(a, RowAction::Remove, window, cx)
            }));
        Some(deferred(anchored().position(at).snap_to_window().child(menu)).with_priority(2).into_any_element())
    }

    /// A wallet's form under its row: its name as it is to rename it, the
    /// password asked for the others.
    fn open_form(&mut self, address: String, action: RowAction, window: &mut Window, cx: &mut Context<Self>) {
        self.device.forget_export();
        let input = if action == RowAction::Rename {
            let name = self.dev.wallets.iter().find(|w| w.address == address).map(|w| w.label.clone()).unwrap_or_default();
            self.label.update(cx, |s, cx| s.set_value(name, window, cx));
            self.label.clone()
        } else {
            self.password.update(cx, |s, cx| s.set_value("", window, cx));
            self.password.clone()
        };
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.sidebar.open = Some(address);
        self.sidebar.action = Some(action);
    }

    fn close_form(&mut self, cx: &mut Context<Self>) {
        self.sidebar.open = None;
        self.sidebar.action = None;
        self.device.forget_export();
        cx.notify();
    }

    fn row_form(&self, w: &WalletInfo, action: RowAction, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match action {
            RowAction::Rename => "Rename",
            RowAction::Backup => "Back up the key",
            RowAction::Remove => "Remove the wallet",
        };
        let mut panel = v_flex()
            .gap(px(6.))
            .mx(px(2.))
            .mb(px(4.))
            .p(px(8.))
            .rounded(px(8.))
            .bg(p.wash(0.03))
            .border_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title))
                    .child(ui::tool("close-form", "x", "Close", p, true).on_click(cx.listener(|this, _, _, cx| this.close_form(cx)))),
            );
        let address = w.address.clone();
        match action {
            RowAction::Rename => {
                panel = panel.child(field(&self.label, p)).child(
                    ui::button("save-name", "Save", Tone::Solid, p, true)
                        .w_full()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let label = take(&this.label, window, cx);
                            this.device.rename(address.clone(), label.to_string());
                            this.close_form(cx);
                        })),
                );
            }
            RowAction::Backup => {
                let shown = self
                    .dev
                    .exported
                    .as_ref()
                    .filter(|(a, _)| *a == w.address)
                    .map(|(_, s)| s.clone());
                panel = match shown {
                    None => panel
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.muted)
                                .child("The private key, for another wallet. Anyone with it owns the funds."),
                        )
                        .child(field(&self.password, p))
                        .child(
                            ui::button("show-key", "Show key", Tone::Filled, p, true)
                                .w_full()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let pw = take(&this.password, window, cx);
                                    this.device.export(address.clone(), pw);
                                    cx.notify();
                                })),
                        ),
                    Some(secret) => {
                        let copy = secret.clone();
                        let mark: SharedString = format!("copy-key:{}", w.address).into();
                        panel
                            .child(
                                div()
                                    .p(px(8.))
                                    .rounded(px(6.))
                                    .bg(p.wash(0.04))
                                    .border_1()
                                    .border_color(p.border)
                                    .font_family(assets::MONO)
                                    .text_size(px(11.))
                                    .text_color(p.text)
                                    .child(secret.expose().to_string()),
                            )
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(ui::copy_button("copy-key", &mark, Tone::Filled, p).flex_1().on_click(
                                        move |_, window, cx| ui::copy(mark.clone(), copy.expose().to_string(), window, cx),
                                    ))
                                    .child(
                                        ui::button("hide-key", "Hide", Tone::Solid, p, true)
                                            .flex_1()
                                            .on_click(cx.listener(|this, _, _, cx| this.close_form(cx))),
                                    ),
                            )
                    }
                };
            }
            RowAction::Remove => {
                panel = panel
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.muted)
                            .child("Without a backup, its key is gone for good."),
                    )
                    .child(field(&self.password, p))
                    .child(
                        ui::button("remove", "Remove wallet", Tone::Danger, p, true)
                            .w_full()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let pw = take(&this.password, window, cx);
                                this.device.remove(address.clone(), pw);
                                this.close_form(cx);
                            })),
                    );
            }
        }
        panel
    }

    // ------------------------------------------------------------ footer

    fn sidebar_footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let label = self
            .trading()
            .first()
            .and_then(|a| self.own_label(a))
            .unwrap_or_default();
        let initial = label.chars().next().map_or("·".into(), |c| c.to_uppercase().to_string());
        let on = *self.page() == Page::Portfolio;
        let hover = p.hover;
        let text = p.text;
        h_flex()
            .flex_none()
            .h(px(44.))
            .px(px(8.))
            .gap(px(4.))
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .id("vault-pill")
                    .min_w_0()
                    .h(px(28.))
                    .pl(px(5.))
                    .pr(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.selected).text_color(p.text))
                    .when(!on, |d| d.text_color(p.body).hover(move |s| s.bg(hover).text_color(text)))
                    .tip("Keys on this computer, encrypted. Click for the portfolio.")
                    .on_click(cx.listener(|this, _, window, cx| this.go(Page::Portfolio, window, cx)))
                    .child(
                        div()
                            .size(px(18.))
                            .flex_none()
                            .rounded(px(5.))
                            .bg(p.wash(0.08))
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(initial),
                    )
                    .child("Portfolio"),
            )
            .child(
                h_flex()
                    .gap(px(2.))
                    .child(
                        ui::header_button("lock", "lock", "Lock the vault", &p)
                            .on_click(cx.listener(|this, _, _, _| this.device.lock())),
                    )
                    .child(
                        ui::header_button("settings", "settings", "Settings", &p)
                            .on_click(cx.listener(|this, _, window, cx| this.go(Page::Settings, window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{back_out, picked, quote_figure, toggled, within_cap};

    fn ws(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("W{i}")).collect()
    }

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn no_more_wallets_trade_than_the_plan_has() {
        let vault = ws(5);
        // In the vault's order, the first of those ticked within the cap.
        assert_eq!(picked(&vault, &s(&["W4", "W2", "W5"]), 2), (s(&["W2", "W4"]), s(&["W5"])));
        assert_eq!(picked(&vault, &s(&["W4", "W2"]), 3), (s(&["W2", "W4"]), vec![]));
        // None ticked: the first, if the plan has room for one.
        assert_eq!(picked(&vault, &[], 3), (s(&["W1"]), vec![]));
        // An unknown plan, no plan: none trades.
        assert_eq!(picked(&vault, &s(&["W1", "W2"]), 0), (vec![], s(&["W1", "W2"])));
        assert_eq!(picked(&vault, &[], 0), (vec![], s(&["W1"])));
        // A wallet the vault no longer holds is passed over.
        assert_eq!(picked(&vault, &s(&["W9", "W3"]), 1), (s(&["W3"]), vec![]));
        assert_eq!(picked(&[], &s(&["W1"]), 3), (vec![], vec![]));
    }

    #[test]
    fn a_click_ticks_only_while_the_plan_has_room() {
        let vault = ws(4);
        assert_eq!(toggled(&vault, &s(&["W1"]), 2, "W3"), Some(s(&["W1", "W3"])));
        assert_eq!(toggled(&vault, &s(&["W1", "W3"]), 2, "W2"), None, "the cap is full");
        assert_eq!(toggled(&vault, &s(&["W1", "W3"]), 2, "W3"), Some(s(&["W1"])));
        assert_eq!(toggled(&vault, &s(&["W1"]), 2, "W1"), None, "the last one stays");
        assert_eq!(toggled(&vault, &s(&["W1"]), 0, "W2"), None, "no plan, no tick");
        assert_eq!(toggled(&vault, &s(&["W1"]), 2, "W9"), None, "not the vault's");
        // An older file ticked past the cap: a click leaves out one that
        // trades, and the ticks are the cap's from then on.
        assert_eq!(toggled(&vault, &s(&["W1", "W2", "W3", "W4"]), 2, "W2"), Some(s(&["W1"])));
        assert_eq!(toggled(&vault, &s(&["W1", "W2", "W3", "W4"]), 2, "W4"), None, "held out");
    }

    #[test]
    fn an_order_goes_from_no_more_wallets_than_the_plan_has() {
        let trading = s(&["W1", "W2"]);
        assert_eq!(within_cap(&trading, 2, &s(&["W1", "W2"])), [true, true]);
        assert_eq!(within_cap(&trading, 2, &s(&["W3"])), [false], "a quick trade past the cap");
        assert_eq!(within_cap(&trading, 3, &s(&["W3", "W4", "W3"])), [true, false, true]);
        assert_eq!(within_cap(&[], 0, &s(&["W1"])), [false]);
        assert_eq!(within_cap(&s(&["W1"]), 1, &s(&["W1", "W1"])), [true, true], "one wallet, several orders");
    }

    #[test]
    fn a_balance_is_as_short_as_a_row_has_room_for() {
        assert_eq!(quote_figure(0.0004, true), "0");
        assert_eq!(quote_figure(f64::NAN, true), "0");
        assert_eq!(quote_figure(0.1234, true), "0.123");
        assert_eq!(quote_figure(12.346, true), "12.35");
        assert_eq!(quote_figure(0.005, false), "0.0050");
        assert_eq!(quote_figure(12.346, false), "12.35");
        assert_eq!(quote_figure(1234.4, false), "1234");
    }

    #[test]
    fn the_fan_springs_past_its_place_and_settles() {
        assert!(back_out(0.).abs() < 1e-6);
        assert!(back_out(0.6) > 1.);
        assert!((back_out(1.) - 1.).abs() < 1e-6);
    }
}
