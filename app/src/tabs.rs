//! The tabs of the title bar, as a browser has them: each shows a page and
//! keeps its own back and forward. A new tab opens on the New tab page
//! (`pages/new_tab.rs`), and so does the app.
//!
//! A page opened from anywhere (a board's row, the New tab, the sidebar)
//! goes to the tab that shows it already; else the tab on screen takes it,
//! keeping the page it leaves for back. A Ctrl-click or the middle button
//! opens it in a tab of its own, right of the one on screen, and stays
//! where it is. The pages draw from one state each (one Monitor, one token's desk
//! at a time), so a page has one tab: only back and forward show it twice.
//!
//! A token's tab shows the token's face, its symbol and its market cap,
//! live: each reads its mint's trades on the tape (`tradeSubscribe {mints}`,
//! the subscription the desk itself reads), and its last price times the
//! supply is the cap, tinted a moment up or down as it moves. Before the
//! tape says anything, the market's price stands in. A perp's tab shows its
//! face, its symbol without `-PERP` and its price, as live: its market's
//! fills on the tape (`perpFillSubscribe`). The others show their page's
//! icon and name.
//!
//! A tab closes on its cross, a middle click or Ctrl W; closing the one on
//! screen shows its neighbour, the right one first, and the last one closed
//! leaves a New tab. Ctrl Shift T opens again the last one closed, where it was,
//! with its back and forward. Ctrl T opens a tab, Ctrl Tab and Ctrl Shift Tab
//! (or Ctrl Page Down and Up) step through them, Ctrl 1 to 8 picks one and
//! Ctrl 9 the last. Past [`MAX_TABS`], the tab looked at longest ago gives
//! way. The tabs are kept between runs (`prefs.rs`), their histories not.
//!
//! A tab is dragged along the strip to move it: the others make way as it
//! passes their middle. Ctrl Shift Page Up and Down move the one on screen.
//! A right click opens its menu: close it, the others, those to its right,
//! or open again the last closed.

use std::mem;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dad_desktop_engine::api::TapeEvent;
use dad_desktop_engine::{Engine, Tape};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::nav::{History, Page};
use crate::pages::perps;
use crate::shell::{is_pubkey, Desk, Opens as _};
use crate::theme::Pal;
use crate::ui::{self, tabular, TipExt as _};
use crate::zoom::px;
use crate::{assets, fmt};

gpui_kit::actions!(tabs, [
    /// A new tab, on the New tab page.
    NewTab,
    /// The tab on screen closed.
    CloseTab,
    /// The tab right of the one on screen, round to the first.
    NextTab,
    /// The tab left of it, round to the last.
    PrevTab,
    /// The last tab closed, open again.
    ReopenTab,
    /// The tab on screen one place left.
    MoveTabLeft,
    /// The tab on screen one place right.
    MoveTabRight,
    /// A tab by its place: the first to the eighth, and the last.
    Tab1, Tab2, Tab3, Tab4, Tab5, Tab6, Tab7, Tab8, LastTab,
]);

/// Ctrl T, Ctrl W, Ctrl Shift T, Ctrl Tab and Ctrl Shift Tab, Ctrl Page Up
/// and Down, Ctrl Shift Page Up and Down, Ctrl 1 to 9. Bound for the whole
/// app, as the zoom's: a key reaches them with nothing focused.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-shift-t", ReopenTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-pagedown", NextTab, None),
        KeyBinding::new("ctrl-pageup", PrevTab, None),
        KeyBinding::new("ctrl-shift-pageup", MoveTabLeft, None),
        KeyBinding::new("ctrl-shift-pagedown", MoveTabRight, None),
        KeyBinding::new("ctrl-1", Tab1, None),
        KeyBinding::new("ctrl-2", Tab2, None),
        KeyBinding::new("ctrl-3", Tab3, None),
        KeyBinding::new("ctrl-4", Tab4, None),
        KeyBinding::new("ctrl-5", Tab5, None),
        KeyBinding::new("ctrl-6", Tab6, None),
        KeyBinding::new("ctrl-7", Tab7, None),
        KeyBinding::new("ctrl-8", Tab8, None),
        KeyBinding::new("ctrl-9", LastTab, None),
    ]);
}

