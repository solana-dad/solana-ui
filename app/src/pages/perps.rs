//! **Perpetuals**: the catalog of `getMarkets` (a grid of tiles, one per
//! venue and symbol, led by its pool with the most volume) and a market's desk: its chart,
//! its fills (`getTrades` and `perpFillSubscribe`), its trigger book, and
//! the order panel (`perp_trade.rs`): orders `buildPerp` builds, which the
//! vault reads and signs like a swap.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dad_desktop_engine::api::{Answer, Market, Row, Trade};
use dad_desktop_engine::{Engine, Query, Tape};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use crate::nav::Page;
use crate::pages::column;
use crate::chart::{ChartInput, ChartView};
use crate::prefs::Recent;
use crate::shell::{pick, Desk, Opens as _};
use crate::theme::{Pal, Palette};
use crate::ui::{self, TipExt as _};
use crate::fmt;
use crate::zoom::{self, px};

#[derive(Default)]
pub struct Perps {
    /// The catalog's venue filter.
    pub venue: Option<String>,
    pub id: String,
    pub live: Vec<Trade>,
    seq: u64,
    /// The market's chart, in its unit, opened once the market is known.
    pub chart: Option<Entity<ChartView>>,
    remembered: bool,
    /// The catalog's order.
    pub sort: Sort,
    /// The catalog's width, as last drawn: how many tiles fit abreast.
    width: f32,
}

/// How the catalog is ordered: by name, or by how far each market moved
/// in a day.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Sort {
    #[default]
    Name,
    Movers,
}

/// A catalog tile's least width, its height, the gap between tiles, and
/// its logo.
const TILE_MIN: f32 = 260.;
const TILE_H: f32 = 72.;
const TILE_GAP: f32 = 8.;
const LOGO: f32 = 40.;

/// One tile: the pools of a venue's symbol.
struct Group {
    lead: Row,
    pools: usize,
}

fn symbol_of(r: &Row) -> String {
    r.market
        .as_ref()
        .and_then(|m| m.symbol.clone())
        .unwrap_or_else(|| fmt::short_key(&r.id, 4, 4))
}

fn venue_of(r: &Row) -> String {
    r.market.as_ref().and_then(|m| m.venue.clone()).unwrap_or_default()
}

/// The day's change in percent, if the market has one.
fn change_of(r: &Row) -> Option<f64> {
    r.changes.as_ref().and_then(|c| c.h24).map(|c| c.pct)
}

/// The pools of each venue's symbol, each led by its busiest.
fn groups(rows: &[Row]) -> Vec<Group> {
    let mut by: BTreeMap<String, Group> = BTreeMap::new();
    for r in rows {
        if r.state.as_ref().and_then(|s| s.price.or(s.price_usd)).is_none() {
            continue;
        }
        let key = format!("{}:{}", venue_of(r), symbol_of(r));
        let vol = r.volume.as_ref().map_or(0., |v| v.vol_usd);
        let g = by.entry(key).or_insert_with(|| Group { lead: r.clone(), pools: 0 });
        g.pools += 1;
        let lead_vol = g.lead.volume.as_ref().map_or(0., |v| v.vol_usd);
        let newer = r.state.as_ref().map_or(0, |s| s.updated) > g.lead.state.as_ref().map_or(0, |s| s.updated);
        if vol > lead_vol || (vol == lead_vol && newer) {
            g.lead = r.clone();
        }
    }
    by.into_values().collect()
}

/// The market id a perp's fills are heard by on the tape, once its market
/// is known.
pub fn market_id(engine: &Engine, id: &str) -> Option<String> {
    match engine.query(&Query::Perp(id.to_string()), Duration::from_secs(30)).value.as_deref() {
        Some(Answer::Market(m)) => m.market.market_id.clone(),
        _ => None,
    }
}

