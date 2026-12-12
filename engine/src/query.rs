//! The pages' cache, stale while it fetches again, and the tape the socket
//! delivers to them.
//!
//! A page asks for what it shows every frame ([`Queries::get`]): the answer
//! held comes back at once, and when it is older than the page's interval
//! the runtime fetches it again (failures wait twice as long each time, a
//! minute at most). An answer nobody asked for in five minutes is dropped.
//!
//! The tape works the same way: a page reads the events of a subscription
//! ([`TapeLog::read`]) and the socket holds the subscriptions read in the
//! last few seconds, no others.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::api::{Answer, BoardList, TapeEvent};
use crate::plan::RECHECK;

/// What a page reads, by the call that answers it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Query {
    /// `getBoard`: a list, its length, the window of the lists by volume,
    /// and the volume floor of `gainers` and `losers` in USD.
    Board {
        list: BoardList,
        limit: u32,
        window_secs: Option<u32>,
        min_vol_usd: Option<u32>,
    },
    /// `getMarket` of a token: `token state changes volume stats`.
    Token(String),
    /// `getMarket` of a perp: `state changes volume stats book`.
    Perp(String),
    /// `getMarket`'s `traders` of a spot market.
    Traders(String),
    /// `getMarkets` without markets: the perps that trade.
    Perps,
    /// `getMarkets` of named markets: `token state`.
    Names(Vec<String>),
    /// `getMarkets` of named tokens as a board has them: `token state
    /// changes volume`, the volume over `window_secs`.
    Rows { markets: Vec<String>, window_secs: u32 },
    /// `getTrades` of a market, a wallet, or both.
    Trades {
        market: Option<String>,
        wallet: Option<String>,
        kind: Option<&'static str>,
        limit: u32,
    },
    /// `getCandles`: the `limit` buckets before `to_ms` (now when `None`).
    Candles {
        market: String,
        tf: &'static str,
        kind: Option<&'static str>,
        to_ms: Option<i64>,
        limit: u32,
    },
    /// `getWallet` `totals perp`, a day.
    Wallet(String),
    /// Each wallet's lamports.
    Lamports(Vec<String>),
    /// A wallet's token accounts.
    Holdings(String),
    /// A mint's supply.
    Supply(String),
    /// A token's links, by its mint.
    Links(String),
    /// A token's or a perp's logo.
    Logo(crate::meta::Logo),
    /// SOL in USD.
    SolUsd,
}

/// What a page gets back.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub value: Option<Arc<Answer>>,
    pub error: Option<String>,
    /// A fetch is on its way.
    pub loading: bool,
}

struct Entry {
    value: Option<Arc<Answer>>,
    error: Option<String>,
    at: Option<Instant>,
    inflight: bool,
    fails: u32,
    read: Instant,
}

/// Forgotten when nobody read it for this long.
const FORGET: Duration = Duration::from_secs(300);
/// The longest wait after failures.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

pub struct Queries {
    entries: Mutex<HashMap<Query, Entry>>,
    tx: mpsc::UnboundedSender<Query>,
    /// One more at every answer put in or changed.
    changes: AtomicU64,
}