/// The tabs' actions, the desk's in its window. An action comes while the
/// window dispatches its key, so the desk does it once that is done; none
/// while the vault is shut (`lock.rs`).
pub fn on_actions(desk: WeakEntity<Desk>, window: AnyWindowHandle, cx: &mut App) {
    type Act = Rc<dyn Fn(&mut Desk, &mut Window, &mut Context<Desk>)>;
    let on = |act: Act| {
        let desk = desk.clone();
        move |cx: &mut App| {
            let (desk, act) = (desk.clone(), act.clone());
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    desk.update(cx, |d, cx| {
                        if d.dev.unlocked {
                            act(d, window, cx);
                        }
                    })
                });
            });
        }
    };
    let nth = |i: Option<usize>| -> Act { Rc::new(move |d, w, cx| d.nth_tab(i, w, cx)) };
    let new_tab = on(Rc::new(|d, w, cx| d.new_tab(w, cx)));
    let close = on(Rc::new(|d, w, cx| d.close_tab(d.tabs.current().id, w, cx)));
    let next = on(Rc::new(|d, w, cx| d.step_tab(1, w, cx)));
    let prev = on(Rc::new(|d, w, cx| d.step_tab(-1, w, cx)));
    let reopen = on(Rc::new(|d, w, cx| d.reopen_tab(w, cx)));
    let left = on(Rc::new(|d, w, cx| d.shift_tab(-1, w, cx)));
    let right = on(Rc::new(|d, w, cx| d.shift_tab(1, w, cx)));
    let places = [0, 1, 2, 3, 4, 5, 6, 7].map(|i| on(nth(Some(i))));
    let last = on(nth(None));
    cx.on_action(move |_: &NewTab, cx| new_tab(cx));
    cx.on_action(move |_: &CloseTab, cx| close(cx));
    cx.on_action(move |_: &NextTab, cx| next(cx));
    cx.on_action(move |_: &PrevTab, cx| prev(cx));
    cx.on_action(move |_: &ReopenTab, cx| reopen(cx));
    cx.on_action(move |_: &MoveTabLeft, cx| left(cx));
    cx.on_action(move |_: &MoveTabRight, cx| right(cx));
    let [t1, t2, t3, t4, t5, t6, t7, t8] = places;
    cx.on_action(move |_: &Tab1, cx| t1(cx));
    cx.on_action(move |_: &Tab2, cx| t2(cx));
    cx.on_action(move |_: &Tab3, cx| t3(cx));
    cx.on_action(move |_: &Tab4, cx| t4(cx));
    cx.on_action(move |_: &Tab5, cx| t5(cx));
    cx.on_action(move |_: &Tab6, cx| t6(cx));
    cx.on_action(move |_: &Tab7, cx| t7(cx));
    cx.on_action(move |_: &Tab8, cx| t8(cx));
    cx.on_action(move |_: &LastTab, cx| last(cx));
}

/// Tabs kept open: past these, the one looked at longest ago gives way.
pub const MAX_TABS: usize = 12;
/// Closed tabs Ctrl Shift T can open again.
const MAX_CLOSED: usize = 16;
/// How long a price that moved keeps its tint.
const MOVED_FOR: Duration = Duration::from_millis(1200);

/// A market's price, as its tab hears it on the tape: a token's in dollars,
/// a perp's in its unit.
#[derive(Default)]
struct Last {
    seq: u64,
    /// The price of the newest trade the tape brought, and its time.
    price: Option<f64>,
    time: i64,
    /// Which way the price last moved, up or not, and when.
    moved: Option<(bool, Instant)>,
}

impl Last {
    /// The tape's trades since the last read, each its price and time as
    /// `trade` reads them: whether the price moved.
    fn tick(&mut self, engine: &Engine, tape: &Tape, trade: impl Fn(&TapeEvent) -> (f64, i64)) -> bool {
        let (events, seq) = engine.tape(tape, self.seq);
        self.seq = seq;
        let mut moved = false;
        for e in events {
            let (price, time) = trade(&e);
            if price <= 0. || time < self.time {
                continue;
            }
            self.time = time;
            if let Some(was) = self.price.filter(|was| *was != price) {
                self.moved = Some((price > was, Instant::now()));
            }
            moved |= self.price != Some(price);
            self.price = Some(price);
        }
        // A tint that just faded is drawn away.
        if self.moved.is_some_and(|(_, at)| at.elapsed() >= MOVED_FOR) {
            self.moved = None;
            moved = true;
        }
        moved
    }

    /// Up (true) or down while the tint lasts.
    fn moving(&self) -> Option<bool> {
        self.moved.filter(|(_, at)| at.elapsed() < MOVED_FOR).map(|(up, _)| up)
    }
}

pub struct Tab {
    /// The tab's own, for as long as it is open: its index moves.
    pub id: u64,
    pub page: Page,
    history: History,
    last: Last,
    /// When the tab was last on screen, on the tabs' clock.
    used: u64,
}

impl Tab {
    /// Another page in this tab: a market's price is heard afresh.
    fn show(&mut self, page: Page) {
        self.page = page;
        self.last = Last::default();
    }

    pub fn can_back(&self) -> bool {
        self.history.can_back()
    }

    pub fn can_forward(&self) -> bool {
        self.history.can_forward()
    }

    /// A tab as it was opened, on the New tab: closing it loses nothing.
    fn fresh(&self) -> bool {
        self.page == Page::NewTab && !self.can_back() && !self.can_forward()
    }
}

/// A tab closed, as Ctrl Shift T opens it again: where it was, its page
/// and its back and forward.
struct Closed {
    at: usize,
    page: Page,
    history: History,
}

/// The tab dragged along the strip.
#[derive(Clone, Copy)]
pub struct DraggedTab {
    id: u64,
}

/// What follows the pointer as a tab is dragged: its title, in a pill.
#[derive(Clone)]
struct TabGhost {
    title: SharedString,
    bg: Hsla,
    border: Hsla,
    text: Hsla,
}

impl Render for TabGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(28.))
            .max_w(px(200.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(self.border)
            .bg(self.bg)
            .opacity(0.95)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.3),
                offset: point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(-2.),
                inset: false,
            }])
            .font_family(assets::SANS)
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.text)
            .child(div().min_w_0().truncate().child(self.title.clone()))
    }
}

