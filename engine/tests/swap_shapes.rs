//! The signer against the transactions the engine builds: the router's
//! search and assembler on mainnet pools recorded with the `record` example
//! (`fixtures/markets.json`: a Pump.fun curve, a PumpSwap pool, a Raydium
//! CPMM pool, the Orca USDC/SOL pool of the hub window, the `swap`
//! program's config as the chain holds it). What the engine builds is signed
//! and the signature verifies, in v0 and in v1; the drains a page could ask
//! for, around the swap or inside it, are not.

use base64::Engine as _;
use dad_desktop_engine::book::{Account, Book, MarketHub, MarketPools};
use dad_desktop_engine::build::{build, BuildAsk, Blockhash, Built};
use dad_desktop_engine::dad_token::address::{
    SYSTEM_PROGRAM as SYSTEM, TOKEN_PROGRAM as TOKEN, WRAPPED_SOL_MINT as WSOL_MINT,
};
use dad_desktop_engine::route::{route, Ask, Direction, NoRoute};
use dad_desktop_engine::Address;
use dad_tx::wire::{self, Version};
use dad_vault::sign::{check, inspect, sign_swap, Version as SignedVersion};
use dad_vault::{keys, Device, Kdf, Policy, Settings, VaultError};
use dad_venue::{Account as ChainAccount, AccountMeta, Instruction};
use ed25519_dalek::{Signature, SigningKey, Verifier};

const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const WSOL: &str = "So11111111111111111111111111111111111111112";
/// The coins of the recorded markets: on a Pump.fun curve, on a PumpSwap
/// pool, and on a Raydium CPMM pool, each against SOL.
const CURVE_COIN: &str = "GKFzT5N1qAB9kcueD1ggCzG7Jzr8DTAaf54J7JkBpump";
const PUMPSWAP_COIN: &str = "3hWpZf2er2qr55qB26Jh5F3vGUn1H5ioXgPrtSRUpump";
const CPMM_COIN: &str = "4G5YDqDvwgwSS3nLPDGDpGuetbG7rZYzNSBb1U4Tqbzi";
const STRANGER: Address = Address::from_str_const("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH");
/// A Jito tip account: the app never tips, and the signer never signs one.
const JITO_TIP: Address = Address::from_str_const("96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5");
const PUMPSWAP: Address = Address::from_str_const("pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA");

fn w(k: &Address) -> AccountMeta {
    AccountMeta::new(*k, false)
}

fn r(k: &Address) -> AccountMeta {
    AccountMeta::new_readonly(*k, false)
}

fn ws(k: &Address) -> AccountMeta {
    AccountMeta::new(*k, true)
}

fn ata(owner: &Address, program: &Address, mint: &Address) -> Address {
    dad_desktop_engine::dad_token::pda::ata(owner, program, mint).unwrap()
}

/// The book the recorded markets make: their snapshots, the hub window, the
/// accounts the modules read, the deploy.
fn book() -> Book {
    let doc: serde_json::Value = serde_json::from_str(include_str!("fixtures/markets.json")).unwrap();
    let mut book = Book::new();
    for (m, pools) in doc["markets"].as_object().unwrap() {
        let pools: MarketPools = serde_json::from_value(pools.clone()).unwrap();
        book.apply_snapshot(&m.parse().unwrap(), &pools);
    }
    let hub: MarketHub = serde_json::from_value(doc["hub"].clone()).unwrap();
    book.hub_snapshot(&hub).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD;
    let accounts = doc["accounts"].as_object().unwrap().iter().map(|(k, a)| {
        let slot = a["slot"].as_u64().unwrap();
        let held = if a["absent"].as_bool() == Some(true) {
            Account::Absent { slot }
        } else {
            Account::Present {
                slot,
                account: ChainAccount {
                    data: b64.decode(a["data"].as_str().unwrap()).unwrap().into(),
                    owner: a["owner"].as_str().unwrap().parse().unwrap(),
                    lamports: a["lamports"].as_u64().unwrap(),
                },
            }
        };
        (k.parse().unwrap(), held)
    });
    let left = book.set_accounts(accounts.collect::<Vec<_>>());
    assert!(left.wanted.is_empty(), "the fixture holds what the pools read: {:?}", left.wanted);
    book.read_deploy(doc["programBytes"].as_u64().map(|n| n as u32));
    assert!(book.deploy.is_some());
    book
}

fn mint(s: &str) -> Address {
    s.parse().unwrap()
}

