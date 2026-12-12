//! **Sends and burns**: SOL or a token out of a wallet of the vault, to
//! another wallet or burned, built here on the wallet's token accounts as the
//! streams hold them. The device reads the bytes by rules of their own
//! (`dad_vault::send`) and signs only once the trader approves what it read
//! there: the amount, the mint, the recipient.
//!
//! A token is taken from the wallet's associated account first, then from
//! its other accounts of the mint, the largest first; it goes to the
//! recipient's associated account, created in the same transaction when it
//! is not there (the wallet pays its rent). An account a send or a burn of
//! everything empties may be closed after it, its rent back to the wallet.

use dad_tx::ix::{close_account, compute_budget, create_associated_account, transfer};
use dad_tx::wire::MAX_BYTES_V0 as MAX_TX_BYTES;
use dad_venue::{AccountMeta, Address, Instruction};

use crate::build::Blockhash;
use crate::wallets::TokenAccount;

/// What leaves a wallet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendAsk {
    /// Lamports to `to`.
    Sol { to: Address, lamports: u64 },
    /// Atoms of `mint` to `to`'s associated account. With `close`, the
    /// wallet's accounts the send empties are closed.
    Token {
        mint: Address,
        to: Address,
        atoms: u64,
        close: bool,
    },
    /// Atoms of `mint` burned; `close` as a send's.
    Burn { mint: Address, atoms: u64, close: bool },
}

impl SendAsk {
    pub fn mint(&self) -> Option<&Address> {
        match self {
            SendAsk::Sol { .. } => None,
            SendAsk::Token { mint, .. } | SendAsk::Burn { mint, .. } => Some(mint),
        }
    }
}

/// The most of the wallet's accounts of a mint one transaction takes from.
const SOURCES_MAX: usize = 6;
/// Compute units: a SOL transfer and the budget's own instructions; the
/// recipient's account created; a move or a burn; a close. A million over
/// [`SOL_CU`] is whole, so a SOL send bids exactly the priority fee asked: a
/// send of everything but the fee leaves the wallet at zero, not under its
/// rent.
const SOL_CU: u32 = 2_000;
const OPEN_CU: u32 = 40_000;
const TAKE_CU: u32 = 15_000;
const CLOSE_CU: u32 = 5_000;

/// What a send or a burn takes from: the mint's token program and decimals,
/// and each of the wallet's accounts with what it gives and whether that
/// empties it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    pub program: Address,
    pub decimals: u8,
    pub from: Vec<(Address, u64, bool)>,
}

/// The wallet's accounts of a mint that a send or a burn of `atoms` takes
/// from: the associated account first, then the others, the largest first.
pub fn sources(user: &Address, mint: &Address, accounts: &[(String, TokenAccount)], atoms: u64) -> Result<Sources, String> {
    let mint_key = mint.to_string();
    let mut held: Vec<(Address, &TokenAccount)> = accounts
        .iter()
        .filter(|(_, a)| a.mint == mint_key && a.atoms > 0)
        .filter_map(|(k, a)| Some((k.parse().ok()?, a)))
        .collect();
    let first = held.first().ok_or("the wallet holds none of it")?;
    let program: Address = first.1.program.parse().map_err(|_| "its token program does not read".to_string())?;
    let decimals = first.1.decimals;
    let ata = dad_token::pda::ata(user, &program, mint).ok_or("no associated account")?;
    held.sort_by(|a, b| (b.0 == ata).cmp(&(a.0 == ata)).then(b.1.atoms.cmp(&a.1.atoms)));
    let mut left = atoms;
    let mut out = Vec::new();
    for (key, a) in held {
        if left == 0 {
            break;
        }
        let take = a.atoms.min(left);
        left -= take;
        out.push((key, take, take == a.atoms));
    }
    if left > 0 {
        return Err("the wallet holds less than that".into());
    }
    if out.len() > SOURCES_MAX {
        return Err(format!("it is spread over more than {SOURCES_MAX} accounts of the wallet"));
    }
    Ok(Sources {
        program,
        decimals,
        from: out,
    })
}

fn w(k: &Address) -> AccountMeta {
    AccountMeta::new(*k, false)
}

fn r(k: &Address) -> AccountMeta {
    AccountMeta::new_readonly(*k, false)
}

fn rs(k: &Address) -> AccountMeta {
    AccountMeta::new_readonly(*k, true)
}

/// A `*Checked` token instruction: the tag, the atoms, the decimals.
fn checked(program: &Address, tag: u8, accounts: Vec<AccountMeta>, atoms: u64, decimals: u8) -> Instruction {
    let mut data = Vec::with_capacity(10);
    data.push(tag);
    data.extend_from_slice(&atoms.to_le_bytes());
    data.push(decimals);
    Instruction {
        program_id: *program,
        accounts,
        data,
    }
}

