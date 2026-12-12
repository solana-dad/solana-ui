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
use dad_desktop_engine::build::{build, BuildAsk};
use dad_desktop_engine::route::{route, ROUTE_MIDDLES};
use dad_desktop_engine::rpc::Http;
use dad_desktop_engine::{Address, Ask, Config, Connection, Direction, USDC, USDT, WSOL};
use dad_swapbuild::native::{Priority, PriorityFee, PriorityFeeSource};
use dad_swapbuild::swap::SwapDeploy;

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
            "{m}: {} pools, settled {}, origin {}, {} configs",
            pools.pools.len(),
            pools.settled,
            pools.origin,
            pools.configs.len()
        );
        let t = book.apply_snapshot(&m, &pools);
        if !t.wanted.is_empty() {
            for (k, a) in http.accounts(&t.wanted).await? {
                book.set_account(k, a);
            }
        }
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
    for (k, a) in http.accounts(&[SwapDeploy::DADMM.config]).await? {
        book.set_account(k, a);
    }

    let r = match route(&book, &ask) {
        Ok(r) => r,
        Err(e) => {
            println!("no route: {}", e.label());
            for r in e.refusals() {
                println!("  {} {}: {}", r.label, r.pool, r.refusal.detail());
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
    let built = build(
        &book,
        &r,
        &BuildAsk {
            user,
            user_accounts: Vec::new(),
            priority: Some(Priority {
                fee: PriorityFee::Lamports(cfg.priority_lamports),
                source: PriorityFeeSource::Client,
                max_lamports: None,
            }),
            tx_version: None,
            blockhash,
            rent_lamports_per_byte: dad_swapbuild::tx::RENT_LAMPORTS_PER_BYTE,
        },
    )
    .map_err(|e| format!("build: {e}"))?;
    println!(
        "built: {:?}, {} bytes, CU limit {}",
        built.tx_version, built.wire_bytes, built.compute_unit_limit
    );
    // What the signing device reads in the bytes, and would show the trader.
    {
        use base64::Engine as _;
        let wire = base64::engine::general_purpose::STANDARD
            .decode(&built.transaction)
            .map_err(|e| e.to_string())?;
        match dad_desktop_engine::dad_vault::sign::inspect(
            &user.to_bytes(),
            &wire,
            &dad_desktop_engine::dad_vault::Policy::default(),
        ) {
            Ok(s) => println!("device: {s:?}"),
            Err(e) => println!("device refuses: {e}"),
        }
    }
    let sim = http.simulate(&built.transaction).await?;
    println!(
        "simulation: err {:?}, units {:?}",
        sim.err, sim.units_consumed
    );
    for l in sim.logs.unwrap_or_default().iter().rev().take(12).rev() {
        println!("  {l}");
    }
    Ok(())
}
