//! **The wallets' balances, as the socket streams them.** Each wallet of the
//! vault, while it is unlocked, holds three subscriptions on the engine's
//! socket: `accountSubscribe` on the wallet (its lamports) and one
//! `programSubscribe` per token program, filtered on the owner (every token
//! account of the wallet, created or changed), all at `confirmed`.
//!
//! The pages read the balances through the cache (`Query::Lamports`,
//! `Query::Holdings`), which a notification changes in place: nothing is
//! asked again while the streams are held. A balance is fetched once, when
//! its stream is acked (at the first connection, and after each reconnect:
//! what changed while the socket was down is in no notification).
//!
//! A token account's notification names the account, not the mint's sum, so
//! the accounts are kept one by one here, seeded by the fetch.
//!
//! What no notification says: a token account another program closes (its
//! data is gone, the owner filter no longer matches it). The swaps of this
//! app never close the account of the token they sell; a reconnect's fetch
//! puts such an account right.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use dad_venue::Address;
use serde_json::{json, Value};

use crate::api::{Holding, TOKEN_2022, TOKEN_PROGRAM};

/// The two token programs, in the order of their subscriptions.
pub const TOKEN_PROGRAMS: [&str; 2] = [TOKEN_PROGRAM, TOKEN_2022];

/// Every subscription holds a balance at this commitment: a `processed` one
/// could be of a fork that loses, and no notification would undo it.
const COMMITMENT: &str = "confirmed";

/// A token account as the chain has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenAccount {
    pub mint: String,
    pub atoms: u64,
    pub decimals: u8,
    /// The token program that owns the account.
    pub program: String,
}

/// A `jsonParsed` token account, keyed by its address, as both
/// `getTokenAccountsByOwner` and a `programNotification` carry it.
pub fn parse_token_account(keyed: &Value) -> Option<(String, TokenAccount)> {
    let key = keyed.get("pubkey")?.as_str()?.to_string();
    let info = keyed.pointer("/account/data/parsed/info")?;
    let amount = info.get("tokenAmount")?;
    Some((
        key,
        TokenAccount {
            mint: info.get("mint")?.as_str()?.to_string(),
            atoms: amount.get("amount")?.as_str()?.parse().ok()?,
            decimals: u8::try_from(amount.get("decimals")?.as_u64()?).ok()?,
            program: keyed
                .pointer("/account/owner")
                .and_then(Value::as_str)
                .unwrap_or(TOKEN_PROGRAM)
                .to_string(),
        },
    ))
}

/// A wallet's holdings: its token accounts summed per mint, empty ones left
/// out.
pub fn sum<'a>(accounts: impl IntoIterator<Item = &'a TokenAccount>) -> Vec<Holding> {
    let mut by_mint: HashMap<&str, Holding> = HashMap::new();
    for a in accounts {
        if a.atoms == 0 {
            continue;
        }
        let h = by_mint.entry(a.mint.as_str()).or_insert_with(|| Holding {
            mint: a.mint.clone(),
            decimals: a.decimals,
            ..Holding::default()
        });
        h.atoms = h.atoms.saturating_add(a.atoms);
        h.amount = h.atoms as f64 / 10f64.powi(h.decimals as i32);
    }
    let mut out: Vec<Holding> = by_mint.into_values().collect();
    out.sort_by(|a, b| a.mint.cmp(&b.mint));
    out
}

/// `accountSubscribe`'s params: the wallet's lamports.
pub fn lamports_params(wallet: &Address) -> Value {
    json!([wallet.to_string(), {"encoding": "base64", "commitment": COMMITMENT}])
}

/// `programSubscribe`'s params: the wallet's accounts of one token program.
/// An SPL account is 165 bytes; a Token-2022 one has extensions after them.
/// The owner is at byte 32 of both.
pub fn tokens_params(wallet: &Address, program: &str) -> Value {
    let mut filters = vec![json!({"memcmp": {"offset": 32, "bytes": wallet.to_string()}})];
    if program == TOKEN_PROGRAM {
        filters.insert(0, json!({"dataSize": 165}));
    }
    json!([program, {"encoding": "jsonParsed", "commitment": COMMITMENT, "filters": filters}])
}

/// The lamports of an `accountNotification`'s `result`.
pub fn notified_lamports(result: &Value) -> Option<u64> {
    result.pointer("/value/lamports")?.as_u64()
}