/// The unsigned v0 transaction of `ask` for `user`, on `blockhash`, bidding
/// `priority_lamports`.
pub fn build(
    user: &Address,
    ask: &SendAsk,
    accounts: &[(String, TokenAccount)],
    blockhash: &Blockhash,
    priority_lamports: u64,
) -> Result<Vec<u8>, String> {
    let mut body: Vec<Instruction> = Vec::new();
    let cu = match ask {
        SendAsk::Sol { to, lamports } => {
            body.push(transfer(user, to, *lamports));
            SOL_CU
        }
        SendAsk::Token { mint, to, atoms, close } => {
            let Sources { program, decimals, from } = sources(user, mint, accounts, *atoms)?;
            let dest = dad_token::pda::ata(to, &program, mint).ok_or("the recipient has no associated account")?;
            let (open, _) = create_associated_account(user, to, mint, &program, &())
                .ok_or("the recipient has no associated account")?;
            body.push(open);
            let mut closes = 0;
            for (src, take, emptied) in &from {
                body.push(checked(&program, 12, vec![w(src), r(mint), w(&dest), rs(user)], *take, decimals));
                if *close && *emptied {
                    body.push(close_account(&program, src, user, user));
                    closes += 1;
                }
            }
            OPEN_CU + TAKE_CU * from.len() as u32 + CLOSE_CU * closes
        }
        SendAsk::Burn { mint, atoms, close } => {
            let Sources { program, decimals, from } = sources(user, mint, accounts, *atoms)?;
            let mut closes = 0;
            for (src, take, emptied) in &from {
                body.push(checked(&program, 15, vec![w(src), w(mint), rs(user)], *take, decimals));
                if *close && *emptied {
                    body.push(close_account(&program, src, user, user));
                    closes += 1;
                }
            }
            TAKE_CU * from.len() as u32 + CLOSE_CU * closes
        }
    };
    let mut all = compute_budget(cu, priority_lamports);
    all.extend(body);
    let wire = dad_tx::wire::v0(user, &all, &blockhash.hash).map_err(|e| e.label().to_string())?.into_bytes();
    if wire.len() > MAX_TX_BYTES {
        return Err(format!("{} bytes, over the {MAX_TX_BYTES} a transaction holds", wire.len()));
    }
    Ok(wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPL: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

    fn uniq(n: u8) -> Address {
        Address::new_from_array([n; 32])
    }

    fn acct(mint: &Address, atoms: u64) -> TokenAccount {
        TokenAccount {
            mint: mint.to_string(),
            atoms,
            decimals: 6,
            program: SPL.to_string(),
        }
    }

    fn hash() -> Blockhash {
        Blockhash {
            hash: [7; 32],
            last_valid_block_height: 100,
            slot: 1,
        }
    }

    #[test]
    fn the_associated_account_goes_first_then_the_largest() {
        let (user, mint) = (uniq(1), uniq(2));
        let ata = dad_token::pda::ata(&user, &SPL.parse().unwrap(), &mint).unwrap();
        let held = vec![
            (uniq(3).to_string(), acct(&mint, 50)),
            (uniq(4).to_string(), acct(&mint, 200)),
            (ata.to_string(), acct(&mint, 100)),
            (uniq(5).to_string(), acct(&uniq(9), 1_000)),
        ];
        let s = sources(&user, &mint, &held, 250).unwrap();
        assert_eq!(s.decimals, 6);
        assert_eq!(s.from, vec![(ata, 100, true), (uniq(4), 150, false)]);
        assert!(sources(&user, &mint, &held, 351).is_err());
        assert!(sources(&user, &uniq(8), &held, 1).is_err());
    }

    #[test]
    fn what_is_built_is_what_the_device_signs() {
        let policy = dad_vault::Policy::default();
        let (user, mint, to) = (uniq(1), uniq(2), uniq(6));
        let ata = dad_token::pda::ata(&user, &SPL.parse().unwrap(), &mint).unwrap();
        let held = vec![(ata.to_string(), acct(&mint, 100)), (uniq(3).to_string(), acct(&mint, 50))];
        let me = user.to_bytes();
        let read = |ask: SendAsk| {
            let wire = build(&user, &ask, &held, &hash(), 20_000).unwrap();
            dad_vault::send::inspect(&me, &wire, &policy).unwrap()
        };

        let out = read(SendAsk::Sol { to, lamports: 5 });
        assert_eq!((out.amount, out.to, out.mint), (5, Some(to.to_string()), None));
        assert!(out.priority_lamports <= 20_000);

        let out = read(SendAsk::Token { mint, to, atoms: 150, close: true });
        assert_eq!((out.amount, out.decimals, out.opens), (150, 6, true));
        assert_eq!((out.sources, out.closes), (2, 2));
        assert_eq!(out.to, Some(to.to_string()));

        let out = read(SendAsk::Burn { mint, atoms: 120, close: true });
        assert_eq!((out.amount, out.flow), (120, dad_vault::Outflow::Burn));
        assert_eq!((out.sources, out.closes), (2, 1), "the stray gives 20 of its 50: kept");
    }
}
