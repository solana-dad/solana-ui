//! **What the desktop holds of the chain**: the pools of the markets it
//! watches, the accounts their quotes and builds read, and the hub window,
//! with the router's market opened on them.
//!
//! The pools come from solana.dad's streams: `getMarket`'s `pools` section
//! and the pool frames of `poolSubscribe`. A frame is read as its envelope
//! (`dad_frame`): which pool, of which pair, at which chain position, and
//! whether it closed. The pool's state is its accounts, read from the chain
//! by `getMultipleAccounts` and opened by its venue's module (the router's
//! `dad-venue-*`): a frame at a newer position says which accounts to read
//! again. The hub window ([`crate::hub`]) carries the accounts of the
//! concentrated pools on wSOL, USDC and USDT, and the chain's clock.
//!
//! Every account held, the window's first, is one moment of the router's
//! in-memory market ([`MemoryMarket`]), which the route search reads
//! ([`crate::route`]) and the build pins ([`crate::build`]). What a pool's
//! module needs and the book does not hold is [`Touched::wanted`].
//!
//! No I/O and no lock here: the engine holds the book behind its lock.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use dad_frame::{Kind, PoolFrame, PoolStatus, Pos};
use dad_search::market::memory::MemoryMarket;
use dad_search::market::{Market, Pinned, Status as PoolStatusInMarket};
use dad_venue::{Account as ChainAccount, Accounts, Address, Candidate, Clock, Held, Refusal, Registry, Venue as _, Walk};
use serde::Deserialize;

use crate::hub::{HubApplyError, HubFrame, HubKey, HubKind, HubState, StreamGap};

/// wSOL, USDC, USDT: a pool is never filed under one of them unless both of
/// its sides are, and `poolSubscribe` refuses them in `mints`.
pub const HUB_MINTS: [Address; 3] = [crate::WSOL, crate::USDC, crate::USDT];

/// The decimals of the hub mints: SPL mints, fixed.
const HUB_DECIMALS: [u8; 3] = [9, 6, 6];

/// Slots a pool's last frame is remembered by, for a `dead` that follows it.
const RECENT_SLOTS: u64 = 150;

/// Slots in an epoch of mainnet-beta, which has no warm-up epochs.
const SLOTS_PER_EPOCH: u64 = 432_000;

/// An account as fetched: its bytes, owner and lamports, or its absence, at
/// a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Account {
    Present { slot: u64, account: ChainAccount },
    Absent { slot: u64 },
}

impl Account {
    pub fn slot(&self) -> u64 {
        match self {
            Account::Present { slot, .. } | Account::Absent { slot } => *slot,
        }
    }

    /// The bytes, when present.
    pub fn data(&self) -> Option<&[u8]> {
        match self {
            Account::Present { account, .. } => Some(&account.data),
            Account::Absent { .. } => None,
        }
    }
}

/// A pool of a watched market, as the streams name it.
#[derive(Clone, Debug)]
pub struct Pool {
    /// The venue's identifier as the frames write it (`PumpSwap`).
    pub venue: String,
    pub base_mint: Address,
    pub quote_mint: Address,
    /// The position of the last frame applied, or of the snapshot's state.
    pub pos: Option<Pos>,
    /// Complete or migrated: not quoted, not built on.
    pub closed: bool,
}

/// What a frame, a snapshot or new accounts changed that the engine acts on.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Touched {
    /// Accounts the market's pools read that the book does not hold yet:
    /// fetched, and kept fresh.
    pub wanted: Vec<Address>,
    /// Accounts of pools a frame moved: fetched again now.
    pub stale: Vec<Address>,
}

/// The accounts of one moment: the window's, then the book's.
struct Moment {
    accounts: HashMap<Address, Held>,
}

