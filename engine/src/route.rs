//! **The route**: what a swap pays on the pools the book holds.
//!
//! `dad-route` shares candidate paths, quote chaining and ranking with
//! `getQuote`. This adapter supplies the client's book: pools of the pair and, unless
//! `only_direct`, the routes of two steps through wSOL, USDC or USDT, each
//! step a pool of the book or of the hub window. For one middle mint the best
//! route is the best first step followed by the best second step on what it
//! delivers. `ExactOut` is one step, as the build makes it. The arithmetic is
//! `dad_quote`'s, so a number here is the number the server would give on
//! the same state.
//!
//! A call is a pure function of the book: no I/O, no clock read but the
//! fallback when the hub has none.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use dad_pool_types::hub::{HubKey, HubVenue};
use dad_pool_types::{FeeFacts, Venue};
use dad_quote::{Accounts, Clock, Direction, Held, PoolStatic, Query, Quoted, Refusal};
use dad_route::Mode;
use dad_swapbuild::plan::threshold;
use dad_swapbuild::Address;

use crate::book::{Account, Book, PoolState, HUB_MINTS};

/// The price impact compares the route with itself on a thousandth of the
/// amount, at least this many atoms.
const IMPACT_FLOOR: u64 = 1_000_000;

/// The mints besides wSOL, USDC and USDT a route of two steps may cross, per
/// end of the pair ([`Book::middles`]): the engine holds their markets too.
pub const ROUTE_MIDDLES: usize = 4;

/// What the trader asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    pub input: Address,
    pub output: Address,
    /// Atoms: of `input` in `ExactIn`, of `output` in `ExactOut`.
    pub amount: u64,
    pub mode: Direction,
    pub slippage_bps: u32,
    pub only_direct: bool,
}

/// One step of a route.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub pool: Address,
    /// The venue's label (`PumpSwap`, `OrcaWhirlpool`, …).
    pub label: &'static str,
    pub hub: Option<HubVenue>,
    pub input: Address,
    pub output: Address,
    pub in_amount: u64,
    pub out_amount: u64,
    pub fee_amount: u64,
    pub fee_mint: Address,
    pub walk_steps: Option<u16>,
    /// The slot of the state the step was quoted on.
    pub state_slot: u64,
}

/// The best route of an [`Ask`].
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub ask: Ask,
    pub steps: Vec<Step>,
    pub in_amount: u64,
    pub out_amount: u64,
    /// The slippage's bound: the least out (`ExactIn`), the most in
    /// (`ExactOut`).
    pub threshold: u64,
    /// `1 − rate(amount) / rate(amount / 1000)`, fees in both; 0 below the
    /// floor.
    pub impact: f64,
    /// The chain slot the clock of the quote was at.
    pub context_slot: u64,
}

/// A pool that gave no number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub pool: Address,
    pub label: &'static str,
    pub refusal: Refusal,
}

/// Why there is no route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoRoute {
    /// The two mints are one.
    SameMint,
    Zero,
    /// The book holds no pool of the pair, directly or through a middle mint.
    NoPool,
    /// A pool's state or an account its venue reads is not held yet: it
    /// comes with the stream.
    NotHeld(Vec<Refused>),
    /// Every pool of the pair refused the amount.
    Refused(Vec<Refused>),
}

impl NoRoute {
    pub fn label(&self) -> &'static str {
        match self {
            NoRoute::SameMint => "same_mint",
            NoRoute::Zero => "zero",
            NoRoute::NoPool => "no_route",
            NoRoute::NotHeld(_) => "not_held",
            NoRoute::Refused(_) => "refused",
        }
    }

    pub fn refusals(&self) -> &[Refused] {
        match self {
            NoRoute::NotHeld(r) | NoRoute::Refused(r) => r,
            _ => &[],
        }
    }
}

/// What a step is quoted on.
#[allow(clippy::large_enum_variant)]
enum On {
    Frame {
        venue: Venue,
        stat: PoolStatic,
        state: PoolState,
        facts: FeeFacts,
    },
    Hub {
        venue: HubVenue,
    },
}

struct Leg {
    pool: Address,
    on: On,
}

impl Leg {
    fn label(&self) -> &'static str {
        match &self.on {
            On::Frame { venue, .. } => venue.name(),
            On::Hub { venue } => venue.name(),
        }
    }
}

/// The accounts a step on a frame pool reads: the book's.
struct BookAccounts<'a> {
    book: &'a Book,
}

impl Accounts for BookAccounts<'_> {
    fn get(&self, key: &Address) -> Held {
        match self.book.account(key) {
            Some(Account::Present { data, .. }) => Held::Present(Arc::clone(data)),
            Some(Account::Absent { .. }) => Held::Absent,
            None => Held::NotHeld,
        }
    }
}

