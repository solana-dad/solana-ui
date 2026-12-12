//! **New tab**: a new tab's page, and the app's first. One field at its top
//! finds anything the app can open or do: the pages, the markets opened
//! lately, an address pasted (as a token, or as a wallet), every setting by
//! name, the vault's wallets and those the Tracker follows, and the
//! actions: a closed tab again, the theme, the sidebar, the lock, a wallet
//! added or tracked, and the send, burn and receive dialog, from any wallet
//! of the vault.
//!
//! Empty, the field leaves the page to what is done most: the quick
//! actions, the pages a tile each, then the markets opened lately, a tile
//! each. Typed, the page is what it finds, in
//! groups: words each have to be found, in any order, in an entry's name,
//! what it says under it, or the words it is known by. Up and Down pick,
//! Enter does, Escape empties the field; Ctrl K comes back to it from
//! anywhere (`shell.rs`).
//!
//! A page opens in this tab, or brings forward the tab that shows it
//! already; Ctrl (with a click or Enter) or the middle button opens it in a
//! tab behind (`tabs.rs`).

use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::add_wallet::AddKind;
use crate::fmt;
use crate::fps::Badge;
use crate::nav::Page;
use crate::pages::settings::{SettingsTab, SETTINGS_INDEX};
use crate::prefs::Recent;
use crate::shell::{is_pubkey, Desk, Opens as _};
use crate::theme::{Appearance, Pal, Palette};
use crate::transfer::Mode;
use crate::ui::{self, keycap, keycaps, TipExt as _};
use crate::zoom::px;

/// The page's column.
const WIDTH: f32 = 760.;
/// The most entries found shown at once.
const MOST: usize = 60;
/// The most recents listed while nothing is typed.
const LISTED: usize = 6;
/// The keys the page lists at its foot.
const KEYS: [(&str, &str); 5] =
    [("Ctrl K", "Search"), ("Ctrl T", "New tab"), ("Ctrl W", "Close tab"), ("Ctrl Tab", "Next tab"), ("Ctrl 1-9", "Tab by place")];

/// The page's own: one for every new tab, as each page has one.
pub struct NewTabPage {
    /// The entry picked, by its place in the list found.
    pub selected: usize,
    scroll: ScrollHandle,
    /// The field takes the keys at the next draw.
    pub focus: bool,
}

impl Default for NewTabPage {
    fn default() -> Self {
        NewTabPage { selected: 0, scroll: ScrollHandle::new(), focus: true }
    }
}

/// What an entry does.
#[derive(Clone, Debug)]
pub enum Do {
    Page(Page),
    Settings(SettingsTab),
    Wallet(String),
    Transfer(Mode, Option<String>, Option<String>),
    AddWallet(AddKind),
    Track,
    Theme(Appearance),
    Badge(Badge),
    Sidebar,
    ReopenTab,
    Lock,
    RecheckPlan,
    Discover(String),
}

/// What an entry shows at its left.
#[derive(Clone)]
enum Face {
    Icon(&'static str),
    Token(String),
    Perp(String),
    Wallet(String),
}

/// An entry of the list.
struct Item {
    group: &'static str,
    face: Face,
    title: SharedString,
    sub: SharedString,
    keys: Option<&'static str>,
    /// Words it is found by besides its title and sub.
    words: &'static str,
    act: Do,
}

/// The groups in their order, and on a tie.
const GROUPS: [&str; 7] = ["Open", "Recent", "Pages", "Actions", "Wallets", "Settings", "Search"];

fn item(group: &'static str, icon: &'static str, title: impl Into<SharedString>, sub: impl Into<SharedString>, act: Do) -> Item {
    Item { group, face: Face::Icon(icon), title: title.into(), sub: sub.into(), keys: None, words: "", act }
}

impl Item {
    fn keys(mut self, keys: &'static str) -> Self {
        self.keys = Some(keys);
        self
    }

    fn words(mut self, words: &'static str) -> Self {
        self.words = words;
        self
    }

    fn face(mut self, face: Face) -> Self {
        self.face = face;
        self
    }