impl Accounts for Moment {
    fn get(&self, key: &Address) -> Held {
        self.accounts.get(key).cloned().unwrap_or(Held::NotHeld)
    }
}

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
    /// The router's market on the accounts held.
    market: MemoryMarket,
    /// The pools whose accounts are older than what the stream lost (a
    /// socket that closed, a `dead` slot): not quoted until read again.
    behind: HashSet<Address>,
    /// Why a pool the market could not open was refused.
    refused: HashMap<Address, Refusal>,
    /// The accounts asked for already: what [`Touched::wanted`] does not
    /// say twice.
    asked: HashSet<Address>,
    /// The `swap` program's deploy, as last read: what routes are built
    /// through.
    pub deploy: Option<dad_assembler::Deploy>,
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

/// The venues the market opens pools of: the router's modules
/// ([`dad_vault::venues::ALL`]).
pub fn registry() -> Registry {
    Registry::new(dad_vault::venues::ALL).expect("the venues' numbers are distinct")
}

impl Default for Book {
    fn default() -> Self {
        Book::new()
    }
}

impl Book {
    pub fn new() -> Self {
        let mut market = MemoryMarket::new(&registry(), Arc::new(Moment { accounts: HashMap::new() }));
        market.set_hubs(&HUB_MINTS);
        let mut b = Book {
            pools: HashMap::new(),
            by_market: HashMap::new(),
            accounts: HashMap::new(),
            decimals: HashMap::new(),
            symbols: HashMap::new(),
            recent: BTreeMap::new(),
            head: None,
            origin: None,
            hub: HubState::new(),
            hub_pending: Some(Vec::new()),
            market,
            behind: HashSet::new(),
            refused: HashMap::new(),
            asked: HashSet::new(),
            deploy: None,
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

    /// The router's market on what the book holds.
    pub fn market(&self) -> &MemoryMarket {
        &self.market
    }

    /// Why the market holds no number for `pool`, when it refused it.
    pub fn refusal(&self, pool: &Address) -> Option<&Refusal> {
        self.refused.get(pool)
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
    /// at most `cap`, in the order the book filed the pools.
    pub fn middles(&self, mint: &Address, cap: usize) -> Vec<Address> {
        let pumps = [
            dad_venue_pumpfun::MODULE.info().name,
            dad_venue_pumpswap::MODULE.info().name,
        ];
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
            let into = if pumps.contains(&e.venue.as_str()) { &mut pump } else { &mut rest };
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

    pub fn account(&self, key: &Address) -> Option<&Account> {
        self.accounts.get(key)
    }

    pub fn decimals(&self, mint: &Address) -> Option<u8> {
        self.decimals.get(mint).copied()
    }

    pub fn symbol(&self, mint: &Address) -> Option<&str> {
        self.symbols.get(mint).map(String::as_str)
    }

    /// Accounts as fetched: the newer slot wins, the same slot replaces. A
    /// pool whose own account is among them follows the chain again. The
    /// market opens its pools on them, and says what else they read.
    pub fn set_accounts(&mut self, got: impl IntoIterator<Item = (Address, Account)>) -> Touched {
        for (key, a) in got {
            if self.accounts.get(&key).is_none_or(|h| h.slot() <= a.slot()) {
                if let Account::Present { account, .. } = &a {
                    if dad_token::address::is_token_program(&account.owner) {
                        if let Some(d) = mint_decimals(&account.data) {
                            self.decimals.entry(key).or_insert(d);
                        }
                    }
                }
                self.accounts.insert(key, a);
            }
            self.behind.remove(&key);
        }
        self.settle()
    }

    /// One account, as [`Book::set_accounts`].
    pub fn set_account(&mut self, key: Address, a: Account) -> Touched {
        self.set_accounts([(key, a)])
    }

    /// Every account the book holds, for a refresh.
    pub fn account_keys(&self) -> Vec<Address> {
        self.accounts.keys().copied().collect()
    }

    /// The frames since the accounts were read are lost (the socket
    /// closed, a `gap`): no pool is quoted until its accounts are read
    /// again.
    pub fn forget_states(&mut self) -> Touched {
        for p in self.pools.values_mut() {
            p.pos = None;
        }
        self.behind.extend(self.pools.keys().copied());
        self.recent.clear();
        self.head = None;
        let mut t = self.settle();
        t.stale = self.reads_of(self.behind.iter().copied().collect::<Vec<_>>().iter());
        t
    }

    /// The `swap` program's deploy routes are built through, read again:
    /// its config as held, and the length of its program data.
    pub fn read_deploy(&mut self, program_bytes: Option<u32>) {
        let config = Address::new_from_array(dad_wire::consts::CONFIG_PDA);
        self.deploy = (|| {
            Some(dad_assembler::Deploy {
                program: Address::new_from_array(dad_wire::consts::PROGRAM_ID),
                config,
                config_data: self.account(&config)?.data()?.to_vec(),
                program_bytes: program_bytes?,
            })
        })();
    }

    // -----------------------------------------------------------------
    // The market
    // -----------------------------------------------------------------

    /// The chain clock: the hub's (the last block the server saw), or the
    /// head slot of the frames at the wall clock.
    pub fn clock(&self) -> Option<Clock> {
        if let Some(c) = self.hub.clock() {
            return Some(Clock {
                slot: c.slot,
                unix_timestamp: c.unix_timestamp,
                epoch: c.epoch,
            });
        }
        let slot = self.head?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Some(Clock {
            slot,
            unix_timestamp: now,
            epoch: slot / SLOTS_PER_EPOCH,
        })
    }

    /// Every account held, the window's first, as one moment.
    fn moment(&self) -> Moment {
        let mut accounts: HashMap<Address, Held> = self
            .accounts
            .iter()
            .map(|(k, a)| {
                let held = match a {
                    Account::Present { account, .. } => Held::Present(account.clone()),
                    Account::Absent { .. } => Held::Absent,
                };
                (*k, held)
            })
            .collect();
        for (k, h) in self.hub.keys() {
            let Some(k) = key(k) else { continue };
            let held = match h {
                HubKey::Present(h) => match h.owner.parse() {
                    Ok(owner) => Held::Present(ChainAccount {
                        data: Arc::from(h.data.as_slice()),
                        owner,
                        lamports: h.lamports,
                    }),
                    Err(_) => continue,
                },
                HubKey::Absent { .. } => Held::Absent,
            };
            accounts.insert(k, held);
        }
        Moment { accounts }
    }

    /// The pools the market should hold: the book's that are not closed,
    /// and the window's while it follows the server.
    fn candidates(&self) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = self
            .pools
            .iter()
            .filter(|(_, p)| !p.closed)
            .map(|(k, p)| {
                let mint = if HUB_MINTS.contains(&p.base_mint) { p.quote_mint } else { p.base_mint };
                Candidate::of_mint(*k, mint)
            })
            .collect();
        if self.hub_live() {
            for p in self.hub.pools() {
                if let Some(k) = key(&p.pool) {
                    if !self.pools.contains_key(&k) {
                        out.push(Candidate::account(k));
                    }
                }
            }
        }
        out
    }

    /// The market opened again on what the book holds now: every pool it
    /// should hold opened, every other let go, the pools behind marked
    /// missing. What the pools read that the book does not hold is
    /// [`Touched::wanted`], once.
    pub fn settle(&mut self) -> Touched {
        let moment = Arc::new(self.moment());
        self.market.set_clock(self.clock());
        self.market.set_head(self.head.unwrap_or(0).max(self.hub.slot()));
        self.market.set_accounts(Arc::clone(&moment) as _);
        let want: Vec<Candidate> = self.candidates();
        let keep: HashSet<Address> = want.iter().map(|c| c.pool).collect();
        let held: Vec<Address> = self.refused.keys().copied().collect();
        for k in held {
            if !keep.contains(&k) {
                self.refused.remove(&k);
            }
        }
        let mut wanted: BTreeSet<Address> = BTreeSet::new();
        for k in self.market_keys() {
            if !keep.contains(&k) {
                self.market.remove(&k);
            }
        }
        for c in want {
            if self.market.pool_id(&c.pool).is_some() {
                continue;
            }
            match self.market.open(c) {
                Ok(_) => {
                    self.refused.remove(&c.pool);
                }
                Err(r) => {
                    if let Refusal::NotHeld(k) = r {
                        wanted.insert(k);
                    }
                    self.refused.insert(c.pool, r);
                }
            }
        }
        for k in keep.iter() {
            let Some(id) = self.market.pool_id(k) else { continue };
            if self.behind.contains(k) {
                self.market.set_status(id, PoolStatusInMarket::Missing(*k));
            }
            let Some(pin) = self.market.pool(id) else { continue };
            let held = pin.held();
            if let PoolStatusInMarket::Missing(m) = held.status {
                wanted.insert(*m);
            }
            let pair = held.pool.pair();
            for input in [pair.base.mint, pair.quote.mint] {
                for r in held.pool.reads(&input, Walk::WIDEST, &*moment) {
                    if matches!(moment.get(&r), Held::NotHeld) {
                        wanted.insert(r);
                    }
                }
                if !matches!(moment.get(&input), Held::Present(_)) {
                    wanted.insert(input);
                }
            }
        }
        let wanted: Vec<Address> = wanted
            .into_iter()
            .filter(|k| !self.accounts.contains_key(k) && self.asked.insert(*k))
            .collect();
        Touched { wanted, stale: Vec::new() }
    }

    /// The pools the market holds, by address.
    fn market_keys(&self) -> Vec<Address> {
        let mut out: Vec<Address> = self.pools.keys().copied().collect();
        out.extend(self.hub.pools().iter().filter_map(|p| key(&p.pool)));
        out.extend(self.refused.keys().copied());
        out.sort();
        out.dedup();
        out.retain(|k| self.market.pool_id(k).is_some());
        out
    }

    /// The accounts the pools at `pools` read, themselves included: what a
    /// frame that moved them reads again.
    fn reads_of<'a>(&self, pools: impl Iterator<Item = &'a Address>) -> Vec<Address> {
        let mut out = BTreeSet::new();
        for k in pools {
            out.insert(*k);
            let Some(pin) = self.market.pool_id(k).and_then(|id| self.market.pool(id)) else {
                continue;
            };
            let held = pin.held();
            let pair = held.pool.pair();
            for input in [pair.base.mint, pair.quote.mint] {
                out.extend(held.pool.reads(&input, Walk::WIDEST, held.accounts));
            }
        }
        out.into_iter().collect()
    }

    // -----------------------------------------------------------------
    // The pool stream
    // -----------------------------------------------------------------

    /// Pool frames, in order. A frame of a newer position makes its pool's
    /// accounts stale; a new pool is opened once its accounts are read.
    pub fn apply_frames<'a>(&mut self, frames: impl IntoIterator<Item = &'a PoolFrame>) -> Touched {
        let mut moved: BTreeSet<Address> = BTreeSet::new();
        let mut new = false;
        for f in frames {
            match self.apply_frame(f) {
                Some(true) => {
                    new = true;
                    moved.insert(key(&f.pool).unwrap_or_default());
                }
                Some(false) => {
                    moved.insert(key(&f.pool).unwrap_or_default());
                }
                None => {}
            }
        }
        let mut t = if new { self.settle() } else { Touched::default() };
        t.stale = self.reads_of(moved.iter());
        t
    }

    /// One frame: `Some(new)` when it moved a pool (a new one: `true`),
    /// `None` when it says nothing of one.
    fn apply_frame(&mut self, f: &PoolFrame) -> Option<bool> {
        f.pos.packed()?;
        let pool = key(&f.pool)?;
        if !f.kind.names_a_pool() || f.kind == Kind::Config {
            return None;
        }
        let (base_mint, quote_mint) = (key(&f.base_mint)?, key(&f.quote_mint)?);
        let slot = f.pos.0;
        self.head = Some(self.head.map_or(slot, |h| h.max(slot)));
        let in_slot = self.recent.entry(slot).or_default();
        if !in_slot.contains(&pool) {
            in_slot.push(pool);
        }
        if let Some(head) = self.head {
            while self.recent.first_key_value().is_some_and(|(s, _)| *s + RECENT_SLOTS < head) {
                self.recent.pop_first();
            }
        }
        let new = !self.pools.contains_key(&pool);
        let e = self.pools.entry(pool).or_insert_with(|| Pool {
            venue: f.venue.clone(),
            base_mint,
            quote_mint,
            pos: None,
            closed: false,
        });
        if e.pos.is_some_and(|p| p >= f.pos) {
            return None;
        }
        e.pos = Some(f.pos);
        if f.kind == Kind::Status && matches!(f.status, Some(PoolStatus::Complete | PoolStatus::Migrated)) {
            e.closed = true;
        }
        for m in markets_of(&base_mint, &quote_mint) {
            let list = self.by_market.entry(m).or_default();
            if !list.contains(&pool) {
                list.push(pool);
            }
        }
        Some(new || e.closed)
    }

    /// `dead {slot}`: every pool whose last frame is in that slot is not
    /// quoted until its accounts are read again.
    pub fn dead(&mut self, slot: u64) -> Touched {
        let Some(pools) = self.recent.get(&slot).cloned() else {
            return Touched::default();
        };
        self.behind.extend(pools.iter().copied());
        let mut t = self.settle();
        t.stale = self.reads_of(pools.iter());
        t
    }

    // -----------------------------------------------------------------
    // The snapshot (`getMarket`'s `pools` section)
    // -----------------------------------------------------------------

    /// One market's snapshot, merged by position: a pool's accounts are read
    /// again where the snapshot is newer than the book.
    pub fn apply_snapshot(&mut self, market: &Address, s: &MarketPools) -> Touched {
        let mut moved: Vec<Address> = Vec::new();
        for (k, m) in &s.mints {
            if let Some(k) = key(k) {
                self.decimals.insert(k, m.decimals);
            }
        }
        for p in &s.pools {
            let Some(pool) = key(&p.pool) else { continue };
            let (Some(base_mint), Some(quote_mint)) = (
                p.base_mint.as_deref().and_then(key),
                p.quote_mint.as_deref().and_then(key),
            ) else {
                continue;
            };
            let e = self.pools.entry(pool).or_insert_with(|| Pool {
                venue: p.venue.clone(),
                base_mint,
                quote_mint,
                pos: None,
                closed: false,
            });
            if let Some([s0, s1, s2]) = p.pos {
                let pos = Pos(s0, s1 as u32, s2 as u16);
                if e.pos.is_none_or(|h| h < pos) {
                    e.pos = Some(pos);
                    moved.push(pool);
                }
            }
            if p.closed {
                e.closed = true;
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
        let mut t = self.settle();
        t.stale = self.reads_of(moved.iter());
        t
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
    pub fn hub_frame(&mut self, f: HubFrame) -> Result<Touched, HubApplyError> {
        if let Some(buf) = &mut self.hub_pending {
            buf.push(f);
            return Ok(Touched::default());
        }
        self.hub.apply(&f).inspect_err(|_| self.hub_relink())?;
        Ok(self.settle())
    }

    /// The `hub` section's snapshot, then every frame that waited for it.
    pub fn hub_snapshot(&mut self, s: &MarketHub) -> Result<Touched, HubApplyError> {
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
        Ok(self.settle())
    }

    /// The window follows the server: a snapshot on this subscription and no
    /// gap open.
    pub fn hub_live(&self) -> bool {
        self.hub.ready() && self.hub.live() && self.hub.gap().is_none()
    }
}

/// The decimals of a mint's account, under either token program.
fn mint_decimals(data: &[u8]) -> Option<u8> {
    dad_token::mint::decimals(data).ok()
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

