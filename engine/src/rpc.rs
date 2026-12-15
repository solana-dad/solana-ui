//! The HTTP side of solana.dad (`rpc.solana.dad` with a key, `solana.dad` free): the snapshots the streams follow
//! (`getMarket`), the accounts no stream carries to a client
//! (`getMultipleAccounts`), the blockhash, the send and its status.
//!
//! Every call goes through the key's [`Plan`]: it waits its lane's turn, is
//! answered here when the plan does not sell it, and teaches the plan what
//! its answer says. A wait the server says is waited and the call asked
//! again, up to [`TRIES`] times. On the free endpoint every call also waits
//! its turn of one a second ([`Http::set_free`]); with an RPC of the
//! trader's own, the standard calls go there ([`standard`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine as _;
use dad_venue::{Account as ChainAccount, Address};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::book::{Account, MarketHub, MarketPools};
use crate::build::Blockhash;
use crate::plan::{Plan, Refusal};

/// `getMultipleAccounts` takes at most this many keys.
pub(crate) const ACCOUNTS_PER_CALL: usize = 100;
/// Waits a call takes before its refusal goes to the caller.
const TRIES: u32 = 4;

#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
    /// Shared by the clones: [`Http::set_url`] moves them all. None while
    /// there is no key.
    url: Arc<RwLock<Option<String>>>,
    /// Shared by the clones: sends skip the node's preflight simulation.
    skip_preflight: Arc<AtomicBool>,
    /// Shared by the clones: sends take the protected path.
    mev_protection: Arc<AtomicBool>,
    /// Shared by the clones: the free endpoint's one call a second, burst
    /// five, per address; every call to it waits its turn here.
    free: Arc<std::sync::Mutex<Option<Bucket>>>,
    /// Shared by the clones: the trader's own RPC, for the standard calls
    /// ([`standard`]).
    own: Arc<RwLock<Option<String>>>,
    plan: Arc<Plan>,
}

/// The free endpoint's limit: one call a second, a burst of five.
const FREE_RATE: f64 = 1.0;
/// The pools of a market held on the free endpoint: its deepest.
pub const FREE_POOLS: u32 = 16;
const FREE_BURST: f64 = 5.0;

/// A token bucket: `tokens` refill at `rate` a second up to `burst`.
struct Bucket {
    tokens: f64,
    at: std::time::Instant,
}

impl Bucket {
    fn full() -> Bucket {
        Bucket { tokens: FREE_BURST, at: std::time::Instant::now() }
    }

    /// Take one now, or how long until one is there.
    fn take(&mut self, now: std::time::Instant) -> Result<(), Duration> {
        let refill = now.saturating_duration_since(self.at).as_secs_f64() * FREE_RATE;
        self.tokens = (self.tokens + refill).min(FREE_BURST);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - self.tokens) / FREE_RATE))
        }
    }
}

/// The standard Solana methods the engine calls: those the trader's own
/// RPC answers when there is one. solana.dad's own methods (`getMarket`,
/// `getBoard`, …) always go to solana.dad.
pub fn standard(method: &str) -> bool {
    matches!(
        method,
        "getMultipleAccounts"
            | "getAccountInfo"
            | "getBalance"
            | "getTokenAccountsByOwner"
            | "getTokenSupply"
            | "getLatestBlockhash"
            | "getBlockHeight"
            | "getSignatureStatuses"
            | "sendTransaction"
            | "simulateTransaction"
    )
}

/// One POST's answer: its status, its `Retry-After`, its body.
struct Posted {
    status: u16,
    retry_after: Option<Duration>,
    body: Vec<u8>,
}

/// A market's page as the engine asks it: its `token` and `pools` sections.
#[derive(Deserialize, Debug)]
pub struct MarketPage {
    pub token: Option<TokenFacts>,
    pub pools: Option<MarketPools>,
    pub hub: Option<MarketHub>,
}

#[derive(Deserialize, Debug)]
pub struct TokenFacts {
    pub deploy: Option<Deploy>,
}

#[derive(Deserialize, Debug)]
pub struct Deploy {
    pub symbol: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    result: Option<T>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Ctx<T> {
    context: Slot,
    value: T,
}

#[derive(Deserialize)]
struct Slot {
    slot: u64,
}

#[derive(Deserialize)]
struct RawAccount {
    owner: Option<String>,
    #[serde(default)]
    lamports: u64,
    data: (String, String),
}

fn decode_account(slot: u64, raw: Option<RawAccount>) -> Result<Account, &'static str> {
    let Some(raw) = raw else { return Ok(Account::Absent { slot }) };
    if raw.data.1 != "base64" { return Err("expected base64 account data"); }
    let data = base64::engine::general_purpose::STANDARD.decode(raw.data.0)
        .map_err(|_| "invalid base64 account data")?;
    let owner = raw.owner.as_deref().and_then(|o| o.parse().ok()).ok_or("no owner")?;
    Ok(Account::Present {
        slot,
        account: ChainAccount { data: data.into(), owner, lamports: raw.lamports },
    })
}