    /// How well `q` (lowercased) finds it: 0 its title starts so, 1 its
    /// title holds it, 2 every word is somewhere; `None` not found.
    fn score(&self, q: &str) -> Option<u8> {
        let title = self.title.to_lowercase();
        if title.starts_with(q) {
            return Some(0);
        }
        if title.contains(q) {
            return Some(1);
        }
        let hay = format!("{title} {} {} {}", self.sub.to_lowercase(), self.words, self.group.to_lowercase());
        q.split_whitespace().all(|w| hay.contains(w)).then_some(2)
    }
}

/// The child place of entry `i` in the list: its group's heads come before it.
fn child_index(items: &[Item], i: usize) -> usize {
    let heads = items[..=i.min(items.len().saturating_sub(1))]
        .iter()
        .enumerate()
        .filter(|(j, it)| *j == 0 || items[j - 1].group != it.group)
        .count();
    i + heads
}

/// What a page is, in a line under its name.
pub fn about(page: &Page) -> &'static str {
    match page {
        Page::Monitor => "New launches, the tokens about to migrate and those just migrated, live.",
        Page::Discover => "The movers by volume, gains or losses, from five minutes to a day.",
        Page::Perps => "Perpetual markets by venue, each with its chart, fills and orders.",
        Page::Portfolio => "Every wallet of the vault: what it is worth, holds and traded.",
        Page::Tracker => "Any wallet's trades, perp fills and launches, live and while you were away.",
        Page::Settings => "The theme, the vault, signing, the connection and the plan.",
        _ => "",
    }
}

/// A block's label, sentence case, with what it counts at the right.
fn label(text: &'static str, aside: Option<SharedString>, p: &Palette) -> Div {
    h_flex()
        .justify_between()
        .items_center()
        .px(px(2.))
        .pb(px(8.))
        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(p.muted).child(text))
        .when_some(aside, |d, a| d.child(div().text_size(px(12.)).text_color(p.faint).child(a)))
}

/// A tile's plate: one step up the ladder, a hairline, radius 8; one more
/// step under the pointer.
fn plate(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    let (hover_bg, hover_line) = (p.l2, p.border_strong);
    div()
        .id(id)
        .min_w_0()
        .rounded(px(8.))
        .bg(p.l1)
        .border_1()
        .border_color(p.border)
        .hover(move |s| s.bg(hover_bg).border_color(hover_line))
}

/// Nothing yet in a list: an icon and a line, on the tiles' plate.
fn none_yet(icon: &'static str, text: &'static str, p: &Palette) -> Div {
    h_flex()
        .h(px(52.))
        .px(px(14.))
        .gap(px(10.))
        .items_center()
        .rounded(px(8.))
        .border_1()
        .border_color(p.border)
        .text_size(px(12.))
        .text_color(p.muted)
        .child(ui::icon(icon).size(px(14.)).text_color(p.faint))
        .child(text)
}

/// A key and what it does, as the foot lists them.
fn hint(keys: &str, what: &'static str, p: &Palette) -> Div {
    h_flex().gap(px(6.)).items_center().child(keycaps(keys, p)).child(div().text_size(px(11.5)).text_color(p.faint).child(what))
}

impl Desk {
    // ------------------------------------------------------------ the search

    /// What the field holds, as typed.
    fn new_tab_query(&self, cx: &App) -> String {
        self.new_tab_find.read(cx).value().to_string()
    }

