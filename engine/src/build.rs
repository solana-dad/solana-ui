//! **The build**: a route of the book into an unsigned transaction, with the
//! same steps as the solana.dad server's `buildSwap`: each
//! step's pool from the hub window or the book, the venue configs, the mints
//! and the `swap` program's config from the accounts the book holds, then
//! `dad_swapbuild::swap::build`. The blockhash is the caller's.

use dad_pool_types::Atoms;
use dad_swapbuild::decline::{BuildError, Decline, NotReady, NotReadyReason, Reason};
use dad_swapbuild::native::{Built, ClosureSource, Priority, TxVersion, UserAccount};
use dad_swapbuild::plan::{self, QuoteResponse, RoutePlanStep, SwapInfo};
use dad_swapbuild::ix::tx::{
    create_ata_idempotent_ix, r, rs, unsigned_v0_wire, unsigned_v1_wire, w, TransactionConfig,
};
use dad_swapbuild::native::{priority_of, serialize_as, v0_budget};
use dad_swapbuild::swap::{RouteHop, SwapDeploy, SwapRequest};
use dad_swapbuild::{Address, Direction, Hash, Instruction};

use crate::book::{Account, Book};
use crate::route::Route;
use crate::wallets::TokenAccount;

/// A blockhash and how long it lives.
#[derive(Debug, Clone)]
pub struct Blockhash {
    pub hash: Hash,
    pub last_valid_block_height: u64,
    pub slot: u64,
}

/// What a build takes besides the route.
#[derive(Debug, Clone)]
pub struct BuildAsk {
    pub user: Address,
    pub user_accounts: Vec<(Address, UserAccount)>,
    pub priority: Option<Priority>,
    /// `None`: v0 when it fits, v1 otherwise.
    pub tx_version: Option<TxVersion>,
    pub blockhash: Blockhash,
    pub rent_lamports_per_byte: u64,
}

/// The route as the `/quote` answer `buildSwap` takes, checked into a plan by
/// the same code the server checks a client's quote with.
pub fn plan_of(r: &Route) -> Result<plan::Plan, BuildError> {
    let q = QuoteResponse {
        input_mint: r.ask.input.to_string(),
        in_amount: Atoms(r.in_amount),
        output_mint: r.ask.output.to_string(),
        out_amount: Atoms(r.out_amount),
        other_amount_threshold: Some(Atoms(r.threshold)),
        swap_mode: match r.ask.mode {
            Direction::ExactIn => "ExactIn",
            Direction::ExactOut => "ExactOut",
        }
        .to_string(),
        slippage_bps: r.ask.slippage_bps,
        platform_fee: None,
        route_plan: r
            .steps
            .iter()
            .map(|s| RoutePlanStep {
                swap_info: SwapInfo {
                    amm_key: s.pool.to_string(),
                    input_mint: s.input.to_string(),
                    output_mint: s.output.to_string(),
                    in_amount: Atoms(s.in_amount),
                    out_amount: Atoms(s.out_amount),
                    walk_steps: s.walk_steps,
                },
                percent: Some(100),
                bps: None,
            })
            .collect(),
    };
    plan::from_quote(&q)
}

