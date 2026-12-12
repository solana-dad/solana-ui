//! **The build**: a route of the book into an unsigned transaction, by the
//! router's assembler (`dad_assembler::build`): each step's pool pinned in
//! the router's market as the search priced it, the `swap` program's deploy
//! as the chain holds it, the wallet's own accounts the legs read. The
//! blockhash is the caller's.

use std::collections::HashMap;

use dad_assembler::{Declined, Fact, Planned, Priority, Request, WalletFacts};
use dad_search::market::{Market, Pinned};
use dad_tx::wire::{self, Version};
use dad_venue::{Account as ChainAccount, AccountMeta, Accounts, Address, Held, Instruction};

use crate::book::{Account, Book};
use crate::route::Route;
use crate::wallets::TokenAccount;

/// A blockhash and how long it lives.
#[derive(Debug, Clone)]
pub struct Blockhash {
    pub hash: [u8; 32],
    pub last_valid_block_height: u64,
    pub slot: u64,
}

/// What a build takes besides the route.
#[derive(Debug, Clone)]
pub struct BuildAsk {
    pub user: Address,
    /// The wallet's accounts known to be on chain: its associated token
    /// accounts the wallet's inventory shows.
    pub known: Vec<Address>,
    /// The wallet's own accounts the legs read ([`trader_reads`]), as read.
    pub trader_accounts: Vec<(Address, Account)>,
    /// The priority fee, in lamports.
    pub priority_lamports: u64,
    /// `None`: v0 when it fits, v1 otherwise.
    pub version: Option<Version>,
    pub blockhash: Blockhash,
}

/// **A swap, built**: its instructions, the unsigned transaction and what it
/// declares.
#[derive(Debug, Clone)]
pub struct Built {
    pub instructions: Vec<Instruction>,
    /// The place of the `swap` program's instruction among them.
    pub swap_at: usize,
    pub version: Version,
    pub compute_units: u32,
    pub loaded_bytes: u32,
    pub priority_lamports: u64,
    /// The least the swap delivers, and the most it takes.
    pub min_return: u64,
    pub max_amount_in: u64,
    /// The unsigned transaction.
    pub wire: Vec<u8>,
    pub last_valid_block_height: u64,
}

/// Why a route is not built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// The `swap` program's deploy, the chain's clock or the rent are not
    /// read yet.
    NotReady(&'static str),
    /// A step's pool is not held any more.
    PoolGone(Address),
    /// The assembler declined, with its word and its reason.
    Declined(Declined),
    /// The bytes do not go on the wire.
    Wire(&'static str),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::NotReady(what) => write!(f, "not ready: {what}"),
            BuildError::PoolGone(p) => write!(f, "the pool {p} is not held"),
            BuildError::Declined(d) => write!(f, "{}: {d:?}", d.label()),
            BuildError::Wire(why) => write!(f, "wire: {why}"),
        }
    }
}

/// The wallet's own accounts the legs of `route` read (a venue's volume
/// account of the trader): what the build reads with the wallet's accounts.
pub fn trader_reads(book: &Book, route: &Route, user: &Address) -> Vec<Address> {
    let market = book.market();
    let mut out = Vec::new();
    for s in route.found.steps.iter() {
        if let Some(pin) = market.pool_id(&s.pool).and_then(|id| market.pool(id)) {
            for k in pin.held().pool.trader_reads(user) {
                if !out.contains(&k) {
                    out.push(k);
                }
            }
        }
    }
    out
}

/// What the wallet's inventory says of its accounts.
struct Facts<'a>(&'a [Address]);

impl WalletFacts for Facts<'_> {
    fn fact(&self, account: &Address) -> Fact {
        if self.0.contains(account) {
            Fact::Exists
        } else {
            Fact::NotKnown
        }
    }
}

/// A step's accounts: the wallet's own as read for this build, then the
/// market's moment the pool was priced on.
struct Over<'a> {
    trader: &'a HashMap<Address, Held>,
    held: &'a dyn Accounts,
}

impl Accounts for Over<'_> {
    fn get(&self, key: &Address) -> Held {
        match self.trader.get(key) {
            Some(h) => h.clone(),
            None => self.held.get(key),
        }
    }
}

