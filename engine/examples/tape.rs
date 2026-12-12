//! The tape as the socket says it: subscribe once and print what comes.
//!
//! ```sh
//! cargo run -p dad-desktop-engine --example tape -- tradeSubscribe '{"mints":["<mint>"]}' 5
//! ```

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut args = std::env::args().skip(1);
    let method = args.next().unwrap_or_else(|| "deploySubscribe".into());
    let params: Value = args
        .next()
        .map(|p| serde_json::from_str(&p).expect("params are JSON"))
        .unwrap_or_else(|| json!({}));
    let count: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(3);
    let endpoint = dad_desktop_engine::Connection::saved().endpoint();
    let url = endpoint.ws_url().expect("the tape needs a solana.dad key (`dad.key` in desktop.json)");
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("the socket");
    let (mut sink, mut stream) = ws.split();
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    sink.send(Message::text(body.to_string())).await.expect("send");
    let mut seen = 0;
    while let Some(Ok(m)) = stream.next().await {
        if let Message::Text(t) = m {
            println!("{t}");
            seen += 1;
            if seen > count {
                break;
            }
        }
    }
}