/// The accounts a step on a hub pool reads: the window first, then the book.
struct HubAccounts<'a> {
    book: &'a Book,
}

impl Accounts for HubAccounts<'_> {
    fn get(&self, key: &Address) -> Held {
        match self.book.hub.key(&key.to_string()) {
            Some(HubKey::Present(h)) => Held::Present(Arc::from(h.data.as_slice())),
            Some(HubKey::Absent { .. }) => Held::Absent,
            None => BookAccounts { book: self.book }.get(key),
        }
    }
}

struct Ctx<'a> {
    book: &'a Book,
    hub: bool,
    clock: Clock,
}

/// The chain clock: the hub's (the last block the server saw), or the head
/// slot of the frames at the wall clock.
pub fn clock(book: &Book) -> Clock {
    if let Some(c) = book.hub.clock() {
        return Clock {
            slot: c.slot,
            unix_timestamp: c.unix_timestamp,
            epoch: c.epoch,
        };
    }
    let slot = book.head().unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    Clock {
        slot,
        unix_timestamp: now,
        epoch: dad_swapbuild::token_fee::epoch_of_slot(slot),
    }
}

/// The pools of the pair `{a, b}`: the book's, with a state and a static
/// part, open; the hub's while the window follows the server.
fn legs(ctx: &Ctx<'_>, a: Address, b: Address, refused: &mut Vec<Refused>) -> Vec<Leg> {
    let markets: Vec<Address> = match (HUB_MINTS.contains(&a), HUB_MINTS.contains(&b)) {
        (true, false) => vec![b],
        (false, true) => vec![a],
        _ => vec![a, b],
    };
    let mut out: Vec<Leg> = Vec::new();
    for m in &markets {
        for (pool, e) in ctx.book.pools_of(m) {
            let pair = (e.base_mint == a && e.quote_mint == b) || (e.base_mint == b && e.quote_mint == a);
            if !pair || out.iter().any(|l| l.pool == *pool) || refused.iter().any(|r| r.pool == *pool) {
                continue;
            }
            let label = e.venue.name();
            let refuse = |refusal| Refused {
                pool: *pool,
                label,
                refusal,
            };
            let (Some(stat), Some(state)) = (&e.stat, &e.state) else {
                refused.push(refuse(Refusal::NotHeld(*pool)));
                continue;
            };
            if state.closed {
                refused.push(refuse(Refusal::Inactive("the pool is complete or migrated")));
                continue;
            }
            if state.state.is_none() {
                refused.push(refuse(Refusal::NotHeld(*pool)));
                continue;
            }
            match dad_swapbuild::closure::from_frame(stat.venue, *pool, &stat.closure) {
                Ok(s) => out.push(Leg {
                    pool: *pool,
                    on: On::Frame {
                        venue: e.venue,
                        stat: s,
                        state: state.clone(),
                        facts: e.facts,
                    },
                }),
                Err(d) => refused.push(refuse(Refusal::Unsupported(d.reason.label()))),
            }
        }
    }
    if ctx.hub {
        let (sa, sb) = (a.to_string(), b.to_string());
        for p in ctx.book.hub.pools() {
            let pair = (p.mint_a == sa && p.mint_b == sb) || (p.mint_a == sb && p.mint_b == sa);
            if !pair {
                continue;
            }
            if let Ok(pool) = p.pool.parse::<Address>() {
                out.push(Leg {
                    pool,
                    on: On::Hub { venue: p.venue },
                });
            }
        }
    }
    out
}

