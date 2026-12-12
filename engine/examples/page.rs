//! One page of the DAD methods as the window reads it, or why it does not
//! read: `getMarket` of a market, with its kind.
//!
//! ```sh
//! cargo run -p dad-desktop-engine --example page -- <market> [perp]
//! ```

use dad_desktop_engine::rpc::Http;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut args = std::env::args().skip(1);
    let market = args.next().expect("a market");
    let kind = args.next().unwrap_or_default();
    let perp = kind == "perp";
    let http = Http::new(dad_desktop_engine::Connection::saved().endpoint().http_url());
    let r = if perp {
        http.page(&market, &["state", "changes", "volume", "stats", "book"], Some("perp")).await
    } else {
        http.page(&market, &["token", "state", "changes", "volume", "stats"], None).await
    };
    match r {
        Ok(m) => println!("{:#?}", m.market),
        Err(e) => println!("error: {e}"),
    }
}
