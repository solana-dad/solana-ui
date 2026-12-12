//! The rooms of the old app, one file each, the New tab and the Tracker.

pub mod monitor;
pub mod monitor_filter;
pub mod new_tab;
pub mod perps;
pub mod portfolio;
pub mod settings;
pub mod token;
pub mod tracker;
pub mod discover;
pub mod wallet;

use dad_desktop_engine::api::{Market, MarketId, Row, TokenFacts};
use dad_desktop_engine::{Access, Lane};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::nav::Page;
use crate::shell::Desk;
use crate::theme::Pal;
use crate::ui::{self, Tone};
use crate::zoom::px;

impl Desk {
    pub fn page_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(why) = self.locked_by(self.page().needs()) {
            return self.locked_view(why, cx).into_any_element();
        }
        match self.page().clone() {
            Page::NewTab => self.new_tab_view(window, cx).into_any_element(),
            Page::Monitor => self.monitor_view(cx).into_any_element(),
            Page::Discover => self.discover_view(cx).into_any_element(),
            Page::Perps => self.perps_view(cx).into_any_element(),
            Page::Portfolio => self.portfolio_view(cx).into_any_element(),
            Page::Tracker => self.tracker_view(cx).into_any_element(),
            Page::Token(m) => self.token_view(&m, cx).into_any_element(),
            Page::Perp(id) => self.perp_view(&id, cx).into_any_element(),
            Page::Settings => self.settings_view(window, cx).into_any_element(),
        }
    }
}

impl Desk {
    /// Why the key's plan keeps `needs` out of reach, if it does: the plan
    /// as the server's answers said it, nothing assumed.
    pub fn locked_by(&self, needs: &[Lane]) -> Option<String> {
        needs.iter().find_map(|l| self.plan.why_closed(*l))
    }

    /// A page the plan does not sell, or the key refused by solana.dad:
    /// said once, with a way to ask again, and to solana.dad when the key
    /// is the reason.
    pub fn locked_view(&self, why: String, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.pal();
        let account = matches!(self.plan.access, Access::NoKey | Access::NoPlan | Access::Suspended);
        let manage = dad_desktop_engine::connection::DASHBOARD.to_string();
        let (title, sub) = match self.plan.access {
            Access::NoKey => (
                "solana.dad does not know this key".to_string(),
                "Check it in Settings › Connection, or clear it to use solana.dad for free.".to_string(),
            ),
            Access::NoPlan => ("No active plan on this key".into(), "Renew it on solana.dad, or clear it to use solana.dad for free.".into()),
            Access::Suspended => ("Key suspended".into(), "See your account on solana.dad.".into()),
            Access::Exhausted => ("Quota used up".into(), "For this billing period.".into()),
            Access::Open | Access::Unknown => ("Not on your plan".into(), why),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(ui::empty("lock", title, sub, &p).py(px(12.)))
            .child(
                h_flex()
                    .mt(px(8.))
                    .gap(px(8.))
                    .when(account, |d| {
                        d.child(
                            ui::button("to-account", "Open solana.dad", Tone::Solid, &p, true)
                                .child(ui::icon("external-link").size(px(14.)))
                                .on_click(cx.listener(move |this, _, _, cx| this.open_link(&manage, cx))),
                        )
                    })
                    .child(
                        ui::button("recheck", "Check again", Tone::Outlined, &p, true)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.engine.recheck_plan();
                                this.plan = this.engine.plan();
                                cx.notify();
                            })),
                    ),
            )
    }
}

/// A page that scrolls in one centered column, as Settings does.
pub fn column(id: &'static str, max_w: f32, content: impl IntoElement) -> Stateful<Div> {
    div().id(id).size_full().overflow_y_scroll().child(
        div()
            .w_full()
            .max_w(px(max_w))
            .mx_auto()
            .px(px(32.))
            .pt(px(16.))
            .pb(px(48.))
            .child(content),
    )
}

/// A token's launch facts or on-chain metadata; an unknown name uses the mint.
pub struct Facts {
    pub name: String,
    pub symbol: String,
    pub supply: Option<f64>,
}

impl Desk {
    pub fn facts(&self, mint: &str, token: Option<&TokenFacts>) -> Facts {
        Facts {
            name: token.and_then(TokenFacts::name).map_or_else(|| crate::fmt::short_key(mint, 4, 4), str::to_owned),
            symbol: token.and_then(TokenFacts::symbol).unwrap_or_default().into(),
            supply: token.and_then(TokenFacts::supply),
        }
    }
}

/// What a board row already knows of its market, to show before the fetch.
pub fn market_of(r: &Row) -> Market {
    Market {
        market: r.market.clone().unwrap_or(MarketId {
            id: r.id.clone(),
            kind: "spot".into(),
            unit: "SOL".into(),
            ..MarketId::default()
        }),
        token: r.token.clone(),
        state: r.state.clone(),
        changes: r.changes.clone(),
        volume: r.volume.clone(),
        stats: None,
        book: None,
        traders: None,
    }
}