impl Queries {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Query>) -> Queries {
        Queries {
            entries: Mutex::default(),
            tx,
            changes: AtomicU64::new(0),
        }
    }

    /// Moves whenever an answer held changes: nothing to draw again while
    /// it stays.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// The answer held for `q`; fetched again when older than `every`.
    pub fn get(&self, q: &Query, every: Duration) -> Snapshot {
        let mut map = self.entries.lock().unwrap();
        let now = Instant::now();
        // A page asks every frame: the key is cloned only the first time.
        if !map.contains_key(q) {
            map.retain(|_, e| e.inflight || now.duration_since(e.read) < FORGET);
            map.insert(
                q.clone(),
                Entry {
                    value: None,
                    error: None,
                    at: None,
                    inflight: false,
                    fails: 0,
                    read: now,
                },
            );
        }
        let e = map.get_mut(q).expect("inserted above");
        e.read = now;
        // `every` may be "never" (`Duration::MAX`): what a stream keeps.
        let wait = if e.fails == 0 {
            every
        } else {
            every.saturating_mul(2u32.pow(e.fails.min(6))).min(MAX_BACKOFF)
        };
        let due = e.at.is_none_or(|at| now.duration_since(at) >= wait);
        if due && !e.inflight && self.tx.send(q.clone()).is_ok() {
            e.inflight = true;
        }
        Snapshot {
            value: e.value.clone(),
            error: e.error.clone(),
            loading: e.inflight,
        }
    }

    /// Fetched again at the next read.
    pub fn refresh(&self, q: &Query) {
        if let Some(e) = self.entries.lock().unwrap().get_mut(q) {
            e.at = None;
            e.fails = 0;
        }
    }

    /// What `f` picks fetched again at its next read.
    pub(crate) fn refresh_where(&self, f: impl Fn(&Query) -> bool) {
        for (q, e) in self.entries.lock().unwrap().iter_mut() {
            if f(q) {
                e.at = None;
                e.fails = 0;
            }
        }
    }

    /// Change the answers held, as a stream says them: `f` gives the new
    /// answer of a query, or `None` to leave it.
    pub(crate) fn update(&self, f: impl Fn(&Query, &Answer) -> Option<Answer>) {
        let mut changed = false;
        for (q, e) in self.entries.lock().unwrap().iter_mut() {
            if let Some(a) = e.value.as_deref().and_then(|v| f(q, v)) {
                e.value = Some(Arc::new(a));
                changed = true;
            }
        }
        if changed {
            self.changed();
        }
    }

    /// Everything held fetched again at its next read.
    pub fn refresh_all(&self) {
        for e in self.entries.lock().unwrap().values_mut() {
            e.at = None;
            e.fails = 0;
        }
    }

    /// Change the answer held, as a live event does.
    pub fn patch(&self, q: &Query, f: impl FnOnce(&mut Answer)) {
        if let Some(e) = self.entries.lock().unwrap().get_mut(q) {
            if let Some(v) = e.value.as_mut() {
                f(Arc::make_mut(v));
                self.changed();
            }
        }
    }

    /// Put an answer in before its fetch, as a click on a row does with what
    /// the row already knows.
    pub fn prime(&self, q: Query, a: Answer) {
        let mut map = self.entries.lock().unwrap();
        let e = map.entry(q).or_insert_with(|| Entry {
            value: None,
            error: None,
            at: None,
            inflight: false,
            fails: 0,
            read: Instant::now(),
        });
        if e.value.is_none() {
            e.value = Some(Arc::new(a));
            self.changed();
        }
    }

    pub(crate) fn put(&self, q: &Query, r: Result<Answer, String>) {
        let mut map = self.entries.lock().unwrap();
        let Some(e) = map.get_mut(q) else { return };
        self.changed();
        e.inflight = false;
        e.at = Some(Instant::now());
        match r {
            Ok(a) => {
                e.value = Some(Arc::new(a));
                e.error = None;
                e.fails = 0;
            }
            Err(why) => {
                e.error = Some(why);
                e.fails += 1;
            }
        }
    }
}

/// A tape subscription.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Tape {
    /// `tradeSubscribe {mints}`.
    Trades(Vec<String>),
    /// `tradeSubscribe {signers}`.
    Signers(Vec<String>),
    /// `tradeSubscribe {}`: every trade of the chain, some hundreds a
    /// second. It costs none of the plan's filter entries, and its events
    /// move no [`TapeLog::changes`]: what reads it says what changed for it.
    AllTrades,
    /// `deploySubscribe {}`.
    Deploys,
    /// `migrationSubscribe {}`.
    Migrations,
    /// `perpFillSubscribe {markets}`, by the id perp events carry.
    PerpFills(String),
    /// `signerSubscribe {signers}`: every event that names one of them as
    /// its signer (trades, deploys, migrations, funding, the perp events),
    /// each under its own `type`.
    Wallets(Vec<String>),
}