    /// The actions, as the field finds them.
    fn new_tab_actions(&self) -> Vec<Item> {
        let a = |icon, title: &'static str, sub: &'static str, act| item("Actions", icon, title, sub, act);
        let mut all = Vec::new();
        if !self.dev.wallets.is_empty() {
            all.push(a("send", "Send", "SOL or a token, from a wallet of the vault", Do::Transfer(Mode::Send, None, None)).words("transfer pay"));
            all.push(a("flame", "Burn", "Destroy tokens, and close their accounts", Do::Transfer(Mode::Burn, None, None)).words("destroy close account"));
            all.push(a("download", "Receive", "A wallet's address, to copy", Do::Transfer(Mode::Receive, None, None)).words("deposit address qr"));
        }
        if self.tabs.can_reopen() {
            all.push(a("undo-2", "Reopen closed tab", "The last one closed", Do::ReopenTab).keys("Ctrl Shift T"));
        }
        all.push(a("wallet", "Create wallet", "A new key pair, in the vault", Do::AddWallet(AddKind::New)).words("new add generate"));
        all.push(a("key-round", "Import wallet", "From a private key", Do::AddWallet(AddKind::Import)).words("add private key"));
        all.push(a("crosshair", "Track a wallet", "Follow its trades in the Tracker", Do::Track).words("follow watch add"));
        all.push(a(
            "panel-left",
            if self.prefs.sidebar_open { "Hide sidebar" } else { "Show sidebar" },
            "The wallets and holdings at the left",
            Do::Sidebar,
        ));
        for (look, icon, title) in [
            (Appearance::Dark, "moon", "Dark theme"),
            (Appearance::Light, "sun", "Light theme"),
            (Appearance::System, "monitor", "System theme"),
        ] {
            if self.prefs.appearance != look {
                all.push(a(icon, title, "Appearance", Do::Theme(look)).words("theme appearance mode color"));
            }
        }
        all.push(match self.prefs.badge {
            Badge::Ping => a("activity", "Show FPS in the title bar", "Instead of the ping", Do::Badge(Badge::Fps)).words("badge frames"),
            Badge::Fps => a("activity", "Show ping in the title bar", "Instead of the FPS", Do::Badge(Badge::Ping)).words("badge latency"),
        });
        all.push(a("refresh-cw", "Check plan again", "Ask solana.dad again what your key may call", Do::RecheckPlan).words("access subscription account"));
        all.push(a("lock", "Lock vault", "Locks the wallets until the password", Do::Lock).words("close password"));
        all
    }

    /// Everything the field can find, before the search.
    fn new_tab_all(&self, raw: &str) -> Vec<Item> {
        let mut all = Vec::new();

        // An address pasted: its token's desk, or its wallet.
        let raw = raw.trim();
        if is_pubkey(raw) {
            let short = fmt::short_key(raw, 4, 4);
            all.push(item("Open", "coins", format!("Open token {short}"), "Its desk, in this tab", Do::Page(Page::Token(raw.into()))).face(Face::Token(raw.into())));
            all.push(item("Open", "wallet", format!("Open wallet {short}"), "Its holdings and trades", Do::Wallet(raw.into())).face(Face::Wallet(raw.into())));
        }

        for r in &self.prefs.recents {
            let page = if r.perp { Page::Perp(r.id.clone()) } else { Page::Token(r.id.clone()) };
            let title = if r.name.is_empty() { fmt::short_key(&r.id, 4, 4) } else { r.name.clone() };
            let sub = if r.perp { format!("Perp · {}", fmt::capitalize(&r.symbol)) } else { format!("Token · {}", r.symbol) };
            let face = if r.perp { Face::Perp(r.id.clone()) } else { Face::Token(r.id.clone()) };
            all.push(item("Recent", "coins", title, sub, Do::Page(page)).face(face).words("market"));
        }

        for page in Page::ROOMS {
            let (name, icon) = page.label();
            all.push(item("Pages", icon, name, about(&page), Do::Page(page)).words("go open page"));
        }

        all.extend(self.new_tab_actions());

        // The vault's wallets, then those followed.
        for w in &self.dev.wallets {
            let short = fmt::short_key(&w.address, 4, 4);
            let name = if w.label.is_empty() { short.clone() } else { w.label.clone() };
            all.push(
                item("Wallets", "wallet", name.clone(), format!("Vault · {short}"), Do::Wallet(w.address.clone()))
                    .face(Face::Wallet(w.address.clone()))
                    .words("own"),
            );
            all.push(
                item("Wallets", "send", format!("Send from {name}"), short.clone(), Do::Transfer(Mode::Send, Some(w.address.clone()), None))
                    .words("transfer"),
            );
            all.push(
                item("Wallets", "flame", format!("Burn from {name}"), short.clone(), Do::Transfer(Mode::Burn, Some(w.address.clone()), None))
                    .words("destroy"),
            );
            all.push(
                item("Wallets", "download", format!("Receive to {name}"), short, Do::Transfer(Mode::Receive, Some(w.address.clone()), None))
                    .words("deposit address"),
            );
        }
        for t in &self.prefs.tracked {
            let short = fmt::short_key(&t.address, 4, 4);
            let name = if t.name.is_empty() { short.clone() } else { t.name.clone() };
            all.push(
                item("Wallets", "crosshair", name, format!("Tracked · {short}"), Do::Wallet(t.address.clone()))
                    .face(Face::Wallet(t.address.clone()))
                    .words("tracker followed"),
            );
        }

        for (title, tab, words) in SETTINGS_INDEX {
            let (label, icon) = (tab.label(), tab.icon());
            all.push(item("Settings", icon, *title, format!("Settings › {label}"), Do::Settings(*tab)).words(words));
        }

        if !raw.is_empty() && !is_pubkey(raw) {
            all.push(item("Search", "search", format!("Search tokens for “{raw}”"), "On Discover", Do::Discover(raw.into())));
        }
        all
    }

