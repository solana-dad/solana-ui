//! A wallet's streams, as the engine holds them: its lamports
//! (`accountSubscribe`), its token accounts (`programSubscribe` on both token
//! programs, filtered on the owner) and its trades on the tape
//! (`tradeSubscribe {signers}`, where a swap is seen landing). Prints each
//! ack, refusal and notification for a while; nothing is signed or sent.
//!
//! ```text
//! cargo run -p dad-desktop-engine --example streams -- <wallet> [seconds]
//! ```

use std::time::Duration;

use dad_desktop_engine::wallets::{lamports_params, tokens_params, TOKEN_PROGRAMS};
use dad_desktop_engine::{Address, Connection};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(wallet) = args.first().and_then(|w| w.parse::<Address>().ok()) else {
        eprintln!("usage: streams <wallet> [seconds]");
        std::process::exit(2);
    };
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(20);
    let url = Connection::saved().endpoint().ws_url().ok_or("streams need a solana.dad key (`dad.key` in desktop.json)")?;
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let (mut sink, mut stream) = ws.split();
    let asks = [
        ("accountSubscribe", lamports_params(&wallet)),
        ("programSubscribe", tokens_params(&wallet, TOKEN_PROGRAMS[0])),
        ("programSubscribe", tokens_params(&wallet, TOKEN_PROGRAMS[1])),
        ("tradeSubscribe", json!({"signers": [wallet.to_string()]})),
    ];
    for (id, (method, params)) in asks.iter().enumerate() {
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        sink.send(Message::text(body.to_string())).await.map_err(|e| e.to_string())?;
    }
    let until = tokio::time::sleep(Duration::from_secs(secs));
    tokio::pin!(until);
    loop {
        tokio::select! {
            _ = &mut until => return Ok(()),
            msg = stream.next() => {
                let t = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    other => {
                        println!("socket: {other:?}");
                        return Ok(());
                    }
                };
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                match v.get("id").and_then(Value::as_u64) {
                    Some(id) => println!("{}: {}", asks[id as usize].0, v.get("error").unwrap_or(&v["result"])),
                    None => println!("{} {}", v["method"], v["params"]["result"]),
                }
            }
        }
    }
}