/// The engine's transaction of `amount` of `input` into `output` for `user`.
fn built_as(user: Address, input: &str, output: &str, amount: u64, version: Option<Version>) -> Built {
    let book = book();
    let ask = Ask {
        input: mint(input),
        output: mint(output),
        amount,
        mode: Direction::ExactIn,
        slippage_bps: 1_000,
        only_direct: false,
    };
    let found = route(&book, &ask).unwrap_or_else(|e| panic!("a route of {input} → {output}: {e:?}"));
    build(
        &book,
        &found,
        &BuildAsk {
            user,
            known: Vec::new(),
            trader_accounts: Vec::new(),
            priority_lamports: 0,
            version,
            blockhash: Blockhash { hash: [7; 32], last_valid_block_height: 1, slot: 1 },
        },
    )
    .unwrap_or_else(|e| panic!("a build of {input} → {output}: {e}"))
}

/// What the CPMM sell gives, in atoms of the coin.
const SELL: u64 = 5_000_000;

fn built(user: Address, input: &str, output: &str, amount: u64) -> Built {
    built_as(user, input, output, amount, None)
}

fn payer_of(key: &SigningKey) -> Address {
    Address::from(key.verifying_key().to_bytes())
}

/// The Pump.fun curve in SOL, bought with 0.08 SOL, as v1: these tests are
/// about v1's signature at the tail.
fn pump_buy(user: Address) -> (Built, Address) {
    (built_as(user, WSOL, CURVE_COIN, 80_000_000, Some(Version::V1)), mint(CURVE_COIN))
}

/// The transaction's instructions, in order.
fn instructions(b: &Built) -> Vec<Instruction> {
    b.instructions.clone()
}

fn swap_ix(b: &Built) -> Instruction {
    b.instructions[b.swap_at].clone()
}

/// `ixs` in the same version as `b`, with `b`'s budget.
fn rewire(user: &Address, b: &Built, ixs: &[Instruction], priority: u64) -> Vec<u8> {
    match b.version {
        Version::V0 => wire::v0(user, ixs, &[7; 32]).unwrap().into_bytes(),
        Version::V1 => {
            let config = wire::Config::budget(b.compute_units, b.loaded_bytes, priority);
            wire::v1(user, ixs, &[7; 32], &config).unwrap().into_bytes()
        }
    }
}

fn wire_of(b: &Built) -> Vec<u8> {
    b.wire.clone()
}

/// The base58 of the fixtures' blockhash.
fn hash_text() -> String {
    bs58::encode([7u8; 32]).into_string()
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
    assert_eq!(b.version, Version::V1);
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
    assert_eq!(s.version, SignedVersion::V1);
    assert_eq!(s.wallet, payer.to_string());
    assert_eq!(
        s.spend_mint, None,
        "a curve in SOL spends the wallet's lamports"
    );
    assert_eq!(s.spend_min, 80_000_000);
    // Nothing more: the recorded curve holds more than its account's rent
    // and the SOL it owes, so the program tops nothing up, and the
    // trader's volume account is created ahead of the swap, outside it.
    let book = book();
    let curve = dad_venue_pumpfun::program::bonding_curve(&mint).unwrap();
    let Some(Account::Present { account: curve, .. }) = book.account(&curve) else {
        panic!("the fixture holds the curve");
    };
    let per_byte = book
        .account(&dad_token::address::RENT_SYSVAR)
        .and_then(|a| dad_token::rent::lamports_per_byte(a.data()?))
        .unwrap();
    let real_sol = u64::from_le_bytes(curve.data[32..40].try_into().unwrap());
    assert!(curve.lamports > dad_token::rent::exempt(curve.data.len(), per_byte) + real_sol);
    let init = dad_venue_pumpfun::program::instruction::INIT_USER_VOLUME_ACCUMULATOR;
    assert!(b.instructions[..b.swap_at].iter().any(|ix| ix.data == init));
    assert_eq!(
        s.spend_max, s.spend_min,
        "the swap takes no rent from the wallet: {s:?}"
    );
    assert_eq!(s.receive_mint, Some(mint.to_string()));
    assert_eq!(s.receive_at_least, b.min_return);
    assert_eq!(s.venues, vec!["PumpFunBc".to_string()]);
    assert_eq!(s.slippage_bps, 1000);
    // The blockhash it was built on, read out of v1's header: what the
    // extension asks the chain about before it signs a swap that waited.
    assert_eq!(s.blockhash, hash_text());
}