/// The length of an account's data, without its bytes.
#[derive(Deserialize)]
struct RawSpace {
    space: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBlockhash {
    blockhash: String,
    last_valid_block_height: u64,
}

/// A transaction's status, as `getSignatureStatuses` tells it.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SigStatus {
    pub slot: u64,
    pub confirmation_status: Option<String>,
    pub err: Option<Value>,
}

/// `simulateTransaction`'s answer.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Simulation {
    pub err: Option<Value>,
    #[serde(default)]
    pub logs: Option<Vec<String>>,
    pub units_consumed: Option<u64>,
}

/// A JSON-RPC error in words: its message on the first line (what a toast
/// shows), then the lines of the chain's logs that say what failed, as a
/// send's preflight returns them.
fn error_words(e: &Value) -> String {
    let Some(message) = e.get("message").and_then(Value::as_str) else {
        return e.to_string();
    };
    let mut out = message.to_string();
    // A build's refusal says why in `data`: `detail`, else `reason`.
    let why = e.pointer("/data/detail").or_else(|| e.pointer("/data/reason")).and_then(Value::as_str);
    if let Some(why) = why {
        out = format!("{message}: {why}");
    }
    let logs = e.pointer("/data/logs").and_then(Value::as_array);
    for l in logs.into_iter().flatten().filter_map(Value::as_str) {
        let l = l.strip_prefix("Program log: ").unwrap_or(l);
        if ["rror", "failed", "insufficient", "exceed", "slippage"].iter().any(|w| l.contains(w)) {
            out.push('\n');
            out.push_str(l);
        }
    }
    if let Some(err) = e.pointer("/data/err").filter(|v| !v.is_null()) {
        out.push('\n');
        out.push_str(&err.to_string());
    }
    out
}

/// How long a connection may take to open.
const CONNECT_WITHIN: Duration = Duration::from_secs(5);
/// How long a call may take, its answer read whole: a node that stops
/// answering fails the call, which is asked again, instead of holding it
/// (and its place among the key's calls in flight) for good.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);
/// An idle HTTP/2 connection is pinged this often, and dropped when the ping
/// is not answered in [`PING_WITHIN`]: a connection that died on the way (a
/// network change, a lost NAT entry) is not reused.
const PING_EVERY: Duration = Duration::from_secs(15);
const PING_WITHIN: Duration = Duration::from_secs(10);

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .timeout(ANSWER_WITHIN)
        .http2_keep_alive_interval(PING_EVERY)
        .http2_keep_alive_timeout(PING_WITHIN)
        .http2_keep_alive_while_idle(true)
        .tcp_keepalive(PING_EVERY)
        .build()
        .unwrap_or_default()
}

impl Http {
    /// A client with a plan of its own.
    pub fn new(url: String) -> Http {
        Http::with_plan(url, Arc::default())
    }

    /// A client that learns into `plan`, and waits on it.
    pub fn with_plan(url: String, plan: Arc<Plan>) -> Http {
        Http {
            client: client(),
            url: Arc::new(RwLock::new(Some(url))),
            skip_preflight: Arc::default(),
            mev_protection: Arc::default(),
            free: Arc::default(),
            own: Arc::default(),
            plan,
        }
    }

    /// Whether the URL is solana.dad's free endpoint, whose limit every
    /// call to it then keeps.
    pub fn set_free(&self, free: bool) {
        let mut b = self.free.lock().unwrap();
        match (free, b.is_some()) {
            (true, false) => *b = Some(Bucket::full()),
            (false, true) => *b = None,
            _ => {}
        }
    }

    /// Whether calls go to solana.dad's free endpoint.
    pub fn is_free(&self) -> bool {
        self.free.lock().unwrap().is_some()
    }

    /// Whether the standard calls go to the trader's own RPC.
    pub fn has_own_rpc(&self) -> bool {
        self.own.read().unwrap().is_some()
    }

    /// The trader's own RPC, or none: the standard calls go there.
    pub fn set_own_rpc(&self, url: Option<String>) {
        *self.own.write().unwrap() = url;
    }

