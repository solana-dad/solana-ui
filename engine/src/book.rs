//! **What the desktop holds of the chain**: the pools of the markets it
//! watches, the accounts their quotes and builds read, and the hub window.
//!
//! The pools follow the rules of the solana.dad server's pool map, which
//! reads the same frames: a frame
//! applies over a smaller `pos` of the same pool only, the static part
//! changes with the closure's hash (a whole closure over an incomplete one,
//! never the reverse), a pool `config` without its closure changes the
//! closure held, and the fee facts fold in `pos` order. The snapshot of
//! `getMarket`'s `pools` section merges by the same positions, so the order
//! in which a snapshot and the frames of its subscription arrive does not
//! matter: the newer wins.
//!
//! The hub window is `dad_pool_types::hub::HubState`, the reader of the solana.dad server's
//! replica applies the frames with. Its frames wait in `hub_pending` until a
//! snapshot is applied over which they follow (`seq` by `seq`).
//!
//! No I/O and no lock here: the engine holds the book behind its lock.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use base64::Engine as _;
use dad_pool_types::hub::{HubApplyError, HubFrame, HubKind, HubState};
use dad_pool_types::{
    closure_hash, Closure, FeeFacts, Kind, PoolFrame, PoolStatus, Pos, State, StreamGap, Venue,
};
use dad_swapbuild::Address;
use serde::Deserialize;

/// wSOL, USDC, USDT: a pool is never filed under one of them unless both of
/// its sides are, and `poolSubscribe` refuses them in `mints`.
pub const HUB_MINTS: [Address; 3] = [
    dad_signals::pubkeys::WSOL_MINT,
    dad_signals::pubkeys::USDC,
    dad_signals::pubkeys::USDT,
];

/// The decimals of the hub mints: SPL mints, fixed.
const HUB_DECIMALS: [u8; 3] = [9, 6, 6];

/// Slots a pool's last frame is remembered by, for a `dead` that follows it.
const RECENT_SLOTS: u64 = 150;

/// What the closure said last.
#[derive(Clone, Debug)]
pub struct Static {
    pub venue: Venue,
    pub closure: Closure,
    /// `None` for an incomplete closure: the build declines it.
    pub closure_hash: Option<String>,
    pub closure_pos: Pos,
}

/// The last state of a pool.
#[derive(Clone, Debug)]
pub struct PoolState {
    pub pos: Pos,
    /// `None` after a `status`, an `invalidate` or a `dead` slot.
    pub state: Option<State>,
    /// Complete or migrated: not quoted, not built on.
    pub closed: bool,
}

#[derive(Clone, Debug)]
pub struct Pool {
    pub venue: Venue,
    pub base_mint: Address,
    pub quote_mint: Address,
    pub stat: Option<Static>,
    pub state: Option<PoolState>,
    /// What the pool's swaps said of its fees, read in place of its account.
    pub facts: FeeFacts,
    facts_pos: Option<Pos>,
}

/// An account a quote or a build reads, as last fetched: its bytes, or its
/// absence, at a slot.
#[derive(Clone, Debug)]
pub enum Account {
    Present { slot: u64, data: Arc<[u8]> },
    Absent { slot: u64 },
}

impl Account {
    fn slot(&self) -> u64 {
        match self {
            Account::Present { slot, .. } | Account::Absent { slot } => *slot,
        }
    }
}

/// What a pool frame changed that the engine acts on.
#[derive(Debug, Default)]
pub struct Touched {
    /// Accounts the pool's quote or build reads (its venue configs, its
    /// Token-2022 mints) that the book does not hold yet.
    pub wanted: Vec<Address>,
}

#[derive(Default)]
pub struct Book {
    pools: HashMap<Address, Pool>,
    /// market → its pools (`markets_of`).
    by_market: HashMap<Address, Vec<Address>>,
    accounts: HashMap<Address, Account>,
    decimals: HashMap<Address, u8>,
    symbols: HashMap<Address, String>,
    /// slot → the pools a frame was applied for in it, for `dead`.
    recent: BTreeMap<u64, Vec<Address>>,
    head: Option<u64>,
    /// The `origin` of the pool socket's `hello`.
    pub origin: Option<String>,
    pub hub: HubState,
    /// Hub frames waiting for a snapshot to follow; `None` once one is applied
    /// on the current subscription.
    hub_pending: Option<Vec<HubFrame>>,
}

/// A key of the wire.
pub fn key(s: &str) -> Option<Address> {
    s.parse().ok()
}