impl Tape {
    pub fn method(&self) -> &'static str {
        match self {
            Tape::Trades(_) | Tape::Signers(_) | Tape::AllTrades => "tradeSubscribe",
            Tape::Deploys => "deploySubscribe",
            Tape::Migrations => "migrationSubscribe",
            Tape::PerpFills(_) => "perpFillSubscribe",
            Tape::Wallets(_) => "signerSubscribe",
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Tape::Trades(m) => json!({"mints": m}),
            Tape::Signers(s) | Tape::Wallets(s) => json!({"signers": s}),
            Tape::AllTrades | Tape::Deploys | Tape::Migrations => json!({}),
            Tape::PerpFills(m) => json!({"markets": [m]}),
        }
    }

    /// The events kept: the chain's trades come by the hundred between two
    /// reads.
    fn keep(&self) -> usize {
        match self {
            Tape::AllTrades => KEEP_ALL_TRADES,
            _ => KEEP,
        }
    }
}

/// Events kept per subscription.
const KEEP: usize = 512;
/// Events kept of [`Tape::AllTrades`]: some seconds of the chain.
const KEEP_ALL_TRADES: usize = 4096;
/// A subscription nobody read for this long is ended.
const LINGER: Duration = Duration::from_secs(5);
/// The tape's SOL price is good for this long.
const SOL_PRICE_FRESH: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Log {
    seq: u64,
    /// One more at every event and every refusal that comes or goes.
    changes: u64,
    reading: HashMap<Tape, Instant>,
    events: HashMap<Tape, VecDeque<(u64, Arc<TapeEvent>)>>,
    sol_usd: Option<(f64, Instant)>,
    /// Subscriptions the server refused, why and when.
    refused: HashMap<Tape, (String, Instant)>,
}

pub struct TapeLog {
    log: Mutex<Log>,
    want: watch::Sender<Vec<Tape>>,
    /// One more at every event: what waits for one wakes.
    pushed: watch::Sender<u64>,
}

impl TapeLog {
    pub(crate) fn new() -> (TapeLog, watch::Receiver<Vec<Tape>>) {
        let (want, rx) = watch::channel(Vec::new());
        (
            TapeLog {
                log: Mutex::default(),
                want,
                pushed: watch::Sender::new(0),
            },
            rx,
        )
    }

    /// The events of `t` after `after` and the last one's number: pass it
    /// back next time. The first read subscribes.
    pub fn read(&self, t: &Tape, after: u64) -> (Vec<Arc<TapeEvent>>, u64) {
        let mut log = self.log.lock().unwrap();
        let fresh = log.reading.insert(t.clone(), Instant::now()).is_none();
        let seq = log.seq;
        let out = log
            .events
            .get(t)
            .map(|q| {
                q.iter()
                    .filter(|(s, _)| *s > after)
                    .map(|(_, e)| Arc::clone(e))
                    .collect()
            })
            .unwrap_or_default();
        if fresh {
            self.publish(&log);
        }
        (out, seq)
    }

    /// Keeps `t` subscribed without reading it, as a page reading it would.
    pub fn hold(&self, t: &Tape) {
        let mut log = self.log.lock().unwrap();
        if log.reading.insert(t.clone(), Instant::now()).is_none() {
            self.publish(&log);
        }
    }

    /// Changes at every event, of any subscription.
    pub fn wake(&self) -> watch::Receiver<u64> {
        self.pushed.subscribe()
    }

    /// Moves whenever an event comes or a refusal changes: nothing to draw
    /// again while it stays.
    pub fn changes(&self) -> u64 {
        self.log.lock().unwrap().changes
    }

    pub fn sol_usd(&self) -> Option<f64> {
        let log = self.log.lock().unwrap();
        log.sol_usd
            .filter(|(_, at)| at.elapsed() < SOL_PRICE_FRESH)
            .map(|(p, _)| p)
    }

    /// Why the server refused `t`, while it does: the plan's tape caps, a
    /// method its plan does not sell.
    pub fn refusal(&self, t: &Tape) -> Option<String> {
        self.log.lock().unwrap().refused.get(t).map(|(why, _)| why.clone())
    }

    pub(crate) fn refuse(&self, t: &Tape, why: String) {
        let mut log = self.log.lock().unwrap();
        log.refused.insert(t.clone(), (why, Instant::now()));
        log.changes += 1;
    }