    /// Wait the free endpoint's turn, when it is the one asked.
    async fn free_turn(&self) {
        loop {
            let wait = match self.free.lock().unwrap().as_mut() {
                None => return,
                Some(b) => match b.take(std::time::Instant::now()) {
                    Ok(()) => return,
                    Err(w) => w,
                },
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// `method` on the trader's own RPC: no plan of ours, the node's own
    /// limits. The protected send is solana.dad's alone: left out there.
    async fn call_own<T: DeserializeOwned>(&self, url: &str, method: &str, mut params: Value) -> Result<T, String> {
        if method == "sendTransaction" {
            if let Some(cfg) = params.get_mut(1).and_then(Value::as_object_mut) {
                cfg.remove("mev_protection");
            }
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut tries = 0;
        loop {
            let resp = self
                .client
                .post(url)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("{method} (your RPC): {}", e.without_url()))?;
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.map_err(|e| format!("{method} (your RPC): HTTP {status}: {}", e.without_url()))?;
            if status == 429 && tries < TRIES {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(500 << tries)).await;
                continue;
            }
            let env: Envelope<T> = serde_json::from_slice(&bytes)
                .map_err(|e| format!("{method} (your RPC): HTTP {status}: {e}"))?;
            return match env.error {
                Some(e) => Err(format!("{method} (your RPC): {}", error_words(&e))),
                None => env.result.ok_or_else(|| format!("{method} (your RPC): no result")),
            };
        }
    }

    /// Another server or key, for every clone from the next call on; none
    /// while there is no key.
    pub fn set_url(&self, url: Option<String>) {
        *self.url.write().unwrap() = url;
    }

    /// Whether a send skips the node's preflight (its simulation of the
    /// transaction), for every clone from the next send on.
    pub fn set_skip_preflight(&self, skip: bool) {
        self.skip_preflight.store(skip, Ordering::Relaxed);
    }

    /// Whether a send goes through the data plane's protected path
    /// (`mev_protection`), for every clone from the next send on.
    pub fn set_mev_protection(&self, on: bool) {
        self.mev_protection.store(on, Ordering::Relaxed);
    }

    pub fn plan(&self) -> &Arc<Plan> {
        &self.plan
    }

    async fn post(&self, method: &str, body: &Value) -> Result<Posted, String> {
        let Some(url) = self.url.read().unwrap().clone() else {
            return Err(format!("{method}: not signed in"));
        };
        let resp = self
            .client
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| format!("{method}: {}", e.without_url()))?;
        let status = resp.status().as_u16();
        // Whole seconds, as the solana.dad server writes it.
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = resp
            .bytes()
            .await
            .map_err(|e| format!("{method}: HTTP {status}: {}", e.without_url()))?
            .to_vec();
        Ok(Posted {
            status,
            retry_after,
            body,
        })
    }

    pub(crate) async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        if standard(method) {
            let own = self.own.read().unwrap().clone();
            if let Some(url) = own {
                return self.call_own(&url, method, params).await;
            }
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut tries = 0;
        loop {
            let slot = self.plan.admit(method).await?;
            self.free_turn().await;
            // Before the URL: asked with the old key, the answer is that
            // key's and teaches the plan nothing.
            let epoch = self.plan.epoch();
            let posted = self.post(method, &body).await?;
            drop(slot);
            let ours = self.plan.epoch() == epoch;
            if posted.status == 401 {
                if ours {
                    self.plan.refused(method, 401, &Value::Null, None);
                }
                return Err(format!("{method}: HTTP 401: the key is not known"));
            }
            let env: Envelope<T> = serde_json::from_slice(&posted.body)
                .map_err(|e| format!("{method}: HTTP {}: {e}", posted.status))?;
            let Some(e) = env.error else {
                if ours {
                    self.plan.served(method);
                }
                return env.result.ok_or_else(|| format!("{method}: no result"));
            };
            let refusal = if ours {
                self.plan.refused(method, posted.status, &e, posted.retry_after)
            } else {
                Refusal::Other
            };
            match refusal {
                Refusal::Wait(wait) if tries < TRIES => {
                    tries += 1;
                    tokio::time::sleep(wait).await;
                }
                _ => return Err(format!("{method}: {}", error_words(&e))),
            }
        }
    }

    /// A market's `token` and `pools` sections: `poolsLimit` at its maximum,
    /// or on the free endpoint [`FREE_POOLS`], whose accounts one call a
    /// second reads in a few seconds.
    pub async fn market(&self, mint: &Address) -> Result<MarketPage, String> {
        let limit = if self.is_free() { FREE_POOLS } else { 128 };
        self.call(
            "getMarket",
            json!({"market": mint.to_string(), "include": ["token", "pools"], "poolsLimit": limit}),
        )
        .await
    }

    /// Bootstrap the global stream with one unfiltered snapshot. The market
    /// is only a getMarket anchor; it does not select the pool inventory.
    pub async fn hub(&self) -> Result<MarketHub, String> {
        let market = crate::WSOL.to_string();
        let page: MarketPage = match self.call(
            "getMarket", json!({"market": market, "include": ["hub"], "hubAll": true}),
        ).await {
            // Old origins deny unknown fields. Preserve their existing SOL
            // window while the additive parameter rolls out to the fleet.
            Err(e) if e.contains("unknown field `hubAll`") => {
                self.call("getMarket", json!({"market": market, "include": ["hub"]})).await?
            }
            result => result?,
        };
        page.hub.ok_or_else(|| "getMarket: no hub section".to_string())
    }

    /// The accounts at `processed`, each present or absent at the answer's
    /// slot.
    pub async fn accounts(&self, keys: &[Address]) -> Result<Vec<(Address, Account)>, String> {
        let mut out = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(ACCOUNTS_PER_CALL) {
            let names: Vec<String> = chunk.iter().map(Address::to_string).collect();
            let r: Ctx<Vec<Option<RawAccount>>> = self
                .call(
                    "getMultipleAccounts",
                    json!([names, {"encoding": "base64", "commitment": "processed"}]),
                )
                .await?;
            let slot = r.context.slot;
            for (k, a) in chunk.iter().zip(r.value) {
                let acc = decode_account(slot, a).map_err(|e| format!("{k}: {e}"))?;
                out.push((*k, acc));
            }
        }
        Ok(out)
    }

    /// The length of `key`'s data (`space`), without reading its bytes;
    /// `None` where it is not on chain.
    pub async fn account_len(&self, key: &Address) -> Result<Option<u64>, String> {
        let r: Ctx<Option<RawSpace>> = self
            .call(
                "getAccountInfo",
                json!([key.to_string(), {"encoding": "base64", "dataSlice": {"offset": 0, "length": 0}}]),
            )
            .await?;
        match r.value {
            None => Ok(None),
            Some(RawSpace { space: Some(n) }) => Ok(Some(n)),
            Some(RawSpace { space: None }) => Err("getAccountInfo: no space".into()),
        }
    }

    /// Batch every mint with its Metaplex PDA. Never follow metadata URLs.
    pub(crate) async fn mint_facts(&self, mints: &[Address]) -> std::collections::HashMap<Address, crate::meta::MintFacts> {
        let mut out = std::collections::HashMap::new();
        for chunk in mints.chunks(ACCOUNTS_PER_CALL / 2) {
            let keys: Vec<String> = chunk.iter().flat_map(|m| [m.to_string(), crate::meta::metadata_address(m).to_string()]).collect();
            let r: Result<Ctx<Vec<Option<RawAccount>>>, _> = self.call(
                "getMultipleAccounts", json!([keys, {"encoding": "base64", "commitment": "confirmed"}]),
            ).await;
            let Ok(r) = r else { continue };
            let decode = |a: &Option<RawAccount>| -> Option<(Address, Vec<u8>)> {
                let a = a.as_ref()?;
                if a.data.1 != "base64" { return None; }
                Some((a.owner.as_deref()?.parse().ok()?, base64::engine::general_purpose::STANDARD.decode(&a.data.0).ok()?))
            };
            for (m, pair) in chunk.iter().zip(r.value.as_chunks::<2>().0) {
                let Some((owner, bytes)) = decode(&pair[0]) else { continue };
                let metadata = decode(&pair[1]);
                let raw = metadata.as_ref().map(|(owner, data)| (*owner, data.as_slice()));
                if let Some(facts) = crate::meta::mint_facts(m, owner, &bytes, raw) {
                    out.insert(*m, facts);
                }
            }
        }
        out
    }

    pub async fn blockhash(&self) -> Result<Blockhash, String> {
        let r: Ctx<RawBlockhash> = self
            .call("getLatestBlockhash", json!([{"commitment": "processed"}]))
            .await?;
        let bytes: [u8; 32] = bs58::decode(&r.value.blockhash)
            .into_vec()
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or("getLatestBlockhash: the hash does not decode")?;
        Ok(Blockhash {
            hash: bytes,
            last_valid_block_height: r.value.last_valid_block_height,
            slot: r.context.slot,
        })
    }

    /// Send a signed transaction (base64). The node's own retries are off:
    /// the engine asks for the status and the blockhash bounds its life.
    pub async fn send(&self, tx_b64: &str) -> Result<String, String> {
        let mut config = json!({
            "encoding": "base64",
            "skipPreflight": self.skip_preflight.load(Ordering::Relaxed),
            "preflightCommitment": "processed"
        });
        // Only when on: left out, the send is the standard one.
        if self.mev_protection.load(Ordering::Relaxed) {
            config["mev_protection"] = json!(true);
        }
        self.call("sendTransaction", json!([tx_b64, config])).await
    }

    pub async fn status(&self, signature: &str) -> Result<Option<SigStatus>, String> {
        let r: Ctx<Vec<Option<SigStatus>>> = self
            .call("getSignatureStatuses", json!([[signature]]))
            .await?;
        Ok(r.value.into_iter().next().flatten())
    }

    /// What the chain would do with `tx_b64` now: the signature not checked,
    /// the blockhash replaced, so an unsigned build can be tried.
    pub async fn simulate(&self, tx_b64: &str) -> Result<Simulation, String> {
        let r: Ctx<Simulation> = self
            .call(
                "simulateTransaction",
                json!([tx_b64, {
                    "encoding": "base64",
                    "sigVerify": false,
                    "replaceRecentBlockhash": true,
                    "commitment": "processed"
                }]),
            )
            .await?;
        Ok(r.value)
    }

    pub async fn block_height(&self) -> Result<u64, String> {
        self.call("getBlockHeight", json!([{"commitment": "processed"}]))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key is in the address's path: a call that fails on the way says
    /// why without the address, so no message on screen shows the key.
    #[tokio::test]
    async fn a_failed_call_never_shows_the_key_in_its_address() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = Http::new("https://127.0.0.1:1/dad_s3cr3t".into());
        let e = http.call::<Value>("getSlot", json!([])).await.unwrap_err();
        assert!(e.starts_with("getSlot: ") && !e.contains("s3cr3t"), "{e}");
        http.set_own_rpc(Some("http://127.0.0.1:1/t0k3n".into()));
        let e = http.call::<Value>("getLatestBlockhash", json!([])).await.unwrap_err();
        assert!(e.contains("(your RPC)") && !e.contains("t0k3n"), "{e}");
    }

    #[test]
    fn the_free_endpoint_takes_five_at_once_then_one_a_second() {
        let mut b = Bucket::full();
        let t = std::time::Instant::now();
        for _ in 0..5 {
            assert!(b.take(t).is_ok());
        }
        let wait = b.take(t).unwrap_err();
        assert!(wait > Duration::from_millis(900) && wait <= Duration::from_secs(1), "{wait:?}");
        assert!(b.take(t + Duration::from_secs(1)).is_ok());
        assert!(b.take(t + Duration::from_secs(1)).is_err());
    }

    #[test]
    fn solana_dads_own_methods_never_go_to_the_traders_rpc() {
        for m in ["sendTransaction", "getSignatureStatuses", "getLatestBlockhash", "getMultipleAccounts", "getTokenAccountsByOwner"] {
            assert!(standard(m), "{m}");
        }
        for m in ["getMarket", "getMarkets", "getBoard", "getTrades", "getWallet", "getCandles", "buildSwap", "getQuote"] {
            assert!(!standard(m), "{m}");
        }
    }

    #[test]
    fn a_failed_preflight_says_why_on_its_first_line_and_the_logs_after() {
        let e = json!({
            "code": -32002,
            "message": "Transaction simulation failed: Error processing Instruction 2: custom program error: 0x1772",
            "data": {
                "err": {"InstructionError": [2, {"Custom": 6002}]},
                "logs": [
                    "Program DADMMjfNnY6z8H9h9RfHZ9tfarBySsj4Yb65qLyKJDAD invoke [1]",
                    "Program log: AnchorError occurred. Error Code: TooLittleOut. Error Number: 6002.",
                    "Program DADMMjfNnY6z8H9h9RfHZ9tfarBySsj4Yb65qLyKJDAD failed: custom program error: 0x1772"
                ]
            }
        });
        let words = error_words(&e);
        let lines: Vec<&str> = words.lines().collect();
        assert_eq!(lines[0], e["message"]);
        assert!(lines[1].starts_with("AnchorError occurred"));
        assert!(lines[2].ends_with("failed: custom program error: 0x1772"));
        assert_eq!(lines[3], r#"{"InstructionError":[2,{"Custom":6002}]}"#);
        assert_eq!(lines.len(), 4, "the invoke line says nothing");

        let bare = json!({"code": -32603, "message": "internal error"});
        assert_eq!(error_words(&bare), "internal error");
        assert_eq!(error_words(&json!("odd")), r#""odd""#);
    }
}
