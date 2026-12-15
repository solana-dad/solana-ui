//! The pages' data: the DAD methods (`getBoard`, `getMarket`, `getMarkets`,
//! `getTrades`, `getCandles`, `getWallet`) and the chain reads a portfolio
//! needs (`getMultipleAccounts`, `getTokenAccountsByOwner`), in the shapes of
//! solana.dad's OpenRPC document. Fields the window does not read are left out.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::rpc::Http;
use crate::wallets::{parse_token_account, TokenAccount, TOKEN_PROGRAMS};

/// The SOL-PERP market the old app read SOL/USD on, when the tape had said
/// no price for a while.
pub const SOL_USD_MARKET: &str = "7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz";

pub const TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
pub const TOKEN_2022: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Deploy {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub signer: String,
    #[serde(default)]
    pub quote_mint: String,
    /// The metadata's address: the picture, the links.
    #[serde(default)]
    pub uri: String,
    pub supply: Option<f64>,
    #[serde(default)]
    pub time: i64,
    #[serde(default)]
    pub is_cashback: bool,
    #[serde(default)]
    pub is_holder_reward: bool,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Migration {
    pub time: i64,
    #[serde(default)]
    pub platform: String,
    pub pool: Option<String>,
    pub venue: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct TokenFacts {
    pub deploy: Option<Deploy>,
    pub migration: Option<Migration>,
    #[serde(default)]
    pub metadata: Option<crate::meta::MintFacts>,
}

impl TokenFacts {
    pub fn name(&self) -> Option<&str> {
        self.deploy.as_ref().map(|d| d.name.as_str()).filter(|s| !s.is_empty())
            .or_else(|| self.metadata.as_ref()?.name.as_deref())
    }

    pub fn symbol(&self) -> Option<&str> {
        self.deploy.as_ref().map(|d| d.symbol.as_str()).filter(|s| !s.is_empty())
            .or_else(|| self.metadata.as_ref()?.symbol.as_deref())
    }

    pub fn supply(&self) -> Option<f64> {
        self.deploy.as_ref().and_then(|d| d.supply)
            .or_else(|| self.metadata.as_ref().map(|m| m.supply))
    }

    fn incomplete(&self) -> bool {
        self.name().is_none() || self.symbol().is_none() || self.supply().is_none()
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct MintState {
    pub price: Option<f64>,
    pub price_usd: Option<f64>,
    pub liquidity_usd: Option<f64>,
    /// The pool's token side, in tokens: on a Pump.fun curve, what is left
    /// to sell before it completes.
    pub base_reserves: Option<f64>,
    pub pool: Option<String>,
    pub program: Option<String>,
    pub venue: Option<String>,
    pub slot: Option<u64>,
    #[serde(default)]
    pub updated: i64,
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    #[serde(default)]
    pub n: u64,
    #[serde(default)]
    pub pct: f64,
    #[serde(default)]
    pub vol_sol: f64,
    #[serde(default)]
    pub vol_usd: f64,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Changes {
    #[serde(rename = "5m")]
    pub m5: Option<Change>,
    #[serde(rename = "1h")]
    pub h1: Option<Change>,
    #[serde(rename = "6h")]
    pub h6: Option<Change>,
    #[serde(rename = "24h")]
    pub h24: Option<Change>,
}

impl Changes {
    pub fn get(&self, w: Window) -> Option<&Change> {
        match w {
            Window::M5 => self.m5.as_ref(),
            Window::H1 => self.h1.as_ref(),
            Window::H6 => self.h6.as_ref(),
            Window::H24 => self.h24.as_ref(),
        }
    }

    pub fn get_mut(&mut self, w: Window) -> &mut Option<Change> {
        match w {
            Window::M5 => &mut self.m5,
            Window::H1 => &mut self.h1,
            Window::H6 => &mut self.h6,
            Window::H24 => &mut self.h24,
        }
    }
}

/// The windows `changes` is counted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Window {
    M5,
    H1,
    H6,
    H24,
}

impl Window {
    pub const ALL: [Window; 4] = [Window::M5, Window::H1, Window::H6, Window::H24];

    pub fn secs(self) -> u32 {
        match self {
            Window::M5 => 300,
            Window::H1 => 3_600,
            Window::H6 => 21_600,
            Window::H24 => 86_400,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Window::M5 => "5m",
            Window::H1 => "1h",
            Window::H6 => "6h",
            Window::H24 => "24h",
        }
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    #[serde(default)]
    pub trades: u64,
    #[serde(default)]
    pub vol_usd: f64,
    pub vol_sol: Option<f64>,
    pub buys: Option<u64>,
    pub sells: Option<u64>,
    pub traders: Option<u64>,
    pub snipers: Option<u64>,
    pub bundles: Option<u64>,
    pub mev: Option<u64>,
    pub price_change_pct: Option<f64>,
    #[serde(default)]
    pub window_secs: i64,
}

/// A row of a board, of `getMarkets`, or the head of `getMarket`.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct Row {
    #[serde(default, alias = "mint")]
    pub id: String,
    pub market: Option<MarketId>,
    /// The instant the list is ordered by: the deploy, the migration.
    pub time: Option<i64>,
    pub token: Option<TokenFacts>,
    pub state: Option<MintState>,
    pub changes: Option<Changes>,
    pub volume: Option<Stats>,
}

impl Row {
    pub fn deploy(&self) -> Option<&Deploy> {
        self.token.as_ref()?.deploy.as_ref()
    }

    pub fn migration(&self) -> Option<&Migration> {
        self.token.as_ref()?.migration.as_ref()
    }

    pub fn name(&self) -> Option<&str> {
        self.token.as_ref()?.name()
    }

    pub fn symbol(&self) -> Option<&str> {
        self.token.as_ref()?.symbol()
    }

    pub fn price_usd(&self) -> Option<f64> {
        self.state.as_ref()?.price_usd
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct MarketId {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub unit: String,
    pub symbol: Option<String>,
    pub venue: Option<String>,
    pub asset: Option<String>,
    pub pool: Option<String>,
    pub market_id: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Board {
    #[serde(default)]
    pub tokens: Vec<Row>,
}

/// The lists of `getBoard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoardList {
    New,
    Migrating,
    Migrated,
    Top,
    Gainers,
    Losers,
}

impl BoardList {
    pub fn wire(self) -> &'static str {
        match self {
            BoardList::New => "new",
            BoardList::Migrating => "migrating",
            BoardList::Migrated => "migrated",
            BoardList::Top => "top",
            BoardList::Gainers => "gainers",
            BoardList::Losers => "losers",
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
#[serde(rename_all = "camelCase")]
pub struct Level {
    pub price_e6: u64,
    pub size_usd: f64,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct OrderBook {
    #[serde(default)]
    pub bids: Vec<Level>,
    #[serde(default)]
    pub asks: Vec<Level>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TraderAgg {
    pub signer: String,
    #[serde(default)]
    pub trades: u64,
    #[serde(default)]
    pub buys: u64,
    #[serde(default)]
    pub sells: u64,
    #[serde(default)]
    pub vol_usd: f64,
    /// The window's trades marked to market: SOL in on sells, less SOL out
    /// on buys, plus the net tokens at the mint's last price.
    #[serde(default)]
    pub pnl_sol: f64,
    #[serde(default)]
    pub pnl_usd: f64,
}

/// `getMarket`: a token's or a perp's page.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct Market {
    #[serde(default)]
    pub market: MarketId,
    pub token: Option<TokenFacts>,
    pub state: Option<MintState>,
    pub changes: Option<Changes>,
    pub volume: Option<Stats>,
    pub stats: Option<Stats>,
    pub book: Option<OrderBook>,
    pub traders: Option<Vec<TraderAgg>>,
}

impl Market {
    pub fn deploy(&self) -> Option<&Deploy> {
        self.token.as_ref()?.deploy.as_ref()
    }
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub struct Flags {
    #[serde(default)]
    pub bundle: bool,
    #[serde(default)]
    pub mev: bool,
    #[serde(default)]
    pub pro: bool,
    #[serde(default)]
    pub sniper: bool,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct SpotLeg {
    #[serde(default)]
    pub tokens: f64,
    #[serde(default)]
    pub sol: f64,
    #[serde(default)]
    pub flags: Flags,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PerpLeg {
    pub size_e6: Option<f64>,
    pub price_e6: Option<f64>,
    /// `open` `add` `reduce` `close` `liquidate`, ...
    pub action: Option<String>,
    /// The position account the fill moved.
    pub position: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Trade {
    #[serde(default)]
    pub market: String,
    #[serde(default)]
    pub venue: String,
    #[serde(default)]
    pub signature: String,
    /// Unix milliseconds.
    #[serde(default)]
    pub time: i64,
    #[serde(default)]
    pub signer: String,
    /// `buy` | `sell` for spot, `long` | `short` for perp.
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub price: f64,
    #[serde(default)]
    pub price_usd: f64,
    #[serde(default)]
    pub value_usd: f64,
    pub spot: Option<SpotLeg>,
    pub perp: Option<PerpLeg>,
}

impl Trade {
    pub fn is_buy(&self) -> bool {
        matches!(self.side.as_str(), "buy" | "long")
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Trades {
    #[serde(default)]
    pub trades: Vec<Trade>,
    pub pagination_token: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
#[serde(rename_all = "camelCase")]
pub struct Candle {
    /// Bucket start, unix milliseconds.
    pub t: i64,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    #[serde(default)]
    pub vol_usd: f64,
    /// The bucket's SOL volume: with `vol_usd`, what SOL was worth in it.
    /// `None` on a perp.
    #[serde(default)]
    pub vol_sol: Option<f64>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Candles {
    #[serde(default)]
    pub candles: Vec<Candle>,
    #[serde(default)]
    pub tf_served: String,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct WalletTotals {
    #[serde(default)]
    pub trades: u64,
    #[serde(default)]
    pub vol_usd: f64,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PerpTotals {
    pub realized_pnl_usd: Option<f64>,
    pub vol_usd: Option<f64>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct WalletPage {
    pub totals: Option<WalletTotals>,
    pub perp: Option<PerpTotals>,
}

/// A wallet's token accounts, summed per mint.
#[derive(Debug, Clone, Default)]
pub struct Holding {
    pub mint: String,
    pub amount: f64,
    pub atoms: u64,
    pub decimals: u8,
}

/// What the cache holds for a [`crate::query::Query`].
#[derive(Debug, Clone)]
pub enum Answer {
    Board(Board),
    Market(Box<Market>),
    Markets(Vec<Row>),
    Trades(Trades),
    Candles(Candles),
    Wallet(WalletPage),
    /// Lamports per wallet, in the order asked.
    Lamports(Vec<Option<u64>>),
    Holdings(Vec<Holding>),
    /// SOL in USD.
    Price(f64),
    /// A mint's supply, in tokens.
    Supply(f64),
    Links(crate::meta::Links),
    /// A logo, a WebP; `None` when there is none.
    Logo(Option<std::sync::Arc<Vec<u8>>>),
}

#[derive(Deserialize)]
struct MarketsPage {
    #[serde(default)]
    markets: Vec<Row>,
}

#[derive(Deserialize)]
struct Ctx<T> {
    value: T,
}

#[derive(Deserialize)]
struct Lamports {
    lamports: u64,
}


impl Http {
    /// `min_vol_usd` is the volume floor of `gainers` and `losers`; the
    /// server's (500) when `None`.
    pub async fn board(
        &self,
        list: BoardList,
        limit: u32,
        window_secs: Option<u32>,
        min_vol_usd: Option<u32>,
    ) -> Result<Board, String> {
        let mut p = json!({
            "list": list.wire(),
            "limit": limit,
            "include": ["token", "state", "changes", "volume"],
        });
        if let Some(w) = window_secs {
            p["windowSecs"] = json!(w);
        }
        if let Some(v) = min_vol_usd {
            p["minVolUsd"] = json!(v);
        }
        self.call("getBoard", p).await
    }

    pub async fn page(&self, market: &str, include: &[&str], kind: Option<&str>) -> Result<Market, String> {
        let mut p = json!({"market": market, "include": include, "tradersLimit": 25});
        if let Some(k) = kind {
            p["kind"] = json!(k);
        }
        self.call("getMarket", p).await
    }

    /// The token page: preserve DAD's launch and market data. Fill gaps from
    /// the chain, including mints that have never had a DAD launch.
    pub(crate) async fn token_page(&self, mint: &str) -> Result<Market, String> {
        let mut page = self.page(mint, &["token", "state", "changes", "volume", "stats"], None).await;
        if page.as_ref().is_ok_and(|p| p.token.as_ref().is_some_and(|t| !t.incomplete())) {
            return page;
        }
        let Ok(address) = mint.parse() else { return page };
        if let Some(facts) = self.mint_facts(&[address]).await.remove(&address) {
            let mut p = page.unwrap_or_else(|_| Market {
                market: MarketId { id: mint.to_owned(), kind: "spot".into(), unit: "SOL".into(), ..MarketId::default() },
                ..Market::default()
            });
            p.token.get_or_insert_with(TokenFacts::default).metadata = Some(facts);
            page = Ok(p);
        }
        page
    }

    pub(crate) async fn name_rows(&self, mints: &[String]) -> Result<Vec<Row>, String> {
        if mints.is_empty() { return Ok(Vec::new()); }
        let mut rows = self.markets(mints, &["token", "state"], None).await?;
        let wanted: Vec<_> = mints.iter().filter(|m| {
            rows.iter().find(|r| r.id == **m).and_then(|r| r.token.as_ref()).is_none_or(TokenFacts::incomplete)
        }).filter_map(|m| m.parse().ok()).collect();
        for (mint, facts) in self.mint_facts(&wanted).await {
            let id = mint.to_string();
            if let Some(r) = rows.iter_mut().find(|r| r.id == id) {
                r.token.get_or_insert_with(TokenFacts::default).metadata = Some(facts);
            } else {
                rows.push(Row { id, token: Some(TokenFacts { metadata: Some(facts), ..TokenFacts::default() }), ..Row::default() });
            }
        }
        Ok(rows)
    }

    /// Named markets (at most 50 a call, asked in pages here), or with none
    /// the catalog of the perps that trade. `window_secs` is the window of
    /// their `volume`.
    pub async fn markets(
        &self,
        markets: &[String],
        include: &[&str],
        window_secs: Option<u32>,
    ) -> Result<Vec<Row>, String> {
        // A row of `getMarkets` names its market in `market.id`, not `mint`.
        let keyed = |mut r: Row| {
            if r.id.is_empty() {
                if let Some(m) = &r.market {
                    r.id = m.id.clone();
                }
            }
            r
        };
        if markets.is_empty() {
            let p: MarketsPage = self
                .call("getMarkets", json!({"include": ["state", "changes", "volume"]}))
                .await?;
            return Ok(p.markets.into_iter().map(keyed).collect());
        }
        let mut out = Vec::with_capacity(markets.len());
        for chunk in markets.chunks(50) {
            let mut p = json!({"markets": chunk, "include": include});
            if let Some(w) = window_secs {
                p["windowSecs"] = json!(w);
            }
            let p: MarketsPage = self.call("getMarkets", p).await?;
            out.extend(p.markets.into_iter().map(keyed));
        }
        Ok(out)
    }

    pub async fn trades(
        &self,
        market: Option<&str>,
        wallet: Option<&str>,
        kind: Option<&str>,
        limit: u32,
    ) -> Result<Trades, String> {
        let mut p = json!({"limit": limit});
        if let Some(m) = market {
            p["market"] = json!(m);
        }
        if let Some(w) = wallet {
            p["wallet"] = json!(w);
        }
        if let Some(k) = kind {
            p["kind"] = json!(k);
        }
        self.call("getTrades", p).await
    }

    /// `limit` buckets of `tf` before `to_ms` (now when `None`).
    pub async fn candles(
        &self,
        market: &str,
        tf: &str,
        limit: u32,
        kind: Option<&str>,
        to_ms: Option<i64>,
    ) -> Result<Candles, String> {
        let mut p = json!({"market": market, "tf": tf, "limit": limit});
        if let Some(k) = kind {
            p["kind"] = json!(k);
        }
        if let Some(t) = to_ms {
            p["toMs"] = json!(t);
        }
        self.call("getCandles", p).await
    }

    pub async fn wallet_page(&self, address: &str) -> Result<WalletPage, String> {
        self.call(
            "getWallet",
            json!({"address": address, "include": ["totals", "perp"], "windowSecs": 86_400}),
        )
        .await
    }

    /// Each wallet's lamports; `None` for an account that does not exist.
    pub async fn lamports(&self, wallets: &[String]) -> Result<Vec<Option<u64>>, String> {
        let mut out = Vec::with_capacity(wallets.len());
        for chunk in wallets.chunks(100) {
            let r: Ctx<Vec<Option<Lamports>>> = self
                .call(
                    "getMultipleAccounts",
                    json!([chunk, {
                        "encoding": "base64",
                        "commitment": "processed",
                        "dataSlice": {"offset": 0, "length": 0}
                    }]),
                )
                .await?;
            out.extend(r.value.into_iter().map(|a| a.map(|a| a.lamports)));
        }
        Ok(out)
    }

    /// Every token account of `owner` on both token programs, summed per
    /// mint; empty ones left out.
    pub async fn holdings(&self, owner: &str) -> Result<Vec<Holding>, String> {
        let accounts = self.token_accounts(owner).await?;
        Ok(crate::wallets::sum(accounts.iter().map(|(_, a)| a)))
    }

    /// Every token account of `owner` on both token programs, one by one:
    /// what the wallet's token stream goes on from.
    pub async fn token_accounts(&self, owner: &str) -> Result<Vec<(String, TokenAccount)>, String> {
        let mut out = Vec::new();
        for program in TOKEN_PROGRAMS {
            let r: Ctx<Vec<Value>> = self
                .call(
                    "getTokenAccountsByOwner",
                    json!([owner, {"programId": program}, {"encoding": "jsonParsed", "commitment": "confirmed"}]),
                )
                .await?;
            out.extend(r.value.iter().filter_map(parse_token_account));
        }
        Ok(out)
    }

    /// `owner`'s associated token accounts of `mints`, on both token
    /// programs, those that exist: what the free endpoint answers, which
    /// does not list an owner's accounts (`getTokenAccountsByOwner` is a
    /// heavy call there).
    pub async fn token_accounts_of(&self, owner: &str, mints: &[crate::Address]) -> Result<Vec<(String, TokenAccount)>, String> {
        let user: crate::Address = owner.parse().map_err(|_| format!("{owner}: not an address"))?;
        let mut keys: Vec<String> = Vec::new();
        for mint in mints.iter().filter(|m| **m != crate::WSOL) {
            for program in TOKEN_PROGRAMS {
                let Ok(program) = program.parse::<crate::Address>() else { continue };
                keys.extend(dad_token::pda::ata(&user, &program, mint).map(|a| a.to_string()));
            }
        }
        let mut out = Vec::new();
        for chunk in keys.chunks(100) {
            let r: Ctx<Vec<Value>> = self
                .call("getMultipleAccounts", json!([chunk, {"encoding": "jsonParsed", "commitment": "confirmed"}]))
                .await?;
            for (key, account) in chunk.iter().zip(r.value) {
                if account.is_null() {
                    continue;
                }
                out.extend(parse_token_account(&json!({"pubkey": key, "account": account})));
            }
        }
        Ok(out)
    }

    /// A mint's supply in tokens, as the chain has it now.
    pub async fn supply(&self, mint: &str) -> Result<f64, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Supply {
            amount: String,
            decimals: u8,
        }
        let r: Ctx<Supply> = self
            .call("getTokenSupply", json!([mint, {"commitment": "processed"}]))
            .await?;
        let atoms: f64 = r.value.amount.parse().map_err(|_| "getTokenSupply: amount".to_string())?;
        Ok(atoms / 10f64.powi(r.value.decimals as i32))
    }

    /// SOL in USD, off the SOL-PERP market's state.
    pub async fn sol_usd(&self) -> Result<f64, String> {
        let m = self.page(SOL_USD_MARKET, &["state"], Some("perp")).await?;
        m.state
            .and_then(|s| s.price_usd.or(s.price))
            .ok_or_else(|| "no SOL price".into())
    }
}

/// A tape notification's `result`, as the socket delivers it.
#[derive(Debug, Clone)]
pub struct TapeEvent {
    /// `trade`, `deploy`, `migration`, a perp fill's kind.
    pub kind: String,
    pub signature: String,
    /// Unix milliseconds.
    pub time: i64,
    pub data: Value,
    pub sol_usd: Option<f64>,
}

impl TapeEvent {
    pub fn parse(result: &Value) -> Option<TapeEvent> {
        let time = match result.get("timestamp") {
            Some(Value::Number(n)) => {
                let n = n.as_f64()?;
                if n > 1e12 { n as i64 } else { (n * 1000.0) as i64 }
            }
            Some(Value::String(s)) => iso_ms(s).unwrap_or_default(),
            _ => 0,
        };
        Some(TapeEvent {
            kind: result.get("type").and_then(Value::as_str).unwrap_or_default().to_string(),
            signature: result
                .get("signature")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            time,
            data: result.get("data").cloned().unwrap_or(Value::Null),
            sol_usd: result
                .get("priceInfo")
                .and_then(|p| p.get("solPrice"))
                .and_then(Value::as_f64),
        })
    }

    fn str(&self, k: &str) -> String {
        self.data.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
    }

    fn num(&self, k: &str) -> Option<f64> {
        self.data.get(k).and_then(Value::as_f64)
    }

    fn flag(&self, k: &str) -> bool {
        self.data.get(k).and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn mint(&self) -> String {
        self.str("mint")
    }

    /// The slot the event landed in.
    pub fn slot(&self) -> Option<u64> {
        self.data.get("slot").and_then(Value::as_u64)
    }

    /// A trade's pool reserves in dollars, as it left them.
    pub fn liquidity_usd(&self) -> Option<f64> {
        self.num("liquidityUsd")
    }

    /// A `tradeNotification` as a row of `getTrades`.
    pub fn trade(&self) -> Trade {
        let sol = self.num("solAmount").unwrap_or(0.0);
        let tokens = self.num("tokenAmount").unwrap_or(0.0);
        let price_usd = self.num("priceUsd").unwrap_or(0.0);
        Trade {
            market: self.mint(),
            venue: self.str("venue"),
            signature: self.signature.clone(),
            time: self.time,
            signer: self.str("signer"),
            side: self.str("type").to_ascii_lowercase(),
            price: self.num("avgPrice").unwrap_or(0.0),
            price_usd,
            value_usd: self.num("usdAmount").unwrap_or(tokens * price_usd),
            spot: Some(SpotLeg {
                tokens,
                sol,
                flags: Flags {
                    bundle: self.flag("isBundle"),
                    mev: self.flag("isMev"),
                    pro: self.flag("proTrade"),
                    sniper: self.flag("isSniper"),
                },
            }),
            perp: None,
        }
    }

    /// A perp fill as a row of `getTrades`: prices and sizes in millionths.
    pub fn perp_trade(&self) -> Trade {
        let price_e6 = self.num("price");
        let size_e6 = self.num("size");
        let price_usd = self.num("price_usd").or(price_e6.map(|p| p / 1e6)).unwrap_or(0.0);
        Trade {
            market: self.str("market_id"),
            venue: self.str("venue"),
            signature: self.signature.clone(),
            time: self.time,
            signer: self.str("signer"),
            side: self.str("side").to_ascii_lowercase(),
            price: price_e6.map_or(price_usd, |p| p / 1e6),
            price_usd,
            value_usd: size_e6.map_or(0.0, |s| s / 1e6),
            spot: None,
            perp: Some(PerpLeg {
                size_e6,
                price_e6,
                action: self.data.get("action").and_then(Value::as_str).map(str::to_string),
                position: self.data.get("position").and_then(Value::as_str).map(str::to_string),
            }),
        }
    }

    /// A `deployNotification` as a row of the `new` board.
    pub fn deploy_row(&self) -> Row {
        let price_usd = self.num("price_usd");
        Row {
            id: self.mint(),
            market: None,
            time: Some(self.time),
            token: Some(TokenFacts {
                deploy: Some(Deploy {
                    name: self.str("name"),
                    symbol: self.str("symbol"),
                    platform: self.str("platform"),
                    signer: self.str("signer"),
                    quote_mint: self.str("quote_mint"),
                    uri: self.str("uri"),
                    supply: self.num("supply"),
                    time: self.time,
                    is_cashback: self.flag("is_cashback"),
                    is_holder_reward: self.flag("is_holder_reward"),
                }),
                migration: None,
                metadata: None,
            }),
            state: Some(MintState {
                price: self.num("avg_price").or(self.num("open_price")),
                price_usd,
                liquidity_usd: self.num("liquidity_usd"),
                base_reserves: None,
                pool: self.data.get("pool").and_then(Value::as_str).map(str::to_string),
                program: self.data.get("program_id").and_then(Value::as_str).map(str::to_string),
                venue: self.data.get("venue").and_then(Value::as_str).map(str::to_string),
                slot: self.data.get("slot").and_then(Value::as_u64),
                updated: self.time,
            }),
            changes: None,
            volume: self.creator_buy(),
        }
    }

    /// The creator's buy in the creation transaction, as the deploy's first
    /// trade. In dollars off its SOL leg, its stablecoin price, or else the
    /// price the creation left.
    fn creator_buy(&self) -> Option<Stats> {
        let tokens = self.num("creator_buy_tokens").filter(|t| *t > 0.0)?;
        let price = self.num("creator_buy_price").filter(|p| *p > 0.0)?;
        let sol = self.num("creator_buy_sol").filter(|s| *s > 0.0);
        let stable = matches!(self.str("quote_kind").as_str(), "USDC" | "USDT" | "PYUSD");
        let vol_usd = match sol {
            Some(sol) => self.sol_usd.map(|px| sol * px),
            None if stable => Some(tokens * price),
            None => None,
        }
        .or_else(|| self.num("price_usd").map(|p| tokens * p));
        Some(Stats {
            trades: 1,
            vol_usd: vol_usd.unwrap_or(0.0),
            vol_sol: sol,
            buys: Some(1),
            sells: Some(0),
            traders: Some(1),
            ..Default::default()
        })
    }

    /// A `migrationNotification`: the mint and its new venue.
    pub fn migration(&self) -> (String, Migration) {
        (
            self.mint(),
            Migration {
                time: self.time,
                platform: self.str("platform"),
                pool: self.data.get("pool").and_then(Value::as_str).map(str::to_string),
                venue: self.data.get("poolDex").and_then(Value::as_str).map(str::to_string),
            },
        )
    }
}

/// `2026-10-08T23:43:51.273410234+00:00` (UTC) as unix milliseconds.
fn iso_ms(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = rest.trim_end_matches('Z');
    let time = time.split(['+', '-']).next()?;
    let mut t = time.split(':');
    let (hh, mm) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec: f64 = t.next()?.parse().ok()?;
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + hh * 3_600 + mm * 60) as f64 * 1000.0 + sec * 1000.0) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_are_unix_ms() {
        assert_eq!(iso_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(iso_ms("2026-10-08T23:43:51.273410234+00:00"), Some(1_791_503_031_273));
    }

    #[test]
    fn a_trade_event_reads_as_a_trade() {
        let v: Value = serde_json::from_str(
            r#"{"data":{"mint":"M","type":"SELL","solAmount":2.5,"tokenAmount":100.0,"priceUsd":0.5,
            "usdAmount":50.0,"signer":"S","venue":"Pumpswap","isBundle":true},
            "priceInfo":{"solPrice":110.18},"signature":"X","timestamp":1791502745878,"type":"trade"}"#,
        )
        .unwrap();
        let e = TapeEvent::parse(&v).unwrap();
        assert_eq!(e.sol_usd, Some(110.18));
        let t = e.trade();
        assert_eq!((t.side.as_str(), t.value_usd, t.time), ("sell", 50.0, 1_791_502_745_878));
        assert!(t.spot.unwrap().flags.bundle);
    }

    #[test]
    fn a_deploys_creator_buy_is_its_first_trade() {
        let deploy = |data: Value, sol_price: Option<f64>| {
            let mut v = json!({"type": "deploy", "signature": "X", "timestamp": 1, "data": data});
            if let Some(px) = sol_price {
                v["priceInfo"] = json!({"solPrice": px});
            }
            TapeEvent::parse(&v).unwrap().deploy_row().volume
        };
        let sol = deploy(
            json!({"mint": "M", "quote_kind": "SOL", "creator_buy_sol": 2.0,
                "creator_buy_tokens": 1e6, "creator_buy_price": 2e-6}),
            Some(150.0),
        )
        .unwrap();
        assert_eq!((sol.trades, sol.vol_usd, sol.vol_sol), (1, 300.0, Some(2.0)));
        let usdc = deploy(
            json!({"mint": "M", "quote_kind": "USDC", "creator_buy_tokens": 1e6, "creator_buy_price": 5e-5}),
            None,
        )
        .unwrap();
        assert_eq!(usdc.trades, 1);
        assert!((usdc.vol_usd - 50.0).abs() < 1e-9, "{}", usdc.vol_usd);
        let unrated = deploy(
            json!({"mint": "M", "quote_kind": "SOL", "creator_buy_sol": 2.0, "creator_buy_tokens": 1e6,
                "creator_buy_price": 2e-6, "price_usd": 3e-4}),
            None,
        )
        .unwrap();
        assert!((unrated.vol_usd - 300.0).abs() < 1e-9, "{}", unrated.vol_usd);
        assert!(deploy(json!({"mint": "M"}), Some(150.0)).is_none(), "no buy, no trade");
    }
}
