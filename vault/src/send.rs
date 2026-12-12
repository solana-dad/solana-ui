//! **Sends and burns: what leaves the wallet for good, on the trader's word.**
//!
//! A swap is bounded by its claims: whatever the route does, the wallet ends
//! with at least what it was quoted. A send has no such bound: the SOL or the
//! tokens go to someone else, or are burned, and nothing comes back. So the
//! device takes these on a call of their own ([`crate::Device::sign_send`]), shows
//! each to the trader every time (the app never approves one unasked), and the
//! swap path ([`crate::sign`]) still refuses every one of them.
//!
//! A transaction is signed here when all of this holds:
//!
//! - it is legacy, v0 or v1, and the bytes are exactly one transaction;
//! - the wallet is the fee payer (key 0) and the only signer, and no
//!   instruction names an account from a lookup table;
//! - besides the Compute Budget (read as a swap's, under the same cap on the
//!   priority fee), it does one of three things:
//!   - **SOL sent**: one System `Transfer` from the wallet to another account;
//!   - **tokens sent**: `TransferChecked` (SPL Token or Token-2022) of one
//!     mint, by the wallet, into one account: the associated account of the
//!     recipient, which the one Associated Token Account create of the
//!     transaction (paid by the wallet) names and derives. The recipient is
//!     the owner that create names, checked against the destination: never a
//!     token account the trader could not read;
//!   - **tokens burned**: `BurnChecked` of one mint, by the wallet;
//! - an account the transaction sends or burns from may be closed after
//!   (`CloseAccount` by the wallet, into the wallet): its rent comes back;
//! - nothing else: another program, a second recipient or mint, an approval,
//!   a close into someone else, SOL and tokens in one.
//!
//! What it does is an [`Outgoing`]: what leaves, of which mint, to whom, and
//! whether that recipient is a key someone holds ([`Outgoing::to_is_wallet`])
//! or an address off the curve that only a program signs for. The amounts are
//! the instructions' own, checked against the mint's decimals on chain.

use dad_token::address::{
    ASSOCIATED_TOKEN_PROGRAM as ATA_PROGRAM, COMPUTE_BUDGET_PROGRAM as COMPUTE_BUDGET,
    SYSTEM_PROGRAM as SYSTEM, TOKEN_2022_PROGRAM as TOKEN_2022, TOKEN_PROGRAM as TOKEN,
};
use ed25519_dalek::SigningKey;
use serde::Serialize;
use solana_address::Address;

use crate::sign::{as_string, b58, bad, refuse, Budget, Policy, Version, Wire};
use crate::VaultError;

/// SOL's decimals: a lamport is 10⁻⁹ of it.
pub const SOL_DECIMALS: u8 = 9;

/// What an [`Outgoing`] does with what leaves the wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outflow {
    /// To another wallet.
    Send,
    /// Destroyed: the mint's supply goes down by it.
    Burn,
}

/// **What a send or a burn does to the wallet**, read from its instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outgoing {
    pub version: Version,
    /// The wallet: fee payer and only signer.
    pub wallet: String,
    pub flow: Outflow,
    /// The mint, `None` for SOL.
    pub mint: Option<String>,
    /// What leaves the wallet: atoms of the mint, or lamports.
    #[serde(serialize_with = "as_string")]
    pub amount: u64,
    /// The mint's decimals as the instructions check them; 9 for SOL.
    pub decimals: u8,
    /// Who receives it, on a send: the account the SOL goes to, or the owner
    /// of the associated account the tokens go to.
    pub to: Option<String>,
    /// `to` is a point of the curve, a key someone may hold. Off it, it is an
    /// address only a program signs for, and what goes there may never come
    /// out.
    pub to_is_wallet: bool,
    /// The recipient's token account is created if it is not there yet, the
    /// wallet paying its rent.
    pub opens: bool,
    /// The wallet's token accounts it takes from, and those it closes once
    /// emptied (their rent back to the wallet).
    pub sources: u32,
    pub closes: u32,
    /// The priority fee the transaction bids, in lamports.
    #[serde(serialize_with = "as_string")]
    pub priority_lamports: u64,
    /// The recent blockhash the transaction was built on, base58.
    pub blockhash: String,
}

/// Why `wire` is not a send or a burn `payer` may sign under `policy`, or
/// what it does.
pub fn inspect(payer: &[u8; 32], wire: &[u8], policy: &Policy) -> Result<Outgoing, VaultError> {
    let tx = Wire::parse(wire)?;
    judge(payer, &tx, policy)
}

