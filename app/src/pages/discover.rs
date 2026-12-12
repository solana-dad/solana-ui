//! **Discover**: `getBoard` by volume, gainers or losers, over 5m, 1h, 6h
//! or 24h, the movers above a volume floor, a hundred rows.
//!
//! A row is all the board says of a token: its picture and launchpad, its
//! ticker, name and links, its age, its price and market cap, its liquidity,
//! the window's volume and trades, and how it moved over each of the four
//! windows. Every trade of the chain comes on the tape, as on Monitor, and
//! the rows take in those of their tokens after their state's slot: the
//! board is fetched again every 30 s and counts none twice. A click on a
//! column's head orders by it; the table holds its order under the pointer,
//! each row as it is now.
//!
//! The search, left of the lists, is a list of its own: the server searches
//! no names, so it looks through every board it can ask (each list over
//! each window, Monitor's three), the tokens opened lately, and a pasted
//! address's own market, any token's. What it keeps is ordered by volume.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dad_desktop_engine::api::{Answer, BoardList, Row, Window};
use dad_desktop_engine::{Engine, Query, Tape};
use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::pages::monitor::{self, copy_button, current, found, mcap, open_button, place, traded, Heard, HEARD_KEPT};
use crate::prefs::Recent;
use crate::shell::{is_pubkey, pick, Desk, Opens as _};
use crate::theme::{Pal, Palette};
use crate::ui::{self, tabular, Size, TipExt as _, Tone};
use crate::fmt;
use crate::zoom::px;

/// The most a list by volume gives.
const ROWS: u32 = 100;
const EVERY: Duration = Duration::from_secs(30);
const ROW_H: f32 = 58.;
const MAX_W: f32 = 1320.;
/// The volume floors of Gainers and Losers, in USD: the server's first.
const FLOORS: [u32; 3] = [500, 5_000, 50_000];
/// The rows' group, for what shows under the pointer.
const ROW: &str = "trend-row";

const RANK_W: f32 = 28.;
const AGE_W: f32 = 44.;
const PRICE_W: f32 = 88.;
const USD_W: f32 = 80.;
const TRADES_W: f32 = 60.;
const MOVE_W: f32 = 58.;

/// A column the table can be ordered by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Col {
    Age,
    Price,
    Mcap,
    Liquidity,
    Volume,
    Trades,
    Move(Window),
}

pub struct Discover {
    pub list: BoardList,
    pub window: Window,
    /// The volume floor of Gainers and Losers, in USD.
    pub floor: u32,
    /// The column ordered by, and whether the highest first; the board's
    /// own order when `None`.
    pub sort: Option<(Col, bool)>,
    /// Whether the pointer is over the table: it holds its order.
    pub hovered: bool,
    /// What the table last showed: shown again, in that order, while held.
    shown: Option<Shown>,
    seq: u64,
    /// The trades heard lately of the tokens on the board, oldest first.
    heard: HashMap<String, VecDeque<Heard>>,
}

impl Default for Discover {
    fn default() -> Self {
        Discover {
            list: BoardList::Top,
            window: Window::H1,
            floor: FLOORS[0],
            sort: None,
            hovered: false,
            shown: None,
            seq: 0,
            heard: HashMap::new(),
        }
    }
}

/// What the rows shown were picked and ordered by.
#[derive(Clone, PartialEq)]
struct Pick {
    list: BoardList,
    window: Window,
    floor: u32,
    sort: Option<(Col, bool)>,
    find: String,
}

struct Shown {
    pick: Pick,
    rows: Rc<Vec<Row>>,
}

/// The rows of a board, or of named markets, held.
fn rows_in(held: Option<&Answer>) -> Option<&[Row]> {
    match held {
        Some(Answer::Board(b)) => Some(&b.tokens),
        Some(Answer::Markets(rows)) => Some(rows),
        _ => None,
    }
}