impl Perps {
    pub fn open(&mut self, id: String) {
        if self.id != id {
            *self = Perps {
                venue: self.venue.clone(),
                sort: self.sort,
                width: self.width,
                id,
                ..Perps::default()
            };
        }
    }

    pub fn tick(&mut self, engine: &Engine, id: &str) {
        engine.watch(&[]);
        let Some(market_id) = market_id(engine, id) else { return };
        let (events, seq) = engine.tape(&Tape::PerpFills(market_id), self.seq);
        self.seq = seq;
        for e in events {
            let t = e.perp_trade();
            if t.signature.is_empty() || self.live.iter().any(|x| x.signature == t.signature) {
                continue;
            }
            self.live.insert(0, t);
        }
        self.live.truncate(300);
    }
}

impl Desk {
    /// Feed the perp's chart: its candles and the fills heard on the tape.
    pub fn perp_chart_tick(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.perps.chart.clone() else { return };
        let engine = self.engine.clone();
        let trades = self.perps.live.clone();
        view.update(cx, |v, cx| {
            v.tick(&engine, ChartInput { scale: None, trades: &trades, mine: &[], launched_ms: None, migrated: None }, cx)
        });
    }

    /// The catalog: a tile per market, as many abreast as the page holds,
    /// each with its face, its price and its day's change; by name, or by
    /// how far it moved.
    pub fn perps_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let snap = self.engine.query(&Query::Perps, Duration::from_secs(15));
        let rows: Option<Vec<Row>> = match snap.value.as_deref() {
            Some(Answer::Markets(m)) => Some(m.clone()),
            _ => None,
        };
        let all = rows.as_deref().map(groups).unwrap_or_default();
        let mut venues: Vec<String> = all.iter().map(|g| venue_of(&g.lead)).collect();
        venues.sort();
        venues.dedup();
        let venue = self.perps.venue.clone();
        let sort = self.perps.sort;
        let mut shown: Vec<&Group> = all
            .iter()
            .filter(|g| venue.as_ref().is_none_or(|v| venue_of(&g.lead) == *v))
            .collect();
        match sort {
            Sort::Name => shown.sort_by_cached_key(|g| (symbol_of(&g.lead).to_lowercase(), venue_of(&g.lead))),
            Sort::Movers => {
                let moved = |g: &Group| change_of(&g.lead).map_or(-1., f64::abs);
                shown.sort_by(|a, b| moved(b).total_cmp(&moved(a)));
            }
        }