/// The tabs, never none, and the one on screen.
pub struct Tabs {
    pub open: Vec<Tab>,
    /// The tab on screen.
    pub active: usize,
    /// The tabs opened behind the one on screen since it came on: the next
    /// goes right of them, so they stay in the order they were opened.
    behind: usize,
    /// Counts what the tabs did: their ids, and when each was looked at.
    clock: u64,
    /// The address the clipboard held, alone, when last read: `+` opens
    /// its token's desk when it is one (`Desk::read_clip`).
    pub clip: Option<String>,
    /// The tabs closed, the last at the end.
    closed: Vec<Closed>,
    /// The tab being dragged, while a drag lasts.
    dragging: Option<u64>,
    /// The tab whose menu is open, and where the right click was.
    menu: Option<(u64, Point<Pixels>)>,
}

impl Default for Tabs {
    fn default() -> Tabs {
        Tabs::restore(&[])
    }
}

impl Tabs {
    /// The tabs kept from the last run, the first New tab on screen, else
    /// one more at the end. A page kept twice opens once.
    pub fn restore(keys: &[String]) -> Tabs {
        let mut tabs = Tabs {
            open: Vec::new(),
            active: 0,
            behind: 0,
            clock: 0,
            clip: None,
            closed: Vec::new(),
            dragging: None,
            menu: None,
        };
        for page in keys.iter().filter_map(|k| Page::from_key(k)) {
            if tabs.find(&page).is_none() {
                tabs.push(page);
            }
        }
        match tabs.open.iter().position(|t| t.page == Page::NewTab) {
            Some(i) => tabs.active = i,
            None => {
                tabs.push(Page::NewTab);
                tabs.active = tabs.open.len() - 1;
            }
        }
        while tabs.open.len() > MAX_TABS {
            tabs.evict();
        }
        tabs.select(tabs.active);
        tabs
    }

    /// The pages, as `desktop.json` keeps them.
    pub fn keys(&self) -> Vec<String> {
        self.open.iter().map(|t| t.page.key()).collect()
    }

    pub fn current(&self) -> &Tab {
        &self.open[self.active]
    }

    pub fn page(&self) -> &Page {
        &self.current().page
    }

    /// Where the tab `id` is.
    pub fn index(&self, id: u64) -> Option<usize> {
        self.open.iter().position(|t| t.id == id)
    }

    /// The tab that shows `page`. The New tab is every new tab's: none is
    /// its.
    pub fn find(&self, page: &Page) -> Option<usize> {
        if *page == Page::NewTab {
            return None;
        }
        self.open.iter().position(|t| t.page == *page)
    }

    /// The tab `i` on screen: whether it was not.
    pub fn select(&mut self, i: usize) -> bool {
        if i >= self.open.len() {
            return false;
        }
        self.clock += 1;
        self.open[i].used = self.clock;
        if i == self.active {
            return false;
        }
        self.active = i;
        self.behind = 0;
        true
    }

    /// The tab `by` steps along, round from the last to the first.
    pub fn step(&mut self, by: isize) -> bool {
        let n = self.open.len() as isize;
        self.select((self.active as isize + by).rem_euclid(n) as usize)
    }

    /// Opens `page` where it goes (the module's head): whether the page on
    /// screen changed.
    pub fn go(&mut self, page: Page) -> bool {
        if *self.page() == page {
            return false;
        }
        if let Some(i) = self.find(&page) {
            // A new tab left for a page open already was opened for nothing.
            let (left, fresh) = (self.active, self.current().fresh());
            self.select(i);
            if fresh {
                self.remove(left);
            }
            return true;
        }
        self.navigate(page)
    }

    /// Opens `page` in a tab behind the one on screen, unless a tab shows it
    /// already: whether one opened.
    pub fn go_behind(&mut self, page: Page) -> bool {
        if page == Page::NewTab || *self.page() == page || self.find(&page).is_some() {
            return false;
        }
        self.insert(page);
        self.behind += 1;
        true
    }

    /// The tab on screen shows `page`, its history keeping the one it
    /// showed: whether it changed.
    pub fn navigate(&mut self, page: Page) -> bool {
        let tab = &mut self.open[self.active];
        if tab.page == page {
            return false;
        }
        tab.history.push(tab.page.clone());
        tab.show(page);
        true
    }

    /// Back in the tab on screen: whether it went.
    pub fn back(&mut self) -> bool {
        let tab = &mut self.open[self.active];
        let Some(p) = tab.history.back(tab.page.clone()) else { return false };
        tab.show(p);
        true
    }

    /// Forward in the tab on screen: whether it went.
    pub fn forward(&mut self) -> bool {
        let tab = &mut self.open[self.active];
        let Some(p) = tab.history.forward(tab.page.clone()) else { return false };
        tab.show(p);
        true
    }

    /// Ctrl K: the tab that shows the New tab when one is open, else a new
    /// one; the page of no tab is replaced. Whether the page on screen
    /// changed.
    #[allow(clippy::wrong_self_convention)]
    pub fn to_new_tab(&mut self) -> bool {
        if self.page() == &Page::NewTab {
            return false;
        }
        match self.open.iter().position(|t| t.page == Page::NewTab) {
            Some(i) => self.select(i),
            None => {
                self.new_tab();
                true
            }
        }
    }

    /// A new tab on the New tab page, at the end, on screen.
    pub fn new_tab(&mut self) {
        if self.open.len() >= MAX_TABS {
            self.evict();
        }
        self.push(Page::NewTab);
        self.select(self.open.len() - 1);
    }