/// A list by volume, gainers or losers over `window`, as the search asks
/// it: the movers above the lowest floor.
fn list_over(list: BoardList, window: Window) -> Query {
    Query::Board {
        list,
        limit: ROWS,
        window_secs: Some(window.secs()),
        min_vol_usd: (list != BoardList::Top).then_some(FLOORS[0]),
    }
}

/// A token opened lately, as its market answers, with the name it was
/// opened by when the market has none.
fn named(mut r: Row, recent: &Recent) -> Row {
    if r.name().is_none() && !recent.name.is_empty() {
        let d = r.token.get_or_insert_with(Default::default).deploy.get_or_insert_with(Default::default);
        d.name = recent.name.clone();
        d.symbol = recent.symbol.clone();
    }
    r
}

/// When the token launched, if its launch is known.
fn launched(r: &Row) -> Option<i64> {
    r.deploy().map(|d| d.time).filter(|t| *t > 0)
}

/// How a row moved over `w`: its changes', else, for the board's own
/// window, its volume's.
fn moved(r: &Row, w: Window, board: Window) -> Option<f64> {
    r.changes
        .as_ref()
        .and_then(|c| c.get(w))
        .map(|c| c.pct)
        .or_else(|| (w == board).then(|| r.volume.as_ref()?.price_change_pct).flatten())
}

/// Where the token launched (a migration is shown as a badge, not here).
fn venue_line(r: &Row) -> String {
    let launch = r.deploy().map(|d| d.platform.as_str()).filter(|p| !p.is_empty());
    let now = r
        .migration()
        .and_then(|m| m.venue.as_deref())
        .or_else(|| r.state.as_ref().and_then(|s| s.venue.as_deref()))
        .filter(|v| !v.is_empty());
    match (launch, now) {
        (Some(l), _) => place(l).to_string(),
        (None, Some(v)) => place(v).to_string(),
        (None, None) => String::new(),
    }
}

impl Discover {
    fn board(&self) -> Query {
        Query::Board {
            list: self.list,
            limit: ROWS,
            window_secs: Some(self.window.secs()),
            min_vol_usd: (self.list != BoardList::Top).then_some(self.floor),
        }
    }

    /// What the tape brought. Whether a trade of a token on the board, or
    /// in the table, came: drawn again for it.
    pub fn tick(&mut self, engine: &Engine) -> bool {
        let held = engine.query(&self.board(), EVERY).value;
        let on_board: HashSet<&str> = rows_in(held.as_deref())
            .into_iter()
            .flatten()
            .chain(self.shown.iter().flat_map(|s| s.rows.iter()))
            .map(|r| r.id.as_str())
            .collect();
        let (trades, seq) = engine.tape(&Tape::AllTrades, self.seq);
        self.seq = seq;
        let mut heard = false;
        for e in trades {
            let mint = e.mint();
            if !on_board.contains(mint.as_str()) {
                continue;
            }
            heard = true;
            let q = self.heard.entry(mint).or_default();
            if q.len() == HEARD_KEPT {
                q.pop_front();
            }
            q.push_back(Heard::of(&e));
        }
        // A list or a window let go takes its tokens' trades with it.
        self.heard.retain(|mint, _| on_board.contains(mint.as_str()));
        heard
    }

    /// The rows `shown` in the same order, each as it is now: the board's
    /// with the trades since its fetch, else as it was drawn.
    fn refreshed(&self, shown: &[Row], fetched: &[Row]) -> Vec<Row> {
        let board: HashMap<&str, &Row> = fetched.iter().map(|r| (r.id.as_str(), r)).collect();
        shown
            .iter()
            .map(|r| match board.get(r.id.as_str()) {
                Some(b) => current(&self.heard, b).into_owned(),
                None => r.clone(),
            })
            .collect()
    }
}

impl Desk {
    pub fn discover_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let t = &self.discover;
        let (list, window, floor, sort) = (t.list, t.window, t.floor, t.sort);
        let snap = self.engine.query(&t.board(), EVERY);
        let find = self.discover_find.read(cx).value().trim().to_string();
        let searching = !find.is_empty();
        let pick_now = Pick { list, window, floor, sort, find: find.clone() };
        // Searched, the rows are those found anywhere; else the board's.
        let found_rows = searching.then(|| self.discover_found(&find));
        let fetched = match &found_rows {
            Some(found) => found.as_deref(),
            None => rows_in(snap.value.as_deref()),
        };

