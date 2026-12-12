//! **The route**: what a swap pays on the pools the book holds.
//!
//! The search is the router's own (`dad_search::route::quote`), on the
//! router's market of the pools the book holds ([`Book::market`]): every
//! pool of the pair and, unless `only_direct`, the routes of two steps
//! through wSOL, USDC, USDT or another coin the book holds a market of. Each
//! pool is priced by its venue's module on the accounts read from the chain,
//! and a route is served only where the assembler builds it on the `swap`
//! program's deploy. The same pools and the same ask give the router's own
//! answer.
//!
//! A call is a pure function of the book: no I/O.

use std::cell::RefCell;

use dad_assembler::{BuildScratch, Buildability, NoneKept, ShapeRequest};
use dad_search::guard::Limits;
use dad_search::market::Market;
use dad_search::route::{self as search, Answer, Buildable, NoAnswer, Scratch, Shape, VenueSet};
use dad_tx::wire::Version;
use dad_venue::Address;

use crate::book::Book;

/// The direction of a swap: what is exact.
pub use dad_venue::Mode as Direction;

/// The mints besides wSOL, USDC and USDT a route of two steps may cross, per
/// end of the pair ([`Book::middles`]): the engine holds their markets too.
pub const ROUTE_MIDDLES: usize = 4;

/// The most pool quotes one ask spends: the router's default.
const WORK: u32 = 1_024;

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
    /// The venue's identifier (`PumpSwap`, `OrcaWhirlpool`, …).
    pub label: &'static str,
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
    /// The price impact the router measured, as a fraction; 0 where nothing
    /// measured one.
    pub impact: f64,
    /// The chain slot the clock of the quote was at.
    pub context_slot: u64,
    /// The search's route, as the build takes it.
    pub(crate) found: search::Route,
}

/// A pool that gave no number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub pool: Address,
    pub label: &'static str,
    /// The refusal's word (`not_held`, `no_depth`, …).
    pub refusal: &'static str,
}

/// Why there is no route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoRoute {
    /// The two mints are one.
    SameMint,
    Zero,
    /// The book holds no pool of the pair, directly or through a middle mint.
    NoPool,
    /// A pool's accounts or the chain's clock are not held yet: they come
    /// with the stream.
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

/// The venue's identifier at its place in the market.
fn label_of(_book: &Book, venue: dad_search::market::VenueIx) -> &'static str {
    dad_vault::venues::ALL
        .get(usize::from(venue.0))
        .map_or("", |v| v.info().name)
}

/// A search that serves every route: before the `swap` program's deploy is
/// read, nothing tells a route that does not build.
struct Unchecked;

impl Buildable for Unchecked {
    fn shape(&self, _routes: &[search::Route], _ask: &search::Ask) -> Result<Shape, &'static str> {
        Ok(Shape {
            keys: 0,
            compute_units: 0,
            loaded_bytes: 0,
            wire_bytes: 0,
            spend: None,
        })
    }
}

/// The search's ask of `ask`.
fn search_ask(ask: &Ask) -> search::Ask {
    search::Ask {
        input: ask.input,
        output: ask.output,
        amount: ask.amount,
        mode: ask.mode,
        slippage_bps: ask.slippage_bps,
        max_steps: if ask.only_direct { 1 } else { 2 },
        venues: VenueSet::ALL,
        split: false,
        deposit: None,
        reserve_keys: 0,
        // The trader sees the impact and the fees before a swap: what a
        // route costs is theirs to judge, as it was before the router.
        limits: Limits::NONE,
        work: WORK,
        until: None,
        sample_deep: false,
    }
}

