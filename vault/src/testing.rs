//! The instructions and wires the unit tests sign, written with the router's
//! `dad-tx` as the engine writes them.

use dad_token::address::ASSOCIATED_TOKEN_PROGRAM;
use dad_tx::{AccountMeta, Address, Instruction};

pub fn w(k: &Address) -> AccountMeta {
    AccountMeta::new(*k, false)
}

pub fn r(k: &Address) -> AccountMeta {
    AccountMeta::new_readonly(*k, false)
}

pub fn rs(k: &Address) -> AccountMeta {
    AccountMeta::new_readonly(*k, true)
}

pub fn system_transfer_ix(from: &Address, to: &Address, lamports: u64) -> Instruction {
    dad_tx::ix::transfer(from, to, lamports)
}

pub fn close_account_ix(program: &Address, account: &Address, to: &Address, owner: &Address) -> Instruction {
    dad_tx::ix::close_account(program, account, to, owner)
}

/// The associated token program's create-idempotent, paid by `payer`.
pub fn create_ata_idempotent_ix(payer: &Address, owner: &Address, mint: &Address, program: &Address) -> Instruction {
    dad_tx::ix::create_associated_account(payer, owner, mint, program, &())
        .map(|(ix, _)| ix)
        .unwrap_or_else(|| Instruction {
            program_id: ASSOCIATED_TOKEN_PROGRAM,
            accounts: vec![],
            data: vec![1],
        })
}

/// A compute-unit limit, and a price a unit in micro-lamports when not zero.
pub fn v0_budget(units: u32, micro_lamports: u64) -> Vec<Instruction> {
    let mut out = vec![dad_tx::ix::compute_unit_limit(units)];
    if micro_lamports > 0 {
        out.push(dad_tx::ix::compute_unit_price(micro_lamports));
    }
    out
}

pub fn unsigned_v0_wire(payer: &Address, ixs: &[Instruction], blockhash: [u8; 32]) -> Result<Vec<u8>, dad_tx::wire::Failure> {
    dad_tx::wire::v0(payer, ixs, &blockhash).map(|u| u.into_bytes())
}