    /// The entries the field finds, the best first in their groups; none
    /// while it is empty.
    fn new_tab_found(&self, cx: &App) -> Vec<Item> {
        let raw = self.new_tab_query(cx);
        let q = raw.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let rank = |g: &str| GROUPS.iter().position(|x| *x == g).unwrap_or(GROUPS.len());
        let mut found: Vec<(u8, usize, Item)> = self
            .new_tab_all(&raw)
            .into_iter()
            .enumerate()
            .filter_map(|(n, it)| {
                let s = if matches!(it.group, "Search" | "Open") { Some(3) } else { it.score(&q) };
                s.map(|s| (s, n, it))
            })
            .collect();
        // Each group ranks by its best entry; the search itself comes last,
        // a pasted address first.
        let best = |g: &str, found: &[(u8, usize, Item)]| match g {
            "Open" => 0,
            "Search" => 9,
            _ => found.iter().filter(|(_, _, i)| i.group == g).map(|(s, _, _)| *s).min().unwrap_or(9),
        };
        let keys: Vec<(u8, usize)> = found.iter().map(|(_, _, i)| (best(i.group, &found), rank(i.group))).collect();
        let mut keyed: Vec<_> = found.drain(..).zip(keys).collect();
        keyed.sort_by_key(|((s, n, _), (gb, gr))| (*gb, *gr, *s, *n));
        keyed.into_iter().map(|((_, _, i), _)| i).take(MOST).collect()
    }

    /// The field typed in: the first entry picked, the list from its top.
    pub fn new_tab_typed(&mut self, cx: &mut Context<Self>) {
        self.new_tab.selected = 0;
        self.new_tab.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// Up or Down: the next entry picked, and scrolled into sight.
    fn new_tab_step(&mut self, by: isize, cx: &mut Context<Self>) {
        let items = self.new_tab_found(cx);
        if items.is_empty() {
            return;
        }
        let n = items.len() as isize;
        let at = (self.new_tab.selected.min(items.len() - 1) as isize + by).rem_euclid(n) as usize;
        self.new_tab.selected = at;
        self.new_tab.scroll.scroll_to_item(child_index(&items, at));
        cx.notify();
    }

    /// Enter: the entry picked, done; with Ctrl, a page goes in a tab behind.
    pub fn new_tab_enter(&mut self, behind: bool, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.new_tab_found(cx);
        if let Some(it) = items.get(self.new_tab.selected.min(items.len().saturating_sub(1))) {
            self.new_tab_run(it.act.clone(), behind, window, cx);
        }
    }

    /// Escape: the field emptied, if it held anything.
    pub fn new_tab_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.new_tab_query(cx).is_empty() {
            return false;
        }
        self.new_tab_find.update(cx, |s, cx| s.set_value("", window, cx));
        self.new_tab_typed(cx);
        true
    }

    /// Ctrl K: the New tab open already comes on screen, else one opens;
    /// its field takes the keys, what it held picked.
    pub fn find_anything(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_wallet(cx);
        let moved = self.tabs.to_new_tab();
        self.tabs_moved(moved, window, cx);
        self.new_tab.focus = true;
        cx.notify();
    }