/// Check `wire` (see the module) and sign it with `key`: the signed
/// transaction, and what it does.
pub fn sign(key: &SigningKey, wire: &[u8], policy: &Policy) -> Result<(Vec<u8>, Outgoing), VaultError> {
    let tx = Wire::parse(wire)?;
    let out = judge(&key.verifying_key().to_bytes(), &tx, policy)?;
    Ok((tx.signed_by(key, wire), out))
}

/// A key someone can hold: a point of ed25519's curve, as Solana's
/// `is_on_curve` decides it.
pub fn on_curve(key: &[u8; 32]) -> bool {
    ed25519_dalek::VerifyingKey::from_bytes(key).is_ok()
}

/// The account create of a token send: the account, its owner, its mint,
/// its token program.
struct Create {
    account: [u8; 32],
    owner: [u8; 32],
    mint: [u8; 32],
    program: [u8; 32],
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes"))
}

fn judge(payer: &[u8; 32], tx: &Wire<'_>, policy: &Policy) -> Result<Outgoing, VaultError> {
    if tx.required == 0 {
        return Err(bad("its header asks for no signature"));
    }
    if tx.keys.first() != Some(payer) {
        return Err(refuse("this wallet is not the fee payer"));
    }
    if tx.required != 1 {
        return Err(refuse(format!(
            "it needs {} signers, and a send needs only the wallet",
            tx.required
        )));
    }
    if tx.signatures != 1 {
        return Err(bad("its signature count does not match its header"));
    }

    let (compute_budget, system, ata_program) = (
        COMPUTE_BUDGET.to_bytes(),
        SYSTEM.to_bytes(),
        ATA_PROGRAM.to_bytes(),
    );
    let (token, token_2022) = (TOKEN.to_bytes(), TOKEN_2022.to_bytes());

    let mut budget = Budget::default();
    let mut others = 0u64;
    // SOL sent: to whom, how much.
    let mut sol: Option<([u8; 32], u64)> = None;
    // Tokens sent or burned: how, of which mint and program at which
    // decimals, how much, into which account, from which.
    let mut flow: Option<Outflow> = None;
    let mut asset: Option<([u8; 32], [u8; 32], u8)> = None;
    let mut amount = 0u64;
    let mut dest: Option<[u8; 32]> = None;
    let mut sources: Vec<[u8; 32]> = Vec::new();
    let mut closes: Vec<[u8; 32]> = Vec::new();
    let mut create: Option<Create> = None;

    for (n, ix) in tx.instructions.iter().enumerate() {
        let n = n + 1;
        let program = tx.keys.get(ix.program).ok_or_else(|| {
            refuse(format!("instruction {n} calls a program from a lookup table"))
        })?;
        if *program == compute_budget {
            budget.read(ix, n)?;
            continue;
        }
        others += 1;
        // Exactly the accounts the instruction takes, every one static: what
        // the device shows is what the chain runs.
        let accounts = |count: usize| -> Result<Vec<[u8; 32]>, VaultError> {
            if ix.accounts.len() != count {
                return Err(refuse(format!(
                    "instruction {n} names {} accounts where it takes {count}",
                    ix.accounts.len()
                )));
            }
            (0..count)
                .map(|j| {
                    tx.account(ix, j).copied().ok_or_else(|| {
                        refuse(format!("instruction {n} names an account from a lookup table"))
                    })
                })
                .collect()
        };

        if *program == system {
            // Transfer: u32 2, then the lamports.
            let transfer = ix.data.len() == 12 && ix.data[..4] == 2u32.to_le_bytes();
            if !transfer {
                return Err(refuse(format!(
                    "instruction {n} is a System instruction other than a transfer"
                )));
            }
            let a = accounts(2)?;
            if a[0] != *payer {
                return Err(refuse(format!("instruction {n} moves SOL from another account")));
            }
            if a[1] == *payer {
                return Err(refuse(format!("instruction {n} sends SOL to the wallet itself")));
            }
            if sol.replace((a[1], u64_at(ix.data, 4))).is_some() {
                return Err(refuse(format!(
                    "instruction {n} is a second SOL transfer; a send is one"
                )));
            }
            continue;
        }

        if *program == token || *program == token_2022 {
            // Notes what a send or a burn takes: one way, one mint.
            let mut take = |way: Outflow, mint: [u8; 32], source: [u8; 32]| -> Result<(), VaultError> {
                if flow.replace(way).is_some_and(|f| f != way) {
                    return Err(refuse(format!("instruction {n} burns and sends in one")));
                }
                let decimals = ix.data[9];
                if asset.replace((*program, mint, decimals)).is_some_and(|a| a != (*program, mint, decimals)) {
                    return Err(refuse(format!("instruction {n} moves a second token")));
                }
                amount = amount
                    .checked_add(u64_at(ix.data, 1))
                    .ok_or_else(|| refuse(format!("instruction {n} overflows the amount")))?;
                if !sources.contains(&source) {
                    sources.push(source);
                }
                Ok(())
            };
            match ix.data.first() {
                // TransferChecked: source, mint, destination, owner.
                Some(12) if ix.data.len() == 10 => {
                    let a = accounts(4)?;
                    if a[3] != *payer {
                        return Err(refuse(format!(
                            "instruction {n} moves tokens on another owner's authority"
                        )));
                    }
                    if a[0] == a[2] {
                        return Err(refuse(format!("instruction {n} moves tokens onto themselves")));
                    }
                    if dest.replace(a[2]).is_some_and(|d| d != a[2]) {
                        return Err(refuse(format!(
                            "instruction {n} sends to a second account; a send has one recipient"
                        )));
                    }
                    take(Outflow::Send, a[1], a[0])?;
                }
                // BurnChecked: account, mint, owner.
                Some(15) if ix.data.len() == 10 => {
                    let a = accounts(3)?;
                    if a[2] != *payer {
                        return Err(refuse(format!(
                            "instruction {n} burns tokens on another owner's authority"
                        )));
                    }
                    take(Outflow::Burn, a[1], a[0])?;
                }
                // CloseAccount: account, destination, owner.
                Some(9) if ix.data.len() == 1 => {
                    let a = accounts(3)?;
                    if a[1] != *payer || a[2] != *payer {
                        return Err(refuse(format!(
                            "instruction {n} closes a token account into another wallet"
                        )));
                    }
                    if closes.contains(&a[0]) {
                        return Err(refuse(format!("instruction {n} closes an account twice")));
                    }
                    closes.push(a[0]);
                }
                Some(tag) => {
                    return Err(refuse(format!(
                        "instruction {n} is token instruction {tag}, not a send, a burn or a close"
                    )))
                }
                None => {
                    return Err(refuse(format!("instruction {n} is an empty token instruction")))
                }
            }
            continue;
        }

        if *program == ata_program {
            // Create ([] or [0]) and create-idempotent ([1]): the payer, the
            // account, its owner, its mint, the System program, the token
            // program.
            if !matches!(ix.data, [] | [0] | [1]) {
                return Err(refuse(format!(
                    "instruction {n} is an associated-token instruction other than a create"
                )));
            }
            let a = accounts(6)?;
            if a[0] != *payer {
                return Err(refuse(format!(
                    "instruction {n} creates an account another wallet pays for"
                )));
            }
            let c = Create {
                account: a[1],
                owner: a[2],
                mint: a[3],
                program: a[5],
            };
            if create.replace(c).is_some() {
                return Err(refuse(format!(
                    "instruction {n} creates a second account; a send opens only the recipient's"
                )));
            }
            continue;
        }

        return Err(refuse(format!(
            "instruction {n} calls {}, a program this signer does not send with",
            b58(program)
        )));
    }

    if let Some(c) = closes.iter().find(|c| !sources.contains(c)) {
        return Err(refuse(format!(
            "it closes {}, an account it neither sends nor burns from",
            b58(c)
        )));
    }
    let wallet_of = |to: &[u8; 32]| (Some(b58(to)), on_curve(to));
    let (flow, mint, decimals, amount, (to, to_is_wallet), opens) = match (sol, flow) {
        (Some(_), Some(_)) => return Err(refuse("it sends SOL and moves tokens in one; a send is one")),
        (Some((to, lamports)), None) => {
            if create.is_some() {
                return Err(refuse("it creates a token account for a SOL send"));
            }
            (Outflow::Send, None, SOL_DECIMALS, lamports, wallet_of(&to), false)
        }
        (None, Some(Outflow::Send)) => {
            let (program, mint, decimals) = asset.expect("a token moved");
            let dest = dest.expect("a transfer names its destination");
            let Some(c) = create else {
                return Err(refuse(
                    "it sends tokens without naming whose account receives them",
                ));
            };
            if c.mint != mint || c.program != program {
                return Err(refuse("the account it creates is for another token"));
            }
            if c.account != dest {
                return Err(refuse(format!(
                    "the tokens go to {}, not to the account it creates for {}",
                    b58(&dest),
                    b58(&c.owner)
                )));
            }
            let derived = crate::venues::ata(
                &Address::from(c.owner),
                &Address::from(program),
                &Address::from(mint),
            );
            if derived != Some(dest) {
                return Err(refuse(format!(
                    "{} is not the associated token account of {}",
                    b58(&dest),
                    b58(&c.owner)
                )));
            }
            if c.owner == *payer {
                return Err(refuse("it sends tokens to the wallet itself"));
            }
            (Outflow::Send, Some(mint), decimals, amount, wallet_of(&c.owner), true)
        }
        (None, Some(Outflow::Burn)) => {
            if create.is_some() {
                return Err(refuse("it creates a token account for a burn"));
            }
            let (_, mint, decimals) = asset.expect("a token burned");
            (Outflow::Burn, Some(mint), decimals, amount, (None, false), false)
        }
        (None, None) => return Err(refuse("it sends nothing and burns nothing")),
    };
    if amount == 0 {
        return Err(refuse("it moves nothing"));
    }

    let priority = budget.priority(tx, others);
    if priority > policy.max_priority_lamports as u128 {
        return Err(refuse(format!(
            "its priority fee is {priority} lamports, over the {} the signer allows",
            policy.max_priority_lamports
        )));
    }
    Ok(Outgoing {
        version: tx.version,
        wallet: b58(payer),
        flow,
        mint: mint.as_ref().map(b58),
        amount,
        decimals,
        to,
        to_is_wallet,
        opens,
        sources: sources.len() as u32,
        closes: closes.len() as u32,
        priority_lamports: priority as u64,
        blockhash: b58(&tx.blockhash),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{
        close_account_ix, create_ata_idempotent_ix, r, rs, system_transfer_ix, unsigned_v0_wire, v0_budget, w,
    };
    use dad_tx::Instruction;
    use ed25519_dalek::{Signature, Verifier};
    use solana_instruction::AccountMeta;

    const MINT: Address = Address::from_str_const("DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263");
    const STRANGER: Address = Address::from_str_const("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH");

    fn key() -> (SigningKey, Address) {
        let k = crate::keys::generate();
        let a = Address::from(k.verifying_key().to_bytes());
        (k, a)
    }

    fn wire(payer: &Address, ixs: Vec<Instruction>) -> Vec<u8> {
        let mut all = v0_budget(60_000, 1_000);
        all.extend(ixs);
        unsigned_v0_wire(payer, &all, [7; 32]).unwrap()
    }

    fn read(payer: &Address, ixs: Vec<Instruction>) -> Result<Outgoing, VaultError> {
        inspect(&payer.to_bytes(), &wire(payer, ixs), &Policy::default())
    }

    fn checked(tag: u8, accounts: Vec<AccountMeta>, atoms: u64) -> Instruction {
        let mut data = vec![tag];
        data.extend_from_slice(&atoms.to_le_bytes());
        data.push(5);
        Instruction { program_id: TOKEN, accounts, data }
    }

    fn transfer(from: &Address, to: &Address, owner: &Address, atoms: u64) -> Instruction {
        checked(12, vec![w(from), r(&MINT), w(to), rs(owner)], atoms)
    }

    fn burn(account: &Address, owner: &Address, atoms: u64) -> Instruction {
        checked(15, vec![w(account), w(&MINT), rs(owner)], atoms)
    }

    fn ata(owner: &Address) -> Address {
        dad_token::pda::ata(owner, &TOKEN, &MINT).unwrap()
    }

    #[test]
    fn sol_sent_is_read_and_signed() {
        let (k, me) = key();
        let bytes = wire(&me, vec![system_transfer_ix(&me, &STRANGER, 1_500_000_000)]);
        let (signed, out) = sign(&k, &bytes, &Policy::default()).unwrap();
        assert_eq!(out.flow, Outflow::Send);
        assert_eq!((out.mint.as_deref(), out.amount, out.decimals), (None, 1_500_000_000, 9));
        assert_eq!(out.to.as_deref(), Some(STRANGER.to_string().as_str()));
        assert!(out.to_is_wallet);
        assert_eq!(out.priority_lamports, 60);
        // The signature verifies over the message, which follows it.
        let sig = Signature::from_bytes(signed[1..65].try_into().unwrap());
        assert!(k.verifying_key().verify(&signed[65..], &sig).is_ok());
        // The swap path will not sign it.
        assert!(matches!(
            crate::sign::inspect(&me.to_bytes(), &bytes, &Policy::default()),
            Err(VaultError::Refused(_))
        ));
    }

    #[test]
    fn tokens_sent_name_the_owner_of_the_account_they_go_to() {
        let (_, me) = key();
        let stray = Address::new_from_array([9; 32]);
        let out = read(
            &me,
            vec![
                create_ata_idempotent_ix(&me, &STRANGER, &MINT, &TOKEN),
                transfer(&ata(&me), &ata(&STRANGER), &me, 700),
                transfer(&stray, &ata(&STRANGER), &me, 300),
                close_account_ix(&TOKEN, &stray, &me, &me),
            ],
        )
        .unwrap();
        assert_eq!(out.flow, Outflow::Send);
        assert_eq!((out.amount, out.decimals), (1_000, 5));
        assert_eq!(out.mint.as_deref(), Some(MINT.to_string().as_str()));
        assert_eq!(out.to.as_deref(), Some(STRANGER.to_string().as_str()));
        assert_eq!((out.opens, out.sources, out.closes), (true, 2, 1));

        // To a program's address: read, and said.
        let pda = ata(&STRANGER);
        let out = read(
            &me,
            vec![
                create_ata_idempotent_ix(&me, &pda, &MINT, &TOKEN),
                transfer(&ata(&me), &ata(&pda), &me, 1),
            ],
        )
        .unwrap();
        assert!(!out.to_is_wallet);
    }

    #[test]
    fn a_burn_may_close_what_it_empties() {
        let (_, me) = key();
        let out = read(&me, vec![burn(&ata(&me), &me, 42), close_account_ix(&TOKEN, &ata(&me), &me, &me)]).unwrap();
        assert_eq!(out.flow, Outflow::Burn);
        assert_eq!((out.amount, out.to, out.closes), (42, None, 1));
    }

    #[test]
    fn what_a_drain_needs_is_refused() {
        let (_, me) = key();
        let refused = |ixs: Vec<Instruction>| matches!(read(&me, ixs), Err(VaultError::Refused(_)));
        let mine = ata(&me);
        // Into an account the create does not name, or with no create at all.
        assert!(refused(vec![
            create_ata_idempotent_ix(&me, &STRANGER, &MINT, &TOKEN),
            transfer(&mine, &Address::new_from_array([3; 32]), &me, 1),
        ]));
        assert!(refused(vec![transfer(&mine, &ata(&STRANGER), &me, 1)]));
        // A second recipient.
        let other = Address::new_from_array([4; 32]);
        assert!(refused(vec![
            create_ata_idempotent_ix(&me, &STRANGER, &MINT, &TOKEN),
            transfer(&mine, &ata(&STRANGER), &me, 1),
            transfer(&mine, &ata(&other), &me, 1),
        ]));
        // A close into someone else, or of an account it does not take from.
        assert!(refused(vec![burn(&mine, &me, 1), close_account_ix(&TOKEN, &mine, &STRANGER, &me)]));
        assert!(refused(vec![burn(&mine, &me, 1), close_account_ix(&TOKEN, &other, &me, &me)]));
        // SOL next to tokens, two SOL transfers, SOL to itself.
        assert!(refused(vec![system_transfer_ix(&me, &STRANGER, 1), burn(&mine, &me, 1)]));
        assert!(refused(vec![system_transfer_ix(&me, &STRANGER, 1), system_transfer_ix(&me, &other, 1)]));
        assert!(refused(vec![system_transfer_ix(&me, &me, 1)]));
        // An approval (Approve, 4) and a plain Transfer (3).
        let approve = Instruction { program_id: TOKEN, accounts: vec![w(&mine), r(&STRANGER), rs(&me)], data: [vec![4], 9u64.to_le_bytes().to_vec()].concat() };
        assert!(refused(vec![approve]));
        let plain = Instruction { program_id: TOKEN, accounts: vec![w(&mine), w(&ata(&STRANGER)), rs(&me)], data: [vec![3], 9u64.to_le_bytes().to_vec()].concat() };
        assert!(refused(vec![plain]));
        // Nothing moved, or another program.
        assert!(refused(vec![]));
        assert!(refused(vec![system_transfer_ix(&me, &STRANGER, 0)]));
        let memo = Instruction { program_id: STRANGER, accounts: vec![], data: vec![1] };
        assert!(refused(vec![system_transfer_ix(&me, &STRANGER, 1), memo]));
        // Over the fee cap.
        let mut all = v0_budget(1_400_000, 1_000_000_000);
        all.push(system_transfer_ix(&me, &STRANGER, 1));
        let bytes = unsigned_v0_wire(&me, &all, [7; 32]).unwrap();
        assert!(matches!(inspect(&me.to_bytes(), &bytes, &Policy::default()), Err(VaultError::Refused(_))));
        // Someone else's transaction.
        let bytes = wire(&STRANGER, vec![system_transfer_ix(&STRANGER, &me, 1)]);
        assert!(matches!(inspect(&me.to_bytes(), &bytes, &Policy::default()), Err(VaultError::Refused(_))));
    }
}