/// The markets a pool is filed under: its token, or both sides when both or
/// neither are hub mints.
pub fn markets_of(base: &Address, quote: &Address) -> Vec<Address> {
    match (HUB_MINTS.contains(base), HUB_MINTS.contains(quote)) {
        (false, true) => vec![*base],
        (true, false) => vec![*quote],
        _ if base == quote => vec![*base],
        _ => vec![*base, *quote],
    }
}

impl Book {
    pub fn new() -> Self {
        let mut b = Book {
            hub_pending: Some(Vec::new()),
            ..Book::default()
        };
        for (m, d) in HUB_MINTS.iter().zip(HUB_DECIMALS) {
            b.decimals.insert(*m, d);
        }
        b.symbols.insert(HUB_MINTS[0], "SOL".into());
        b.symbols.insert(HUB_MINTS[1], "USDC".into());
        b.symbols.insert(HUB_MINTS[2], "USDT".into());
        b
    }

    pub fn head(&self) -> Option<u64> {
        self.head
    }

    pub fn pool(&self, pool: &Address) -> Option<&Pool> {
        self.pools.get(pool)
    }

    pub fn pools_len(&self) -> usize {
        self.pools.len()
    }

    /// The pools filed under `market`.
    pub fn pools_of(&self, market: &Address) -> impl Iterator<Item = (&Address, &Pool)> {
        self.by_market
            .get(market)
            .into_iter()
            .flatten()
            .filter_map(|p| self.pools.get(p).map(|e| (p, e)))
    }

    /// The mints a route of two steps may cross to or from `mint` besides
    /// wSOL, USDC and USDT: the other side of each pool filed under `mint`
    /// that is not a hub mint, those of a Pump.fun curve or a PumpSwap pool
    /// first (a coin quoted in another coin since Pump's release of 08-10),
    /// at most `cap`, in the order the book filed the pools
    /// (`PoolLatest::middles` on the server).
    pub fn middles(&self, mint: &Address, cap: usize) -> Vec<Address> {
        let (mut pump, mut rest): (Vec<Address>, Vec<Address>) = (Vec::new(), Vec::new());
        for (_, e) in self.pools_of(mint) {
            let other = if e.base_mint == *mint {
                e.quote_mint
            } else if e.quote_mint == *mint {
                e.base_mint
            } else {
                continue;
            };
            if other == *mint || HUB_MINTS.contains(&other) {
                continue;
            }
            let into = if matches!(e.venue, Venue::PumpFunBc | Venue::PumpSwap) {
                &mut pump
            } else {
                &mut rest
            };
            if !into.contains(&other) {
                into.push(other);
            }
        }
        for k in rest {
            if !pump.contains(&k) {
                pump.push(k);
            }
        }
        pump.truncate(cap);
        pump
    }

    /// DAMM v2's price and its fee accumulator must come from one account
    /// write. Do not mix the frame's newer price with an older account.
    pub(crate) fn damm_account(&self, key: &Address, frame_slot: u64) -> Option<&Account> {
        self.account(key).filter(|a| a.slot() >= frame_slot)
    }

    pub(crate) fn damm_pools(&self, markets: &[Address]) -> HashSet<Address> {
        markets.iter().flat_map(|m| self.pools_of(m))
            .filter(|(_, p)| p.venue == Venue::MeteoraDammV2 && !p.state.as_ref().is_some_and(|s| s.closed))
            .map(|(key, _)| *key).collect()
    }

    pub(crate) fn forget_account(&mut self, key: &Address) {
        self.accounts.remove(key);
    }

    pub(crate) fn seed_account(&mut self, key: Address, a: Account) {
        // A notification already delivered in the same slot takes precedence.
        if self.accounts.get(&key).is_none_or(|h| h.slot() < a.slot()) {
            self.set_account(key, a);
        }
    }

    pub fn account(&self, key: &Address) -> Option<&Account> {
        self.accounts.get(key)
    }

    pub fn decimals(&self, mint: &Address) -> Option<u8> {
        self.decimals.get(mint).copied()
    }

    pub fn symbol(&self, mint: &Address) -> Option<&str> {
        self.symbols.get(mint).map(String::as_str)
    }

    /// An account as fetched: the newer slot wins, the same slot replaces.
    pub fn set_account(&mut self, key: Address, a: Account) {
        if self.accounts.get(&key).is_none_or(|h| h.slot() <= a.slot()) {
            self.accounts.insert(key, a);
        }
    }

    /// Every account the book holds or wants, for a refresh.
    pub fn account_keys(&self) -> Vec<Address> {
        self.accounts.keys().copied().collect()
    }