    /// Does what an entry says. A page asked behind leaves the field as it
    /// is, for the next; anything else empties it.
    fn new_tab_run(&mut self, act: Do, behind: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let (true, Do::Page(page)) = (behind, &act) {
            self.go_behind(page.clone(), cx);
            return;
        }
        self.new_tab_find.update(cx, |s, cx| s.set_value("", window, cx));
        self.new_tab_typed(cx);
        match act {
            Do::Page(page) => self.go(page, window, cx),
            Do::Settings(tab) => {
                self.go(Page::Settings, window, cx);
                self.settings_find.update(cx, |s, cx| s.set_value("", window, cx));
                self.open_settings_tab(tab, window, cx);
            }
            Do::Wallet(address) => self.open_wallet(address, cx),
            Do::Transfer(mode, from, asset) => self.open_transfer(mode, from, asset, window, cx),
            Do::AddWallet(kind) => self.open_add(kind, window, cx),
            Do::Track => {
                self.go(Page::Tracker, window, cx);
                self.track_address.update(cx, |s, cx| s.focus(window, cx));
            }
            Do::Theme(look) => {
                self.prefs.appearance = look;
                self.prefs.save();
                self.apply_theme(window, cx);
            }
            Do::Badge(b) => {
                self.prefs.badge = b;
                self.prefs.save();
            }
            Do::Sidebar => {
                self.prefs.sidebar_open = !self.prefs.sidebar_open;
                self.prefs.save();
            }
            Do::ReopenTab => self.reopen_tab(window, cx),
            Do::Lock => self.device.lock(),
            Do::RecheckPlan => {
                self.engine.recheck_plan();
                self.plan = self.engine.plan();
            }
            Do::Discover(q) => {
                self.go(Page::Discover, window, cx);
                self.discover_find.update(cx, |s, cx| {
                    s.set_value(q, window, cx);
                    s.focus(window, cx);
                });
            }
        }
        cx.notify();
    }

    // ------------------------------------------------------------ the page

