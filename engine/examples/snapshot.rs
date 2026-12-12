//! The engine's path over HTTP alone, once: the snapshots of a pair's
//! markets and of the hub into a book, the route, and, with a wallet, the
//! build and its simulation (signature not checked). No socket: for a key
//! whose WebSocket connections are all taken, and to check a build against
//! the chain without signing.
//!
//! ```text
//! cargo run -p dad-desktop-engine --example snapshot -- <input> <output> <atoms> [wallet]
//! ```

use dad_desktop_engine::book::Book;
use dad_desktop_engine::build::{build, trader_reads, BuildAsk};
use dad_desktop_engine::route::{route, ROUTE_MIDDLES};
use dad_desktop_engine::rpc::Http;
use dad_desktop_engine::{Address, Ask, Config, Connection, Direction, USDC, USDT, WSOL};

fn mint(s: &str) -> Address {
    match s.to_ascii_uppercase().as_str() {
        "SOL" => WSOL,
        "USDC" => USDC,
        "USDT" => USDT,
        _ => s.parse().expect("a mint address"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: snapshot <input> <output> <atoms> [wallet]");
        std::process::exit(2);
    }
    let ask = Ask {
        input: mint(&args[0]),
        output: mint(&args[1]),
        amount: args[2].parse().expect("atoms"),
        mode: Direction::ExactIn,
        slippage_bps: 100,
        only_direct: false,
    };
    let user: Option<Address> = args.get(3).map(|w| w.parse().expect("a wallet address"));
    let cfg = Config::saved();
    let http = Http::new(Connection::saved().endpoint().http_url());
    let mut book = Book::new();

    // The pair's markets, then those of the coins a route may cross.
    let mut markets = vec![ask.input, ask.output];
    let mut i = 0;
    while i < markets.len() {
        let m = markets[i];
        i += 1;
        if dad_desktop_engine::book::HUB_MINTS.contains(&m) {
            continue;
        }
        let page = http.market(&m).await?;
        let pools = page.pools.ok_or("no pools section")?;
        println!(
            "{m}: {} pools, settled {}, origin {}",
            pools.pools.len(),
            pools.settled,
            pools.origin,
        );
        let t = book.apply_snapshot(&m, &pools);
        read(&http, &mut book, t.wanted).await?;
        if i <= 2 {
            for mid in book.middles(&m, ROUTE_MIDDLES) {
                if !markets.contains(&mid) {
                    markets.push(mid);
                }
            }
        }
    }
    let hub = http.hub().await?;
    book.hub_snapshot(&hub).map_err(|e| e.to_string())?;
    println!(
        "hub: seq {}, {} pools, live {}",
        book.hub.seq(),
        book.hub.pools().len(),
        book.hub_live()
    );
    let t = book.settle();
    read(&http, &mut book, t.wanted).await?;
    let config = Address::new_from_array(dad_desktop_engine::dad_wire::consts::CONFIG_PDA);
    let program_data = Address::new_from_array(dad_desktop_engine::dad_wire::consts::PROGRAM_DATA);
    read(&http, &mut book, vec![config, dad_desktop_engine::dad_token::address::RENT_SYSVAR]).await?;
    let program_bytes = http.account_len(&program_data).await?.and_then(|n| u32::try_from(n).ok());
    book.read_deploy(program_bytes);
    println!("deploy: {}", if book.deploy.is_some() { "read" } else { "not read" });

    let r = match route(&book, &ask) {
        Ok(r) => r,
        Err(e) => {
            println!("no route: {}", e.label());
            for r in e.refusals() {
                println!("  {} {}: {}", r.label, r.pool, r.refusal);
            }
            return Ok(());
        }
    };
    println!(
        "route: in {} out {} min {} impact {:.4}%",
        r.in_amount,
        r.out_amount,
        r.threshold,
        r.impact * 100.0
    );
    for s in &r.steps {
        println!(
            "  {} {} {} → {} in {} out {} (state slot {})",
            s.label, s.pool, s.input, s.output, s.in_amount, s.out_amount, s.state_slot
        );
    }

    let Some(user) = user else { return Ok(()) };
    let blockhash = http.blockhash().await?;
    let reads = trader_reads(&book, &r, &user);
    let trader_accounts = if reads.is_empty() { Vec::new() } else { http.accounts(&reads).await? };
    let built = build(
        &book,
        &r,
        &BuildAsk {
            user,
            known: Vec::new(),
            trader_accounts,
            priority_lamports: cfg.priority_lamports,
            version: None,
            blockhash,
        },
    )
    .map_err(|e| format!("build: {e}"))?;
    println!(
        "built: {:?}, {} bytes, CU limit {}",
        built.version,
        built.wire.len(),
        built.compute_units
    );
    // What the signing device reads in the bytes, and would show the trader.
    match dad_desktop_engine::dad_vault::sign::inspect(
        &user.to_bytes(),
        &built.wire,
        &dad_desktop_engine::dad_vault::Policy::default(),
    ) {
        Ok(s) => println!("device: {s:?}"),
        Err(e) => println!("device refuses: {e}"),
    }
    let transaction = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&built.wire)
    };
    let sim = http.simulate(&transaction).await?;
    println!(
        "simulation: err {:?}, units {:?}",
        sim.err, sim.units_consumed
    );
    for l in sim.logs.unwrap_or_default().iter().rev().take(12).rev() {
        println!("  {l}");
    }
    Ok(())
}

/// The accounts the book wants, read until it wants no more.
async fn read(http: &Http, book: &mut Book, mut wanted: Vec<Address>) -> Result<(), String> {
    for _ in 0..8 {
        if wanted.is_empty() {
            break;
        }
        let got = http.accounts(&wanted).await?;
        wanted = book.set_accounts(got).wanted;
    }
    Ok(())
}
