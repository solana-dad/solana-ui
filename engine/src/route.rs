//! **The route**: what a swap pays on the pools the book holds.
//!
//! The rules are `getQuote`'s, on the client's book in
//! place of the server's maps: every pool of the pair and, unless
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
                let better = best.as_ref().is_none_or(|(_, b, _)| match mode {
                    Direction::ExactIn => q.amount > b.amount,
                    Direction::ExactOut => q.amount < b.amount,
                });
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
    let direct = legs(&ctx, ask.input, ask.output, &mut refused);
    candidates += direct.len();
    let mut routes: Vec<Vec<Picked<'_>>> = Vec::new();
    if let Some((leg, q, state_slot)) = best(&ctx, &direct, ask.input, ask.amount, ask.mode, &mut refused) {
        routes.push(vec![Picked {
            leg,
            input: ask.input,
            output: ask.output,
            in_amount: if ask.mode == Direction::ExactIn {
                ask.amount
            } else {
                q.amount
            },
            quoted: q,
            state_slot,
        }]);
    }
    let mut two: Vec<(Vec<Leg>, Vec<Leg>, Address)> = Vec::new();
    if !ask.only_direct && ask.mode == Direction::ExactIn {
        for m in middles(book, ask) {
            if m == ask.input || m == ask.output {
                continue;
            }
            // A middle mint is a route only where both of its pairs have a
            // pool: the refusals of one step without the other say nothing
            // of this pair.
            let (mut r1, mut r2) = (Vec::new(), Vec::new());
            let first = legs(&ctx, ask.input, m, &mut r1);
            let second = legs(&ctx, m, ask.output, &mut r2);
            if (first.is_empty() && r1.is_empty()) || (second.is_empty() && r2.is_empty()) {
                continue;
            }
            for r in r1.into_iter().chain(r2) {
                if !refused.iter().any(|x| x.pool == r.pool) {
                    refused.push(r);
                }
            }
            if first.is_empty() || second.is_empty() {
                continue;
            }
            candidates += first.len() + second.len();
            two.push((first, second, m));
        }
    }
    for (first, second, m) in &two {
        let Some((l1, q1, slot1)) = best(&ctx, first, ask.input, ask.amount, Direction::ExactIn, &mut refused) else {
            continue;
        };
        let Some((l2, q2, slot2)) = best(&ctx, second, *m, q1.amount, Direction::ExactIn, &mut refused) else {
            continue;
        };
        routes.push(vec![
            Picked {
                leg: l1,
                input: ask.input,
                output: *m,
                in_amount: ask.amount,
                quoted: q1,
                state_slot: slot1,
            },
            Picked {
                leg: l2,
                input: *m,
                output: ask.output,
                in_amount: q1.amount,
                quoted: q2,
                state_slot: slot2,
            },
        ]);
    }

    let end = |r: &Vec<Picked<'_>>| r.last().map_or(0, |s| s.quoted.amount);
    let chosen = match ask.mode {
        Direction::ExactIn => routes.into_iter().max_by_key(end),
        Direction::ExactOut => routes.into_iter().min_by_key(end),
    };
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
        Direction::ExactIn => (ask.amount, end(&chosen)),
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