/// The middle mints of a route of two steps: wSOL, USDC and USDT, then the
/// coins either end is paired with.
fn middles(book: &Book, ask: &Ask) -> Vec<Address> {
    let mut out: Vec<Address> = HUB_MINTS.to_vec();
    for end in [ask.input, ask.output] {
        for m in book.middles(&end, ROUTE_MIDDLES) {
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    out
}

/// The leg's number for `amount`, and the slot of the state it is on.
fn quote_leg(
    ctx: &Ctx<'_>,
    leg: &Leg,
    input: Address,
    amount: u64,
    mode: Direction,
) -> Result<(Quoted, u64), Refusal> {
    match &leg.on {
        On::Frame {
            stat, state, facts, ..
        } => {
            let Some(st) = state.state.as_ref() else {
                return Err(Refusal::NotHeld(leg.pool));
            };
            let accounts = BookAccounts { book: ctx.book };
            let q = Query {
                pool: leg.pool,
                accounts: &accounts,
                clock: &ctx.clock,
                input,
                amount,
                mode,
            };
            // DAMM v2 on a whole account write, at least as new as the frame.
            if let PoolStatic::MeteoraDammV2(s) = stat {
                return match ctx.book.damm_account(&leg.pool, state.pos.0) {
                    Some(Account::Present { slot, data }) => {
                        dad_quote::damm_v2::quote_account(&q, s, data).map(|r| (r, *slot))
                    }
                    Some(Account::Absent { .. }) => Err(Refusal::Absent(leg.pool)),
                    None => Err(Refusal::NotHeld(leg.pool)),
                };
            }
            dad_quote::frame_with(&q, stat, st, facts).map(|r| (r, state.pos.0))
        }
        On::Hub { venue } => {
            let accounts = HubAccounts { book: ctx.book };
            let q = Query {
                pool: leg.pool,
                accounts: &accounts,
                clock: &ctx.clock,
                input,
                amount,
                mode,
            };
            dad_quote::hub(&q, *venue).map(|r| (r, ctx.clock.slot))
        }
    }
}

/// The best of `legs` for `amount` of `input`: the most out (`ExactIn`), the
/// least in (`ExactOut`).
fn best<'l>(
    ctx: &Ctx<'_>,
    legs: &'l [Leg],
    input: Address,
    amount: u64,
    mode: Direction,
    refused: &mut Vec<Refused>,
) -> Option<(&'l Leg, Quoted, u64)> {
    let mut best: Option<(&Leg, Quoted, u64)> = None;
    for leg in legs {
        match quote_leg(ctx, leg, input, amount, mode) {
            Ok((q, slot)) => {
                let rank = |amount| dad_route::rank(search_mode(mode), amount, 1);
                let better = best.as_ref().is_none_or(|(_, b, _)| rank(q.amount) < rank(b.amount));
                if better {
                    best = Some((leg, q, slot));
                }
            }
            Err(r) => {
                if !refused.iter().any(|x| x.pool == leg.pool) {
                    refused.push(Refused {
                        pool: leg.pool,
                        label: leg.label(),
                        refusal: r,
                    });
                }
            }
        }
    }
    best
}

struct Picked<'a> {
    leg: &'a Leg,
    input: Address,
    output: Address,
    in_amount: u64,
    quoted: Quoted,
    state_slot: u64,
}

fn search_mode(direction: Direction) -> Mode {
    match direction {
        Direction::ExactIn => Mode::ExactIn,
        Direction::ExactOut => Mode::ExactOut,
    }
}

/// The best route of `ask` on what `book` holds.
pub fn route(book: &Book, ask: &Ask) -> Result<Route, NoRoute> {
    if ask.input == ask.output {
        return Err(NoRoute::SameMint);
    }
    if ask.amount == 0 {
        return Err(NoRoute::Zero);
    }
    let ctx = Ctx {
        book,
        hub: book.hub_live(),
        clock: clock(book),
    };
    let mut refused: Vec<Refused> = Vec::new();
    let mut candidates = 0usize;
    let mode = search_mode(ask.mode);
    let middles = if !ask.only_direct && mode == Mode::ExactIn { middles(book, ask) } else { Vec::new() };
    let paths = dad_route::paths(ask.input, ask.output, middles);
    let mut inventory = Vec::new();
    for path in paths {
        let pairs: Vec<_> = path.windows(2).map(|p| {
            let mut r = Vec::new();
            (legs(&ctx, p[0], p[1], &mut r), r)
        }).collect();
        // Missing a pair means no route via this middle; do not report
        // refusals from an unrelated half-route.
        if pairs.iter().any(|(legs, refused)| legs.is_empty() && refused.is_empty()) {
            continue;
        }
        let legs: Vec<_> = pairs.into_iter().map(|(legs, r)| {
            for r in r {
                if !refused.iter().any(|old| old.pool == r.pool) { refused.push(r); }
            }
            legs
        }).collect();
        if legs.iter().any(Vec::is_empty) { continue; }
        candidates += legs.iter().map(Vec::len).sum::<usize>();
        inventory.push((path, legs));
    }
    let amount = |r: &[Picked<'_>]| match mode {
        Mode::ExactIn => r.last().unwrap().quoted.amount,
        Mode::ExactOut => r[0].quoted.amount,
    };
    let chosen = inventory.iter().filter_map(|(path, pairs)| {
        dad_route::walk(path, mode, ask.amount, |hop| {
            let (leg, quoted, state_slot) = best(&ctx, &pairs[hop.index], hop.input, hop.amount, ask.mode, &mut refused)?;
            let other = quoted.amount;
            let in_amount = if mode == Mode::ExactIn { hop.amount } else { other };
            Some((Picked { leg, input: hop.input, output: hop.output, in_amount, quoted, state_slot }, other))
        })
    }).min_by_key(|r| dad_route::rank(mode, amount(r), r.len()));
    let Some(chosen) = chosen else {
        if candidates == 0 && refused.is_empty() {
            return Err(NoRoute::NoPool);
        }
        if refused.iter().any(|r| matches!(r.refusal, Refusal::NotHeld(_))) {
            return Err(NoRoute::NotHeld(refused));
        }
        return Err(NoRoute::Refused(refused));
    };

    let (in_amount, out_amount) = match ask.mode {
        Direction::ExactIn => (ask.amount, amount(&chosen)),
        Direction::ExactOut => (chosen[0].quoted.amount, ask.amount),
    };
    let impact = impact(&ctx, &chosen, ask, in_amount, out_amount);
    let steps = chosen
        .iter()
        .map(|s| {
            let (si, so) = match ask.mode {
                Direction::ExactIn => (s.in_amount, s.quoted.amount),
                Direction::ExactOut => (s.quoted.amount, ask.amount),
            };
            Step {
                pool: s.leg.pool,
                label: s.leg.label(),
                hub: match s.leg.on {
                    On::Hub { venue } => Some(venue),
                    On::Frame { .. } => None,
                },
                input: s.input,
                output: s.output,
                in_amount: si,
                out_amount: so,
                fee_amount: s.quoted.fee_amount,
                fee_mint: s.quoted.fee_mint,
                walk_steps: s.quoted.walk_steps,
                state_slot: s.state_slot,
            }
        })
        .collect();
    Ok(Route {
        ask: *ask,
        steps,
        in_amount,
        out_amount,
        threshold: threshold(ask.mode, in_amount, out_amount, ask.slippage_bps),
        impact,
        context_slot: ctx.clock.slot,
    })
}