    /// The frames since a state was taken are lost (the socket closed, a
    /// `gap`): no state is quoted until a frame or a snapshot gives it again.
    /// The static parts stay.
    pub fn forget_states(&mut self) {
        for p in self.pools.values_mut() {
            p.state = None;
        }
        self.recent.clear();
        self.head = None;
    }

    // -----------------------------------------------------------------
    // The pool stream
    // -----------------------------------------------------------------

    /// One pool frame.
    pub fn apply_frame(&mut self, f: &PoolFrame) -> Touched {
        let mut touched = Touched::default();
        if f.pos.packed().is_none() {
            return touched;
        }
        let Some(pool) = key(&f.pool) else {
            return touched;
        };
        // A pool `config` without its closure is the change alone: it
        // changes the static part held, and never makes an entry.
        if let (Kind::Config, None, Some(set)) = (f.kind, &f.closure, &f.set) {
            self.apply_set(f, pool, set, &mut touched.wanted);
            return touched;
        }
        let (Some(base_mint), Some(quote_mint)) = (key(&f.base_mint), key(&f.quote_mint)) else {
            return touched;
        };
        let slot = f.pos.0;
        self.head = Some(self.head.map_or(slot, |h| h.max(slot)));
        let in_slot = self.recent.entry(slot).or_default();
        if !in_slot.contains(&pool) {
            in_slot.push(pool);
        }
        if let Some(head) = self.head {
            while self
                .recent
                .first_key_value()
                .is_some_and(|(s, _)| *s + RECENT_SLOTS < head)
            {
                self.recent.pop_first();
            }
        }
        let markets = markets_of(&base_mint, &quote_mint);
        let e = self.pools.entry(pool).or_insert_with(|| Pool {
            venue: f.venue,
            base_mint,
            quote_mint,
            stat: None,
            state: None,
            facts: FeeFacts::None,
            facts_pos: None,
        });
        if e.facts_pos.is_none_or(|p| p < f.pos) {
            let after = e.facts.after(f);
            if after != e.facts {
                e.facts = after;
                e.facts_pos = Some(f.pos);
            }
        }
        // Every frame carries the closure (`closure: "always"`): what it
        // says of decimals and accounts is read when it is taken, once.
        let taken = f
            .closure
            .as_ref()
            .is_some_and(|c| take_closure(e, c, f.closure_hash.as_ref(), f.pos));
        if let Some(state) = state_of(f) {
            if e.state.as_ref().is_none_or(|s| s.pos < f.pos) {
                e.state = Some(state);
            }
        }
        if let (true, Some(s)) = (taken, &e.stat) {
            learn(&mut self.decimals, &self.accounts, &s.closure, &mut touched.wanted);
        }
        for m in markets {
            let list = self.by_market.entry(m).or_default();
            if !list.contains(&pool) {
                list.push(pool);
            }
        }
        touched
    }

    fn apply_set(
        &mut self,
        f: &PoolFrame,
        pool: Address,
        set: &BTreeMap<String, String>,
        wanted: &mut Vec<Address>,
    ) {
        let Some(e) = self.pools.get_mut(&pool) else {
            return;
        };
        let Some(s) = e
            .stat
            .as_ref()
            .filter(|s| s.venue == f.venue && s.closure_pos < f.pos)
        else {
            return;
        };
        let Some(closure) = s.closure.with_set(set) else {
            return;
        };
        let closure_hash = s
            .closure_hash
            .as_ref()
            .and_then(|_| closure_hash(f.venue, &f.pool, &closure).ok());
        let venue = s.venue;
        let s = e.stat.insert(Static {
            venue,
            closure,
            closure_hash,
            closure_pos: f.pos,
        });
        // Another config account, perhaps.
        learn(&mut self.decimals, &self.accounts, &s.closure, wanted);
    }

    /// `dead {slot}`: every pool whose last frame is in that slot is not
    /// quoted until a frame of a later slot, or a snapshot past it.
    pub fn dead(&mut self, slot: u64) {
        let Some(pools) = self.recent.get(&slot).cloned() else {
            return;
        };
        let pos = Pos(slot, (1 << 20) - 1, (1 << 12) - 1);
        for p in pools {
            if let Some(e) = self.pools.get_mut(&p) {
                if e.state.as_ref().is_some_and(|s| s.pos.0 == slot) {
                    e.state = Some(PoolState {
                        pos,
                        state: None,
                        closed: false,
                    });
                }
            }
        }
    }

    // -----------------------------------------------------------------
    // The snapshot (`getMarket`'s `pools` section)
    // -----------------------------------------------------------------

