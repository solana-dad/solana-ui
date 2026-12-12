//! **Send, burn, receive**: SOL and tokens out of the vault's wallets, in a
//! dialog over the page. Portfolio opens it from its actions and from each
//! holding's row, a wallet of the vault from its head. The trader picks the
//! wallet, the asset and the amount and, for a send, the recipient: any
//! address, or another wallet of the vault in one click. The engine builds
//! the transaction (`dad_desktop_engine::transfer`); the device reads it by
//! rules of its own and shows what it read in a review of its own, which the
//! window never skips: "Don't ask again" is a swap's. Receive shows a
//! wallet's address, to copy.

use dad_desktop_engine::dad_vault::device::REVIEW_TTL;
use dad_desktop_engine::dad_vault::send::on_curve;
use dad_desktop_engine::dad_vault::{Outflow, Outgoing, Review};
use dad_desktop_engine::{Address, Progress, Query, SendAsk, SwapWatch};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};

use crate::shell::{is_pubkey, Desk};
use crate::theme::{Pal, Palette};
use crate::ui::{self, Tone, TipExt as _};
use crate::{assets, fmt};
use crate::zoom::px;

/// Lamports a signature costs, besides the priority fee.
const SIGNATURE_FEE: u64 = 5_000;
/// The least a wallet's account holds unless it holds nothing: its rent.
const RENT_MIN: u64 = 890_880;
/// An SPL token account's rent: what opening the recipient's costs, and
/// what a close gives back (a Token-2022 account's extensions add a little).
const TOKEN_RENT: u64 = 2_039_280;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Send,
    Burn,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picking {
    Wallet,
    Asset,
}

/// Who a holdings table's Send and Burn take from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// Nobody: a wallet's dialog, which acts on nothing.
    Nobody,
    /// The vault's wallets summed: the one that holds the most of it.
    Vault,
}

/// The dialog, while it is open.
pub struct Dialog {
    mode: Mode,
    /// The wallet it takes from.
    from: String,
    /// The asset: `None` for SOL.
    asset: Option<String>,
    amount: Entity<InputState>,
    to: Entity<InputState>,
    /// Close the token accounts a send or a burn of everything empties.
    close: bool,
    picking: Option<Picking>,
    /// The send on its way is this dialog's.
    asked: bool,
    /// How its last send ended: the signature and what it did, or why not.
    ended: Option<Result<(String, String), String>>,
    /// The sheet's own: with no field to type in (Receive), Escape still
    /// reaches the desk through it.
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// A send on its way, and what it does in words ("1.5 SOL to Wallet 2").
struct Sending {
    done: String,
    burn: bool,
    wallet: String,
    rx: SwapWatch,
    progress: Progress,
}

#[derive(Default)]
pub struct Transfers {
    pub dialog: Option<Dialog>,
    sending: Option<Sending>,
}

impl Transfers {
    pub fn busy(&self) -> bool {
        self.sending.as_ref().is_some_and(|s| on_its_way(&s.progress))
    }
}

fn on_its_way(p: &Progress) -> bool {
    matches!(p, Progress::Building | Progress::Review | Progress::Sent { .. })
}

/// What a wallet holds, as the dialog lists it.
struct Asset {
    /// `None` for SOL.
    mint: Option<String>,
    name: String,
    symbol: String,
    atoms: u64,
    /// The balance is known: SOL's comes with the wallet's stream.
    known: bool,
    decimals: u8,
    price_usd: Option<f64>,
}

impl Asset {
    fn amount(&self) -> f64 {
        self.atoms as f64 / 10f64.powi(self.decimals as i32)
    }

    fn value(&self) -> Option<f64> {
        self.price_usd.map(|p| p * self.amount())
    }

    /// Its balance in words, `—` until it is known.
    fn balance(&self) -> String {
        if self.known {
            fmt::atoms(self.atoms, self.decimals)
        } else {
            fmt::NONE.into()
        }
    }

    fn label(&self) -> String {
        if self.symbol.is_empty() {
            self.name.clone()
        } else {
            self.symbol.clone()
        }
    }
}

/// A warning in `color`: its icon, and its words wrapping beside it.
fn warning(text: &'static str, color: Hsla) -> Div {
    h_flex()
        .gap(px(8.))
        .items_start()
        .px(px(10.))
        .py(px(9.))
        .rounded(px(6.))
        .bg(color.opacity(0.08))
        .border_1()
        .border_color(color.opacity(0.22))
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(color)
        .child(div().pt(px(1.)).child(ui::icon("circle-alert").size(px(14.)).text_color(color)))
        .child(div().flex_1().min_w_0().child(text))
}

impl Desk {
    // ------------------------------------------------------------ the state