    /// Closes the tab `i`: whether the page on screen changed. The last one
    /// closed leaves a new tab.
    pub fn close(&mut self, i: usize) -> bool {
        if i >= self.open.len() {
            return false;
        }
        if self.open.len() == 1 {
            if self.open[0].fresh() {
                return false;
            }
            self.shelve(0);
            self.open.clear();
            self.push(Page::NewTab);
            self.select(0);
            return true;
        }
        self.shelve(i);
        if i != self.active {
            self.remove(i);
            return false;
        }
        self.open.remove(i);
        // The right neighbour, now where it was; else the left.
        self.active = i.min(self.open.len() - 1);
        self.behind = 0;
        self.select(self.active);
        true
    }

    /// Closes every tab but `i`, which comes on screen: whether the page
    /// on screen changed.
    pub fn close_others(&mut self, i: usize) -> bool {
        if i >= self.open.len() {
            return false;
        }
        // Shelved from the right, so they open again from the left.
        for j in (0..self.open.len()).rev().filter(|&j| j != i) {
            self.shelve(j);
        }
        let keep = self.open.swap_remove(i);
        self.open = vec![keep];
        let moved = i != self.active;
        self.active = 0;
        self.behind = 0;
        self.select(0);
        moved
    }

    /// Closes the tabs right of `i`: whether the page on screen changed,
    /// `i` coming on screen when it was among them.
    pub fn close_right(&mut self, i: usize) -> bool {
        if i >= self.open.len() {
            return false;
        }
        for j in (i + 1..self.open.len()).rev() {
            self.shelve(j);
        }
        self.open.truncate(i + 1);
        let moved = self.active > i;
        if moved {
            self.active = i;
            self.select(i);
        }
        self.behind = self.behind.min(self.open.len() - 1 - self.active);
        moved
    }

    /// Whether a closed tab can open again.
    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    /// The last tab closed, open again where it was and on screen; its tab
    /// when its page is open already: whether the page on screen changed.
    pub fn reopen(&mut self) -> bool {
        let Some(c) = self.closed.pop() else { return false };
        if let Some(i) = self.find(&c.page) {
            return self.select(i);
        }
        if self.open.len() >= MAX_TABS {
            self.evict();
        }
        self.push(c.page);
        let mut tab = self.open.pop().expect("just pushed");
        tab.history = c.history;
        let at = c.at.min(self.open.len());
        self.open.insert(at, tab);
        if at <= self.active {
            self.active += 1;
        }
        self.select(at);
        true
    }

    /// The tab `from` moved to `to`, the others making way; the one on
    /// screen stays so: whether it moved.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let n = self.open.len();
        let to = to.min(n.saturating_sub(1));
        if from >= n || from == to {
            return false;
        }
        let active = self.current().id;
        let tab = self.open.remove(from);
        self.open.insert(to, tab);
        self.active = self.index(active).expect("still open");
        self.behind = 0;
        true
    }

    /// The tab `i` kept for Ctrl Shift T, before it goes; a fresh one is
    /// not worth it.
    fn shelve(&mut self, i: usize) {
        let tab = &mut self.open[i];
        if tab.fresh() {
            return;
        }
        let history = mem::take(&mut tab.history);
        self.closed.push(Closed { at: i, page: tab.page.clone(), history });
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }

    /// Every market's tab reads its tape, a token's trades or a perp's
    /// fills once its market is known: whether a price moved.
    pub fn tick(&mut self, engine: &Engine) -> bool {
        self.open.iter_mut().fold(false, |moved, t| {
            let heard = match &t.page {
                Page::Token(mint) => t.last.tick(engine, &Tape::Trades(vec![mint.clone()]), |e| {
                    let t = e.trade();
                    (t.price_usd, t.time)
                }),
                Page::Perp(id) => perps::market_id(engine, id).is_some_and(|m| {
                    t.last.tick(engine, &Tape::PerpFills(m), |e| {
                        let t = e.perp_trade();
                        (t.price, t.time)
                    })
                }),
                _ => false,
            };
            heard | moved
        })
    }

    /// `page` in a tab at the end.
    fn push(&mut self, page: Page) {
        self.clock += 1;
        self.open.push(Tab {
            id: self.clock,
            page,
            history: History::default(),
            last: Last::default(),
            used: self.clock,
        });
    }

    /// `page` in a tab right of the one on screen and of those opened
    /// behind it: where it went.
    fn insert(&mut self, page: Page) -> usize {
        if self.open.len() >= MAX_TABS {
            self.evict();
        }
        self.push(page);
        let at = (self.active + 1 + self.behind).min(self.open.len() - 1);
        let tab = self.open.pop().expect("just pushed");
        self.open.insert(at, tab);
        at
    }

    /// The tab looked at longest ago, but the one on screen, gives way.
    fn evict(&mut self) {
        let active = self.active;
        let oldest = (0..self.open.len()).filter(|&i| i != active).min_by_key(|&i| self.open[i].used);
        if let Some(i) = oldest {
            self.remove(i);
        }
    }

    /// Takes out the tab `i`, not the one on screen, which stays.
    fn remove(&mut self, i: usize) {
        self.open.remove(i);
        if i < self.active {
            self.active -= 1;
        } else if i <= self.active + self.behind {
            self.behind = self.behind.saturating_sub(1);
        }
    }
}

impl Desk {
    /// The page of the tab on screen.
    pub fn page(&self) -> &Page {
        self.tabs.page()
    }