    /// One market's snapshot, merged by position. Returns what the engine
    /// fetches besides: the venue configs and Token-2022 mints the snapshot
    /// names but does not carry, and the DAMM v2 pools.
    pub fn apply_snapshot(&mut self, market: &Address, s: &MarketPools) -> Touched {
        let mut touched = Touched::default();
        for (k, a) in &s.configs {
            let (Some(k), Ok(data)) = (
                key(k),
                base64::engine::general_purpose::STANDARD.decode(&a.data),
            ) else {
                continue;
            };
            self.set_account(
                k,
                Account::Present {
                    slot: a.slot,
                    data: data.into(),
                },
            );
        }
        for (k, m) in &s.mints {
            if let Some(k) = key(k) {
                self.decimals.insert(k, m.decimals);
                if m.token_program == dad_pool_types::TOKEN_2022_PROGRAM
                    && !self.accounts.contains_key(&k)
                {
                    touched.wanted.push(k);
                }
            }
        }
        for p in &s.pools {
            let (Some(pool), Some(venue)) = (key(&p.pool), Venue::parse(&p.venue)) else {
                continue;
            };
            let (Some(base_mint), Some(quote_mint)) = (
                p.base_mint.as_deref().and_then(key),
                p.quote_mint.as_deref().and_then(key),
            ) else {
                continue;
            };
            let e = self.pools.entry(pool).or_insert_with(|| Pool {
                venue,
                base_mint,
                quote_mint,
                stat: None,
                state: None,
                facts: FeeFacts::None,
                facts_pos: None,
            });
            if let (Some(c), Some([s0, s1, s2])) = (&p.closure, p.closure_pos) {
                if let Ok(c) = serde_json::from_value::<Closure>(c.clone()) {
                    take_closure(e, &c, p.closure_hash.as_ref(), Pos(s0, s1 as u32, s2 as u16));
                }
            }
            if let Some([s0, s1, s2]) = p.pos {
                let pos = Pos(s0, s1 as u32, s2 as u16);
                if e.state.as_ref().is_none_or(|h| h.pos < pos) {
                    let state = p
                        .state
                        .as_ref()
                        .and_then(|v| serde_json::from_value::<State>(v.clone()).ok());
                    let closed = p.closed || state.as_ref().is_some_and(state_closed);
                    e.state = Some(PoolState { pos, state, closed });
                }
            }
            if let Some(s) = &e.stat {
                learn(&mut self.decimals, &self.accounts, &s.closure, &mut touched.wanted);
            }
            for m in markets_of(&base_mint, &quote_mint) {
                let list = self.by_market.entry(m).or_default();
                if !list.contains(&pool) {
                    list.push(pool);
                }
            }
        }
        // The market's own list is the snapshot's even when it has no pool.
        self.by_market.entry(*market).or_default();
        touched.wanted.sort();
        touched.wanted.dedup();
        touched
    }

    pub fn set_symbol(&mut self, mint: Address, symbol: String) {
        if !symbol.is_empty() {
            self.symbols.insert(mint, symbol);
        }
    }

    // -----------------------------------------------------------------
    // The hub
    // -----------------------------------------------------------------

    /// A new hub subscription: its frames wait for a snapshot.
    pub fn hub_relink(&mut self) {
        self.hub.relink();
        self.hub_pending = Some(Vec::new());
    }

    /// One frame of `hubSubscribe`. `Err` = the window no longer follows
    /// the server: the engine fetches a snapshot again.
    pub fn hub_frame(&mut self, f: HubFrame) -> Result<(), HubApplyError> {
        if let Some(buf) = &mut self.hub_pending {
            buf.push(f);
            return Ok(());
        }
        self.hub.apply(&f).map(|_| ()).inspect_err(|_| self.hub_relink())
    }

    /// The `hub` section's snapshot, then every frame that waited for it.
    pub fn hub_snapshot(&mut self, s: &MarketHub) -> Result<(), HubApplyError> {
        let frame = s.frame().ok_or(HubApplyError::NoPools)?;
        self.hub.apply(&frame)?;
        let waiting = self.hub_pending.take().unwrap_or_default();
        for f in waiting {
            if f.generation == frame.generation && f.seq <= frame.seq {
                continue;
            }
            if let Err(e) = self.hub.apply(&f) {
                self.hub_relink();
                return Err(e);
            }
        }
        Ok(())
    }

    /// The window follows the server: a snapshot on this subscription and no
    /// gap open.
    pub fn hub_live(&self) -> bool {
        self.hub.ready() && self.hub.live() && self.hub.gap().is_none()
    }
}