/// The token accounts the streams follow, wallet by wallet.
#[derive(Default)]
pub struct Balances {
    tokens: Mutex<HashMap<String, HashMap<String, TokenAccount>>>,
    /// Every wallet followed has its three subscriptions on the socket.
    streamed: AtomicBool,
}

impl Balances {
    /// A wallet's token accounts as fetched, from which its notifications
    /// go on; its holdings.
    pub fn seed(&self, wallet: &str, accounts: Vec<(String, TokenAccount)>) -> Vec<Holding> {
        let accounts: HashMap<String, TokenAccount> = accounts.into_iter().collect();
        let out = sum(accounts.values());
        self.tokens.lock().unwrap().insert(wallet.to_string(), accounts);
        out
    }

    /// One token account as a notification says it now; the wallet's
    /// holdings after it, or `None` before the fetch seeded the wallet (the
    /// fetch comes with all of it).
    pub fn account(&self, wallet: &str, key: String, a: TokenAccount) -> Option<Vec<Holding>> {
        let mut tokens = self.tokens.lock().unwrap();
        let accounts = tokens.get_mut(wallet)?;
        accounts.insert(key, a);
        Some(sum(accounts.values()))
    }

    /// A wallet's token accounts as the streams hold them, one by one;
    /// `None` before the fetch seeded the wallet.
    pub fn accounts(&self, wallet: &str) -> Option<Vec<(String, TokenAccount)>> {
        let tokens = self.tokens.lock().unwrap();
        let accounts = tokens.get(wallet)?;
        Some(accounts.iter().map(|(k, a)| (k.clone(), a.clone())).collect())
    }

    pub fn streamed(&self) -> bool {
        self.streamed.load(Ordering::Relaxed)
    }

    pub fn set_streamed(&self, held: bool) {
        self.streamed.store(held, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyed(key: &str, mint: &str, amount: &str) -> Value {
        json!({"pubkey": key, "account": {"lamports": 2039280, "data": {"program": "spl-token",
            "parsed": {"type": "account", "info": {"mint": mint, "owner": "W",
            "tokenAmount": {"amount": amount, "decimals": 6, "uiAmount": 1.0}}}, "space": 165}}})
    }

    #[test]
    fn a_notification_changes_one_account_and_the_sum_follows() {
        let b = Balances::default();
        let (k1, a1) = parse_token_account(&keyed("A1", "M", "1500000")).unwrap();
        let (k2, a2) = parse_token_account(&keyed("A2", "M", "500000")).unwrap();
        assert!(b.account("W", k1.clone(), a1.clone()).is_none(), "nothing before the fetch");

        let held = b.seed("W", vec![(k1, a1), (k2, a2)]);
        assert_eq!((held.len(), held[0].atoms, held[0].amount), (1, 2_000_000, 2.0));

        // Sold out: the account stays, at 0; the mint leaves the holdings.
        let (k, a) = parse_token_account(&keyed("A1", "M", "0")).unwrap();
        assert_eq!(b.account("W", k, a).unwrap()[0].atoms, 500_000);
        let (k, a) = parse_token_account(&keyed("A2", "M", "0")).unwrap();
        assert!(b.account("W", k, a).unwrap().is_empty());

        assert_eq!(notified_lamports(&json!({"context": {"slot": 9}, "value": {"lamports": 42}})), Some(42));
        assert!(parse_token_account(&json!({"pubkey": "X", "account": {"data": ["", "base64"]}})).is_none());
    }

    #[test]
    fn the_token_programs_are_the_chains() {
        assert_eq!(TOKEN_PROGRAM, "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
        assert_eq!(TOKEN_2022, "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
        assert_eq!(dad_token::address::TOKEN_2022_PROGRAM.to_string(), TOKEN_2022);
    }

    #[test]
    fn the_subscriptions_filter_on_the_owner() {
        let w = Address::default();
        let spl = tokens_params(&w, TOKEN_PROGRAM);
        assert_eq!(spl[1]["filters"][0]["dataSize"], 165);
        assert_eq!(spl[1]["filters"][1]["memcmp"]["offset"], 32);
        let t22 = tokens_params(&w, TOKEN_2022);
        assert_eq!(t22[1]["filters"].as_array().unwrap().len(), 1, "extensions: no size");
        assert_eq!(lamports_params(&w)[1]["commitment"], "confirmed");
    }
}