/// The unsigned transaction of `route` for `a.user`.
pub fn build(book: &Book, route: &Route, a: &BuildAsk) -> Result<Built, BuildError> {
    let plan = plan_of(route)?;
    let deploy = SwapDeploy::DADMM;

    enum Found<'b> {
        Hub(dad_pool_types::hub::HubVenue),
        Frame(&'b crate::book::Static, Option<&'b dad_pool_types::State>),
    }
    let mut found: Vec<Found<'_>> = Vec::with_capacity(plan.hops.len());
    for (at, (hop, step)) in plan.hops.iter().zip(&route.steps).enumerate() {
        if let Some(venue) = step.hub {
            found.push(Found::Hub(venue));
            continue;
        }
        let Some(p) = book.pool(&hop.amm_key) else {
            return Err(Decline::new(Reason::PoolUnknown, "the book holds no such pool")
                .at(at)
                .into());
        };
        let Some(stat) = &p.stat else {
            return Err(Decline::new(Reason::PoolUnknown, "no closure for this pool")
                .at(at)
                .into());
        };
        if p.state.as_ref().is_some_and(|s| s.closed) {
            return Err(Decline::new(Reason::PoolClosed, "the pool is complete or migrated")
                .at(at)
                .into());
        }
        found.push(Found::Frame(
            stat,
            p.state.as_ref().and_then(|s| s.state.as_ref()),
        ));
    }
    let uses_hub = found.iter().any(|f| matches!(f, Found::Hub(_)));
    if uses_hub && !book.hub_live() {
        return Err(NotReady::new(
            NotReadyReason::HubNotReady,
            "the hub window does not follow the server",
        )
        .into());
    }

    // The accounts the legs read: the venue configs of every frame step, the
    // `swap` config, and every mint of the route the book holds.
    let mut accounts: Vec<(Address, Vec<u8>)> = Vec::new();
    for (at, (f, hop)) in found.iter().zip(&plan.hops).enumerate() {
        let Found::Frame(stat, _) = f else {
            continue;
        };
        let static_part = dad_swapbuild::closure::from_frame(stat.venue, hop.amm_key, &stat.closure)
            .map_err(|d| d.at(at))?;
        for k in dad_swapbuild::config::config_accounts(&static_part, &hop.amm_key) {
            if accounts.iter().any(|(x, _)| *x == k) {
                continue;
            }
            match book.account(&k) {
                Some(Account::Present { data, .. }) => accounts.push((k, data.to_vec())),
                Some(Account::Absent { .. }) if stat.venue == dad_pool_types::Venue::Moonit => {
                    return Err(Decline::new(Reason::PoolClosed, "the Moonit curve account is closed")
                        .at(at)
                        .into());
                }
                Some(Account::Absent { .. }) => {
                    return Err(NotReady::new(
                        NotReadyReason::VenueConfigNotReady,
                        format!("{k} is not on chain"),
                    )
                    .into());
                }
                None => {
                    return Err(NotReady::new(
                        NotReadyReason::VenueConfigNotReady,
                        format!("{k} is not held yet"),
                    )
                    .into());
                }
            }
        }
    }
    match book.account(&deploy.config) {
        Some(Account::Present { data, .. }) => accounts.push((deploy.config, data.to_vec())),
        Some(Account::Absent { .. }) => {
            return Err(Decline::new(
                Reason::ProgramNotDeployed,
                "the swap program's config is not on chain",
            )
            .into());
        }
        None => {
            return Err(NotReady::new(
                NotReadyReason::VenueConfigNotReady,
                format!("{} is not held yet", deploy.config),
            )
            .into());
        }
    }
    for hop in &plan.hops {
        for m in [hop.input_mint, hop.output_mint] {
            if accounts.iter().any(|(x, _)| *x == m) {
                continue;
            }
            if let Some(Account::Present { data, .. }) = book.account(&m) {
                accounts.push((m, data.to_vec()));
            }
        }
    }

    let hops: Vec<RouteHop<'_>> = found
        .iter()
        .map(|f| match f {
            Found::Hub(venue) => RouteHop::Hub { venue: *venue },
            Found::Frame(stat, state) => RouteHop::Frame {
                venue: stat.venue,
                closure: &stat.closure,
                closure_source: ClosureSource::Ram,
                state: *state,
            },
        })
        .collect();
    let data = |k: &Address| match book.hub.key(&k.to_string()) {
        Some(dad_pool_types::hub::HubKey::Present(h)) => Some(h.data.clone()),
        _ => None,
    };
    let known = |k: &Address| book.hub.key(&k.to_string()).is_some();
    let hub_source = dad_swapbuild::hub::HubSource {
        data: &data,
        known: &known,
    };
    dad_swapbuild::swap::build(&SwapRequest {
        user: a.user,
        plan: &plan,
        hops: &hops,
        hub: uses_hub.then_some(&hub_source),
        deploy,
        accounts: &accounts,
        user_accounts: &a.user_accounts,
        priority: a.priority,
        tip: None,
        tx_version: a.tx_version,
        blockhash: a.blockhash.hash.clone(),
        last_valid_block_height: a.blockhash.last_valid_block_height,
        blockhash_slot: a.blockhash.slot,
        rent_lamports_per_byte: a.rent_lamports_per_byte,
    })
}

