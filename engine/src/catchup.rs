//! **What tracked wallets did while nobody listened**: the app closed, or the
//! socket down. The live tape (`signerSubscribe`) repeats nothing, so DAD's
//! history is asked from the last instant each wallet was seen:
//!
//! - `getTrades {wallet, afterMs}`: the wallet's swaps and perp fills
//!   together (`kind` absent), or one of them; `afterMs` inclusive. At most
//!   [`MAX_PAGES`] pages of [`PAGE`] rows: DAD keeps the newest 5,000 rows
//!   of a signer, and a page token still there after them says the rest is
//!   out of reach;
//! - `getWallet {include: ["created"]}`: the wallet's launches, newest
//!   first, without a lower bound: those after `seen_ms` are kept, and a
//!   page that is all newer says there may be more.
//!
//! Both are DAD methods: the plan's waits and refusals are [`Http::call`]'s.

use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use crate::api::{TokenFacts, Trade, Trades};
use crate::rpc::Http;

/// Pages of `getTrades` asked per wallet, at most.
pub const MAX_PAGES: usize = 5;
/// Rows a page: the method's maximum.
pub const PAGE: u32 = 1000;
/// Launches asked: `getWallet`'s maximum.
pub const CREATED: u32 = 100;

/// A wallet to catch up on, from when, and on what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Since {
    pub wallet: String,
    /// Unix milliseconds: the last instant its events were heard.
    pub seen_ms: i64,
    pub spot: bool,
    pub perp: bool,
    pub deploys: bool,
}

impl Since {
    /// `getTrades`' `kind`: absent for both tapes. `None` when neither is
    /// asked.
    fn kind(&self) -> Option<Option<&'static str>> {
        match (self.spot, self.perp) {
            (true, true) => Some(None),
            (true, false) => Some(Some("spot")),
            (false, true) => Some(Some("perp")),
            (false, false) => None,
        }
    }
}

/// A launch of the wallet's, as `getWallet`'s `created` has it.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct Created {
    #[serde(default)]
    pub mint: String,
    #[serde(default)]
    pub token: TokenFacts,
}

impl Created {
    /// The launch's time, in unix milliseconds.
    pub fn time(&self) -> i64 {
        let t = self.token.deploy.as_ref().map_or(0, |d| d.time);
        if t > 0 && t < 1_000_000_000_000 {
            t * 1000
        } else {
            t
        }
    }
}

#[derive(Deserialize, Default)]
struct WalletCreated {
    #[serde(default)]
    tokens: Vec<Created>,
}

#[derive(Deserialize, Default)]
struct CreatedPage {
    created: Option<WalletCreated>,
}

/// What one wallet did since its `seen_ms`.
#[derive(Debug, Clone, Default)]
pub struct Missed {
    pub wallet: String,
    pub trades: Vec<Trade>,
    pub launches: Vec<Created>,
    /// More happened than DAD gave back.
    pub truncated: bool,
    /// Why it could not be asked, if it could not: what came before the
    /// error is kept.
    pub error: Option<String>,
}

/// A catch-up, as [`crate::Engine::catch_up`] reports it.
#[derive(Debug, Clone)]
pub enum CatchUp {
    Running,
    /// One per wallet asked, in the order asked.
    Done(Vec<Missed>),
}

impl Http {
    /// A page of a wallet's trades at or after `after_ms`.
    pub async fn wallet_trades(
        &self,
        wallet: &str,
        kind: Option<&str>,
        after_ms: i64,
        limit: u32,
        pagination_token: Option<&str>,
    ) -> Result<Trades, String> {
        let mut p = json!({"wallet": wallet, "afterMs": after_ms, "limit": limit});
        if let Some(k) = kind {
            p["kind"] = json!(k);
        }
        if let Some(t) = pagination_token {
            p["paginationToken"] = json!(t);
        }
        self.call("getTrades", p).await
    }

    /// A wallet's launches, newest first.
    pub async fn created(&self, wallet: &str, limit: u32) -> Result<Vec<Created>, String> {
        let p: CreatedPage = self
            .call("getWallet", json!({"address": wallet, "include": ["created"], "limit": limit}))
            .await?;
        Ok(p.created.unwrap_or_default().tokens)
    }
}