/// How much worse the route pays on the amount than on a thousandth of it.
fn impact(ctx: &Ctx<'_>, route: &[Picked<'_>], ask: &Ask, in_amount: u64, out_amount: u64) -> f64 {
    let (given, got) = match ask.mode {
        Direction::ExactIn => (in_amount, out_amount),
        Direction::ExactOut => (out_amount, in_amount),
    };
    if given <= IMPACT_FLOOR {
        return 0.0;
    }
    let small = (given / 1_000).max(IMPACT_FLOOR);
    let mut a = small;
    for s in route {
        match quote_leg(ctx, s.leg, s.input, a, ask.mode) {
            Ok((q, _)) => a = q.amount,
            Err(_) => return 0.0,
        }
    }
    if a == 0 {
        return 0.0;
    }
    let rate = got as f64 / given as f64;
    let small_rate = a as f64 / small as f64;
    let i = match ask.mode {
        Direction::ExactIn => 1.0 - rate / small_rate,
        Direction::ExactOut => 1.0 - small_rate / rate,
    };
    i.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::{MarketPools, PoolSnapshot};
    use dad_pool_types::{Atoms, Closure, State, V4Closure, V4State};

    #[test]
    fn routes_the_book_forward_but_keeps_exact_out_direct() {
        let address = |n| Address::new_from_array([n; 32]);
        let (input, mid, output) = (address(1), address(2), address(3));
        let pool = |key: Address, a: Address, b: Address, output_reserve| PoolSnapshot {
            pool: key.to_string(), venue: "RaydiumV4".into(),
            base_mint: Some(a.to_string()), quote_mint: Some(b.to_string()),
            pos: Some([10, 0, 0]), closed: false,
            state: Some(serde_json::to_value(State::RaydiumV4(V4State {
                coin_reserve: Atoms(100_000), pc_reserve: Atoms(output_reserve),
                coin_vault: None, pc_vault: None,
            })).unwrap()),
            closure: Some(serde_json::to_value(Closure::RaydiumV4(V4Closure {
                base_vault: address(41).to_string(), quote_vault: address(42).to_string(),
                base_mint: a.to_string(), quote_mint: b.to_string(),
                base_decimals: 6, quote_decimals: 6,
            })).unwrap()),
            closure_hash: None, closure_pos: Some([10, 0, 0]),
        };
        let mut book = Book::new();
        book.apply_snapshot(&input, &MarketPools {
            settled: true, pending: vec![], retry_after_ms: None, origin: "local".into(),
            pools: vec![
                pool(address(4), input, output, 100_000),
                pool(address(5), input, mid, 100_000),
                pool(address(6), mid, output, 200_000),
            ],
            configs: Default::default(), mints: Default::default(),
        });
        let mut ask = Ask { input, output, amount: 1_000, mode: Direction::ExactIn, slippage_bps: 100, only_direct: false };
        let best = route(&book, &ask).unwrap();
        assert_eq!(best.steps.iter().map(|s| s.pool).collect::<Vec<_>>(), [address(5), address(6)]);
        assert_eq!(best.steps[0].out_amount, best.steps[1].in_amount);
        ask.only_direct = true;
        assert_eq!(route(&book, &ask).unwrap().steps[0].pool, address(4));
        ask.only_direct = false;
        ask.mode = Direction::ExactOut;
        let exact_out = route(&book, &ask).unwrap();
        assert_eq!((exact_out.steps.len(), exact_out.out_amount), (1, ask.amount));
    }
}