    /// Whether `t` was refused less than `within` ago: not asked again yet.
    pub(crate) fn refused_within(&self, t: &Tape, within: Duration) -> bool {
        self.log
            .lock()
            .unwrap()
            .refused
            .get(t)
            .is_some_and(|(_, at)| at.elapsed() < within)
    }

    pub(crate) fn held(&self, t: &Tape) {
        let mut log = self.log.lock().unwrap();
        if log.refused.remove(t).is_some() {
            log.changes += 1;
        }
    }

    /// Ask every refused subscription again.
    pub(crate) fn forget_refusals(&self) {
        let mut log = self.log.lock().unwrap();
        log.refused.clear();
        log.changes += 1;
        drop(log);
        // Woken, so the socket looks at the set again.
        self.want.send_modify(|_| {});
    }

    pub(crate) fn push(&self, t: &Tape, e: TapeEvent) {
        let mut log = self.log.lock().unwrap();
        if let Some(p) = e.sol_usd {
            log.sol_usd = Some((p, Instant::now()));
        }
        log.seq += 1;
        if *t != Tape::AllTrades {
            log.changes += 1;
        }
        let seq = log.seq;
        let q = log.events.entry(t.clone()).or_default();
        if q.len() == t.keep() {
            q.pop_front();
        }
        q.push_back((seq, Arc::new(e)));
        drop(log);
        self.pushed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// End what nobody reads any more; ask again what was refused long ago.
    pub(crate) fn sweep(&self) {
        let mut log = self.log.lock().unwrap();
        let before = log.reading.len();
        log.reading.retain(|_, at| at.elapsed() < LINGER);
        if log.reading.len() != before {
            let Log { reading, events, .. } = &mut *log;
            events.retain(|t, _| reading.contains_key(t));
            self.publish(&log);
        }
        let refused = log.refused.len();
        log.refused.retain(|_, (_, at)| at.elapsed() < RECHECK);
        if log.refused.len() != refused {
            log.changes += 1;
            self.want.send_modify(|_| {});
        }
    }

    fn publish(&self, log: &Log) {
        let mut want: Vec<Tape> = log.reading.keys().cloned().collect();
        want.sort_by_key(|t| format!("{t:?}"));
        self.want.send_if_modified(|cur| {
            if *cur == want {
                return false;
            }
            *cur = want;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_changes_nothing_an_answer_or_an_event_does() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let q = Queries::new(tx);
        let every = Duration::from_secs(30);
        assert!(q.get(&Query::SolUsd, every).value.is_none());
        assert_eq!(rx.try_recv().ok(), Some(Query::SolUsd), "the first read asks");
        assert_eq!(q.changes(), 0);
        q.put(&Query::SolUsd, Ok(Answer::Price(150.0)));
        assert_eq!(q.changes(), 1);
        assert!(q.get(&Query::SolUsd, every).value.is_some());
        assert_eq!(q.changes(), 1, "a read is not a change");

        let (tape, _want) = TapeLog::new();
        let t = Tape::Deploys;
        let (_, seq) = tape.read(&t, 0);
        assert_eq!(tape.changes(), 0);
        let e = TapeEvent::parse(&json!({"type": "deploy", "signature": "X", "timestamp": 1, "data": {}})).unwrap();
        tape.push(&t, e);
        assert_eq!(tape.changes(), 1);
        assert_eq!(tape.read(&t, seq).0.len(), 1);
        assert_eq!(tape.changes(), 1);
        tape.refuse(&t, "capped".into());
        assert_eq!(tape.changes(), 2);

        let all = Tape::AllTrades;
        let (_, seq) = tape.read(&all, 0);
        let e = TapeEvent::parse(&json!({"type": "trade", "signature": "Y", "timestamp": 2, "data": {}})).unwrap();
        tape.push(&all, e);
        assert_eq!(tape.changes(), 2, "the chain's trades are the reader's to count");
        assert_eq!(tape.read(&all, seq).0.len(), 1);
    }

    #[test]
    fn a_wallets_tape_is_a_signer_subscription() {
        let t = Tape::Wallets(vec!["W".into()]);
        assert_eq!(t.method(), "signerSubscribe");
        assert_eq!(t.params(), json!({"signers": ["W"]}));
    }
}