/// The launches at or after `seen_ms`, and whether the page may hide more:
/// it came full and none of it was older.
pub fn launches_after(tokens: Vec<Created>, seen_ms: i64, limit: usize) -> (Vec<Created>, bool) {
    let full = tokens.len() >= limit;
    let all = tokens.len();
    let fresh: Vec<Created> = tokens.into_iter().filter(|c| c.time() >= seen_ms).collect();
    let more = full && fresh.len() == all;
    (fresh, more)
}

/// Ask DAD what each wallet did, one after another, and say it once done.
pub(crate) async fn catch_up(http: Http, asks: Vec<Since>, tx: watch::Sender<CatchUp>) {
    let mut out = Vec::with_capacity(asks.len());
    for s in &asks {
        out.push(wallet(&http, s).await);
    }
    let _ = tx.send(CatchUp::Done(out));
}

async fn wallet(http: &Http, s: &Since) -> Missed {
    let mut out = Missed {
        wallet: s.wallet.clone(),
        ..Missed::default()
    };
    if let Some(kind) = s.kind() {
        let mut token: Option<String> = None;
        for page in 0..MAX_PAGES {
            match http.wallet_trades(&s.wallet, kind, s.seen_ms, PAGE, token.as_deref()).await {
                Ok(t) => {
                    out.trades.extend(t.trades.into_iter().filter(|t| t.time >= s.seen_ms));
                    token = t.pagination_token.filter(|t| !t.is_empty());
                    if token.is_none() {
                        break;
                    }
                    if page + 1 == MAX_PAGES {
                        out.truncated = true;
                    }
                }
                Err(e) => {
                    out.error = Some(e);
                    break;
                }
            }
        }
    }
    if s.deploys && out.error.is_none() {
        match http.created(&s.wallet, CREATED).await {
            Ok(tokens) => {
                let (fresh, more) = launches_after(tokens, s.seen_ms, CREATED as usize);
                out.launches = fresh;
                out.truncated |= more;
            }
            Err(e) => out.error = Some(e),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Deploy;

    fn launch(mint: &str, time: i64) -> Created {
        Created {
            mint: mint.into(),
            token: TokenFacts {
                deploy: Some(Deploy { time, ..Deploy::default() }),
                migration: None,
                metadata: None,
            },
        }
    }

    #[test]
    fn launches_are_cut_at_the_last_seen() {
        const T: i64 = 1_791_503_031_000;
        let (fresh, more) = launches_after(vec![launch("A", T + 2), launch("B", T + 1), launch("C", T)], T + 1, 100);
        assert_eq!(fresh.iter().map(|c| c.mint.as_str()).collect::<Vec<_>>(), ["A", "B"], "inclusive");
        assert!(!more);
        let (fresh, more) = launches_after(vec![launch("A", T + 2), launch("B", T + 1)], T, 2);
        assert_eq!(fresh.len(), 2);
        assert!(more, "a full page of new launches may hide more");
    }

    #[test]
    fn a_launch_in_seconds_reads_in_milliseconds() {
        assert_eq!(launch("A", 1_791_503_031).time(), 1_791_503_031_000);
        assert_eq!(launch("A", 1_791_503_031_273).time(), 1_791_503_031_273);
    }

    #[test]
    fn the_kind_follows_what_is_asked() {
        let s = |spot, perp| Since { wallet: "W".into(), seen_ms: 0, spot, perp, deploys: false };
        assert_eq!(s(true, true).kind(), Some(None));
        assert_eq!(s(true, false).kind(), Some(Some("spot")));
        assert_eq!(s(false, true).kind(), Some(Some("perp")));
        assert_eq!(s(false, false).kind(), None);
    }

    #[test]
    fn the_created_page_reads() {
        let p: CreatedPage = serde_json::from_str(
            r#"{"wallet":"W","windowSecs":86400,"resolved":["created"],"created":{"order":"launches","total":2,
            "tokens":[{"mint":"M","token":{"deploy":{"name":"N","symbol":"S","platform":"Pumpfun","signer":"W","time":5}}}]}}"#,
        )
        .unwrap();
        let tokens = p.created.unwrap().tokens;
        assert_eq!(tokens[0].mint, "M");
        assert_eq!(tokens[0].token.deploy.as_ref().unwrap().symbol, "S");
    }
}