/// Only positively seen, canonical ATAs of the route. An empty or partial
/// inventory proves no absence, and wSOL wrapping keeps its normal setup.
pub(crate) fn ata_hints(user: &Address, mints: impl IntoIterator<Item = Address>, accounts: &[(String, TokenAccount)]) -> Vec<(Address, UserAccount)> {
    let mut hints = Vec::new();
    for mint in mints.into_iter().filter(|m| *m != crate::WSOL) {
        let name = mint.to_string();
        for (key, a) in accounts.iter().filter(|(_, a)| a.mint == name) {
            if !crate::wallets::TOKEN_PROGRAMS.contains(&a.program.as_str()) { continue; }
            let Ok(program) = a.program.parse() else { continue };
            let ata = dad_swapbuild::pda::ata(user, &program, &mint);
            let hint = (ata, UserAccount::Exists);
            if *key == ata.to_string() && !hints.contains(&hint) { hints.push(hint); }
        }
    }
    hints
}

/// The most stray accounts one transaction gathers: the rest waits for the
/// next sell.
const GATHER_MAX: usize = 4;
/// What one `TransferChecked` costs in compute units, either token program,
/// with room for an extension.
const GATHER_CU: u32 = 15_000;
/// Bytes a stray account adds to the loaded-accounts limit v1 declares.
const GATHER_LOADED: u32 = 1_024;

/// Tokens a wallet holds outside the associated token account every venue
/// takes them from (received to another account, or bought elsewhere): moved
/// into it, in the sell's own transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gather {
    pub mint: Address,
    pub program: Address,
    pub decimals: u8,
    /// The stray accounts and what each holds, the largest first.
    pub from: Vec<(Address, u64)>,
}

impl Gather {
    /// What to move for a wallet to hold `need` atoms of `mint` in its
    /// associated account: `None` when it does already, or holds nothing
    /// elsewhere.
    pub fn of(user: &Address, mint: &Address, accounts: &[(String, TokenAccount)], need: u64) -> Option<Gather> {
        let mint_key = mint.to_string();
        let held: Vec<&(String, TokenAccount)> = accounts.iter().filter(|(_, a)| a.mint == mint_key).collect();
        let first = held.first()?;
        let program: Address = first.1.program.parse().ok()?;
        let decimals = first.1.decimals;
        let ata = dad_swapbuild::pda::ata(user, &program, mint).to_string();
        let have = held.iter().find(|(k, _)| *k == ata).map_or(0, |(_, a)| a.atoms);
        if have >= need {
            return None;
        }
        let mut from: Vec<(Address, u64)> = held
            .iter()
            .filter(|(k, a)| *k != ata && a.atoms > 0)
            .filter_map(|(k, a)| Some((k.parse().ok()?, a.atoms)))
            .collect();
        if from.is_empty() {
            return None;
        }
        from.sort_by_key(|a| std::cmp::Reverse(a.1));
        from.truncate(GATHER_MAX);
        Some(Gather {
            mint: *mint,
            program,
            decimals,
            from,
        })
    }
}

/// `TransferChecked` (tag 12) of `atoms` from `from` to `to`, by `owner`.
fn transfer_checked(g: &Gather, from: &Address, atoms: u64, to: &Address, owner: &Address) -> Instruction {
    let mut data = Vec::with_capacity(10);
    data.push(12u8);
    data.extend_from_slice(&atoms.to_le_bytes());
    data.push(g.decimals);
    Instruction {
        program_id: g.program,
        accounts: vec![w(from), r(&g.mint), w(to), rs(owner)],
        data,
    }
}

