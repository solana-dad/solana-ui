//! The signer against transactions `buildSwap` itself makes: `dad-swapbuild`'s
//! swap form on the closures of mainnet pools (copied from `shared/swapbuild/tests/fixtures` in solana.dad, at the rev the vault pins)
//! and the deploy's config as the chain holds it. What `buildSwap` returns is
//! signed and the signature verifies, in v0 and in v1; the drains a page could
//! ask for, around the swap or inside it, are not.

use std::collections::HashMap;

use base64::Engine as _;
use dad_pool_types::hub::HubVenue;
use dad_pool_types::{Closure, Venue as FrameVenue};
use dad_signals::pubkeys::{PUMPSWAP, SYSTEM, TOKEN, WSOL_MINT};
use dad_swapbuild::closure::{from_frame, PoolStatic};
use dad_swapbuild::config::{config_accounts, MOONIT_CURVE_DISC};
use dad_swapbuild::hub::HubSource;
use dad_swapbuild::ix::tx::{
    close_account_ix, r, system_transfer_ix, unsigned_v0_wire, unsigned_v1_wire, w, ws,
    TransactionConfig,
};
use dad_swapbuild::native::{Built, ClosureSource, TxVersion};
use dad_swapbuild::plan::from_quote;
use dad_swapbuild::swap::{build, RouteHop, SwapDeploy, SwapRequest};
use dad_vault::sign::{check, inspect, sign_swap, Version};
use dad_vault::{keys, Device, Kdf, Policy, Settings, VaultError};
use ed25519_dalek::{Signature, SigningKey, Verifier};
use solana_address::Address;
use solana_hash::Hash;
use solana_instruction::Instruction;

const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const WSOL: &str = "So11111111111111111111111111111111111111112";
const WHIRLPOOL: &str = "Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE";
const STRANGER: Address = Address::from_str_const("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH");

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    venue: FrameVenue,
    pool: String,
    closure: Closure,
}

fn rows() -> Vec<Row> {
    include_str!("fixtures/frame_closures.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn swap_config() -> Vec<u8> {
    let v: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/swap_config.json"
    ))
    .unwrap();
    base64::engine::general_purpose::STANDARD
        .decode(v["data"].as_str().unwrap())
        .unwrap()
}

fn hub_bytes() -> HashMap<String, Option<Vec<u8>>> {
    let v: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/hub_accounts.json"
    ))
    .unwrap();
    v["accounts"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, a)| {
            let bytes = a["data"]
                .as_str()
                .map(|d| base64::engine::general_purpose::STANDARD.decode(d).unwrap());
            (k.clone(), bytes)
        })
        .collect()
}

/// The venue configs a leg reads, synthetic as in swapbuild's own tests.
const T22: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";

fn configs(stat: &PoolStatic, pool: &Address) -> Vec<(Address, Vec<u8>)> {
    let mut out: Vec<(Address, Vec<u8>)> = config_accounts(stat, pool)
        .into_iter()
        .map(|k| {
            let bytes = match stat {
                PoolStatic::Moonit(_) => {
                    let mut d = vec![0u8; 80];
                    d[..8].copy_from_slice(&MOONIT_CURVE_DISC);
                    d[16..24].copy_from_slice(&1_000_000u64.to_le_bytes());
                    d
                }
                PoolStatic::PumpSwap(_) => {
                    let mut d = vec![0u8; 899];
                    d[57..89].copy_from_slice(&[41; 32]);
                    d[385..417].copy_from_slice(&[42; 32]);
                    d
                }
                _ => {
                    let mut d = vec![0u8; 997];
                    d[41..73].copy_from_slice(&[31; 32]);
                    d[483..515].copy_from_slice(&[32; 32]);
                    d
                }
            };
            (k, bytes)
        })
        .collect();
    out.push((SwapDeploy::DADMM.config, swap_config()));
    out
}