    pub fn new_tab_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.new_tab.focus) {
            self.new_tab_find.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
        }
        let p = cx.pal();
        let typed = !self.new_tab_query(cx).trim().is_empty();

        let focused = self.new_tab_find.read(cx).focus_handle(cx).is_focused(window);
        let top = v_flex().w_full().max_w(px(WIDTH)).child(self.new_tab_field(typed, focused, &p, cx));

        // The list scrolled to the entry picked is this element's children.
        let body = v_flex()
            .id("new-tab-body")
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .px(px(32.))
            .pb(px(40.))
            .overflow_y_scroll()
            .track_scroll(&self.new_tab.scroll);
        let body = if typed { self.new_tab_results(body, &p, cx) } else { self.new_tab_home(body, &p, cx) };

        let foot = typed.then(|| {
            h_flex()
                .flex_none()
                .w_full()
                .h(px(34.))
                .justify_center()
                .border_t_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .w_full()
                        .max_w(px(WIDTH))
                        .px(px(32.))
                        .gap(px(16.))
                        .items_center()
                        .child(hint("↑ ↓", "Pick", &p))
                        .child(hint("Enter", "Open", &p))
                        .child(hint("Ctrl Enter", "In a tab behind", &p))
                        .child(hint("Esc", "Clear", &p)),
                )
        });

        v_flex()
            .id("new-tab")
            .size_full()
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let by = match ev.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => return,
                };
                if !this.new_tab_query(cx).trim().is_empty() {
                    this.new_tab_step(by, cx);
                    cx.stop_propagation();
                }
            }))
            .child(h_flex().flex_none().w_full().justify_center().px(px(32.)).pt(px(36.)).pb(px(20.)).child(top))
            .child(body)
            .children(foot)
    }

    /// The field; a press anywhere on it gives it the keys.
    fn new_tab_field(&self, typed: bool, focused: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        h_flex()
            .h(px(46.))
            .px(px(14.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .bg(p.l1)
            .border_1()
            .border_color(if focused { p.focus() } else { p.border_strong })
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.new_tab_find.update(cx, |s, cx| s.focus(window, cx))),
            )
            .child(ui::icon("search").size(px(16.)).text_color(if typed { p.text } else { p.muted }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.new_tab_find).appearance(false)))
            .child(if typed { keycap("Esc", p) } else { keycaps("Ctrl K", p) })
    }

    /// What an entry shows at its left: its icon, a market's face, a
    /// wallet's avatar.
    fn new_tab_face(&self, it: &Item, on: bool, p: &Palette) -> AnyElement {
        const SIZE: f32 = 18.;
        match &it.face {
            Face::Icon(icon) => ui::icon(icon).size(px(15.)).text_color(if on { p.text } else { p.muted }).into_any_element(),
            Face::Token(mint) => self.token_logo(mint, &it.title, SIZE, p),
            Face::Perp(market) => self.perp_logo(market, &it.title, SIZE, p),
            Face::Wallet(address) => ui::avatar(address, &it.title, SIZE, p).into_any_element(),
        }
    }

    /// What the field finds, in its groups, the entry picked lit.
    fn new_tab_results(&self, mut body: Stateful<Div>, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let items = self.new_tab_found(cx);
        if items.is_empty() {
            return body.child(
                div()
                    .flex_none()
                    .w_full()
                    .max_w(px(WIDTH))
                    .child(ui::empty("search", "Nothing found", "Try another word, or paste an address", p).py(px(28.))),
            );
        }
        let sel = self.new_tab.selected.min(items.len() - 1);
        for (i, it) in items.iter().enumerate() {
            if i == 0 || items[i - 1].group != it.group {
                body = body.child(
                    div()
                        .flex_none()
                        .w_full()
                        .max_w(px(WIDTH))
                        .px(px(10.))
                        .pt(px(if i == 0 { 4. } else { 16. }))
                        .pb(px(6.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted)
                        .child(it.group),
                );
            }
            let on = i == sel;
            let act = it.act.clone();
            body = body.child(
                h_flex()
                    .id(("new-tab-item", i))
                    .flex_none()
                    .w_full()
                    .max_w(px(WIDTH))
                    .h(px(40.))
                    .px(px(10.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.selected))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.new_tab.selected != i {
                            this.new_tab.selected = i;
                            cx.notify();
                        }
                    }))
                    .child(div().flex_none().size(px(20.)).flex().items_center().justify_center().child(self.new_tab_face(it, on, p)))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(relative(0.7))
                                    .truncate()
                                    .text_size(px(13.))
                                    .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                                    .text_color(p.text)
                                    .child(it.title.clone()),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(if on { p.muted } else { p.faint }).child(it.sub.clone())),
                    )
                    .when_some(it.keys, |d, k| d.child(keycaps(k, p)))
                    .when(on && it.keys.is_none(), |d| d.child(ui::icon("corner-down-left").size(px(13.)).text_color(p.muted)))
                    .opens(cx, move |this, behind, window, cx| this.new_tab_run(act.clone(), behind, window, cx)),
            );
        }
        body
    }

    /// Nothing typed: the quick actions, the pages, the recents, the keys at
    /// the foot.
    fn new_tab_home(&self, body: Stateful<Div>, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let block = || v_flex().flex_none().w_full().max_w(px(WIDTH));

        let mut pages = div().grid().grid_cols(3).gap(px(8.));
        for page in Page::ROOMS {
            pages = pages.child(self.new_tab_tile(page, p, cx));
        }

        let keys = h_flex()
            .flex_wrap()
            .justify_center()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .children(KEYS.map(|(k, what)| hint(k, what, p)));

        body.gap(px(28.))
            .child(block().child(label("Quick actions", None, p)).child(self.new_tab_actions_grid(p, cx)))
            .child(block().child(label("Pages", None, p)).child(pages))
            .child(block().child(label("Recent", None, p)).child(self.new_tab_recents(p, cx)))
            .child(block().child(keys))
    }

    /// The things done most, a tile each.
    fn new_tab_actions_grid(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let has_wallets = !self.dev.wallets.is_empty();
        let no_wallet = "Add a wallet first";
        let actions: [(&str, &str, &str, Do, Option<&str>); 5] = [
            ("send", "Send", "SOL or a token, from a wallet of the vault", Do::Transfer(Mode::Send, None, None), (!has_wallets).then_some(no_wallet)),
            ("download", "Receive", "A wallet's address, to copy", Do::Transfer(Mode::Receive, None, None), (!has_wallets).then_some(no_wallet)),
            ("flame", "Burn", "Destroy tokens, and close their accounts", Do::Transfer(Mode::Burn, None, None), (!has_wallets).then_some(no_wallet)),
            ("wallet", "Add wallet", "Create one, or import a private key", Do::AddWallet(AddKind::New), None),
            ("crosshair", "Track", "Follow a wallet's trades in the Tracker", Do::Track, None),
        ];
        let mut grid = div().grid().grid_cols(5).gap(px(8.));
        for (icon, name, tip, act, off) in actions {
            let on = off.is_none();
            let tile = if on {
                plate(SharedString::from(format!("new-tab-act-{name}")), p)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| this.new_tab_run(act.clone(), false, window, cx)))
            } else {
                // Off: no plate to press, the hairline alone.
                div()
                    .id(SharedString::from(format!("new-tab-act-{name}")))
                    .min_w_0()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.border)
            };
            grid = grid.child(
                tile.h(px(64.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .items_center()
                    .justify_center()
                    .tip(off.unwrap_or(tip).to_string())
                    .child(ui::icon(icon).size(px(16.)).text_color(if on { p.text } else { p.faint }))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if on { p.text } else { p.faint })
                            .child(name),
                    ),
            );
        }
        grid
    }

    /// A page's tile: its icon, its name, what it is in a line; whether a
    /// tab shows it already, or the plan keeps it closed.
    fn new_tab_tile(&self, page: Page, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (name, icon) = page.label();
        let locked = self.locked_by(page.needs());
        let open = self.tabs.find(&page).is_some() && locked.is_none();
        plate(SharedString::from(format!("new-tab-{name}")), p)
            .h(px(56.))
            .px(px(12.))
            .flex()
            .gap(px(12.))
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .size(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .bg(p.l3)
                    .border_1()
                    .border_color(p.border)
                    .child(ui::icon(icon).size(px(15.)).text_color(if locked.is_some() { p.muted } else { p.text })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(name))
                            .when(open, |d| d.child(ui::dot(p.faint))),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(p.muted).child(about(&page))),
            )
            .when_some(locked, |d, why| {
                d.child(
                    div()
                        .id(SharedString::from(format!("new-tab-lock-{name}")))
                        .flex_none()
                        .tip(why)
                        .child(ui::icon("lock").size(px(13.)).text_color(p.faint)),
                )
            })
            .when(open, |d| d.tip("In a tab already"))
            .opens(cx, move |this, behind, window, cx| this.go_to(page.clone(), behind, window, cx))
    }

    /// The markets opened lately, newest first, a tile each in a grid, each
    /// a link to its desk.
    fn new_tab_recents(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        if self.prefs.recents.is_empty() {
            return v_flex().child(none_yet("clock", "The markets you open show here.", p));
        }
        let mut grid = div().grid().grid_cols(3).gap(px(8.));
        for (i, r) in self.prefs.recents.iter().take(LISTED).enumerate() {
            let Recent { id, perp, name, symbol } = r;
            let page = if *perp { Page::Perp(id.clone()) } else { Page::Token(id.clone()) };
            let title = if name.is_empty() { fmt::short_key(id, 4, 4) } else { name.clone() };
            // A token's ticker; a perp's venue, when its desk said it.
            let sub = match (*perp, symbol.is_empty()) {
                (true, true) => "Perp".to_string(),
                (true, false) => format!("Perp · {}", fmt::capitalize(symbol)),
                (false, _) => symbol.clone(),
            };
            let logo = if *perp { self.perp_logo(id, &title, 28., p) } else { self.token_logo(id, &title, 28., p) };
            let open = self.tabs.find(&page).is_some();
            grid = grid.child(
                plate(("new-tab-recent", i), p)
                    .h(px(56.))
                    .px(px(12.))
                    .flex()
                    .gap(px(12.))
                    .items_center()
                    .cursor_pointer()
                    .child(div().flex_none().child(logo))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title))
                            .when(!sub.is_empty(), |d| d.child(div().truncate().text_size(px(12.)).text_color(p.muted).child(sub))),
                    )
                    .when(open, |d| d.child(ui::dot(p.faint)))
                    .when(open, |d| d.tip("In a tab already"))
                    .opens(cx, move |this, behind, window, cx| this.go_to(page.clone(), behind, window, cx)),
            );
        }
        v_flex().child(grid)
    }
}