/// `built` with the stray tokens moved into the wallet's associated account
/// right before the swap: the same blockhash, the compute raised for them,
/// the version chosen again.
pub fn gather(mut built: Built, g: &Gather, a: &BuildAsk) -> Result<Built, String> {
    let user = a.user;
    let ata = dad_swapbuild::pda::ata(&user, &g.program, &g.mint);
    let mut setup = built.setup_instructions.clone();
    let created = setup.iter().any(|ix| {
        ix.program_id == dad_signals::pubkeys::ATA_PROGRAM
            && ix.data == [1u8]
            && ix.accounts.get(1).is_some_and(|m| m.pubkey == ata)
    });
    if !created && !a.user_accounts.contains(&(ata, UserAccount::Exists)) {
        setup.push(create_ata_idempotent_ix(&user, &user, &g.mint, &g.program));
    }
    setup.extend(g.from.iter().map(|(from, atoms)| transfer_checked(g, from, *atoms, &ata, &user)));

    let n = g.from.len() as u32;
    let cu = built
        .compute_unit_limit
        .saturating_add(GATHER_CU * n)
        .min(dad_swapbuild::budget::CU_MAX);
    let loaded = built.loaded_accounts_data_size_limit.saturating_add(GATHER_LOADED * n);
    let (micro, lamports_v0, lamports_v1) = priority_of(a.priority, cu);

    let mut body = setup.clone();
    body.push(built.swap_instruction.clone());
    body.extend(built.cleanup_instruction.clone());
    body.extend(built.other_instructions.iter().cloned());
    let budget = v0_budget(cu, micro);
    let hash = a.blockhash.hash.clone();
    let with_budget = || {
        let mut v = budget.clone();
        v.extend(body.iter().cloned());
        v
    };
    let (version, wire) = serialize_as(
        a.tx_version,
        || unsigned_v0_wire(&user, &with_budget(), hash.clone()),
        || {
            let mut cfg = TransactionConfig::empty()
                .with_compute_unit_limit(cu)
                .with_loaded_accounts_data_size_limit(loaded);
            if lamports_v1 > 0 {
                cfg = cfg.with_priority_fee(lamports_v1);
            }
            unsigned_v1_wire(&user, &body, hash.clone(), cfg)
        },
    )
    .map_err(|d| BuildError::from(d).to_string())?;

    use base64::Engine;
    built.transaction = base64::engine::general_purpose::STANDARD.encode(&wire);
    built.wire_bytes = wire.len();
    built.compute_unit_limit = cu;
    built.loaded_accounts_data_size_limit = loaded;
    match version {
        dad_swapbuild::native::TxVersion::V0 => {
            built.priority_fee_lamports = lamports_v0;
            built.compute_budget_instructions = budget;
        }
        dad_swapbuild::native::TxVersion::V1 => {
            built.priority_fee_lamports = lamports_v1;
            built.compute_budget_instructions = Vec::new();
        }
    }
    built.tx_version = version;
    built.setup_instructions = setup;
    Ok(built)
}

#[cfg(test)]
mod gather_tests {
    use super::*;

    const T22: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";

    fn uniq(n: u8) -> Address {
        Address::new_from_array([n; 32])
    }

    fn acct(mint: &Address, atoms: u64) -> TokenAccount {
        TokenAccount {
            mint: mint.to_string(),
            atoms,
            decimals: 6,
            program: T22.to_string(),
        }
    }

    #[test]
    fn only_known_associated_accounts_of_route_mints_are_hints() {
        let user = uniq(1);
        let mint = uniq(2);
        let other = uniq(3);
        let program = T22.parse().unwrap();
        let ata = dad_swapbuild::pda::ata(&user, &program, &mint);
        let held = vec![
            (ata.to_string(), acct(&mint, 0)),
            (uniq(4).to_string(), acct(&mint, 150)),
            (dad_swapbuild::pda::ata(&user, &program, &other).to_string(), acct(&other, 20)),
        ];
        assert_eq!(ata_hints(&user, [mint, mint], &held), vec![(ata, UserAccount::Exists)]);
        assert!(ata_hints(&user, [mint], &[]).is_empty());
    }

    #[test]
    fn tokens_outside_the_ata_are_gathered() {
        let user = uniq(1);
        let mint = uniq(2);
        let program: Address = T22.parse().unwrap();
        let ata = dad_swapbuild::pda::ata(&user, &program, &mint);
        let stray = uniq(3);

        // The case that failed on chain: all in a stray, the ATA absent.
        let held = vec![(stray.to_string(), acct(&mint, 353_111_444_784))];
        let g = Gather::of(&user, &mint, &held, 353_111_444_784).unwrap();
        assert_eq!(g.from, vec![(stray, 353_111_444_784)]);
        assert_eq!((g.program, g.decimals), (program, 6));

        // Enough in the ATA: nothing to move.
        let held = vec![
            (ata.to_string(), acct(&mint, 500)),
            (stray.to_string(), acct(&mint, 100)),
        ];
        assert!(Gather::of(&user, &mint, &held, 500).is_none());
        // Short in the ATA: the stray follows.
        assert_eq!(Gather::of(&user, &mint, &held, 501).unwrap().from, vec![(stray, 100)]);
        // Nothing of the mint at all, or only an empty stray.
        assert!(Gather::of(&user, &uniq(9), &held, 1).is_none());
        let held = vec![(stray.to_string(), acct(&mint, 0))];
        assert!(Gather::of(&user, &mint, &held, 1).is_none());
    }
}
