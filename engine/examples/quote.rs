//! The engine without a window: hold a pair's markets and print the route
//! of an amount every second, as the window would show it.
//!
//! ```text
//! cargo run -p dad-desktop-engine --example quote -- <input> <output> <atoms>
//! ```
//!
//! `<input>` and `<output>` are mints, or `SOL`, `USDC`, `USDT`; `<atoms>` is
//! the input amount in its smallest unit.

use std::time::Duration;

use dad_desktop_engine::dad_vault::{device, Device};
use dad_desktop_engine::{Address, Ask, Config, Connection, Direction, Engine, USDC, USDT, WSOL};

fn mint(s: &str) -> Address {
    match s.to_ascii_uppercase().as_str() {
        "SOL" => WSOL,
        "USDC" => USDC,
        "USDT" => USDT,
        _ => s.parse().expect("a mint address"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, amount] = args.as_slice() else {
        eprintln!("usage: quote <input> <output> <atoms>");
        std::process::exit(2);
    };
    let ask = Ask {
        input: mint(input),
        output: mint(output),
        amount: amount.parse().expect("atoms"),
        mode: Direction::ExactIn,
        slippage_bps: 100,
        only_direct: false,
    };
    let device = Device::open(device::default_path(), device::Settings::default());
    let engine = Engine::start(Config::saved(), Connection::saved(), device);
    engine.watch(&[ask.input, ask.output]);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let s = engine.status();
        let link = format!(
            "{:?} origin={} head={:?} pools={} hub={} markets={:?}",
            s.link,
            s.origin.as_deref().unwrap_or("-"),
            s.head,
            s.pools,
            s.hub,
            s.markets
        );
        match engine.quote(&ask) {
            Ok(r) => {
                let via: Vec<String> = r
                    .steps
                    .iter()
                    .map(|st| format!("{} {}", st.label, st.pool))
                    .collect();
                println!(
                    "{link}\n  out {} min {} impact {:.4}% via {}",
                    r.out_amount,
                    r.threshold,
                    r.impact * 100.0,
                    via.join(" → ")
                );
            }
            Err(e) => {
                println!("{link}\n  no route: {}", e.label());
                for r in e.refusals().iter().take(4) {
                    println!("    {} {}: {}", r.label, r.pool, r.refusal.detail());
                }
            }
        }
        if let Some(e) = s.last_error {
            println!("  last error: {e}");
        }
    }
}