    /// The dialog in `mode`, from `from` (else the first wallet that trades,
    /// else the vault's first), on `asset` (`None`: SOL, or a burn's first
    /// token).
    pub fn open_transfer(
        &mut self,
        mode: Mode,
        from: Option<String>,
        asset: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let own = self.own_wallets();
        // A send is not a trade: the plan's cap does not hold it.
        let first = || self.trading().into_iter().next().or_else(|| own.first().cloned());
        let Some(from) = from.filter(|f| own.contains(f)).or_else(first) else {
            return;
        };
        let input = |window: &mut Window, cx: &mut Context<Self>, placeholder: &str| {
            let placeholder = placeholder.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let amount = input(window, cx, "0.0");
        let to = input(window, cx, "Recipient's address");
        let mut subs = Vec::new();
        for f in [&amount, &to] {
            subs.push(cx.subscribe_in(f, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    if let Some(d) = &mut this.portfolio.transfer.dialog {
                        if !d.asked {
                            d.ended = None;
                        }
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.do_transfer(cx),
                _ => {}
            }));
        }
        let asset = match mode {
            Mode::Burn => asset.or_else(|| self.first_token(&from)),
            _ => asset,
        };
        let field = amount.read(cx).focus_handle(cx);
        let focus = cx.focus_handle();
        self.portfolio.transfer.dialog = Some(Dialog {
            mode,
            from,
            asset,
            amount,
            to,
            close: true,
            picking: None,
            asked: false,
            ended: None,
            focus: focus.clone(),
            _subs: subs,
        });
        window.focus(if mode == Mode::Receive { &focus } else { &field }, cx);
        cx.notify();
    }

    pub fn close_transfer(&mut self, cx: &mut Context<Self>) {
        if self.portfolio.transfer.dialog.take().is_some() {
            cx.notify();
        }
    }

    pub fn transfer_open(&self) -> bool {
        self.portfolio.transfer.dialog.is_some()
    }

    fn with_dialog(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Dialog)) {
        if let Some(d) = &mut self.portfolio.transfer.dialog {
            f(d);
            cx.notify();
        }
    }