/// The decimals a closure writes beside its mints, and the accounts its
/// quote and build read that the book does not hold.
fn learn(
    decimals: &mut HashMap<Address, u8>,
    accounts: &HashMap<Address, Account>,
    c: &Closure,
    wanted: &mut Vec<Address>,
) {
    if let Ok(serde_json::Value::Object(m)) = serde_json::to_value(c) {
        for (mint, dec) in MINT_DECIMALS {
            if let (Some(mint), Some(d)) = (
                m.get(mint).and_then(|v| v.as_str()).and_then(key),
                m.get(dec).and_then(serde_json::Value::as_u64),
            ) {
                decimals.entry(mint).or_insert(d as u8);
            }
        }
    }
    let mut want = |k: Option<Address>| {
        if let Some(k) = k.filter(|k| !accounts.contains_key(k) && !wanted.contains(k)) {
            wanted.push(k);
        }
    };
    for (_, k) in c.config_keys() {
        want(key(k));
    }
    for (mint, program) in closure_mints(c) {
        if program == dad_pool_types::TOKEN_2022_PROGRAM {
            want(key(mint));
        }
    }
}

/// A closure over the one held: a whole closure over an incomplete one, a
/// new hash over the old one; never an incomplete closure over a whole one.
/// Whether it was taken.
fn take_closure(e: &mut Pool, c: &Closure, hash: Option<&String>, pos: Pos) -> bool {
    let whole = c.missing().is_empty();
    let replace = match &e.stat {
        None => true,
        Some(s) => {
            pos > s.closure_pos
                && (s.closure_hash.is_none() || whole)
                && (s.closure_hash.as_ref() != hash || s.closure_hash.is_none() && whole)
        }
    };
    if replace {
        e.stat = Some(Static {
            venue: e.venue,
            closure: c.clone(),
            closure_hash: if whole { hash.cloned() } else { None },
            closure_pos: pos,
        });
    }
    replace
}

/// The state a frame leaves, as the pool map keeps it: a swap, a liquidity
/// change or a create with its state; a complete or migrated status closes
/// the pool; any other status, an invalidate or a stateful kind without a
/// state leaves it unquotable. `None` for the kinds that say nothing of it.
fn state_of(f: &PoolFrame) -> Option<PoolState> {
    let unquotable = || PoolState {
        pos: f.pos,
        state: None,
        closed: false,
    };
    Some(match f.kind {
        Kind::Swap | Kind::Liquidity | Kind::Create => match &f.state {
            Some(s) => PoolState {
                pos: f.pos,
                state: Some(s.clone()),
                closed: state_closed(s),
            },
            None => unquotable(),
        },
        Kind::Status => match f.status {
            Some(PoolStatus::Complete | PoolStatus::Migrated) => PoolState {
                pos: f.pos,
                state: None,
                closed: true,
            },
            _ => unquotable(),
        },
        Kind::Invalidate => unquotable(),
        Kind::Config | Kind::Gap | Kind::Dead | Kind::Lag | Kind::Hello => return None,
    })
}

fn state_closed(s: &State) -> bool {
    matches!(s, State::PumpFunBc(c) if c.complete)
}

/// Where a closure writes each mint and the decimals beside it
/// (`MINT_DECIMALS`): by name, never by position.
const MINT_DECIMALS: [(&str, &str); 9] = [
    ("baseMint", "baseDecimals"),
    ("mint", "baseDecimals"),
    ("token0Mint", "baseDecimals"),
    ("tokenAMint", "baseDecimals"),
    ("quoteMint", "quoteDecimals"),
    ("token1Mint", "quoteDecimals"),
    ("tokenBMint", "quoteDecimals"),
    ("token0Mint", "token0Decimals"),
    ("token1Mint", "token1Decimals"),
];

/// The two mints of a closure and their token programs.
fn closure_mints(c: &Closure) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for m in [
        closure_base(c),
        closure_quote(c),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(tp) = c.token_program_of(m) {
            out.push((m, tp));
        }
    }
    out
}

fn closure_base(c: &Closure) -> Option<&str> {
    Some(match c {
        Closure::PumpFunBc(c) => &c.mint,
        Closure::RaydiumLaunchpad(c) => &c.base_mint,
        Closure::MeteoraDbc(c) => &c.base_mint,
        Closure::Moonit(c) => &c.mint,
        Closure::PumpSwap(c) => &c.base_mint,
        Closure::RaydiumCpmm(c) => &c.token0_mint,
        Closure::RaydiumV4(c) => &c.base_mint,
        Closure::MeteoraDammV2(c) => &c.token_a_mint,
    })
}