/// The unsigned transaction of `route` for `a.user`.
pub fn build(book: &Book, route: &Route, a: &BuildAsk) -> Result<Built, BuildError> {
    let market = book.market();
    let deploy = book.deploy.as_ref().ok_or(BuildError::NotReady("the swap program's config"))?;
    let clock = market.clock().ok_or(BuildError::NotReady("the chain's clock"))?;
    let rent = match book.account(&dad_token::address::RENT_SYSVAR) {
        Some(Account::Present { account, .. }) => dad_token::rent::lamports_per_byte(&account.data),
        _ => None,
    }
    .ok_or(BuildError::NotReady("the rent"))?;
    let mut pins = Vec::with_capacity(route.found.steps.len());
    for s in route.found.steps.iter() {
        let pin = market
            .pool_id(&s.pool)
            .and_then(|id| market.pool(id))
            .ok_or(BuildError::PoolGone(s.pool))?;
        pins.push(pin);
    }
    let trader: HashMap<Address, Held> = a
        .trader_accounts
        .iter()
        .map(|(k, acc)| {
            let h = match acc {
                Account::Present { account, .. } => Held::Present(account.clone()),
                Account::Absent { .. } => Held::Absent,
            };
            (*k, h)
        })
        .collect();
    let overs: Vec<(&dyn dad_venue::Pool, Over<'_>)> = pins
        .iter()
        .map(|pin| {
            let h = pin.held();
            (h.pool, Over { trader: &trader, held: h.accounts })
        })
        .collect();
    let facts = Facts(&a.known);
    let routes = [route.found];
    let attempt = |version: Version| {
        let req = Request {
            trader: a.user,
            recipient: a.user,
            payer: a.user,
            mode: route.ask.mode,
            slippage_bps: route.ask.slippage_bps,
            min_profit: None,
            fee: None,
            tip: None,
            priority: if a.priority_lamports > 0 { Priority::Total(a.priority_lamports) } else { Priority::None },
            wrap_sol: true,
            version,
            deploy,
            images: &[],
            blockhash: Some(a.blockhash.hash),
            wallet: &facts,
            clock: &clock,
            rent,
        };
        let mut held = overs.iter().map(|(p, o)| (*p, o as &dyn Accounts));
        Planned::with_routes(&routes, || held.next(), |planned| {
            dad_assembler::build(planned, &req, &mut dad_assembler::BuildScratch::new())
        })
    };
    let (built, version) = match a.version {
        Some(v) => (attempt(v), v),
        None => match attempt(Version::V0) {
            Err(Declined::WireLimit) => (attempt(Version::V1), Version::V1),
            other => (other, Version::V0),
        },
    };
    let b = built.map_err(BuildError::Declined)?;
    Ok(Built {
        swap_at: usize::from(b.swaps.first().copied().unwrap_or(0)),
        version,
        compute_units: b.compute_units,
        loaded_bytes: b.config.loaded_accounts_data_size_limit.unwrap_or(b.loaded_bytes),
        priority_lamports: b.priority_lamports,
        min_return: b.min_return,
        max_amount_in: b.max_amount_in,
        wire: b.transaction.ok_or(BuildError::Wire("no bytes written"))?,
        instructions: b.instructions,
        last_valid_block_height: a.blockhash.last_valid_block_height,
    })
}

/// Only positively seen, canonical ATAs of the route. An empty or partial
/// inventory proves no absence, and wSOL wrapping keeps its normal setup.
pub(crate) fn ata_hints(user: &Address, mints: impl IntoIterator<Item = Address>, accounts: &[(String, TokenAccount)]) -> Vec<Address> {
    let mut hints = Vec::new();
    for mint in mints.into_iter().filter(|m| *m != crate::WSOL) {
        let name = mint.to_string();
        for (key, a) in accounts.iter().filter(|(_, a)| a.mint == name) {
            if !crate::wallets::TOKEN_PROGRAMS.contains(&a.program.as_str()) { continue; }
            let Ok(program) = a.program.parse() else { continue };
            let Some(ata) = dad_token::pda::ata(user, &program, &mint) else { continue };
            if *key == ata.to_string() && !hints.contains(&ata) { hints.push(ata); }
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
        let ata = dad_token::pda::ata(user, &program, mint)?.to_string();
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
        accounts: vec![
            AccountMeta::new(*from, false),
            AccountMeta::new_readonly(g.mint, false),
            AccountMeta::new(*to, false),
            AccountMeta::new_readonly(*owner, true),
        ],
        data,
    }
}

/// `built` with the stray tokens moved into the wallet's associated account
/// right before the swap: the same blockhash, the compute raised for them.
pub fn gather(mut built: Built, g: &Gather, a: &BuildAsk) -> Result<Built, String> {
    let user = a.user;
    let ata = dad_token::pda::ata(&user, &g.program, &g.mint).ok_or("no associated account")?;
    let before = &built.instructions[..built.swap_at];
    let created = before.iter().any(|ix| {
        ix.program_id == dad_token::address::ASSOCIATED_TOKEN_PROGRAM
            && ix.accounts.get(1).is_some_and(|m| m.pubkey == ata)
    });
    let mut setup = Vec::new();
    if !created && !a.known.contains(&ata) {
        if let Some((ix, _)) = dad_tx::ix::create_associated_account(&user, &user, &g.mint, &g.program, &()) {
            setup.push(ix);
        }
    }
    setup.extend(g.from.iter().map(|(from, atoms)| transfer_checked(g, from, *atoms, &ata, &user)));
    let n = g.from.len() as u32;
    built.compute_units = built
        .compute_units
        .saturating_add(GATHER_CU * (n + 1))
        .min(dad_tx::budget::COMPUTE_UNITS_MOST);
    built.loaded_bytes = built.loaded_bytes.saturating_add(GATHER_LOADED * n);
    let at = built.swap_at;
    let added = setup.len();
    built.instructions.splice(at..at, setup);
    built.swap_at += added;
    built.wire = rewire(&built, &user, &a.blockhash.hash)?;
    Ok(built)
}

/// The transaction of `built`'s instructions again, its budget as `built`
/// declares it now.
fn rewire(built: &Built, user: &Address, blockhash: &[u8; 32]) -> Result<Vec<u8>, String> {
    let budget = dad_token::address::COMPUTE_BUDGET_PROGRAM;
    let unsigned = match built.version {
        Version::V0 => {
            let mut ixs = dad_tx::ix::compute_budget(built.compute_units, built.priority_lamports);
            ixs.extend(built.instructions.iter().filter(|ix| ix.program_id != budget).cloned());
            wire::v0(user, &ixs, blockhash)
        }
        Version::V1 => {
            let config = wire::Config::budget(built.compute_units, built.loaded_bytes, built.priority_lamports);
            wire::v1(user, &built.instructions, blockhash, &config)
        }
    };
    unsigned
        .and_then(wire::Unsigned::within_limit)
        .map(wire::Unsigned::into_bytes)
        .map_err(|e| format!("the gathered swap does not go on the wire: {}", e.label()))
}

/// The holding of an account as the chain says it, for the build.
pub fn held_of(a: &Account) -> Held {
    match a {
        Account::Present { account, .. } => Held::Present(ChainAccount::clone(account)),
        Account::Absent { .. } => Held::Absent,
    }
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
        let ata = dad_token::pda::ata(&user, &program, &mint).unwrap();
        let held = vec![
            (ata.to_string(), acct(&mint, 0)),
            (uniq(4).to_string(), acct(&mint, 150)),
            (dad_token::pda::ata(&user, &program, &other).unwrap().to_string(), acct(&other, 20)),
        ];
        assert_eq!(ata_hints(&user, [mint, mint], &held), vec![ata]);
        assert!(ata_hints(&user, [mint], &[]).is_empty());
    }

    #[test]
    fn tokens_outside_the_ata_are_gathered() {
        let user = uniq(1);
        let mint = uniq(2);
        let program: Address = T22.parse().unwrap();
        let ata = dad_token::pda::ata(&user, &program, &mint).unwrap();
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