/// A pool of `venue` with wSOL on one side, and the mint on the other.
fn wsol_pair(venue: FrameVenue) -> (Row, Address) {
    rows()
        .into_iter()
        .find_map(|r| {
            if r.venue != venue {
                return None;
            }
            let (a, b) = from_frame(r.venue, r.pool.parse().unwrap(), &r.closure)
                .ok()?
                .mints();
            match (a.to_string() == WSOL, b.to_string() == WSOL) {
                (false, true) => Some((r, a)),
                (true, false) => Some((r, b)),
                _ => None,
            }
        })
        .unwrap_or_else(|| panic!("a {venue:?} pool with wSOL on one side"))
}

fn quote(steps: &[(&str, &str, &str, u64, u64)]) -> dad_swapbuild::plan::Plan {
    let plan: Vec<_> = steps
        .iter()
        .map(|(pool, i, o, a, b)| {
            serde_json::json!({"percent": 100, "swapInfo": {"ammKey": pool, "inputMint": i,
                "outputMint": o, "inAmount": a.to_string(), "outAmount": b.to_string(),
                "walkSteps": 2}})
        })
        .collect();
    let first = steps[0];
    let last = steps[steps.len() - 1];
    from_quote(
        &serde_json::from_value(serde_json::json!({
            "inputMint": first.1, "outputMint": last.2,
            "inAmount": first.3.to_string(), "outAmount": last.4.to_string(),
            "swapMode": "ExactIn", "slippageBps": 1000, "routePlan": plan
        }))
        .unwrap(),
    )
    .unwrap()
}

/// `buildSwap`'s transaction of `steps` for `user`, the way the solana.dad server builds it.
fn built(user: Address, frame: &Row, steps: &[(&str, &str, &str, u64, u64)]) -> Built {
    built_as(user, frame, steps, None)
}

/// [`built`] in the wire version `version` asks for (`None`: v0 when it fits).
fn built_as(
    user: Address,
    frame: &Row,
    steps: &[(&str, &str, &str, u64, u64)],
    version: Option<TxVersion>,
) -> Built {
    let pool: Address = frame.pool.parse().unwrap();
    let stat = from_frame(frame.venue, pool, &frame.closure).unwrap();
    let mut accounts = configs(&stat, &pool);
    // The solana.dad server reads each Token-2022 mint of the route before building, and the
    // library refuses a build without them (`mint_not_held`):
    // a plain one here, no fee, no pause, no hook.
    let (base, quote_mint) = stat.mints();
    for m in [base, quote_mint] {
        if stat.token_program(&m).map(|p| p.to_string()).as_deref() == Some(T22) {
            let mut mint = vec![0u8; 166];
            mint[165] = 1; // AccountType::Mint
            accounts.push((m, mint));
        }
    }
    let hub = hub_bytes();
    let data = |k: &Address| -> Option<Vec<u8>> {
        match hub.get(&k.to_string()) {
            Some(Some(d)) => Some(d.clone()),
            Some(None) => None,
            None => Some(vec![0u8; 10_240]),
        }
    };
    let known = |_: &Address| true;
    let src = HubSource {
        data: &data,
        known: &known,
    };
    let plan = quote(steps);
    let hops: Vec<RouteHop<'_>> = steps
        .iter()
        .map(|(p, ..)| {
            if *p == WHIRLPOOL {
                RouteHop::Hub {
                    venue: HubVenue::OrcaWhirlpool,
                }
            } else {
                RouteHop::Frame {
                    venue: frame.venue,
                    closure: &frame.closure,
                    closure_source: ClosureSource::Ram,
                    state: None,
                }
            }
        })
        .collect();
    build(&SwapRequest {
        user,
        plan: &plan,
        hops: &hops,
        hub: Some(&src),
        deploy: SwapDeploy::DADMM,
        accounts: &accounts,
        user_accounts: &[],
        priority: None,
        tip: None,
        tx_version: version,
        blockhash: Hash::new_from_array([7; 32]),
        last_valid_block_height: 1,
        blockhash_slot: 1,
        rent_lamports_per_byte: dad_swapbuild::tx::RENT_LAMPORTS_PER_BYTE,
    })
    .unwrap()
}

fn payer_of(key: &SigningKey) -> Address {
    Address::from(key.verifying_key().to_bytes())
}