fn closure_quote(c: &Closure) -> Option<&str> {
    Some(match c {
        Closure::PumpFunBc(c) => &c.quote_mint,
        Closure::RaydiumLaunchpad(c) => &c.quote_mint,
        Closure::MeteoraDbc(c) => &c.quote_mint,
        Closure::Moonit(_) => return None,
        Closure::PumpSwap(c) => &c.quote_mint,
        Closure::RaydiumCpmm(c) => &c.token1_mint,
        Closure::RaydiumV4(c) => &c.quote_mint,
        Closure::MeteoraDammV2(c) => &c.token_b_mint,
    })
}

// ---------------------------------------------------------------------
// The sections of `getMarket`, as a client reads them
// (`MarketPools`, `MarketHub`)
// ---------------------------------------------------------------------

/// `getMarket`'s `pools` section.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MarketPools {
    pub settled: bool,
    #[serde(default)]
    pub pending: Vec<Pending>,
    pub retry_after_ms: Option<u64>,
    pub origin: String,
    #[serde(default)]
    pub pools: Vec<PoolSnapshot>,
    #[serde(default)]
    pub configs: HashMap<String, ConfigAccount>,
    #[serde(default)]
    pub mints: HashMap<String, MintInfo>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Pending {
    pub reason: String,
    pub key: String,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PoolSnapshot {
    pub pool: String,
    pub venue: String,
    pub base_mint: Option<String>,
    pub quote_mint: Option<String>,
    pub pos: Option<[u64; 3]>,
    pub state: Option<serde_json::Value>,
    #[serde(default)]
    pub closed: bool,
    pub closure: Option<serde_json::Value>,
    pub closure_hash: Option<String>,
    pub closure_pos: Option<[u64; 3]>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ConfigAccount {
    pub slot: u64,
    /// Base64.
    pub data: String,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MintInfo {
    pub token_program: String,
    pub decimals: u8,
}

/// `getMarket`'s `hub` section (unfiltered for the global subscription).
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MarketHub {
    pub ready: bool,
    pub generation: Option<String>,
    pub seq: u64,
    pub slot: u64,
    pub clock: Option<serde_json::Value>,
    pub gap: Option<StreamGap>,
    pub continuous_since_slot: Option<u64>,
    #[serde(default)]
    pub pools: Vec<serde_json::Value>,
    #[serde(default)]
    pub accounts: Vec<serde_json::Value>,
    #[serde(default)]
    pub absent: Vec<serde_json::Value>,
    pub retry_after_ms: Option<u64>,
}

impl MarketHub {
    /// The section as the `snapshot` frame it was cut from.
    pub fn frame(&self) -> Option<HubFrame> {
        if !self.ready {
            return None;
        }
        fn parse<T: serde::de::DeserializeOwned>(v: &[serde_json::Value]) -> Option<Vec<T>> {
            v.iter()
                .map(|x| serde_json::from_value(x.clone()).ok())
                .collect()
        }
        Some(HubFrame {
            generation: self.generation.clone()?,
            seq: self.seq,
            slot: self.slot,
            kind: HubKind::Snapshot,
            gap: self.gap.clone(),
            continuous_since: self.continuous_since_slot,
            clock: self
                .clock
                .as_ref()
                .and_then(|c| serde_json::from_value(c.clone()).ok()),
            accounts: parse(&self.accounts)?,
            absent: parse(&self.absent)?,
            patches: Vec::new(),
            dropped: Vec::new(),
            pools: Some(parse(&self.pools)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dad_pool_types::{Exact, Ix};

    const WSOL: &str = "So11111111111111111111111111111111111111112";
    const MINT: &str = "4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R";
    const POOL: &str = "8sLbNZoA1cfnvMJLPfp98ZLAnFSYCFApfJKMbiXNLwxj";

    fn frame(kind: Kind, pos: Pos, complete: bool) -> PoolFrame {
        PoolFrame {
            v: 2,
            kind,
            venue: Venue::PumpFunBc,
            pos,
            ix: Ix(0, -1),
            signature: "sig".into(),
            pool: POOL.into(),
            base_mint: MINT.into(),
            quote_mint: WSOL.into(),
            chain_time: None,
            clock_age_slots: None,
            pre: None,
            trade: None,
            state: Some(State::PumpFunBc(dad_pool_types::PumpFunBcState {
                virtual_token_reserves: dad_pool_types::Atoms(1_000),
                virtual_quote_reserves: dad_pool_types::Atoms(pos.0),
                real_token_reserves: dad_pool_types::Atoms(900),
                real_quote_reserves: dad_pool_types::Atoms(10),
                complete,
                base_vault: None,
            })),
            fees: None,
            closure_hash: None,
            closure: None,
            set: None,
            exact: Exact::Yes,
            status: None,
            migrated_to: None,
            mint_created: None,
            reason: None,
        }
    }

    fn quote_reserve(b: &Book) -> Option<u64> {
        match b.pool(&key(POOL).unwrap())?.state.as_ref()?.state.as_ref()? {
            State::PumpFunBc(s) => Some(s.virtual_quote_reserves.0),
            _ => None,
        }
    }

    #[test]
    fn a_frame_applies_over_a_smaller_pos_only_and_files_the_pool_under_its_token() {
        let mut b = Book::new();
        b.apply_frame(&frame(Kind::Swap, Pos(20, 0, 0), false));
        b.apply_frame(&frame(Kind::Swap, Pos(10, 0, 0), false));
        assert_eq!(quote_reserve(&b), Some(20));
        b.apply_frame(&frame(Kind::Swap, Pos(30, 0, 0), false));
        assert_eq!(quote_reserve(&b), Some(30));
        assert_eq!(b.pools_of(&key(MINT).unwrap()).count(), 1);
        assert_eq!(b.pools_of(&key(WSOL).unwrap()).count(), 0);
    }

    #[test]
    fn a_complete_curve_is_closed_and_a_dead_slot_unquotable_until_a_later_frame() {
        let mut b = Book::new();
        b.apply_frame(&frame(Kind::Swap, Pos(10, 0, 0), true));
        assert!(b.pool(&key(POOL).unwrap()).unwrap().state.as_ref().unwrap().closed);

        let mut b = Book::new();
        b.apply_frame(&frame(Kind::Swap, Pos(10, 0, 0), false));
        b.dead(10);
        assert_eq!(quote_reserve(&b), None);
        b.apply_frame(&frame(Kind::Swap, Pos(10, 5, 0), false));
        assert_eq!(quote_reserve(&b), None, "the dead slot's own frames stay out");
        b.apply_frame(&frame(Kind::Swap, Pos(11, 0, 0), false));
        assert_eq!(quote_reserve(&b), Some(11));
    }

    #[test]
    fn a_snapshot_merges_by_position_with_the_frames_already_applied() {
        let mut b = Book::new();
        b.apply_frame(&frame(Kind::Swap, Pos(30, 0, 0), false));
        let older = serde_json::json!({
            "settled": true, "origin": "ams", "pools": [{
                "pool": POOL, "venue": "PumpFunBc", "baseMint": MINT, "quoteMint": WSOL,
                "pos": [20, 0, 0], "closed": false,
                "state": {"virtualTokenReserves": "1000", "virtualQuoteReserves": "20",
                          "realTokenReserves": "900", "realQuoteReserves": "10", "complete": false}
            }]
        });
        let s: MarketPools = serde_json::from_value(older).unwrap();
        b.apply_snapshot(&key(MINT).unwrap(), &s);
        assert_eq!(quote_reserve(&b), Some(30), "the newer frame stays");

        let mut b = Book::new();
        b.apply_snapshot(&key(MINT).unwrap(), &s);
        assert_eq!(quote_reserve(&b), Some(20));
    }

    /// A coin quoted in another coin (Cw9p… on SPCX…): the quote is a middle
    /// of the coin, a pump venue's first, once, never a hub mint, at most
    /// `cap`.
    #[test]
    fn the_middles_of_a_mint_are_the_other_sides_of_its_pools_pump_first() {
        const COIN: &str = "Cw9pn51vqZpNczUvWB25nPzCT6FuG1snKS2KPf3Gpump";
        const SPCX: &str = "SPCXxcqXj6e5dJDVNovHN8744zkbhM2bYudU45BimGb";
        const OTHER: &str = "BBZ3sgY66QVsxcXXBVpuQfDzH2b5Ub8qmfKNQJjBpump";
        let pool = |pool: &str, venue: &str, base: &str, quote: &str| {
            serde_json::json!({"pool": pool, "venue": venue, "baseMint": base, "quoteMint": quote})
        };
        let s: MarketPools = serde_json::from_value(serde_json::json!({
            "settled": true, "origin": "ams", "pools": [
                pool("AuZBiPuKhjs3hYgFWuxbtuXPsLKALHcwPvj5cC2D7eMf", "MeteoraDammV2", COIN, OTHER),
                pool(POOL, "PumpFunBc", COIN, SPCX),
                pool("AJZPEX2nJCdkoXXQ6zExtpZFdbiG2LHGvtjSxV8U8F7u", "PumpSwap", COIN, SPCX),
                pool("5sRRbKFXf6PKNEwmTKc1EVo5Dg8oWkNWtbxPec4V9jV4", "PumpSwap", COIN, WSOL),
            ]
        }))
        .unwrap();
        let mut b = Book::new();
        let coin = key(COIN).unwrap();
        assert!(b.middles(&coin, 4).is_empty());
        b.apply_snapshot(&coin, &s);
        assert_eq!(b.middles(&coin, 4), [key(SPCX).unwrap(), key(OTHER).unwrap()]);
        assert_eq!(b.middles(&coin, 1), [key(SPCX).unwrap()]);
        assert_eq!(b.middles(&key(SPCX).unwrap(), 4), [coin], "filed under both tokens");
    }

    #[test]
    fn damm_uses_a_whole_write_at_or_after_its_frame() {
        let mut b = Book::new();
        let pool = Address::new_from_array([7; 32]);
        let write = |slot, byte| Account::Present { slot, data: vec![byte].into() };
        b.seed_account(pool, write(9, 1));
        assert!(b.damm_account(&pool, 10).is_none());
        b.set_account(pool, write(10, 2));
        b.seed_account(pool, write(10, 1));
        b.set_account(pool, write(9, 1));
        assert!(matches!(b.damm_account(&pool, 10), Some(Account::Present { data, .. }) if data.as_ref() == [2]));
        assert!(b.damm_account(&pool, 11).is_none());
    }

    #[test]
    fn global_hub_snapshot_lets_a_non_sol_pool_take_its_first_patch() {
        use dad_pool_types::hub::{encode_data, hub_hash, HubPatch};
        let mut b = Book::new();
        let pool = Address::new_from_array([77; 32]).to_string();
        let first = [1, 2, 3];
        let next = [1, 9, 3];
        let snap: MarketHub = serde_json::from_value(serde_json::json!({
            "ready": true, "generation": "00000000000000aa", "seq": 5, "slot": 5,
            "pools": [{"pool": pool, "venue": "OrcaWhirlpool", "mintA": HUB_MINTS[1].to_string(),
                "mintB": HUB_MINTS[2].to_string(), "keys": [pool],
                "window": {"fromIndex": -1, "toIndex": 1}, "arraysPerLeg": {"native": 3, "swap": 3}}],
            "accounts": [{"pubkey": pool, "owner": "owner", "lamports": "1", "slot": 5,
                "data": encode_data(&first), "hash": hub_hash(&first)}],
            "absent": []
        })).unwrap();
        let mut delta = snap.frame().unwrap();
        delta.kind = HubKind::Delta;
        delta.seq += 1;
        delta.slot += 1;
        delta.accounts.clear();
        delta.pools = None;
        delta.patches.push(HubPatch { pubkey: pool.clone(), slot: 6, runs: vec![(1, encode_data(&[9]))], hash: hub_hash(&next) });
        b.hub_frame(delta).unwrap();
        b.hub_snapshot(&snap).unwrap();
        assert!(b.hub_live());
        assert!(matches!(b.hub.key(&pool), Some(dad_pool_types::hub::HubKey::Present(h)) if h.data == next));
    }

    #[test]
    fn hub_frames_wait_for_a_snapshot_and_a_hole_relinks() {
        let mut b = Book::new();
        let delta = |seq| HubFrame {
            generation: "00000000000000aa".into(),
            seq,
            slot: seq,
            kind: HubKind::Delta,
            gap: None,
            continuous_since: None,
            clock: None,
            accounts: Vec::new(),
            absent: Vec::new(),
            patches: Vec::new(),
            dropped: Vec::new(),
            pools: None,
        };
        b.hub_frame(delta(5)).unwrap();
        b.hub_frame(delta(6)).unwrap();
        assert!(!b.hub.ready());
        let snap: MarketHub = serde_json::from_value(serde_json::json!({
            "ready": true, "generation": "00000000000000aa", "seq": 5, "slot": 5,
            "pools": [], "accounts": [], "absent": []
        }))
        .unwrap();
        b.hub_snapshot(&snap).unwrap();
        assert_eq!(b.hub.seq(), 6, "5 is in the snapshot, 6 follows it");
        assert!(b.hub_live());
        assert!(b.hub_frame(delta(8)).is_err());
        assert!(!b.hub_live());
    }
}