    fn set_transfer_field(&mut self, to: bool, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &self.portfolio.transfer.dialog {
            let f = if to { d.to.clone() } else { d.amount.clone() };
            f.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    /// Whom a holding's Send and Burn take from: the wallet, or the vault's
    /// wallet that holds the most of it.
    pub fn transfer_from(&self, holder: &Holder, mint: Option<&str>) -> Option<String> {
        match holder {
            Holder::Nobody => None,
            Holder::Vault => self
                .own_wallets()
                .into_iter()
                .map(|w| {
                    let held = match mint {
                        None => self.lamports_of(&w),
                        Some(m) => self.atoms_of(&w, m),
                    };
                    (held.unwrap_or(0), w)
                })
                .max_by_key(|(held, _)| *held)
                .map(|(_, w)| w),
        }
    }

    /// SOL, then the wallet's tokens, the most valued first.
    fn assets_of(&self, wallet: &str) -> Vec<Asset> {
        let lamports = self.lamports_of(wallet);
        let mut out = vec![Asset {
            mint: None,
            name: "Solana".into(),
            symbol: "SOL".into(),
            atoms: lamports.unwrap_or(0),
            known: lamports.is_some(),
            decimals: 9,
            price_usd: self.engine.sol_usd(),
        }];
        if let Some(held) = self.holdings_of(wallet) {
            let rows = self.names_of(held.iter().map(|h| h.mint.clone()).collect());
            let mut tokens: Vec<Asset> = self
                .priced(held.into_iter().map(|h| (h, 1)).collect(), &rows)
                .into_iter()
                .map(|x| Asset {
                    mint: Some(x.h.mint.clone()),
                    price_usd: x.price_usd,
                    name: x.name,
                    symbol: x.symbol,
                    atoms: x.h.atoms,
                    known: true,
                    decimals: x.h.decimals,
                })
                .collect();
            tokens.sort_by(|a, b| {
                b.value().unwrap_or(-1.).total_cmp(&a.value().unwrap_or(-1.)).then_with(|| a.mint.cmp(&b.mint))
            });
            out.extend(tokens);
        }
        out
    }

    /// What the dialog moves, and what it may pick from: the wallet's
    /// assets (a burn's, its tokens), and the one picked, else the first of
    /// them (what was picked is gone: sold, sent).
    fn dialog_assets(&self, d: &Dialog) -> (Vec<Asset>, Option<usize>) {
        let mut list = self.assets_of(&d.from);
        if d.mode == Mode::Burn {
            list.retain(|a| a.mint.is_some());
        }
        let at = list.iter().position(|a| a.mint == d.asset).or((!list.is_empty()).then_some(0));
        (list, at)
    }

    fn first_token(&self, wallet: &str) -> Option<String> {
        self.assets_of(wallet).into_iter().find_map(|a| a.mint)
    }

    /// A send's fee at most: a signature and the priority fee of Settings.
    fn transfer_fee(&self) -> u64 {
        SIGNATURE_FEE + self.engine.config().priority_lamports
    }

    /// The most of `a` a send or a burn from `from` takes: SOL keeps the fee.
    fn transfer_max(&self, a: &Asset) -> u64 {
        match a.mint {
            None => a.atoms.saturating_sub(self.transfer_fee()),
            Some(_) => a.atoms,
        }
    }

    /// The recipient typed, or why it is not one.
    fn transfer_to(&self, d: &Dialog, cx: &App) -> Result<Address, String> {
        let text = d.to.read(cx).value().trim().to_string();
        if text.is_empty() {
            return Err("Enter a recipient".into());
        }
        let to: Address = text
            .parse()
            .ok()
            .filter(|_| is_pubkey(&text))
            .ok_or_else(|| "Not a Solana address".to_string())?;
        if text == d.from {
            return Err("That is the wallet it leaves from".into());
        }
        Ok(to)
    }

    /// What the dialog asks the engine, or why it cannot yet: the words of
    /// its button.
    fn transfer_ask(&self, d: &Dialog, a: &Asset, cx: &App) -> Result<SendAsk, String> {
        if !a.known || self.lamports_of(&d.from).is_none() {
            return Err("Reading the balance…".into());
        }
        let text = d.amount.read(cx).value().to_string();
        let atoms = match fmt::parse_amount(&text, a.decimals) {
            Some(x) => x,
            None if text.trim().is_empty() => return Err("Enter an amount".into()),
            None => return Err("Not an amount".into()),
        };
        if atoms > a.atoms {
            return Err(format!("Only {} {} here", fmt::atoms(a.atoms, a.decimals), a.label()));
        }
        let fee = self.transfer_fee();
        let lamports = self.lamports_of(&d.from).unwrap_or(0);
        let close = d.close && atoms == a.atoms;
        let mint = |m: &String| m.parse::<Address>().map_err(|_| "Not a token".to_string());
        match (d.mode, &a.mint) {
            (Mode::Receive, _) => Err(String::new()),
            (Mode::Burn, None) => Err("SOL cannot be burned".into()),
            (Mode::Burn, Some(m)) => {
                if lamports < fee {
                    return Err("Not enough SOL for the fee".into());
                }
                Ok(SendAsk::Burn { mint: mint(m)?, atoms, close })
            }
            (Mode::Send, None) => {
                let to = self.transfer_to(d, cx)?;
                let Some(left) = lamports.checked_sub(atoms).and_then(|l| l.checked_sub(fee)) else {
                    return Err("Not enough SOL for this and the fee".into());
                };
                if left > 0 && left < RENT_MIN {
                    return Err(format!("Leave {} SOL or more, or send it all", fmt::atoms(RENT_MIN, 9)));
                }
                // An account that is not there yet starts at its rent.
                if atoms < RENT_MIN && self.lamports_of(&to.to_string()) == Some(0) {
                    return Err(format!("A new account takes {} SOL or more", fmt::atoms(RENT_MIN, 9)));
                }
                Ok(SendAsk::Sol { to, lamports: atoms })
            }
            (Mode::Send, Some(m)) => {
                let to = self.transfer_to(d, cx)?;
                if lamports < fee {
                    return Err("Not enough SOL for the fee".into());
                }
                Ok(SendAsk::Token { mint: mint(m)?, to, atoms, close })
            }
        }
    }

    /// A wallet as a send names it: the vault's name, else its address cut.
    fn recipient_name(&self, address: &str) -> String {
        self.own_label(address).unwrap_or_else(|| fmt::short_key(address, 4, 4))
    }

    fn do_transfer(&mut self, cx: &mut Context<Self>) {
        if self.portfolio.transfer.busy() {
            return;
        }
        let Some(d) = &self.portfolio.transfer.dialog else { return };
        let (list, at) = self.dialog_assets(d);
        let Some(a) = at.map(|i| &list[i]) else { return };
        let Ok(ask) = self.transfer_ask(d, a, cx) else { return };
        let Ok(wallet) = d.from.parse::<Address>() else { return };
        let from = d.from.clone();
        let amount = |atoms: u64| format!("{} {}", fmt::atoms(atoms, a.decimals), a.label());
        let done = match &ask {
            SendAsk::Sol { to, lamports } => format!("Sent {} to {}", amount(*lamports), self.recipient_name(&to.to_string())),
            SendAsk::Token { to, atoms, .. } => format!("Sent {} to {}", amount(*atoms), self.recipient_name(&to.to_string())),
            SendAsk::Burn { atoms, .. } => format!("Burned {}", amount(*atoms)),
        };
        let burn = matches!(ask, SendAsk::Burn { .. });
        let rx = self.engine.send(wallet, ask);
        let progress = rx.borrow().clone();
        self.portfolio.transfer.sending = Some(Sending {
            done,
            burn,
            wallet: from,
            rx,
            progress,
        });
        self.with_dialog(cx, |d| {
            d.asked = true;
            d.ended = None;
            d.picking = None;
        });
    }

    /// Follow the send on its way, and tell its end once: in the dialog
    /// that asked it, else in a toast. Whether anything moved.
    pub fn transfer_progress(&mut self) -> bool {
        let mut moved = false;
        if !self.dev.unlocked && self.portfolio.transfer.dialog.take().is_some() {
            moved = true;
        }
        let Some(s) = &mut self.portfolio.transfer.sending else { return moved };
        let now = s.rx.borrow().clone();
        if s.progress == now {
            return moved;
        }
        s.progress = now.clone();
        if on_its_way(&now) {
            return true;
        }
        let (done, burn, wallet) = (s.done.clone(), s.burn, s.wallet.clone());
        let p = if self.dark == Some(false) { Palette::light() } else { Palette::dark() };
        let tx = |s: &str| format!("https://solscan.io/tx/{s}");
        let ended = match &now {
            Progress::Landed { signature, .. } => Ok((signature.clone(), done.clone())),
            Progress::Failed { why, .. } => Err(fmt::first_line(why)),
            _ => return true,
        };
        let shown = match &mut self.portfolio.transfer.dialog {
            Some(d) if d.asked => {
                d.asked = false;
                d.ended = Some(ended.clone());
                true
            }
            _ => false,
        };
        if !shown {
            match (&ended, &now) {
                (Ok((sig, _)), _) => self.toast(done, p.success, Some(tx(sig))),
                (Err(why), Progress::Failed { signature, .. }) => {
                    let what = if burn { "Not burned" } else { "Not sent" };
                    self.toast(format!("{what}: {why}"), p.danger, signature.as_deref().map(tx));
                }
                _ => {}
            }
        }
        // Streamed, the balances move on their own.
        if ended.is_ok() && !self.engine.balances_streamed() {
            self.engine.queries().refresh(&Query::Lamports(self.own_wallets()));
            self.engine.queries().refresh(&Query::Holdings(wallet));
        }
        true
    }

    // ------------------------------------------------------------ the dialog

    pub fn transfer_dialog(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let Some(d) = self.portfolio.transfer.dialog.as_ref() else {
            return div().into_any_element();
        };
        let mode = d.mode;
        // Each function is a dialog of its own: it names itself, and has no
        // tabs to turn it into another.
        let (icon, title) = match mode {
            Mode::Send => ("send", "Send"),
            Mode::Burn => ("flame", "Burn"),
            Mode::Receive => ("arrow-down", "Receive"),
        };
        let head = h_flex()
            .justify_between()
            .items_center()
            .pb(px(4.))
            .child(
                h_flex()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(if mode == Mode::Burn { p.danger.opacity(0.10) } else { p.wash(0.05) })
                            .border_1()
                            .border_color(if mode == Mode::Burn { p.danger.opacity(0.22) } else { p.border })
                            .child(ui::icon(icon).size(px(15.)).text_color(if mode == Mode::Burn { p.danger } else { p.muted })),
                    )
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title)),
            )
            .child(
                ui::tool("transfer-close", "x", "Close (Esc)", &p, true)
                    .on_click(cx.listener(|this, _, _, cx| this.close_transfer(cx))),
            );
        let body = match &d.ended {
            Some(Ok((sig, done))) if !d.asked => self.transfer_done(mode, sig, done, &p, cx).into_any_element(),
            _ if mode == Mode::Receive => self.receive_body(&p, cx).into_any_element(),
            _ => self.transfer_form(&p, cx).into_any_element(),
        };
        let sheet = v_flex()
            .id("transfer-sheet")
            .track_focus(&d.focus)
            .w(px(440.))
            .max_w(relative(0.94))
            .max_h_full()
            .overflow_y_scroll()
            .p(px(20.))
            .gap(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(dialog_shadow(&p))
            .text_size(px(13.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .child(body);
        // Pinned to the window's corner, as the wallet's dialog is; its top
        // stays put as its content grows or shrinks (a list opened, another
        // mode), so its tabs do not move under the pointer.
        div()
            .id("transfer-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .pt(px(72.))
            .pb(px(24.))
            .bg(hsla(0., 0., 0., if p.dark { 0.45 } else { 0.24 }))
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_transfer(cx)))
            .child(sheet)
            .into_any_element()
    }

    /// A field's label, small over it.
    fn field_label(text: &'static str, p: &Palette) -> Div {
        ui::field_label(text, p)
    }

    /// The wallet it takes from, and the list of the vault's to pick another.
    fn wallet_picker(&self, d: &Dialog, p: &Palette, cx: &mut Context<Self>) -> Div {
        let open = d.picking == Some(Picking::Wallet);
        let line = |address: &str| {
            let name = self.own_label(address).unwrap_or_default();
            let sol = self.lamports_of(address).map_or_else(|| fmt::NONE.to_string(), |l| format!("{} SOL", fmt::atoms(l, 9)));
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(10.))
                .items_center()
                .child(ui::avatar(address, &name, 28., p))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(p.text).child(name))
                        .child(div().font_family(assets::MONO).text_size(px(11.)).text_color(p.muted).child(fmt::short_key(address, 4, 4))),
                )
                .child(div().flex_none().text_color(p.body).font_features(ui::tabular()).child(sol))
        };
        let (hover, edge) = (p.wash(0.06), p.border_strong);
        let field = h_flex()
            .id("transfer-from")
            .h(px(52.))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .rounded(px(8.))
            .bg(p.wash(0.035))
            .border_1()
            .border_color(if open { p.border_strong } else { p.border })
            .cursor_pointer()
            .hover(move |s| s.bg(hover).border_color(edge))
            .on_click(cx.listener(|this, _, _, cx| {
                this.with_dialog(cx, |d| {
                    d.picking = if d.picking == Some(Picking::Wallet) { None } else { Some(Picking::Wallet) }
                })
            }))
            .child(line(&d.from))
            .child(ui::icon(if open { "chevron-up" } else { "chevron-down" }).size(px(14.)).text_color(p.faint));
        let label = if d.mode == Mode::Receive { "Wallet" } else { "From" };
        let mut col = v_flex().gap(px(6.)).child(Self::field_label(label, p)).child(field);
        if open {
            let mut list = v_flex().id("transfer-wallets").max_h(px(220.)).overflow_y_scroll().p(px(4.));
            for (i, w) in self.own_wallets().into_iter().enumerate() {
                let on = w == d.from;
                let hover = p.hover;
                let pick = w.clone();
                list = list.child(
                    h_flex()
                        .id(("transfer-wallet", i))
                        .h(px(44.))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.selected))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let w = pick.clone();
                            this.with_dialog(cx, |d| {
                                d.from = w;
                                d.picking = None;
                                d.ended = None;
                            })
                        }))
                        .child(line(&w)),
                );
            }
            col = col.child(div().rounded(px(8.)).border_1().border_color(p.border).bg(p.wash(0.015)).child(list));
        }
        col
    }

    /// An asset's face: SOL's initials, a token's logo.
    fn asset_face(&self, a: &Asset, size: f32, p: &Palette) -> AnyElement {
        match &a.mint {
            None => self.sol_logo(size),
            Some(m) => self.token_logo(m, &a.name, size, p),
        }
    }

    /// The asset it moves, and the list of what the wallet holds.
    fn asset_picker(&self, d: &Dialog, list: &[Asset], a: &Asset, p: &Palette, cx: &mut Context<Self>) -> Div {
        let open = d.picking == Some(Picking::Asset);
        let line = |a: &Asset| {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(10.))
                .items_center()
                .child(self.asset_face(a, 28., p))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(p.text).child(a.name.clone()))
                        .child(div().truncate().text_size(px(11.5)).text_color(p.muted).child(a.label())),
                )
                .child(
                    v_flex()
                        .flex_none()
                        .items_end()
                        .font_features(ui::tabular())
                        .child(div().text_color(if a.known { p.text } else { p.faint }).child(a.balance()))
                        .child(div().text_size(px(11.5)).text_color(p.muted).child(fmt::opt_usd(a.value().filter(|_| a.known)))),
                )
        };
        let (hover, edge) = (p.wash(0.06), p.border_strong);
        let field = h_flex()
            .id("transfer-asset")
            .h(px(52.))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .rounded(px(8.))
            .bg(p.wash(0.035))
            .border_1()
            .border_color(if open { p.border_strong } else { p.border })
            .cursor_pointer()
            .hover(move |s| s.bg(hover).border_color(edge))
            .on_click(cx.listener(|this, _, _, cx| {
                this.with_dialog(cx, |d| {
                    d.picking = if d.picking == Some(Picking::Asset) { None } else { Some(Picking::Asset) }
                })
            }))
            .child(line(a))
            .child(ui::icon(if open { "chevron-up" } else { "chevron-down" }).size(px(14.)).text_color(p.faint));
        let mut col = v_flex().gap(px(6.)).child(Self::field_label("Asset", p)).child(field);
        if open {
            let mut rows = v_flex().id("transfer-assets").max_h(px(260.)).overflow_y_scroll().p(px(4.));
            for (i, x) in list.iter().enumerate() {
                let on = x.mint == a.mint;
                let hover = p.hover;
                let mint = x.mint.clone();
                rows = rows.child(
                    h_flex()
                        .id(("transfer-asset-row", i))
                        .h(px(44.))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.selected))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let m = mint.clone();
                            this.with_dialog(cx, |d| {
                                d.asset = m;
                                d.picking = None;
                                d.ended = None;
                            });
                            this.set_transfer_field(false, String::new(), window, cx);
                        }))
                        .child(line(x)),
                );
            }
            col = col.child(div().rounded(px(8.)).border_1().border_color(p.border).bg(p.wash(0.015)).child(rows));
        }
        col
    }

    fn transfer_form(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let d = self.portfolio.transfer.dialog.as_ref().expect("the dialog is open");
        let burn = d.mode == Mode::Burn;
        let (list, at) = self.dialog_assets(d);
        let mut form = v_flex().gap(px(14.)).child(self.wallet_picker(d, p, cx));
        let Some(a) = at.map(|i| &list[i]) else {
            return form.child(ui::empty("flame", "No token to burn", "This wallet holds none.", p));
        };
        let busy = self.portfolio.transfer.busy();
        let ask = self.transfer_ask(d, a, cx);
        form = form.child(self.asset_picker(d, &list, a, p, cx));

        // The amount, its presets, what it is worth.
        let typed = fmt::parse_amount(&d.amount.read(cx).value(), a.decimals);
        let max = self.transfer_max(a);
        let presets = h_flex().gap(px(4.)).children([25u64, 50, 75, 100].into_iter().map(|pct| {
            let atoms = (max as u128 * pct as u128 / 100) as u64;
            let text = fmt::atoms_plain(atoms, a.decimals);
            ui::button_sized(("transfer-preset", pct as usize), if pct == 100 { "Max".to_string() } else { format!("{pct}%") }, Tone::Filled, ui::Size::Xs, p, atoms > 0)
                .flex_1()
                .font_features(ui::tabular())
                .when(atoms > 0, |b| b.on_click(cx.listener(move |this, _, window, cx| this.set_transfer_field(false, text.clone(), window, cx))))
        }));
        let worth = typed.and_then(|t| a.price_usd.map(|u| u * t as f64 / 10f64.powi(a.decimals as i32)));
        let amount = v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .justify_between()
                    .child(Self::field_label("Amount", p))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_features(ui::tabular())
                            .text_color(p.muted)
                            .child(format!("Balance {} {}", a.balance(), a.label())),
                    ),
            )
            .child(
                h_flex()
                    .h(px(52.))
                    .px(px(12.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(if p.dark { p.wash(0.035) } else { p.overlay })
                    .border_1()
                    .border_color(p.hairline(0.10))
                    .font_features(ui::tabular())
                    .child(div().flex_1().child(Input::new(&d.amount).appearance(false).large()))
                    .child(
                        v_flex()
                            .flex_none()
                            .items_end()
                            .child(div().font_weight(FontWeight::MEDIUM).text_color(p.body).child(a.label()))
                            .when_some(worth, |c, w| c.child(div().text_size(px(11.5)).text_color(p.faint).child(format!("≈ {}", fmt::usd(w))))),
                    ),
            )
            .child(presets);
        form = form.child(amount);

        if d.mode == Mode::Send {
            form = form.child(self.recipient_field(d, p, cx));
        }
        // A send or a burn of everything may close what it empties.
        let all = typed.is_some_and(|t| t == a.atoms);
        if a.mint.is_some() && all {
            let on = d.close;
            form = form.child(
                h_flex()
                    .id("transfer-close-account")
                    .gap(px(8.))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .tip("The wallet's token account of it is left empty: closed, its rent comes back to the wallet.")
                    .on_click(cx.listener(|this, _, _, cx| this.with_dialog(cx, |d| d.close = !d.close)))
                    .child(ui::check(on, p))
                    .child(format!("Close the empty account, get back ≈ {} SOL", fmt::atoms(TOKEN_RENT, 9))),
            );
        }
        if burn {
            form = form.child(warning("Burned tokens are gone for good: nobody can bring them back.", p.danger));
        }

        // The fee, and what a token send may open for the recipient.
        let mut costs = v_flex()
            .gap(px(6.))
            .pt(px(12.))
            .border_t_1()
            .border_color(p.border)
            .text_size(px(12.))
            .font_features(ui::tabular())
            .text_color(p.muted)
            .child(
                h_flex()
                    .justify_between()
                    .child("Network fee")
                    .child(div().text_color(p.body).child(format!("≤ {} SOL", fmt::atoms(self.transfer_fee(), 9)))),
            );
        if d.mode == Mode::Send && a.mint.is_some() {
            costs = costs.child(
                h_flex()
                    .id("transfer-rent")
                    .justify_between()
                    .tip("Paid once, when the recipient has no account of this token yet.")
                    .child("Their token account, if new")
                    .child(div().text_color(p.body).child(format!("≈ {} SOL", fmt::atoms(TOKEN_RENT, 9)))),
            );
        }
        form = form.child(costs);

        let state = self.portfolio.transfer.sending.as_ref().filter(|_| d.asked).map(|s| &s.progress);
        let (label, enabled) = match (state, &ask) {
            (Some(Progress::Building), _) => ("Building…".to_string(), false),
            (Some(Progress::Review), _) => ("Approve it on the vault's screen".to_string(), false),
            (Some(Progress::Sent { .. }), _) => (if burn { "Burning…" } else { "Sending…" }.to_string(), false),
            (_, _) if busy => ("Another send is on its way".to_string(), false),
            (_, Ok(_)) => (if burn { "Review burn" } else { "Review send" }.to_string(), true),
            (_, Err(why)) => (why.clone(), false),
        };
        let button = ui::button_sized("transfer-go", label, if burn { Tone::Danger } else { Tone::Solid }, ui::Size::Lg, p, enabled)
            .w_full()
            .when(enabled, |b| b.on_click(cx.listener(|this, _, _, cx| this.do_transfer(cx))));
        form = form.child(button);
        if let Some(Err(why)) = &d.ended {
            form = form.child(
                h_flex()
                    .gap(px(6.))
                    .items_start()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(p.danger)
                    .child(div().pt(px(1.)).child(ui::icon("circle-alert").size(px(13.)).text_color(p.danger)))
                    .child(div().flex_1().min_w_0().child(why.clone())),
            );
        }
        form
    }

    /// The recipient: typed or pasted, or another wallet of the vault.
    fn recipient_field(&self, d: &Dialog, p: &Palette, cx: &mut Context<Self>) -> Div {
        let text = d.to.read(cx).value().trim().to_string();
        let field = h_flex()
            .h(px(44.))
            .pl(px(12.))
            .pr(px(6.))
            .gap(px(8.))
            .items_center()
            .rounded(px(8.))
            .bg(if p.dark { p.wash(0.035) } else { p.overlay })
            .border_1()
            .border_color(p.hairline(0.10))
            .font_family(assets::MONO)
            .child(div().flex_1().min_w_0().child(Input::new(&d.to).appearance(false)))
            .child(
                ui::button_sized("transfer-paste", "Paste", Tone::Filled, ui::Size::Xs, p, true)
                    .font_family(assets::SANS)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let clip = cx.read_from_clipboard().and_then(|c| c.text()).map(|t| t.trim().to_string());
                        if let Some(t) = clip {
                            this.set_transfer_field(true, t, window, cx);
                        }
                    })),
            );
        // Who it is, once it reads as an address.
        let who: Option<Div> = match self.transfer_to(d, cx) {
            _ if text.is_empty() => None,
            Ok(to) => {
                let address = to.to_string();
                Some(match self.own_label(&address) {
                    Some(name) => h_flex()
                        .gap(px(6.))
                        .items_center()
                        .text_color(p.success)
                        .child(ui::icon("wallet").size(px(13.)).text_color(p.success))
                        .child(format!("{name}, your wallet")),
                    None if !on_curve(&to.to_bytes()) => {
                        warning("A program's address, not a wallet: what is sent there may be lost.", p.warning)
                    }
                    None => h_flex().text_color(p.muted).child("A wallet outside the vault: check it twice"),
                })
            }
            Err(why) => Some(h_flex().text_color(p.danger).child(why)),
        };
        let others: Vec<String> = self.own_wallets().into_iter().filter(|w| *w != d.from).collect();
        let mut chips = h_flex().flex_wrap().gap(px(6.));
        for (i, w) in others.iter().enumerate() {
            let name = self.own_label(w).unwrap_or_default();
            let on = text == *w;
            let hover = p.hover;
            let address = w.clone();
            chips = chips.child(
                h_flex()
                    .id(("transfer-own", i))
                    .h(px(26.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if on { p.accent } else { p.border })
                    .when(on, |d| d.bg(p.accent_wash))
                    .text_size(px(12.))
                    .text_color(p.body)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tip(w.clone())
                    .on_click(cx.listener(move |this, _, window, cx| this.set_transfer_field(true, address.clone(), window, cx)))
                    .child(ui::avatar(w, &name, 16., p))
                    .child(name),
            );
        }
        v_flex()
            .gap(px(6.))
            .child(Self::field_label("To", p))
            .child(field)
            .when_some(who, |c, w| c.child(div().text_size(px(12.)).child(w)))
            .when(!others.is_empty(), |c| {
                c.child(
                    h_flex()
                        .gap(px(8.))
                        .items_start()
                        .child(div().flex_none().pt(px(5.)).text_size(px(12.)).text_color(p.muted).child("Your wallets"))
                        .child(div().flex_1().child(chips)),
                )
            })
    }

    /// The wallet's address, to copy.
    fn receive_body(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let d = self.portfolio.transfer.dialog.as_ref().expect("the dialog is open");
        let address = d.from.clone();
        let key = format!("receive:{address}");
        let copy = address.clone();
        let copy_key = key.clone();
        v_flex()
            .gap(px(14.))
            .child(self.wallet_picker(d, p, cx))
            .child(
                v_flex()
                    .gap(px(14.))
                    .p(px(20.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(p.wash(0.025))
                    .border_1()
                    .border_color(p.border)
                    .child(ui::avatar(&address, &self.own_label(&address).unwrap_or_default(), 44., p))
                    .child(
                        div()
                            .w_full()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(6.))
                            .bg(p.wash(0.035))
                            .border_1()
                            .border_color(p.border)
                            .text_center()
                            .font_family(assets::MONO)
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(p.text)
                            // Two even lines, not a word and an orphan.
                            .children({
                                let half = address.len().div_ceil(2);
                                let (a, b) = address.split_at(half.min(address.len()));
                                [a.to_string(), b.to_string()].into_iter().filter(|s| !s.is_empty()).map(|s| div().child(s))
                            }),
                    )
                    .child(
                        ui::copy_button("transfer-copy", &key, Tone::Solid, p)
                            .h(px(36.))
                            .px(px(20.))
                            .on_click(move |_, window, cx| ui::copy(copy_key.clone(), copy.clone(), window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .text_size(px(12.))
                    .text_color(p.muted)
                    .child(ui::icon("circle-alert").size(px(13.)).text_color(p.faint))
                    .child("Send only SOL and Solana tokens to this address."),
            )
    }

    /// A send that landed: what it did, the transaction, another or done.
    fn transfer_done(&self, mode: Mode, sig: &str, done: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let url = format!("https://solscan.io/tx/{sig}");
        v_flex()
            .items_center()
            .gap(px(10.))
            .py(px(12.))
            .child(
                div()
                    .size(px(44.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(p.success.opacity(0.10))
                    .border_1()
                    .border_color(p.success.opacity(0.24))
                    .child(ui::icon(if mode == Mode::Burn { "flame" } else { "check" }).size(px(22.)).text_color(p.success)),
            )
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(if mode == Mode::Burn { "Burned" } else { "Sent" }))
            .child(div().text_center().font_features(ui::tabular()).text_color(p.muted).child(done.to_string()))
            .child(
                h_flex()
                    .gap(px(8.))
                    .pt(px(8.))
                    .child(
                        ui::button("transfer-solscan", "View on Solscan", Tone::Outlined, p, true)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .child(
                        ui::button("transfer-again", if mode == Mode::Burn { "Burn more" } else { "New send" }, Tone::Outlined, p, true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.with_dialog(cx, |d| d.ended = None);
                                this.set_transfer_field(false, String::new(), window, cx);
                            })),
                    )
                    .child(
                        ui::button("transfer-done", "Done", Tone::Solid, p, true)
                            .on_click(cx.listener(|this, _, _, cx| this.close_transfer(cx))),
                    ),
            )
    }

    // ------------------------------------------------------------ the review

    /// A token's symbol as the markets name it.
    fn symbol_of(&self, mint: &str) -> (String, Option<f64>) {
        let rows = self.names_of(vec![mint.to_string()]);
        let r = rows.iter().find(|r| r.id == mint);
        let facts = self.facts(mint, r.and_then(|r| r.token.as_ref()));
        let symbol = if !facts.symbol.is_empty() {
            facts.symbol
        } else {
            mint.parse::<Address>().map(|m| self.mint_label(&m)).unwrap_or(facts.name)
        };
        (symbol, r.and_then(|r| r.price_usd()))
    }

    /// The device's screen for a send or a burn: what leaves, to whom, as
    /// the vault read it in the transaction. Never skipped.
    pub fn send_review(&self, r: &Review, out: &Outgoing, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.pal();
        let id = r.id;
        let left = REVIEW_TTL.saturating_sub(r.asked.elapsed()).as_secs();
        let burn = out.flow == Outflow::Burn;
        let (symbol, price) = match &out.mint {
            None => ("SOL".to_string(), self.engine.sol_usd()),
            Some(m) => self.symbol_of(m),
        };
        let amount = format!("{} {symbol}", fmt::atoms(out.amount, out.decimals));
        let usd = price.map(|u| u * out.amount as f64 / 10f64.powi(out.decimals as i32));
        let row = |name: &'static str, value: AnyElement| {
            h_flex()
                .justify_between()
                .items_start()
                .gap(px(12.))
                .py(px(8.))
                .border_t_1()
                .border_color(p.border)
                .font_features(ui::tabular())
                .child(div().flex_none().text_color(p.muted).child(name))
                .child(div().min_w_0().flex().justify_end().child(value))
        };
        let text = |s: String| div().text_color(p.text).child(s).into_any_element();
        let mut sheet = v_flex()
            .w(px(380.))
            .p(px(20.))
            .gap(px(4.))
            .rounded(px(12.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.overlay)
            .shadow(dialog_shadow(&p))
            .text_size(px(13.))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pb(px(8.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(ui::icon("shield-check").size(px(16.)).text_color(p.accent))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(if burn { "Review · Burn" } else { "Review · Send" }),
                            ),
                    )
                    .child(crate::review::countdown(left, &p)),
            )
            .child(
                v_flex()
                    .items_center()
                    .py(px(10.))
                    .child(
                        div()
                            .text_size(px(26.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(ui::tabular())
                            .text_color(if burn { p.danger } else { p.text })
                            .child(amount),
                    )
                    .when_some(usd, |c, u| c.child(div().text_color(p.muted).child(format!("≈ {}", fmt::usd(u))))),
            );
        if let Some(to) = &out.to {
            let name = self.own_label(to).map(|n| format!("{n}, your wallet")).unwrap_or_else(|| "Another wallet".into());
            sheet = sheet.child(row(
                "To",
                v_flex()
                    .items_end()
                    .child(div().font_weight(FontWeight::MEDIUM).child(name))
                    .child(
                        div()
                            .w(px(230.))
                            .text_right()
                            .font_family(assets::MONO)
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(p.muted)
                            .child(to.clone()),
                    )
                    .into_any_element(),
            ));
            if !out.to_is_wallet {
                sheet = sheet.child(
                    warning("Not a wallet's key but a program's address: what is sent there may never come out.", p.warning)
                        .mb(px(4.)),
                );
            }
        }
        if burn {
            sheet = sheet.child(row("Burn", text("Gone for good".into())));
        }
        if out.opens {
            sheet = sheet.child(row(
                "Their account",
                text(format!("Opened if new, ≈ {} SOL", fmt::atoms(TOKEN_RENT, 9))),
            ));
        }
        if out.closes > 0 {
            sheet = sheet.child(row(
                "Closes",
                text(format!(
                    "{} empty account{}, rent back to you",
                    out.closes,
                    if out.closes == 1 { "" } else { "s" }
                )),
            ));
        }
        let from = format!("{} · {}", self.own_label(&out.wallet).unwrap_or_default(), fmt::short_str(&out.wallet));
        sheet = sheet
            .child(row("From", text(from)))
            .child(row(
                "Fee",
                text(format!("{} SOL", fmt::atoms(out.priority_lamports + SIGNATURE_FEE, 9))),
            ))
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(11.5))
                    .text_color(p.faint)
                    .child("Read from the transaction by the vault."),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .pt(px(14.))
                    .child(
                        ui::button_sized("reject", "Reject", Tone::Outlined, ui::Size::Lg, &p, true)
                            .flex_1()
                            .on_click(cx.listener(move |this, _, _, _| this.device.decide(id, false))),
                    )
                    .child(
                        ui::button_sized("approve", if burn { "Burn" } else { "Send" }, if burn { Tone::Danger } else { Tone::Solid }, ui::Size::Lg, &p, true)
                            .flex_1()
                            .on_click(cx.listener(move |this, _, _, _| this.device.decide(id, true))),
                    ),
            );
        div()
            .id("review-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(hsla(0., 0., 0., if p.dark { 0.35 } else { 0.19 }))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .child(sheet)
            .into_any_element()
    }
}

/// A dialog's shadow: weak and close, never a glow.
fn dialog_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.45 } else { 0.12 }),
        offset: point(px(0.), px(8.)),
        blur_radius: px(24.),
        spread_radius: px(0.),
        inset: false,
    }]
}