/// A Pump.fun curve in SOL, bought with 0.08 SOL: v1, since it does not fit v0.
fn pump_buy(user: Address) -> (Built, Address) {
    let (r, mint) = wsol_pair(FrameVenue::PumpFunBc);
    // v1 asked for, as in wallets.zone's copy: at solana.dad b907d195 this
    // buy fits a v0, and these tests are about v1's signature at the tail.
    let b = built_as(
        user,
        &r,
        &[(&r.pool, WSOL, &mint.to_string(), 80_000_000, 5_000_000_000)],
        Some(TxVersion::V1),
    );
    (b, mint)
}

/// The transaction's instructions, in order.
fn instructions(b: &Built) -> Vec<Instruction> {
    let mut ixs = b.compute_budget_instructions.clone();
    ixs.extend(b.setup_instructions.iter().cloned());
    ixs.push(b.swap_instruction.clone());
    ixs.extend(b.cleanup_instruction.iter().cloned());
    ixs.extend(b.other_instructions.iter().cloned());
    ixs
}

/// `ixs` in the same version as `b`, with `b`'s budget.
fn rewire(user: &Address, b: &Built, ixs: &[Instruction], priority: u64) -> Vec<u8> {
    let blockhash = Hash::new_from_array([7; 32]);
    match b.tx_version {
        TxVersion::V0 => unsigned_v0_wire(user, ixs, blockhash).unwrap(),
        TxVersion::V1 => {
            let mut cfg = TransactionConfig::empty()
                .with_compute_unit_limit(b.compute_unit_limit)
                .with_loaded_accounts_data_size_limit(b.loaded_accounts_data_size_limit);
            if priority > 0 {
                cfg = cfg.with_priority_fee(priority);
            }
            unsigned_v1_wire(user, ixs, blockhash, cfg).unwrap()
        }
    }
}

fn wire_of(b: &Built) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(&b.transaction)
        .unwrap()
}

fn refused(result: Result<Vec<u8>, VaultError>) -> String {
    match result {
        Err(VaultError::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A Pump.fun buy is v1: the message first, the one signature after it with
/// no count; only the signature moves, and it verifies over the message.
#[test]
fn a_v1_buy_through_the_program_is_signed_and_the_signature_verifies() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, mint) = pump_buy(payer);
    assert_eq!(b.tx_version, TxVersion::V1);
    let unsigned = wire_of(&b);
    assert_eq!(unsigned[0], 0x81);
    let signed = sign_swap(&key, &unsigned, &Policy::default()).unwrap();
    let end = signed.len() - 64;
    assert_eq!(&signed[..end], &unsigned[..end]);
    assert_eq!(&unsigned[end..], &[0u8; 64][..]);
    let signature = Signature::from_bytes(signed[end..].try_into().unwrap());
    key.verifying_key()
        .verify(&signed[..end], &signature)
        .unwrap();

    // What it does to the wallet: the claims of the program.
    let s = inspect(&payer.to_bytes(), &unsigned, &Policy::default()).unwrap();
    assert_eq!(s.version, Version::V1);
    assert_eq!(s.wallet, payer.to_string());
    assert_eq!(
        s.spend_mint, None,
        "a curve in SOL spends the wallet's lamports"
    );
    assert_eq!(s.spend_min, 80_000_000);
    assert!(
        s.spend_max > s.spend_min,
        "and the rent the curve may charge"
    );
    assert_eq!(s.receive_mint, Some(mint.to_string()));
    assert_eq!(s.receive_at_least, b.other_amount_threshold);
    assert_eq!(s.venues, vec!["PumpFunBc".to_string()]);
    assert_eq!(s.slippage_bps, 1000);
    // The blockhash it was built on, read out of v1's header: what the
    // extension asks the chain about before it signs a swap that waited.
    assert_eq!(s.blockhash, Hash::new_from_array([7; 32]).to_string());
}

/// A CPMM sell into wSOL fits v0: signed in the v0 envelope, the signature
/// in front.
#[test]
fn a_v0_sell_through_the_program_is_signed() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (r, mint) = wsol_pair(FrameVenue::RaydiumCpmm);
    let b = built(
        payer,
        &r,
        &[(&r.pool, &mint.to_string(), WSOL, 5_000_000_000, 80_000_000)],
    );
    assert_eq!(b.tx_version, TxVersion::V0);
    let unsigned = wire_of(&b);
    let signed = sign_swap(&key, &unsigned, &Policy::default()).unwrap();
    assert_eq!(unsigned[0], 1);
    assert_eq!(&signed[65..], &unsigned[65..]);
    let signature = Signature::from_bytes(signed[1..65].try_into().unwrap());
    key.verifying_key()
        .verify(&signed[65..], &signature)
        .unwrap();
    let s = inspect(&payer.to_bytes(), &unsigned, &Policy::default()).unwrap();
    assert_eq!(s.version, Version::V0);
    assert_eq!(s.spend_mint, Some(mint.to_string()));
    assert_eq!((s.spend_min, s.spend_max), (5_000_000_000, 5_000_000_000));
    assert_eq!(s.receive_mint, Some(WSOL.to_string()));
    assert_eq!(s.blockhash, Hash::new_from_array([7; 32]).to_string());
}