        // Held, the rows keep their order, each as it is now; else the
        // board's, with the trades since, searched and ordered.
        let held = t
            .shown
            .as_ref()
            .filter(|s| t.hovered && s.pick == pick_now)
            .zip(fetched)
            .map(|(s, fetched)| Rc::new(t.refreshed(&s.rows, fetched)));
        let rows = match held {
            Some(rows) => Some(rows),
            None => {
                let rows = fetched.map(|fetched| Rc::new(self.discover_rows(fetched, &find)));
                self.discover.shown = rows.as_ref().map(|rows| Shown { pick: pick_now, rows: Rc::clone(rows) });
                rows
            }
        };

        let floors = (list != BoardList::Top && !searching).then(|| {
            ui::segmented(
                "trend-floor",
                FLOORS.iter().map(|f| (*f, format!("${}+", fmt::count(u64::from(*f))).into())).collect(),
                &floor,
                &p,
                pick(cx, |this, f: &u32, _, cx| {
                    this.discover.floor = *f;
                    cx.notify();
                }),
            )
            .id("trend-floor-tip")
            .tip("The least volume a mover needs in the window")
        });
        // The search is a list of its own: on while it holds words, the
        // lists off; a list picked lets the words go.
        let search = h_flex()
            .id("trend-search")
            .flex_none()
            .w(px(240.))
            .h(px(28.))
            .pl(px(10.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .border_1()
            .bg(p.wash(0.04))
            .border_color(if searching { p.hairline(0.16) } else { p.border_strong })
            .child(ui::icon("search").size(px(13.)).text_color(if searching { p.text } else { p.faint }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.discover_find).appearance(false).small()))
            .when(searching, |d| {
                let hover = p.hover;
                d.child(
                    div()
                        .id("trend-search-clear")
                        .size(px(20.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .tip("Clear")
                        .on_click(cx.listener(|this, _, window, cx| this.discover_clear(window, cx)))
                        .child(ui::icon("x").size(px(12.)).text_color(p.muted)),
                )
            });
        let controls = h_flex()
            .flex_none()
            .gap(px(8.))
            .items_center()
            .child(search)
            .child(ui::segmented(
                "trend-list",
                vec![
                    (Some(BoardList::Top), "Volume".into()),
                    (Some(BoardList::Gainers), "Gainers".into()),
                    (Some(BoardList::Losers), "Losers".into()),
                ],
                &(!searching).then_some(list),
                &p,
                pick(cx, |this, l: &Option<BoardList>, window, cx| {
                    if let Some(l) = l {
                        this.discover.list = *l;
                    }
                    this.discover_clear(window, cx);
                }),
            ))
            .children(floors)
            .child(div().flex_1())
            .child(self.discover_status(
                rows.as_ref().map(|r| r.len()),
                snap.error.as_deref().filter(|_| !searching),
                &p,
            ))
            .child(ui::segmented(
                "trend-window",
                Window::ALL.iter().map(|w| (*w, w.label().into())).collect(),
                &window,
                &p,
                pick(cx, |this, w: &Window, _, cx| {
                    this.discover.window = *w;
                    cx.notify();
                }),
            ));

        let head = h_flex()
            .flex_none()
            .h(px(34.))
            .px(px(10.))
            .gap(px(10.))
            .items_center()
            .child(div().w(px(RANK_W)).child(ui::th("#", &p)))
            .child(div().flex_1().min_w_0().child(ui::th("Token", &p)))
            .child(self.discover_head(Col::Age, "Age", AGE_W, &p, cx))
            .child(self.discover_head(Col::Price, "Price", PRICE_W, &p, cx))
            .child(self.discover_head(Col::Mcap, "Mkt cap", USD_W, &p, cx))
            .child(self.discover_head(Col::Liquidity, "Liquidity", USD_W, &p, cx))
            .child(self.discover_head(Col::Volume, &format!("Vol {}", window.label()), USD_W, &p, cx))
            .child(self.discover_head(Col::Trades, "Trades", TRADES_W, &p, cx))
            .children(Window::ALL.map(|w| self.discover_head(Col::Move(w), w.label(), MOVE_W, &p, cx)));

        let body = match rows {
            None => {
                let mut list = v_flex();
                for k in 0..10usize {
                    list = list.child(
                        h_flex()
                            .id(("trend-skeleton", k))
                            .h(px(ROW_H))
                            .px(px(10.))
                            .gap(px(12.))
                            .items_center()
                            .child(div().w(px(RANK_W)).flex_none().child(ui::skeleton(12., 10., &p)))
                            .child(ui::skeleton(40., 40., &p).rounded(px(40. * 0.26)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(8.))
                                    .child(ui::skeleton(130., 11., &p))
                                    .child(ui::skeleton(90., 9., &p)),
                            )
                            .children([PRICE_W, USD_W, USD_W, USD_W].map(|w| {
                                div().w(px(w)).flex_none().flex().justify_end().child(ui::skeleton(w * 0.6, 10., &p))
                            })),
                    );
                }
                list.into_any_element()
            }
            Some(rows) if rows.is_empty() => (if searching {
                ui::empty("search", "No match", "No token found has those words. Paste its address to find any.", &p)
                    .child(
                        ui::button_sized("trend-empty-clear", "Clear search", Tone::Outlined, Size::Sm, &p, true)
                            .mt(px(12.))
                            .on_click(cx.listener(|this, _, window, cx| this.discover_clear(window, cx))),
                    )
            } else {
                ui::empty("flame", "Nothing in this window", "Try a longer window, or a lower volume floor.", &p)
            })
            .into_any_element(),
            // Only the rows on screen are drawn.
            Some(rows) => uniform_list(
                "trend-rows",
                rows.len(),
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    let p = cx.pal();
                    range.map(|i| this.trend_row(i, &rows[i], window, &p, cx)).collect::<Vec<_>>()
                }),
            )
            .size_full()
            .into_any_element(),
        };

        div().size_full().flex().justify_center().child(
            v_flex()
                .h_full()
                .w_full()
                .max_w(px(MAX_W))
                .px(px(32.))
                .pt(px(16.))
                .gap(px(12.))
                .child(controls)
                .child(
                    v_flex()
                        .id("trend-table")
                        .flex_1()
                        .min_h_0()
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.discover.hovered = *hovered;
                            cx.notify();
                        }))
                        .child(head)
                        .child(ui::separator(&p))
                        .child(div().flex_1().min_h_0().pb(px(16.)).child(body)),
                ),
        )
    }

    /// Every token the search reaches that it keeps, each once, in no order:
    /// a pasted address's own market, the lists over the board's window,
    /// the tokens opened lately, the lists over the other windows, then
    /// Monitor's. A row known over another window drops that window's
    /// volume: its changes say the board's. `None` while nothing is held yet.
    fn discover_found(&self, find: &str) -> Option<Vec<Row>> {
        let window = self.discover.window;
        let lists = [BoardList::Top, BoardList::Gainers, BoardList::Losers];
        let recents: Vec<&Recent> = self.prefs.recents.iter().filter(|r| !r.perp).collect();
        let rows_of = |markets: Vec<String>| Query::Rows { markets, window_secs: window.secs() };

        // Each source, and whether its volume is over the board's window.
        let mut sources: Vec<(Query, bool)> = Vec::new();
        if is_pubkey(find) {
            sources.push((rows_of(vec![find.to_string()]), true));
        }
        sources.extend(lists.map(|l| (list_over(l, window), true)));
        if !recents.is_empty() {
            sources.push((rows_of(recents.iter().map(|r| r.id.clone()).collect()), true));
        }
        for w in Window::ALL.into_iter().filter(|w| *w != window) {
            sources.extend(lists.map(|l| (list_over(l, w), false)));
        }
        sources.extend([BoardList::New, BoardList::Migrating, BoardList::Migrated].map(|l| (monitor::board(l), false)));

        let held: Vec<(Arc<Answer>, bool)> = sources
            .iter()
            .filter_map(|(q, own)| Some((self.engine.query(q, EVERY).value?, *own)))
            .collect();
        if held.is_empty() {
            return None;
        }
        let lower = find.to_lowercase();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (answer, own) in &held {
            for r in rows_in(Some(answer)).into_iter().flatten() {
                if seen.contains(r.id.as_str()) {
                    continue;
                }
                let r = match recents.iter().find(|x| x.id == r.id) {
                    Some(recent) => named(r.clone(), recent),
                    None => r.clone(),
                };
                if !found(&r, find, &lower) {
                    continue;
                }
                seen.insert(r.id.clone());
                out.push(if *own { r } else { Row { volume: None, ..r } });
            }
        }
        // A pasted address found nowhere yet waits for its own market.
        if out.is_empty() && is_pubkey(find) {
            let own = self.engine.query(&sources[0].0, EVERY);
            if own.value.is_none() && own.error.is_none() {
                return None;
            }
        }
        Some(out)
    }

    /// The search let go: the board again.
    fn discover_clear(&mut self, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        self.discover_find.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    /// Enter in the search: the first row opened.
    pub fn discover_open_first(&mut self, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        if let Some(r) = self.discover.shown.as_ref().and_then(|s| s.rows.first().cloned()) {
            self.open_row(&r, false, window, cx);
        }
    }

    /// The board's rows with the trades since their fetch, those the search
    /// keeps, in the order asked: those without the figure last. Searched,
    /// by volume unless asked otherwise.
    fn discover_rows(&self, fetched: &[Row], find: &str) -> Vec<Row> {
        let t = &self.discover;
        let lower = find.to_lowercase();
        let rows = fetched
            .iter()
            .filter(|r| found(r, find, &lower))
            .map(|r| current(&t.heard, r).into_owned());
        let Some((col, desc)) = t.sort.or((!find.is_empty()).then_some((Col::Volume, true))) else {
            return rows.collect();
        };
        let mut keyed: Vec<(Option<f64>, Row)> = rows.map(|r| (self.discover_figure(&r, col), r)).collect();
        keyed.sort_by(|(a, _), (b, _)| match (a, b) {
            (Some(a), Some(b)) if desc => b.total_cmp(a),
            (Some(a), Some(b)) => a.total_cmp(b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        keyed.into_iter().map(|(_, r)| r).collect()
    }

    /// A row's figure in column `col`, as the table orders by it.
    fn discover_figure(&self, r: &Row, col: Col) -> Option<f64> {
        let window = self.discover.window;
        match col {
            Col::Age => launched(r).map(|t| (fmt::now_ms() - t) as f64),
            Col::Price => r.price_usd(),
            Col::Mcap => mcap(&self.engine, r),
            Col::Liquidity => r.state.as_ref().and_then(|s| s.liquidity_usd),
            Col::Volume => traded(r, window).0,
            Col::Trades => traded(r, window).1.map(|n| n as f64),
            Col::Move(w) => moved(r, w, window),
        }
    }

    /// A column's head: a click orders by it, the highest first, then the
    /// lowest, then the board's order again. The board's window lit.
    fn discover_head(&self, col: Col, label: &str, w: f32, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.discover.sort.filter(|(c, _)| *c == col).map(|(_, desc)| desc);
        let lit = on.is_some() || col == Col::Move(self.discover.window);
        let text = p.text;
        h_flex()
            .id(SharedString::from(format!("trend-head-{col:?}")))
            .w(px(w))
            .flex_none()
            .justify_end()
            .gap(px(2.))
            .items_center()
            .cursor_pointer()
            .text_size(px(12.))
            .whitespace_nowrap()
            .text_color(if lit { p.text } else { p.muted })
            .hover(move |s| s.text_color(text))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.discover.sort = match this.discover.sort {
                    Some((c, true)) if c == col => Some((col, false)),
                    Some((c, false)) if c == col => None,
                    _ => Some((col, true)),
                };
                cx.notify();
            }))
            .when_some(on, |d, desc| {
                d.child(ui::icon(if desc { "chevron-down" } else { "chevron-up" }).size(px(11.)).text_color(p.muted))
            })
            .child(label.to_string())
    }

    /// How many rows, and when the tape refused or the board is failing.
    fn discover_status(&self, count: Option<usize>, error: Option<&str>, p: &Palette) -> impl IntoElement {
        let state = match (self.engine.tape_refusal(&Tape::AllTrades), error) {
            (Some(why), _) => Some(
                ui::live_off("trend-live", format!("The trades do not come\n{}", fmt::first_line(&why)), p)
                    .into_any_element(),
            ),
            (None, Some(e)) => Some(
                h_flex()
                    .id("trend-live")
                    .gap(px(6.))
                    .items_center()
                    .tip(fmt::first_line(e))
                    .child(ui::dot(p.danger))
                    .child("Not answering")
                    .into_any_element(),
            ),
            (None, None) => None,
        };
        h_flex()
            .flex_none()
            .gap(px(12.))
            .items_center()
            .text_size(px(12.))
            .text_color(p.muted)
            .when_some(count, |d, n| {
                d.child(
                    div()
                        .text_color(p.faint)
                        .font_features(tabular())
                        .child(format!("{n} token{}", if n == 1 { "" } else { "s" })),
                )
            })
            .children(state)
    }

    /// A token's row. Its id is its mint: what moves in the list keeps its
    /// hover and its tooltips.
    fn trend_row(&self, i: usize, r: &Row, window: Window, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let facts = self.facts(&r.id, r.token.as_ref());
        let (name, symbol) = (facts.name, facts.symbol);
        let (title, sub) = if symbol.is_empty() {
            (name.clone(), None)
        } else {
            (symbol, Some(name.clone()))
        };
        let (vol, trades) = traded(r, window);
        let liq = r.state.as_ref().and_then(|s| s.liquidity_usd);
        let mc = mcap(&self.engine, r);
        let age = launched(r);

        // The token's own links, and the address's under the pointer.
        let mut socials = h_flex().flex_none().gap(px(1.)).my(px(-4.));
        if let Some(m) = self.links_of(r) {
            for (id, icon, url) in [("x", "brand-x", &m.twitter), ("web", "globe", &m.website), ("tg", "send", &m.telegram)] {
                if let Some(url) = url {
                    socials = socials.child(open_button(id, icon, url.clone(), url.clone(), p));
                }
            }
        }
        let address = h_flex()
            .flex_none()
            .gap(px(2.))
            .my(px(-4.))
            .opacity(0.)
            .group_hover(ROW, |s| s.opacity(1.))
            .child(copy_button(&r.id, p))
            .child(open_button(
                "find",
                "search",
                "Search the address on X",
                format!("https://x.com/search?q={}", r.id),
                p,
            ));
        let names = h_flex()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .max_w(px(140.))
                    .truncate()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child(title),
            )
            .when_some(sub, |d, s| d.child(div().min_w_0().truncate().text_size(px(12.5)).text_color(p.muted).child(s)))
            .child(address);
        let venue = venue_line(r);
        // Where it launched, or that it migrated (the launchpad is then on
        // the picture's flag); nothing spills into the next column.
        let line = h_flex()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(p.muted)
            .when(!venue.is_empty() && r.migration().is_none(), |d| d.child(div().min_w(px(24.)).max_w(px(120.)).truncate().child(venue)))
            .child(socials)
            .when(r.migration().is_some(), |d| d.child(ui::badge("Migrated", p)));

        let cell = |w: f32| div().w(px(w)).flex_none().flex().justify_end().whitespace_nowrap();
        let mut moves = h_flex().flex_none().gap(px(10.));
        for w in Window::ALL {
            let pct = moved(r, w, window);
            moves = moves.child(
                cell(MOVE_W)
                    .when(w == window, |d| d.font_weight(FontWeight::MEDIUM))
                    .child(ui::change(pct, p)),
            );
        }

        let hover = p.hover;
        let row = r.clone();
        div()
            .id(SharedString::from(r.id.clone()))
            .w_full()
            .h(px(ROW_H))
            .py(px(1.))
            .child(
                h_flex()
                    .id("row")
                    .group(ROW)
                    .size_full()
                    .px(px(10.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .font_features(tabular())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .opens(cx, move |this, behind, window, cx| this.open_row(&row, behind, window, cx))
                    .child(div().w(px(RANK_W)).flex_none().text_color(p.faint).child((i + 1).to_string()))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(12.))
                            .child(self.face_of(r, &name, p))
                            .child(v_flex().flex_1().min_w_0().gap(px(4.)).child(names).child(line)),
                    )
                    .child(
                        cell(AGE_W)
                            .text_color(if age.is_some_and(|t| fmt::now_ms() - t < 3_600_000) { p.success } else { p.muted })
                            .child(age.map_or_else(|| fmt::NONE.into(), fmt::ago)),
                    )
                    .child(cell(PRICE_W).child(r.price_usd().map_or_else(|| fmt::NONE.into(), fmt::price_usd)))
                    .child(cell(USD_W).font_weight(FontWeight::MEDIUM).child(fmt::opt_usd(mc)))
                    .child(cell(USD_W).text_color(p.muted).child(fmt::opt_usd(liq)))
                    .child(cell(USD_W).child(fmt::opt_usd(vol)))
                    .child(cell(TRADES_W).text_color(p.muted).child(trades.map_or_else(|| fmt::NONE.into(), fmt::count)))
                    .child(moves),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use dad_desktop_engine::api::{Change, Changes, Deploy, Migration, MintState, Row, Stats, TokenFacts, Window};

    use super::{moved, named, venue_line};
    use crate::prefs::Recent;

    fn row() -> Row {
        Row {
            id: "M".into(),
            token: Some(TokenFacts {
                deploy: Some(Deploy { platform: "Pumpfun".into(), ..Default::default() }),
                migration: None,
                metadata: None,
            }),
            state: Some(MintState { venue: Some("Pumpfun".into()), ..Default::default() }),
            changes: Some(Changes {
                h1: Some(Change { n: 3, pct: 12., vol_sol: 0., vol_usd: 0. }),
                ..Default::default()
            }),
            volume: Some(Stats { price_change_pct: Some(40.), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn a_move_is_the_windows_else_the_boards_volume() {
        let r = row();
        assert_eq!(moved(&r, Window::H1, Window::H6), Some(12.));
        assert_eq!(moved(&r, Window::H6, Window::H6), Some(40.), "the board's own window");
        assert_eq!(moved(&r, Window::M5, Window::H6), None);
    }

    #[test]
    fn the_venue_says_where_it_launched() {
        let mut r = row();
        assert_eq!(venue_line(&r), "Pump.fun");
        r.token.as_mut().unwrap().migration = Some(Migration {
            venue: Some("Pumpswap".into()),
            ..Default::default()
        });
        assert_eq!(venue_line(&r), "Pump.fun", "a migration is a badge, not part of the line");
        r.token = None;
        assert_eq!(venue_line(&r), "Pump.fun");
    }

    #[test]
    fn a_token_opened_lately_keeps_its_name() {
        let recent = Recent { id: "M".into(), perp: false, name: "Bonk".into(), symbol: "BONK".into() };
        let bare = named(Row { id: "M".into(), ..Default::default() }, &recent);
        assert_eq!((bare.name(), bare.symbol()), (Some("Bonk"), Some("BONK")));
        let mut own = row();
        own.token.as_mut().unwrap().deploy.as_mut().unwrap().name = "Own".into();
        assert_eq!(named(own, &recent).name(), Some("Own"), "the market's own name first");
    }
}