/// A CPMM sell into wSOL fits v0: signed in the v0 envelope, the signature
/// in front.
#[test]
fn a_v0_sell_through_the_program_is_signed() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let mint = mint(CPMM_COIN);
    let b = built(payer, CPMM_COIN, WSOL, SELL);
    assert_eq!(b.version, Version::V0);
    let unsigned = wire_of(&b);
    let signed = sign_swap(&key, &unsigned, &Policy::default()).unwrap();
    assert_eq!(unsigned[0], 1);
    assert_eq!(&signed[65..], &unsigned[65..]);
    let signature = Signature::from_bytes(signed[1..65].try_into().unwrap());
    key.verifying_key()
        .verify(&signed[65..], &signature)
        .unwrap();
    let s = inspect(&payer.to_bytes(), &unsigned, &Policy::default()).unwrap();
    assert_eq!(s.version, SignedVersion::V0);
    assert_eq!(s.spend_mint, Some(mint.to_string()));
    assert_eq!((s.spend_min, s.spend_max), (SELL, SELL));
    assert_eq!(s.venues, vec!["RaydiumCpmm".to_string()]);
    assert_eq!(s.receive_mint, Some(WSOL.to_string()));
    assert_eq!(s.blockhash, hash_text());
}

/// USDC > SOL on the Whirlpool hub > a PumpSwap token: two venues, one swap.
#[test]
fn a_two_step_route_is_signed() {
    let key = keys::generate();
    let payer = payer_of(&key);
    let mint = mint(PUMPSWAP_COIN);
    let b = built(payer, USDC, PUMPSWAP_COIN, 10_000_000);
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
    let stray = ata(&STRANGER, &TOKEN, &mint);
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

    let own = ata(&payer, &TOKEN, &mint);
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
    let why = refused(sign(with(dad_tx::ix::transfer(
        &payer,
        &STRANGER,
        1_000_000_000,
    ))));
    assert!(why.contains(&STRANGER.to_string()), "{why}");
    refused(sign(with(dad_tx::ix::transfer(&payer, &JITO_TIP, 10_000))));

    // A close into another wallet.
    let wsol = ata(&payer, &TOKEN, &WSOL_MINT);
    let why = refused(sign(with(dad_tx::ix::close_account(
        &TOKEN, &wsol, &STRANGER, &payer,
    ))));
    assert!(why.contains("into another wallet"), "{why}");

    // Transfers and approvals of the wallet's tokens.
    let source = ata(&payer, &TOKEN, &mint);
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
    let why = refused(sign(with(swap_ix(&b))));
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
                if ix == swap_ix(&b) {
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
    let mut swap = swap_ix(&b);
    swap.accounts[1].pubkey = STRANGER;
    let why = refused(sign(with_swap(swap)));
    assert!(why.contains("config that is not the deploy's"), "{why}");

    // A platform fee to someone: the flag, the 4-byte tail, the account.
    let mut swap = swap_ix(&b);
    swap.accounts
        .push(AccountMeta::new(STRANGER, false));
    let fee_ix = (swap.accounts.len() - 1) as u8;
    swap.data[5] |= dad_wire::consts::F_FEE_PRESENT | dad_wire::consts::F_FEE_ON_INPUT;
    let mut tail = 50u16.to_le_bytes().to_vec();
    tail.extend_from_slice(&[fee_ix, 0]);
    swap.data.splice(20..20, tail);
    let why = refused(sign(with_swap(swap)));
    assert!(why.contains("platform fee"), "{why}");

    // More slippage than the signer allows, and exactly as much.
    let mut swap = swap_ix(&b);
    swap.data[6..8].copy_from_slice(&9_000u16.to_le_bytes());
    let why = refused(sign(with_swap(swap.clone())));
    assert!(why.contains("9000 bps"), "{why}");
    swap.data[6..8].copy_from_slice(&5_000u16.to_le_bytes());
    sign(with_swap(swap)).unwrap();

    // The route built for another wallet, handed to this one as payer: its
    // ends are the other wallet's token accounts.
    let (other, _) = pump_buy(STRANGER);
    let mut swap = swap_ix(&other);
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
        .filter(|ix| *ix != swap_ix(&b))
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

/// What the app quoted before the router's crates, on these accounts: each
/// ask's output, its slippage bound and the venues of its steps, to the atom.
/// `None` is a refusal: the curve holds one lamport of SOL, so the program
/// cannot pay a sale.
type Quoted = Option<(u64, u64, &'static [&'static str])>;
const QUOTED: [(&str, &str, u64, bool, Quoted); 23] = [
    ("So11", "GKFz", 1_000_000, true, Some((35_323_892_707, 31_791_503_436, &["PumpFunBc"]))),
    ("So11", "GKFz", 80_000_000, true, Some((2_818_584_701_831, 2_536_726_231_647, &["PumpFunBc"]))),
    ("So11", "GKFz", 2_000_000_000, true, Some((66_285_714_221_450, 59_657_142_799_305, &["PumpFunBc"]))),
    ("EPjF", "GKFz", 10_000_000, false, Some((6_064_880_516_058, 5_458_392_464_452, &["OrcaWhirlpool", "PumpFunBc"]))),
    ("EPjF", "GKFz", 1_000_000_000, false, Some((388_877_699_496_531, 349_989_929_546_877, &["OrcaWhirlpool", "PumpFunBc"]))),
    ("GKFz", "So11", 5_000_000, true, None),
    ("GKFz", "So11", 1_000_000_000_000, true, None),
    ("So11", "3hWp", 1_000_000, true, Some((48_752_720_316, 43_877_448_284, &["PumpSwap"]))),
    ("So11", "3hWp", 80_000_000, true, Some((3_884_803_398_636, 3_496_323_058_772, &["PumpSwap"]))),
    ("So11", "3hWp", 2_000_000_000, true, Some((88_604_471_324_690, 79_744_024_192_221, &["PumpSwap"]))),
    ("EPjF", "3hWp", 10_000_000, false, Some((8_345_835_543_440, 7_511_251_989_096, &["OrcaWhirlpool", "PumpSwap"]))),
    ("EPjF", "3hWp", 1_000_000_000, false, Some((450_710_026_423_195, 405_639_023_780_875, &["OrcaWhirlpool", "PumpSwap"]))),
    ("3hWp", "So11", 5_000_000, true, Some((98, 88, &["PumpSwap"]))),
    ("3hWp", "So11", 1_000_000_000_000, true, Some((19_983_561, 17_985_204, &["PumpSwap"]))),
    ("So11", "4G5Y", 1_000_000, true, Some((24_024_529_682, 21_622_076_713, &["RaydiumCpmm"]))),
    ("So11", "4G5Y", 80_000_000, true, Some((1_916_760_806_924, 1_725_084_726_231, &["RaydiumCpmm"]))),
    ("So11", "4G5Y", 2_000_000_000, true, Some((44_961_649_600_342, 40_465_484_640_307, &["RaydiumCpmm"]))),
    ("EPjF", "4G5Y", 10_000_000, false, Some((4_123_841_763_784, 3_711_457_587_405, &["OrcaWhirlpool", "RaydiumCpmm"]))),
    ("EPjF", "4G5Y", 1_000_000_000, false, Some((260_383_962_511_268, 234_345_566_260_141, &["OrcaWhirlpool", "RaydiumCpmm"]))),
    ("4G5Y", "So11", 5_000_000, true, Some((207, 186, &["RaydiumCpmm"]))),
    ("4G5Y", "So11", 1_000_000_000_000, true, Some((41_355_856, 37_220_270, &["RaydiumCpmm"]))),
    ("So11", "EPjF", 1_000_000_000, true, Some((57_869_752, 52_082_776, &["OrcaWhirlpool"]))),
    ("EPjF", "So11", 100_000_000, true, Some((1_726_633_174, 1_553_969_856, &["OrcaWhirlpool"]))),
];

#[test]
fn every_quote_is_the_one_the_app_gave_before() {
    let book = book();
    let full = |p: &str| [WSOL, USDC, CURVE_COIN, PUMPSWAP_COIN, CPMM_COIN]
        .into_iter()
        .find(|m| m.starts_with(p))
        .unwrap();
    for (input, output, amount, only_direct, want) in QUOTED {
        let ask = Ask {
            input: mint(full(input)),
            output: mint(full(output)),
            amount,
            mode: Direction::ExactIn,
            slippage_bps: 1_000,
            only_direct,
        };
        let got = route(&book, &ask);
        let what = format!("{input} → {output}, {amount}");
        match want {
            Some((out, threshold, venues)) => {
                let r = got.unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert_eq!((r.out_amount, r.threshold), (out, threshold), "{what}");
                let labels: Vec<_> = r.steps.iter().map(|s| s.label).collect();
                assert_eq!(labels, venues, "{what}");
            }
            None => assert!(
                matches!(got, Err(NoRoute::Refused(_))),
                "{what}: {got:?}"
            ),
        }
    }
}