/// USDC > SOL on the Whirlpool hub > a PumpSwap token: two venues, one swap.
#[test]
fn a_two_step_route_is_signed() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (r, mint) = wsol_pair(FrameVenue::PumpSwap);
    let b = built(
        payer,
        &r,
        &[
            (WHIRLPOOL, USDC, WSOL, 10_000_000, 80_000_000),
            (&r.pool, WSOL, &mint.to_string(), 80_000_000, 5_000_000_000),
        ],
    );
    let unsigned = wire_of(&b);
    sign_swap(&key, &unsigned, &Policy::default()).unwrap();
    let s = inspect(&payer.to_bytes(), &unsigned, &Policy::default()).unwrap();
    assert_eq!(
        s.venues,
        vec!["OrcaWhirlpool".to_string(), "PumpSwap".to_string()]
    );
    assert_eq!(s.spend_mint, Some(USDC.to_string()));
    assert_eq!(s.receive_mint, Some(mint.to_string()));
}

#[test]
fn another_fee_payer_is_refused() {
    let key = keys::generate();
    let (b, _) = pump_buy(STRANGER);
    assert!(
        refused(sign_swap(&key, &wire_of(&b), &Policy::default())).contains("not the fee payer")
    );
}

/// A sell gathers the tokens a wallet holds outside its associated account:
/// a `TransferChecked` into that account is signed, into any other is not.
#[test]
fn tokens_gathered_into_the_wallets_own_account_are_signed() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, mint) = pump_buy(payer);
    let with = |extra: Instruction| {
        let mut ixs = instructions(&b);
        ixs.insert(ixs.len() - 1, extra);
        rewire(&payer, &b, &ixs, 0)
    };
    let sign = |wire: Vec<u8>| sign_swap(&key, &wire, &Policy::default());
    let stray = dad_swapbuild::pda::ata(&STRANGER, &TOKEN, &mint);
    let transfer = |to: &Address| {
        let mut data = vec![12u8];
        data.extend_from_slice(&1_000u64.to_le_bytes());
        data.push(6);
        Instruction {
            program_id: TOKEN,
            accounts: vec![w(&stray), r(&mint), w(to), ws(&payer)],
            data,
        }
    };

    let own = dad_swapbuild::pda::ata(&payer, &TOKEN, &mint);
    sign(with(transfer(&own))).unwrap();

    let why = refused(sign(with(transfer(&STRANGER))));
    assert!(why.contains("own token account"), "{why}");
    let why = refused(sign(with(transfer(&stray))));
    assert!(why.contains("own token account"), "{why}");
}