    /// The tabs' pages, kept for the next run when they changed.
    pub fn keep_tabs(&mut self) {
        let keys = self.tabs.keys();
        if keys != self.prefs.tabs {
            self.prefs.tabs = keys;
            self.prefs.save();
        }
    }

    /// The tabs did something: kept, and the page on screen entered if it
    /// is another.
    pub fn tabs_moved(&mut self, moved: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_tabs();
        if moved {
            self.entered(window, cx);
        } else {
            cx.notify();
        }
    }

    /// The tab `id` on screen.
    pub fn select_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.index(id) else { return };
        let moved = self.tabs.select(i);
        self.tabs_moved(moved, window, cx);
    }

    /// The tab `by` steps along: Ctrl Tab, Ctrl Shift Tab.
    pub fn step_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.tabs.step(by);
        self.tabs_moved(moved, window, cx);
    }

    /// The tab at `i`, the last for none: Ctrl 1 to 8, Ctrl 9.
    pub fn nth_tab(&mut self, i: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let i = i.unwrap_or(self.tabs.open.len() - 1);
        let moved = self.tabs.select(i);
        self.tabs_moved(moved, window, cx);
    }

    /// A new tab, on the New tab page, its search emptied: the `+`, Ctrl T.
    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.new_tab();
        self.new_tab_find.update(cx, |s, cx| s.set_value("", window, cx));
        self.tabs_moved(true, window, cx);
    }

    /// Closes the tab `id`; the one on screen gives way to its neighbour.
    pub fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.index(id) else { return };
        let moved = self.tabs.close(i);
        self.tabs_moved(moved, window, cx);
    }

    /// Closes every tab but `id`: its menu.
    pub fn close_other_tabs(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.index(id) else { return };
        let moved = self.tabs.close_others(i);
        self.tabs_moved(moved, window, cx);
    }

    /// Closes the tabs right of `id`: its menu.
    pub fn close_tabs_right(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.index(id) else { return };
        let moved = self.tabs.close_right(i);
        self.tabs_moved(moved, window, cx);
    }

    /// The last tab closed, open again: Ctrl Shift T.
    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.tabs.reopen();
        self.tabs_moved(moved, window, cx);
    }

    /// The tab on screen `by` places along, stopping at the ends: Ctrl
    /// Shift Page Up and Down.
    pub fn shift_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.tabs.active;
        let to = (from as isize + by).clamp(0, self.tabs.open.len() as isize - 1) as usize;
        if self.tabs.move_tab(from, to) {
            self.tabs_moved(false, window, cx);
        }
    }

    /// The dragged tab `id` passing over the tab `over`, the pointer at
    /// `x`: it takes its place once past its middle, the way it goes.
    fn drag_tab_over(&mut self, id: u64, over: u64, x: Pixels, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.dragging = Some(id);
        let (Some(from), Some(to)) = (self.tabs.index(id), self.tabs.index(over)) else { return };
        let middle = bounds.center().x;
        let past = if from < to { x > middle } else { x < middle };
        if from != to && past && self.tabs.move_tab(from, to) {
            self.tabs_moved(false, window, cx);
        }
    }

    fn close_tab_menu(&mut self, cx: &mut Context<Self>) {
        if self.tabs.menu.take().is_some() {
            cx.notify();
        }
    }

    /// The menu of the tab right-clicked, drawn over the page.
    fn tab_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, at) = self.tabs.menu?;
        let i = self.tabs.index(id)?;
        let p = cx.pal();
        let n = self.tabs.open.len();
        let lone = n == 1 && self.tabs.current().fresh();
        let view = cx.entity().downgrade();
        type Do = fn(&mut Desk, u64, &mut Window, &mut Context<Desk>);
        let item = |key: &'static str, label: &'static str, keys: Option<&'static str>, on: bool, act: Do| {
            let hover = p.hover;
            h_flex()
                .id(key)
                .flex_none()
                .gap(px(16.))
                .justify_between()
                .h(px(28.))
                .px(px(8.))
                .items_center()
                .rounded(px(4.))
                .text_color(if on { p.text } else { p.faint })
                .when(on, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _, window, cx| {
                        this.tabs.menu = None;
                        act(this, id, window, cx);
                        cx.notify();
                    }))
                })
                .child(label)
                .when_some(keys, |d, keys| d.child(div().text_color(p.faint).text_size(px(11.5)).child(keys)))
        };
        let rule = || div().flex_none().h(px(1.)).mx(px(-4.)).my(px(4.)).bg(p.border);
        let menu = v_flex()
            .id("tab-menu")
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
                let _ = view.update(cx, |this, cx| this.close_tab_menu(cx));
            })
            .child(item("tm-new", "New tab", Some("Ctrl T"), true, |d, _, w, cx| d.new_tab(w, cx)))
            .child(rule())
            .child(item("tm-left", "Move left", None, i > 0, |d, id, w, cx| {
                if let Some(i) = d.tabs.index(id) {
                    d.tabs.move_tab(i, i.saturating_sub(1));
                    d.tabs_moved(false, w, cx);
                }
            }))
            .child(item("tm-right", "Move right", None, i + 1 < n, |d, id, w, cx| {
                if let Some(i) = d.tabs.index(id) {
                    d.tabs.move_tab(i, i + 1);
                    d.tabs_moved(false, w, cx);
                }
            }))
            .child(rule())
            .child(item("tm-close", "Close tab", Some("Ctrl W"), !lone, |d, id, w, cx| d.close_tab(id, w, cx)))
            .child(item("tm-others", "Close other tabs", None, n > 1, |d, id, w, cx| d.close_other_tabs(id, w, cx)))
            .child(item("tm-right-all", "Close tabs to the right", None, i + 1 < n, |d, id, w, cx| {
                d.close_tabs_right(id, w, cx)
            }))
            .child(rule())
            .child(item("tm-reopen", "Reopen closed tab", Some("Ctrl Shift T"), self.tabs.can_reopen(), |d, _, w, cx| {
                d.reopen_tab(w, cx)
            }));
        Some(deferred(anchored().position(at).snap_to_window().child(menu)).with_priority(2).into_any_element())
    }

    /// The clipboard read again, for an address alone in it. Read as the
    /// window comes forward and as the pointer reaches `+`, never on a
    /// timer: an image in it is read whole.
    pub fn read_clip(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|c| c.text());
        let clip = text.map(|t| t.trim().to_string()).filter(|t| is_pubkey(t));
        if clip != self.tabs.clip {
            self.tabs.clip = clip;
            cx.notify();
        }
    }

    /// The token `+` opens instead of a new tab, and its name: the
    /// clipboard's address when it is a token's that no tab shows.
    fn clip_token(&self) -> Option<(String, String)> {
        let mint = self.tabs.clip.clone()?;
        if self.tabs.find(&Page::Token(mint.clone())).is_some() {
            return None;
        }
        let name = self.token_known(&mint)?;
        Some((mint, name))
    }

    /// The tabs, as the title bar shows them, and the button for a new one.
    pub fn tab_strip(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.pal();
        let lone = self.tabs.open.len() == 1 && self.tabs.current().fresh();
        // A drag that ended anywhere has ended.
        let dragging = self.tabs.dragging.filter(|_| cx.has_active_drag());
        let mut strip = h_flex()
            .flex_initial()
            .min_w_0()
            .overflow_hidden()
            .gap(px(2.))
            .items_center();
        for (i, tab) in self.tabs.open.iter().enumerate() {
            let on = i == self.tabs.active;
            let id = tab.id;
            let mut figure = None;
            // A market's figure, tinted a moment as its price moves.
            let color = match tab.last.moving() {
                Some(true) => p.up(),
                Some(false) => p.down(),
                None if on => p.text,
                None => p.muted,
            };
            let (face, title, about) = match &tab.page {
                Page::Token(mint) => {
                    let (name, symbol, mc) = self.token_tab_facts(mint, tab.last.price);
                    figure = mc.map(|mc| (fmt::usd(mc), color));
                    let about = match mc {
                        Some(mc) => format!("{name}\nMarket cap {}", fmt::usd(mc)),
                        None => name.clone(),
                    };
                    (self.token_logo(mint, &name, 16., &p), symbol, Some(about))
                }
                Page::Perp(market) => {
                    let (name, asset, price, whole) = self.perp_tab_facts(market, tab.last.price);
                    figure = price.map(|price| (price, color));
                    (self.perp_logo(market, &asset, 16., &p), name, Some(whole))
                }
                page => {
                    let (name, icon) = page.label();
                    if *page == Page::Tracker && self.tracker.unread > 0 {
                        figure = Some((self.tracker.unread.to_string(), p.accent));
                    }
                    let locked = self.locked_by(page.needs());
                    let icon = if locked.is_some() { "lock" } else { icon };
                    let face = ui::icon(icon).size(px(14.)).text_color(if on { p.text } else { p.muted });
                    (face.into_any_element(), name.to_string(), locked)
                }
            };
            let (hover, text) = (p.hover, p.text);
            let ghost = TabGhost { title: title.clone().into(), bg: p.overlay, border: p.border_strong, text: p.text };
            let plate = if p.dark { p.wash(0.07) } else { p.overlay };
            strip = strip.child(
                h_flex()
                    .id(("tab", id as usize))
                    .group("tab")
                    .flex_initial()
                    .min_w(px(48.))
                    .max_w(px(200.))
                    .overflow_hidden()
                    .h(px(28.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .occlude()
                    .when(on, |d| d.bg(plate).border_color(p.border).text_color(p.text))
                    .when(!on, |d| d.border_color(p.wash(0.)).text_color(p.muted).hover(move |s| s.bg(hover).text_color(text)))
                    .when(dragging == Some(id), |d| d.opacity(0.4))
                    .when_some(about.filter(|_| dragging.is_none()), |d, about| d.tip(about))
                    // On the press, as a browser's: the tab dragged is the one on screen.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.close_tab_menu(cx);
                            this.select_tab(id, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| this.close_tab(id, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.tabs.menu = Some((id, e.position));
                            cx.notify();
                        }),
                    )
                    .on_drag(DraggedTab { id }, move |_, _, _, cx| cx.new(|_| ghost.clone()))
                    .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, window, cx| {
                        let pos = e.event.position;
                        if e.bounds.contains(&pos) {
                            let dragged = e.drag(cx).id;
                            this.drag_tab_over(dragged, id, pos.x, e.bounds, window, cx);
                        }
                    }))
                    .on_drop(cx.listener(|this, _: &DraggedTab, _, cx| {
                        this.tabs.dragging = None;
                        cx.notify();
                    }))
                    .child(div().flex_none().child(face))
                    .child(div().min_w_0().truncate().child(title))
                    .when_some(figure, |d, (mc, color)| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .font_features(tabular())
                                .text_color(color)
                                .child(mc),
                        )
                    })
                    .when(!lone, |d| {
                        d.child(
                            div()
                                .id(("tab-close", id as usize))
                                .flex_none()
                                .size(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .group("tab-close")
                                .when(!on, |d| d.opacity(0.).group_hover("tab", |s| s.opacity(1.)))
                                .hover(move |s| s.bg(hover))
                                .tip("Close (Ctrl W)")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_tab(id, window, cx);
                                }))
                                .child(ui::icon("x").size(px(12.)).text_color(p.muted).group_hover("tab-close", move |s| s.text_color(text))),
                        )
                    }),
            );
        }
        // `+`, or the face of the token the clipboard holds: a click opens
        // its desk, as a link does.
        let new_tab = match self.clip_token() {
            Some((mint, name)) => {
                let hover = p.hover;
                let page = Page::Token(mint.clone());
                div()
                    .id("new-tab")
                    .size(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .occlude()
                    .hover(move |s| s.bg(hover))
                    .tip(format!("Open {name}, from the clipboard\nA new tab (Ctrl T)"))
                    .child(self.token_logo(&mint, &name, 16., &p))
                    .opens(cx, move |this, behind, window, cx| this.go_to(page.clone(), behind, window, cx))
            }
            None => ui::tool("new-tab", "plus", "New tab (Ctrl T)", &p, true)
                .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .items_center()
            .child(strip)
            .child(
                // The button's own hover is its tooltip's: reading the
                // clipboard hangs on a wrapper.
                div().id("new-tab-clip").flex_none().child(new_tab).on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.read_clip(cx);
                    }
                })),
            )
            .children(self.tab_menu(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{Tabs, MAX_TABS};
    use crate::nav::Page;

    fn token(m: &str) -> Page {
        Page::Token(m.into())
    }

    fn pages(tabs: &Tabs) -> Vec<String> {
        tabs.keys()
    }

    #[test]
    fn the_tabs_kept_open_on_the_new_tab() {
        // As kept when only tokens had tabs: bare mints, no New tab.
        let mint = "So11111111111111111111111111111111111111112";
        let tabs = Tabs::restore(&[mint.into(), "monitor".into(), "monitor".into()]);
        assert_eq!(pages(&tabs), [format!("token:{mint}"), "monitor".into(), "new-tab".into()]);
        assert_eq!(tabs.active, 2);
        let tabs = Tabs::restore(&["monitor".into(), "new-tab".into(), "settings".into()]);
        assert_eq!(tabs.active, 1, "the New tab kept");
        let tabs = Tabs::restore(&["monitor".into(), "home".into()]);
        assert_eq!((pages(&tabs), tabs.active), (vec!["monitor".to_string(), "new-tab".to_string()], 1), "kept as Home");
        assert_eq!(pages(&Tabs::default()), ["new-tab"]);
    }

    #[test]
    fn a_page_goes_to_its_tab_or_to_the_one_on_screen() {
        let mut tabs = Tabs::default();
        // The tab on screen takes the page, and keeps the New tab for back.
        assert!(tabs.go(Page::Monitor));
        assert_eq!(pages(&tabs), ["monitor"]);
        assert!(tabs.current().can_back());
        // Another page too: no tab opened.
        assert!(tabs.go(token("a")));
        assert_eq!(pages(&tabs), ["token:a"]);
        assert!(tabs.back());
        assert_eq!(tabs.page(), &Page::Monitor);
        // A page open already: its tab, none opened.
        assert!(tabs.go_behind(token("b")));
        assert!(tabs.go(token("b")));
        assert_eq!(tabs.active, 1);
        assert_eq!(tabs.open.len(), 2);
        assert!(!tabs.go(token("b")));
        assert!(tabs.go(Page::Monitor));
        assert_eq!(tabs.active, 0);
        assert_eq!(pages(&tabs), ["monitor", "token:b"]);
        // A new tab left for a page open already is closed.
        tabs.new_tab();
        assert_eq!(pages(&tabs), ["monitor", "token:b", "new-tab"]);
        assert!(tabs.go(token("b")));
        assert_eq!(pages(&tabs), ["monitor", "token:b"]);
        assert_eq!(tabs.active, 1);
    }

    #[test]
    fn search_opens_the_new_tab_once() {
        let mut tabs = Tabs::default();
        tabs.go(Page::Monitor);
        // No New tab open: one opens, the Monitor kept.
        assert!(tabs.to_new_tab());
        assert_eq!(pages(&tabs), ["monitor", "new-tab"]);
        assert_eq!(tabs.active, 1);
        // On it already: nothing.
        assert!(!tabs.to_new_tab());
        // Open elsewhere: its tab comes on screen.
        tabs.select(0);
        assert!(tabs.to_new_tab());
        assert_eq!((tabs.active, tabs.open.len()), (1, 2));
    }

    #[test]
    fn tabs_opened_behind_keep_their_order() {
        let mut tabs = Tabs::restore(&["monitor".into(), "settings".into()]);
        tabs.select(0);
        assert!(tabs.go_behind(token("a")));
        assert!(tabs.go_behind(token("b")));
        assert!(!tabs.go_behind(token("a")), "open already");
        assert_eq!(pages(&tabs), ["monitor", "token:a", "token:b", "settings", "new-tab"]);
        assert_eq!(tabs.page(), &Page::Monitor);
        // Looking elsewhere starts again right of the tab on screen.
        tabs.select(3);
        tabs.go_behind(token("c"));
        assert_eq!(pages(&tabs)[4], "token:c");
    }

    #[test]
    fn back_and_forward_are_the_tabs_own() {
        let mut tabs = Tabs::default();
        tabs.go(Page::Discover);
        tabs.new_tab();
        assert!(!tabs.back(), "a new tab has no past");
        tabs.go(Page::Settings);
        assert!(tabs.back());
        assert_eq!(tabs.page(), &Page::NewTab);
        assert!(tabs.forward());
        assert_eq!(tabs.page(), &Page::Settings);
        tabs.select(0);
        assert!(tabs.back());
        assert_eq!(pages(&tabs), ["new-tab", "settings"]);
    }

    #[test]
    fn closing_shows_the_neighbour_and_the_last_leaves_a_new_tab() {
        let mut tabs = Tabs::default();
        tabs.go(Page::Monitor);
        tabs.go_behind(token("a"));
        tabs.go_behind(token("b"));
        tabs.select(1);
        assert!(tabs.close(1));
        assert_eq!(tabs.page(), &token("b"), "the right one first");
        assert!(tabs.close(1));
        assert_eq!(tabs.page(), &Page::Monitor, "else the left");
        assert!(tabs.close(0));
        assert_eq!(pages(&tabs), ["new-tab"]);
        assert!(!tabs.close(0), "a new tab alone stays");
        // A tab behind closed: the one on screen stays.
        tabs.go(Page::Monitor);
        tabs.go_behind(token("a"));
        tabs.select(1);
        assert!(!tabs.close(0));
        assert_eq!((tabs.active, tabs.page()), (0, &token("a")));
    }

    #[test]
    fn a_tab_moved_keeps_the_one_on_screen() {
        let mut tabs = Tabs::restore(&["monitor".into(), "settings".into(), "discover".into()]);
        tabs.select(1);
        assert!(tabs.move_tab(0, 3), "past the end goes to the end");
        assert_eq!(pages(&tabs), ["settings", "discover", "new-tab", "monitor"]);
        assert_eq!(tabs.page(), &Page::Settings);
        assert!(tabs.move_tab(0, 2));
        assert_eq!(pages(&tabs), ["discover", "new-tab", "settings", "monitor"]);
        assert_eq!((tabs.active, tabs.page()), (2, &Page::Settings));
        assert!(!tabs.move_tab(1, 1));
    }

    #[test]
    fn a_closed_tab_opens_again_where_it_was() {
        let mut tabs = Tabs::default();
        tabs.go(Page::Monitor);
        tabs.go(token("a"));
        tabs.go_behind(token("b"));
        tabs.go_behind(token("c"));
        assert!(!tabs.close(1));
        assert_eq!(pages(&tabs), ["token:a", "token:c"]);
        assert!(tabs.reopen());
        assert_eq!(pages(&tabs), ["token:a", "token:b", "token:c"]);
        assert_eq!(tabs.page(), &token("b"));
        // With its back.
        tabs.select(0);
        tabs.close(0);
        assert!(tabs.reopen());
        assert_eq!((tabs.active, tabs.page()), (0, &token("a")));
        assert!(tabs.back());
        assert_eq!(tabs.page(), &Page::Monitor);
        assert!(!tabs.reopen(), "none left");
        // A fresh tab is not kept.
        tabs.new_tab();
        tabs.close(tabs.active);
        assert!(!tabs.can_reopen());
    }

    #[test]
    fn closing_the_others_or_those_right() {
        let mut tabs = Tabs::restore(&["monitor".into(), "settings".into(), "discover".into()]);
        tabs.select(0);
        assert!(!tabs.close_right(1));
        assert_eq!(pages(&tabs), ["monitor", "settings"]);
        assert!(tabs.close_others(1));
        assert_eq!((pages(&tabs), tabs.active), (vec!["settings".to_string()], 0));
        // They open again from the left, where they were.
        assert!(tabs.reopen());
        assert_eq!(pages(&tabs), ["monitor", "settings"]);
        assert!(tabs.reopen());
        assert_eq!(pages(&tabs), ["monitor", "settings", "discover"]);
        tabs.select(2);
        assert!(tabs.close_right(0));
        assert_eq!((pages(&tabs), tabs.active), (vec!["monitor".to_string()], 0));
    }

    #[test]
    fn past_the_most_the_tab_looked_at_longest_ago_gives_way() {
        let mut tabs = Tabs::default();
        tabs.go(Page::Monitor);
        for i in 0..MAX_TABS {
            tabs.new_tab();
            tabs.go(token(&i.to_string()));
        }
        assert_eq!(tabs.open.len(), MAX_TABS);
        assert!(tabs.find(&Page::Monitor).is_none(), "the oldest went");
        tabs.select(0);
        tabs.new_tab();
        tabs.go(token("x"));
        assert_eq!(tabs.open.len(), MAX_TABS);
        assert!(tabs.find(&token("0")).is_some(), "looked at just now");
        assert!(tabs.find(&token("1")).is_none());
        assert_eq!(tabs.page(), &token("x"));
    }
}