/// The router's answer to `ask` on the book.
#[allow(clippy::result_large_err)]
pub(crate) fn answer(book: &Book, ask: &search::Ask) -> Result<Answer, NoAnswer> {
    let market = book.market();
    let mut scratch = Scratch::new();
    let (Some(deploy), Some(clock)) = (book.deploy.as_ref(), market.clock()) else {
        return search::quote(market, &Unchecked, ask, None, &mut scratch);
    };
    let build = RefCell::new(BuildScratch::new());
    let buildable = Buildability {
        market,
        request: ShapeRequest {
            mode: ask.mode,
            slippage_bps: ask.slippage_bps,
            fee: None,
            tip: false,
            another_recipient: false,
            wrap_sol: true,
            version: Version::V1,
            deploy,
            reserve_keys: ask.reserve_keys,
            clock: &clock,
        },
        kept: &NoneKept,
        scratch: &build,
    };
    search::quote(market, &buildable, ask, None, &mut scratch)
}

/// The best route of `ask` on the book.
pub fn route(book: &Book, ask: &Ask) -> Result<Route, NoRoute> {
    if ask.input == ask.output {
        return Err(NoRoute::SameMint);
    }
    if ask.amount == 0 {
        return Err(NoRoute::Zero);
    }
    match answer(book, &search_ask(ask)) {
        Ok(a) => Ok(route_of(book, ask, &a)),
        Err(no) => Err(no_route(book, ask, &no)),
    }
}

fn route_of(book: &Book, ask: &Ask, a: &Answer) -> Route {
    let found = a.routes.iter().next().copied().unwrap_or_default();
    let steps = found
        .steps
        .iter()
        .map(|s| Step {
            pool: s.pool,
            label: label_of(book, s.venue),
            input: s.input,
            output: s.output,
            in_amount: s.amount_in,
            out_amount: s.amount_out,
            fee_amount: s.fee_amount,
            fee_mint: s.fee_mint,
            walk_steps: s.walk_steps,
            state_slot: s.state_slot,
        })
        .collect();
    Route {
        ask: *ask,
        steps,
        in_amount: a.amount_in,
        out_amount: a.amount_out,
        threshold: a.threshold,
        impact: a.measured.impact.map_or(0., |i| f64::from(i.bps) / 10_000.),
        context_slot: a.context_slot,
        found,
    }
}

/// The pools of the pair the book names that the market could not open
/// for an account it does not hold yet.
fn not_held(book: &Book, ask: &Ask) -> Vec<Refused> {
    let mut out = Vec::new();
    for m in [ask.input, ask.output] {
        for (pool, p) in book.pools_of(&m) {
            let refused = matches!(book.refusal(pool), Some(dad_venue::Refusal::NotHeld(_)));
            let unopened = book.market().pool_id(pool).is_none() && !p.closed;
            if (refused || unopened) && !out.iter().any(|r: &Refused| r.pool == *pool) {
                out.push(Refused {
                    pool: *pool,
                    label: "",
                    refusal: "not_held",
                });
            }
        }
    }
    out
}

fn no_route(book: &Book, ask: &Ask, no: &NoAnswer) -> NoRoute {
    let refusals = |list: &[search::PoolRefusal]| -> Vec<Refused> {
        list.iter()
            .map(|r| Refused {
                pool: r.pool,
                label: label_of(book, r.venue),
                refusal: r.why.label(),
            })
            .collect()
    };
    match no {
        NoAnswer::ZeroAmount => NoRoute::Zero,
        NoAnswer::Fetching(_) | NoAnswer::Gated | NoAnswer::GatedPast { .. } => {
            NoRoute::NotHeld(not_held(book, ask))
        }
        NoAnswer::NoRoute | NoAnswer::FilteredOut => {
            let waiting = not_held(book, ask);
            if waiting.is_empty() {
                NoRoute::NoPool
            } else {
                NoRoute::NotHeld(waiting)
            }
        }
        NoAnswer::Refused(r) => {
            let list = refusals(std::slice::from_ref(r));
            if matches!(r.why, search::Unpriced::Refused(dad_venue::Refusal::NotHeld(_))) {
                NoRoute::NotHeld(list)
            } else {
                NoRoute::Refused(list)
            }
        }
        _ => NoRoute::Refused(Vec::new()),
    }
}