/// Everything a page could add around a real swap, one at a time.
#[test]
fn what_a_drain_needs_around_the_swap_is_refused() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, mint) = pump_buy(payer);
    let with = |extra: Instruction| {
        let mut ixs = instructions(&b);
        ixs.push(extra);
        rewire(&payer, &b, &ixs, 0)
    };
    let sign = |wire: Vec<u8>| sign_swap(&key, &wire, &Policy::default());

    // SOL to someone else, a Jito tip included.
    let why = refused(sign(with(system_transfer_ix(
        &payer,
        &STRANGER,
        1_000_000_000,
    ))));
    assert!(why.contains(&STRANGER.to_string()), "{why}");
    refused(sign(with(dad_swapbuild::tx::tip_ix(
        &payer, &STRANGER, 10_000,
    ))));

    // A close into another wallet.
    let wsol = dad_swapbuild::pda::ata(&payer, &TOKEN, &WSOL_MINT);
    let why = refused(sign(with(close_account_ix(
        &TOKEN, &wsol, &STRANGER, &payer,
    ))));
    assert!(why.contains("into another wallet"), "{why}");

    // Transfers and approvals of the wallet's tokens.
    let source = dad_swapbuild::pda::ata(&payer, &TOKEN, &mint);
    for tag in [3u8, 4, 6, 12] {
        let mut data = vec![tag];
        data.extend_from_slice(&u64::MAX.to_le_bytes());
        let why = refused(sign(with(Instruction {
            program_id: TOKEN,
            accounts: vec![w(&source), w(&STRANGER), ws(&payer)],
            data,
        })));
        assert!(why.contains(&format!("token instruction {tag}")), "{why}");
    }

    // A program nobody named.
    let why = refused(sign(with(Instruction {
        program_id: STRANGER,
        accounts: vec![ws(&payer)],
        data: vec![1],
    })));
    assert!(why.contains("does not sign for"), "{why}");

    // A venue called directly, outside the program's claims.
    let why = refused(sign(with(Instruction {
        program_id: PUMPSWAP,
        accounts: vec![ws(&payer), w(&source), r(&mint)],
        data: vec![
            0x33, 0xe6, 0x85, 0xa4, 0x01, 0x7f, 0x83, 0xad, 1, 0, 0, 0, 0, 0, 0, 0,
        ],
    })));
    assert!(why.contains("directly"), "{why}");

    // A second swap.
    let why = refused(sign(with(b.swap_instruction.clone())));
    assert!(why.contains("second swap"), "{why}");

    // A second signer.
    let why = refused(sign(with(Instruction {
        program_id: SYSTEM,
        accounts: vec![ws(&payer), ws(&STRANGER)],
        data: vec![2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    })));
    assert!(why.contains("2 signers"), "{why}");
}

/// The swap instruction itself, edited the ways a page would need to take
/// from the wallet.
#[test]
fn what_a_drain_needs_inside_the_swap_is_refused() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, _) = pump_buy(payer);
    let with_swap = |swap: Instruction| {
        let ixs: Vec<Instruction> = instructions(&b)
            .into_iter()
            .map(|ix| {
                if ix == b.swap_instruction {
                    swap.clone()
                } else {
                    ix
                }
            })
            .collect();
        rewire(&payer, &b, &ixs, 0)
    };
    let sign = |wire: Vec<u8>| sign_swap(&key, &wire, &Policy::default());

    // A config that is not the deploy's.
    let mut swap = b.swap_instruction.clone();
    swap.accounts[1].pubkey = STRANGER;
    let why = refused(sign(with_swap(swap)));
    assert!(why.contains("config that is not the deploy's"), "{why}");

    // A platform fee to someone: the flag, the 4-byte tail, the account.
    let mut swap = b.swap_instruction.clone();
    swap.accounts
        .push(solana_instruction::AccountMeta::new(STRANGER, false));
    let fee_ix = (swap.accounts.len() - 1) as u8;
    swap.data[5] |= swapwire::consts::F_FEE_PRESENT | swapwire::consts::F_FEE_ON_INPUT;
    let mut tail = 50u16.to_le_bytes().to_vec();
    tail.extend_from_slice(&[fee_ix, 0]);
    swap.data.splice(20..20, tail);
    let why = refused(sign(with_swap(swap)));
    assert!(why.contains("platform fee"), "{why}");

    // More slippage than the signer allows, and exactly as much.
    let mut swap = b.swap_instruction.clone();
    swap.data[6..8].copy_from_slice(&9_000u16.to_le_bytes());
    let why = refused(sign(with_swap(swap.clone())));
    assert!(why.contains("9000 bps"), "{why}");
    swap.data[6..8].copy_from_slice(&5_000u16.to_le_bytes());
    sign(with_swap(swap)).unwrap();

    // The route built for another wallet, handed to this one as payer: its
    // ends are the other wallet's token accounts.
    let (other, _) = pump_buy(STRANGER);
    let mut swap = other.swap_instruction.clone();
    swap.accounts[0].pubkey = payer;
    let why = refused(sign(with_swap(swap)));
    assert!(why.contains("not this wallet's token account"), "{why}");
}