        let filter = (venues.len() > 1).then(|| {
            let mut items: Vec<(Option<String>, SharedString)> = vec![(None, "All".into())];
            items.extend(venues.iter().map(|v| (Some(v.clone()), fmt::capitalize(v).into())));
            ui::segmented(
                "venues",
                items,
                &venue,
                &p,
                pick(cx, |this, v: &Option<String>, _, cx| {
                    this.perps.venue = v.clone();
                    cx.notify();
                }),
            )
        });
        let order = ui::segmented(
            "perp-sort",
            vec![(Sort::Name, "A–Z".into()), (Sort::Movers, "Movers".into())],
            &sort,
            &p,
            pick(cx, |this, s: &Sort, _, cx| {
                this.perps.sort = *s;
                cx.notify();
            }),
        );
        let head = h_flex()
            .gap(px(12.))
            .items_center()
            .children(filter)
            .child(div().flex_1())
            .when(rows.is_some(), |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .font_features(ui::tabular())
                        .text_color(p.muted)
                        .child(format!("{} market{}", shown.len(), if shown.len() == 1 { "" } else { "s" })),
                )
            })
            .child(order);

        // As many tiles abreast as the page holds, three till it is measured.
        let cols = if self.perps.width > 0. {
            ((self.perps.width + TILE_GAP) / (TILE_MIN + TILE_GAP)).floor().clamp(1., 5.) as u16
        } else {
            3
        };
        let mut grid = div().grid().grid_cols(cols).gap(px(TILE_GAP));
        if rows.is_none() {
            for k in 0..9usize {
                grid = grid.child(
                    h_flex()
                        .id(("perp-skeleton", k))
                        .h(px(TILE_H))
                        .px(px(14.))
                        .gap(px(12.))
                        .items_center()
                        .rounded(px(8.))
                        .bg(p.wash(0.025))
                        .border_1()
                        .border_color(p.border)
                        .opacity(1. - k as f32 * 0.08)
                        .child(div().flex_none().size(px(LOGO)).rounded(px(10.)).bg(p.wash(0.06)))
                        .child(v_flex().flex_1().gap(px(8.)).child(ui::skeleton(84., 10., &p)).child(ui::skeleton(52., 8., &p)))
                        .child(v_flex().items_end().gap(px(8.)).child(ui::skeleton(64., 10., &p)).child(ui::skeleton(40., 14., &p))),
                );
            }
        }
        for (i, g) in shown.iter().enumerate() {
            let r = &g.lead;
            let symbol = symbol_of(r);
            let asset = r
                .market
                .as_ref()
                .and_then(|m| m.asset.clone())
                .unwrap_or_else(|| symbol.split('-').next().unwrap_or_default().to_string());
            let unit = r.market.as_ref().map(|m| m.unit.clone()).unwrap_or_default();
            let state = r.state.clone().unwrap_or_default();
            let stale = fmt::now_ms() - state.updated > 3_600_000;
            let price = state.price.or(state.price_usd).map_or_else(|| fmt::NONE.into(), |v| fmt::market_price(v, &unit));
            let pools = g.pools;
            let (id, name) = (r.id.clone(), symbol.clone());
            let (hover, edge) = (p.wash(0.05), p.border_strong);
            grid = grid.child(
                h_flex()
                    .id(("perp", i))
                    .h(px(TILE_H))
                    .min_w_0()
                    .px(px(14.))
                    .gap(px(12.))
                    .items_center()
                    .rounded(px(8.))
                    // A card: a step up on dark, white on the light canvas.
                    .bg(if p.dark { p.wash(0.025) } else { p.overlay })
                    .border_1()
                    .border_color(p.border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover).border_color(edge))
                    .opens(cx, move |this, behind, window, cx| {
                        this.remember(Recent {
                            id: id.clone(),
                            perp: true,
                            name: name.clone(),
                            symbol: String::new(),
                        });
                        this.go_to(Page::Perp(id.clone()), behind, window, cx);
                    })
                    .child(div().flex_none().child(self.perp_logo(&r.id, &asset, LOGO, &p)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(symbol))
                            .child(
                                div()
                                    .id(("perp-venue", i))
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(p.faint)
                                    .when(pools > 1, |d| d.tip(format!("The busiest of {pools} pools")))
                                    .child(fmt::capitalize(&venue_of(r))),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .items_end()
                            .gap(px(4.))
                            .font_features(ui::tabular())
                            .child(
                                div()
                                    .id(("perp-price", i))
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .when(stale, |d| {
                                        d.text_color(p.faint)
                                            .tip(format!("Last fill {} ago", fmt::ago(state.updated)))
                                    })
                                    .child(price),
                            )
                            .child(match change_of(r) {
                                Some(v) if v.abs() >= 0.005 => ui::badge_tone(fmt::pct(v), p.tone(v)),
                                Some(v) => ui::badge(fmt::pct(v), &p),
                                None => ui::badge(fmt::NONE, &p),
                            }),
                    ),
            );
        }
        let view = cx.entity();
        let probe = canvas(
            move |bounds, _, cx| {
                let w = zoom::logical(bounds.size.width);
                view.update(cx, |this, cx| {
                    if (this.perps.width - w).abs() > 0.5 {
                        this.perps.width = w;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        column(
            "perps",
            1120.,
            v_flex()
                .gap(px(14.))
                .child(head)
                .child(
                    div()
                        .relative()
                        .w_full()
                        .child(probe)
                        .when(rows.is_some() && shown.is_empty(), |d| {
                            d.child(ui::empty(
                                "chart-candlestick",
                                "No market trades now",
                                "Markets show here once a venue reports a price.",
                                &p,
                            ))
                        })
                        .child(grid),
                )
                .when_some(snap.error, |d, e| {
                    d.child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .bg(p.danger.opacity(0.08))
                            .border_1()
                            .border_color(p.danger.opacity(0.20))
                            .text_size(px(12.))
                            .text_color(p.danger)
                            .child(ui::icon("circle-alert").size(px(14.)).text_color(p.danger))
                            .child(div().min_w_0().truncate().child(format!("Markets could not be read: {}", fmt::first_line(&e)))),
                    )
                }),
        )
    }

    /// The desk: its head, the chart (kept as drawn till it changes), and
    /// the fills and the rail, each a part of its own (`section.rs`).
    pub fn perp_view(&mut self, id: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let snap = self.engine.query(&Query::Perp(id.to_string()), Duration::from_secs(30));
        // Read where the cache holds it, not copied at every draw.
        let held = snap.value.clone();
        let m: Option<&Market> = match held.as_deref() {
            Some(Answer::Market(m)) => Some(m),
            _ => None,
        };
        let Some(m) = m else {
            let failed = snap.error.is_some();
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(
                    ui::icon(if failed { "circle-alert" } else { "chart-candlestick" })
                        .size(px(20.))
                        .text_color(if failed { p.danger } else { p.faint }),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_size(px(12.))
                        .text_color(if failed { p.danger } else { p.muted })
                        .child(snap.error.map_or_else(|| "Loading the market…".to_string(), |e| fmt::first_line(&e))),
                )
                .into_any_element();
        };
        if !self.perps.remembered {
            self.perps.remembered = true;
            self.remember(Recent {
                id: id.to_string(),
                perp: true,
                name: m.market.symbol.clone().unwrap_or_default(),
                symbol: m.market.venue.clone().unwrap_or_default(),
            });
        }
        let unit = m.market.unit.clone();
        let symbol = m.market.symbol.clone().unwrap_or_else(|| fmt::short_key(id, 4, 4));
        let asset = m.market.asset.clone().unwrap_or_else(|| symbol.clone());
        let state = m.state.as_ref();
        let price = self
            .perps
            .live
            .first()
            .map(|t| t.price)
            .or(state.and_then(|s| s.price))
            .or(state.and_then(|s| s.price_usd));
        let stats = m.stats.clone().or(m.volume.clone());
        let day = m.changes.as_ref().and_then(|c| c.h24).map(|c| c.pct);
        let venue = m.market.venue.clone().map(|v| fmt::capitalize(&v));

        let head = h_flex()
            .h(px(64.))
            .flex_none()
            .px(px(20.))
            .gap(px(20.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .child(div().flex_none().child(self.perp_logo(id, &asset, 40., &p)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(16.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(symbol.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(ui::copy_key("perp-head-key", id, 4, &p))
                            .when_some(venue, |d, v| d.child(ui::badge(v, &p))),
                    ),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .gap(px(2.))
                    .child(div().text_size(px(12.)).text_color(p.muted).child("Price"))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .font_features(ui::tabular())
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .whitespace_nowrap()
                                    .child(price.map_or_else(|| fmt::NONE.into(), |v| fmt::market_price(v, &unit))),
                            )
                            .when_some(day, |d, pct| {
                                d.child(
                                    div()
                                        .id("perp-head-day")
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .tip("The price's change over 24 hours")
                                        .child(ui::change(Some(pct), &p)),
                                )
                            }),
                    ),
            )
            .child(ui::vseparator(32., &p))
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(20.))
                    .child(ui::stat("Volume", stats.as_ref().map_or_else(|| fmt::NONE.into(), |s| fmt::usd(s.vol_usd)), None, &p))
                    .child(ui::stat("Fills", stats.as_ref().map_or_else(|| fmt::NONE.into(), |s| fmt::count(s.trades)), None, &p)),
            );

        // The chart, in the market's unit.
        if self.perps.chart.is_none() {
            let (market, sym) = (id.to_string(), symbol.clone());
            self.perps.chart = Some(cx.new(|cx| ChartView::new(market, Some("perp"), sym, "5", cx)));
        }
        // Kept as drawn till it changes: the page drawn again leaves it be.
        let chart = v_flex()
            .h(relative(0.58))
            .min_h(px(300.))
            .border_b_1()
            .border_color(p.border)
            .children(self.perps.chart.clone().map(|c| c.cached(StyleRefinement::default().size_full())));

        let fills = self.section(
            "perp-fills",
            StyleRefinement::default().flex_1().min_h_0().w_full(),
            Desk::perp_fills_section,
            cx,
        );
        let rail = self.section(
            "perp-rail",
            StyleRefinement::default().w(px(ui::RAIL_W)).flex_none().h_full(),
            Desk::perp_rail_section,
            cx,
        );

        v_flex()
            .size_full()
            .child(head)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(v_flex().flex_1().min_w_0().h_full().child(chart).child(fills))
                    .child(rail),
            )
            .into_any_element()
    }

    /// What a perp's tab shows (`tabs.rs`): its symbol without `-PERP`, the
    /// asset its logo is of, its price at the fill the tape last heard, else
    /// the market's, in its unit; and in its tooltip the symbol whole and
    /// the venue.
    pub fn perp_tab_facts(&self, id: &str, live: Option<f64>) -> (String, String, Option<String>, String) {
        let held = self.engine.query(&Query::Perp(id.to_string()), Duration::from_secs(30)).value;
        let m = match held.as_deref() {
            Some(Answer::Market(m)) => Some(m),
            _ => None,
        };
        let symbol = m.and_then(|m| m.market.symbol.clone()).unwrap_or_else(|| fmt::short_key(id, 4, 4));
        let name = symbol.strip_suffix("-PERP").unwrap_or(&symbol).to_string();
        let asset = m.and_then(|m| m.market.asset.clone()).unwrap_or_else(|| name.clone());
        let state = m.and_then(|m| m.state.as_ref());
        let price = live.or(state.and_then(|s| s.price)).or(state.and_then(|s| s.price_usd));
        let unit = m.map_or("", |m| m.market.unit.as_str());
        let about = match m.and_then(|m| m.market.venue.as_deref()) {
            Some(venue) => format!("{symbol} · {}", fmt::capitalize(venue)),
            None => symbol.clone(),
        };
        (name, asset, price.map(|v| fmt::market_price(v, unit)), about)
    }

    /// The market of the perp desk on screen, as the cache holds it.
    fn perp_held(&self) -> Option<(String, Arc<Answer>)> {
        let Page::Perp(id) = self.page() else { return None };
        let held = self.engine.query(&Query::Perp(id.clone()), Duration::from_secs(30)).value?;
        matches!(*held, Answer::Market(_)).then(|| (id.clone(), held))
    }

    /// The fills under the chart, as a part of its own.
    fn perp_fills_section(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((id, held)) = self.perp_held() else { return Empty.into_any_element() };
        let Answer::Market(m) = &*held else { return Empty.into_any_element() };
        let p = cx.pal();
        let q = Query::Trades {
            market: Some(id.clone()),
            wallet: None,
            kind: Some("perp"),
            limit: 60,
        };
        let fetched: Vec<Trade> = match self.engine.query(&q, Duration::from_secs(30)).value.as_deref() {
            Some(Answer::Trades(t)) => t.trades.clone(),
            _ => Vec::new(),
        };
        let mut fills = self.perps.live.clone();
        for t in fetched {
            if !fills.iter().any(|x| x.signature == t.signature) {
                fills.push(t);
            }
        }
        fills.sort_by_key(|t| std::cmp::Reverse(t.time));
        fills.truncate(120);
        let refused = m
            .market
            .market_id
            .clone()
            .and_then(|mid| self.engine.tape_refusal(&Tape::PerpFills(mid)));
        let feed = self.perp_fills(fills, refused, &m.market.unit, &p, cx);
        div().id("fills").size_full().overflow_y_scroll().child(feed).into_any_element()
    }

    /// The order panel, the trigger book and the market's facts, as a part
    /// of its own.
    fn perp_rail_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((id, held)) = self.perp_held() else { return Empty.into_any_element() };
        let Answer::Market(m) = &*held else { return Empty.into_any_element() };
        let p = cx.pal();
        let symbol = m.market.symbol.clone().unwrap_or_else(|| fmt::short_key(&id, 4, 4));
        let asset = m.market.asset.clone().unwrap_or(symbol);
        let updated = m.state.as_ref().map_or(0, |s| s.updated);
        let book = m.book.clone();
        let (venue, held_venue) = (m.market.venue.clone().unwrap_or_default(), m.market.venue.is_some());
        let panel = self.perp_panel(&id, window, cx);
        let fact = |k: &'static str, v: AnyElement| {
            h_flex()
                .h(px(30.))
                .justify_between()
                .items_center()
                .gap(px(12.))
                .child(div().flex_none().text_color(p.muted).child(k))
                .child(div().min_w_0().flex().justify_end().text_color(p.text).child(v))
        };
        let words = |s: String| div().truncate().child(s).into_any_element();
        let rail = v_flex()
            .p(px(12.))
            .gap(px(12.))
            .when(held_venue, |d| d.child(panel))
            .children(book.map(|b| self.trigger_book(&b, &p)))
            .child(
                v_flex()
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.wash(0.015))
                    .text_size(px(12.5))
                    .child(div().pb(px(4.)).text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Market"))
                    .child(fact("Address", ui::copy_key("perp-addr", &id, 5, &p).into_any_element()))
                    .child(fact("Venue", words(fmt::capitalize(&venue))))
                    .child(fact("Asset", words(asset)))
                    .child(fact("Updated", words(format!("{} ago", fmt::ago(updated))))),
            );
        div()
            .id("perp-rail")
            .size_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(p.border)
            .child(rail)
            .into_any_element()
    }

    /// The fills, newest first; `refused`: why the server refused their tape.
    fn perp_fills(&self, fills: Vec<Trade>, refused: Option<String>, unit: &str, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let head = h_flex()
            .h(px(32.))
            .flex_none()
            .px(px(16.))
            .gap(px(10.))
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .child(div().w(px(40.)).flex_none().child(ui::th("Age", p)))
            .child(div().w(px(44.)).flex_none().child(ui::th("Side", p)))
            .child(div().w(px(44.)).flex_none().child(ui::th("Type", p)))
            .child(div().w(px(90.)).flex_none().flex().justify_end().child(ui::th("Notional", p)))
            .child(div().w(px(90.)).flex_none().flex().justify_end().child(ui::th("Price", p)))
            .child(div().flex_1().pl(px(12.)).child(ui::th("Wallet", p)))
            .children(refused.map(|why| ui::live_off("perp-live-off", why, p)));
        let mut list = v_flex().child(head);
        if fills.is_empty() {
            return list.child(ui::empty("activity", "No fills yet", "Each fill shows here as a keeper executes it.", p));
        }
        for (i, t) in fills.into_iter().enumerate() {
            let long = t.is_buy();
            let tone = if long { p.up() } else { p.down() };
            // Opening or adding grows the position; reducing, closing or a
            // liquidation shrinks it.
            let kind = match t.perp.as_ref().and_then(|l| l.action.as_deref()) {
                Some("open" | "add") => "Open",
                Some("reduce" | "close" | "liquidate") => "Close",
                _ => "-",
            };
            let url = format!("https://solscan.io/tx/{}", t.signature);
            let hover = p.hover;
            let typed = kind != "-";
            list = list.child(
                h_flex()
                    .id(("fill", i))
                    .group("fill-row")
                    .h(px(30.))
                    .px(px(16.))
                    .gap(px(10.))
                    .items_center()
                    .text_size(px(12.))
                    .font_features(ui::tabular())
                    .hover(move |s| s.bg(hover))
                    .child(div().id(("fill-age", i)).w(px(40.)).flex_none().text_color(p.faint).tip(fmt::clock(t.time)).child(fmt::ago(t.time)))
                    .child(div().w(px(44.)).flex_none().font_weight(FontWeight::MEDIUM).text_color(tone).child(if long { "Long" } else { "Short" }))
                    .child(div().w(px(44.)).flex_none().text_color(if typed { p.muted } else { p.faint }).child(if typed { kind } else { fmt::NONE }))
                    .child(div().w(px(90.)).flex_none().flex().justify_end().text_color(tone).child(fmt::usd(t.value_usd)))
                    .child(div().w(px(90.)).flex_none().flex().justify_end().text_color(p.body).child(fmt::market_price(t.price, unit)))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .pl(px(12.))
                            .gap(px(6.))
                            .items_center()
                            .child(div().flex_1().min_w_0().flex().child(self.wallet_link(("fill-wallet", i), &t.signer, p, cx)))
                            .child(
                                div()
                                    .id(("fill-tx", i))
                                    .flex_none()
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .opacity(0.)
                                    .group_hover("fill-row", |s| s.opacity(1.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .tip("Open the transaction on Solscan")
                                    .on_click(move |_, _, cx| cx.open_url(&url))
                                    .child(ui::icon("external-link").size(px(12.)).text_color(p.muted)),
                            ),
                    ),
            );
        }
        list
    }

    fn trigger_book(&self, b: &dad_desktop_engine::api::OrderBook, p: &Palette) -> impl IntoElement {
        let top = b
            .asks
            .iter()
            .chain(b.bids.iter())
            .map(|l| l.size_usd)
            .fold(0., f64::max)
            .max(1e-9);
        let level = |l: &dad_desktop_engine::api::Level, tone: Hsla| {
            div()
                .relative()
                .h(px(22.))
                .rounded(px(4.))
                .overflow_hidden()
                .font_features(ui::tabular())
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .h_full()
                        .w(relative((l.size_usd / top) as f32))
                        .bg(tone.opacity(0.10)),
                )
                .child(
                    h_flex()
                        .relative()
                        .h_full()
                        .px(px(6.))
                        .justify_between()
                        .text_size(px(12.))
                        .child(div().text_color(tone).child(fmt::price(l.price_e6 as f64 / 1e6)))
                        .child(div().text_color(p.muted).child(fmt::usd(l.size_usd))),
                )
        };
        let mut col = v_flex()
            .p(px(12.))
            .gap(px(1.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .bg(p.wash(0.015))
            .child(
                h_flex()
                    .id("book-head")
                    .pb(px(6.))
                    .justify_between()
                    .items_baseline()
                    .tip("Resting trigger orders: limit, take-profit, stop-loss")
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Trigger book"))
                    .child(div().text_size(px(11.)).text_color(p.faint).child("Price · Size")),
            );
        let mut asks: Vec<_> = b.asks.iter().take(8).collect();
        asks.reverse();
        for l in asks {
            col = col.child(level(l, p.down()));
        }
        col = col.child(ui::separator(p).my(px(4.)));
        for l in b.bids.iter().take(8) {
            col = col.child(level(l, p.up()));
        }
        if b.asks.is_empty() && b.bids.is_empty() {
            col = col.child(div().py(px(4.)).text_size(px(12.)).text_color(p.muted).child("No resting orders"));
        }
        col
    }
}