#[test]
fn a_priority_fee_over_the_cap_is_refused() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, _) = pump_buy(payer);
    let unsigned = rewire(&payer, &b, &instructions(&b), 50_000_000);
    assert!(refused(sign_swap(&key, &unsigned, &Policy::default())).contains("priority fee"));
    let generous = Policy {
        max_priority_lamports: 60_000_000,
        ..Policy::default()
    };
    sign_swap(&key, &unsigned, &generous).unwrap();
    let s = inspect(&payer.to_bytes(), &unsigned, &generous).unwrap();
    assert_eq!(s.priority_lamports, 50_000_000);
}

#[test]
fn a_transaction_without_the_swap_program_is_refused() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, _) = pump_buy(payer);
    let ixs: Vec<Instruction> = instructions(&b)
        .into_iter()
        .filter(|ix| *ix != b.swap_instruction)
        .collect();
    let why = refused(sign_swap(
        &key,
        &rewire(&payer, &b, &ixs, 0),
        &Policy::default(),
    ));
    assert!(why.contains("swap program nowhere"), "{why}");
}

#[test]
fn check_matches_sign() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let (b, _) = pump_buy(payer);
    check(&payer.to_bytes(), &wire_of(&b), &Policy::default()).unwrap();
    assert!(check(&STRANGER.to_bytes(), &wire_of(&b), &Policy::default()).is_err());
}

/// Swaps of several wallets in one ask: one review shows each, one approval
/// signs them all, each with its own wallet's key; a wallet the vault does
/// not hold is refused alone, before the review.
#[test]
fn one_review_signs_the_swap_of_every_wallet() {
    let dir = std::env::temp_dir().join(format!("dad-batch-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cheap = Kdf { mem_kib: 8 * 1024, iterations: 1, parallelism: 1 };
    let d = Device::open_with(dir.join("vault.json"), Settings::default(), cheap);
    let wait = |f: &dyn Fn(&dad_vault::View) -> bool| {
        for _ in 0..400 {
            let v = d.view();
            if f(&v) {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the device never got there: {:?}", d.view());
    };
    d.create(zeroize::Zeroizing::new("correct horse".into()));
    wait(&|v| v.unlocked);
    d.generate("One".into());
    d.generate("Two".into());
    let wallets: Vec<Address> = wait(&|v| v.wallets.len() == 2)
        .wallets
        .iter()
        .map(|w| w.address.parse().unwrap())
        .collect();
    let unsigned: Vec<Vec<u8>> = wallets.iter().map(|w| wire_of(&pump_buy(*w).0)).collect();
    let mut asked: Vec<(String, Vec<u8>)> =
        wallets.iter().zip(&unsigned).map(|(w, u)| (w.to_string(), u.clone())).collect();
    asked.push((STRANGER.to_string(), unsigned[0].clone()));
    let rx = d.sign(asked);

    let review = wait(&|v| v.review.is_some()).review.unwrap();
    let paying: Vec<String> = review.swaps.iter().map(|s| s.wallet.clone()).collect();
    assert_eq!(paying, vec![wallets[0].to_string(), wallets[1].to_string()]);
    d.decide(review.id, true);
    let answers = rx.blocking_recv().unwrap();
    assert_eq!(answers.len(), 3);
    for ((w, u), signed) in wallets.iter().zip(&unsigned).zip(&answers) {
        let signed = signed.as_ref().unwrap();
        let end = signed.len() - 64;
        assert_eq!(&signed[..end], &u[..end]);
        let key = ed25519_dalek::VerifyingKey::from_bytes(&w.to_bytes()).unwrap();
        key.verify(&signed[..end], &Signature::from_bytes(signed[end..].try_into().unwrap()))
            .unwrap();
    }
    assert_eq!(answers[2], Err(VaultError::NotFound(STRANGER.to_string())));
    assert!(d.view().review.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
