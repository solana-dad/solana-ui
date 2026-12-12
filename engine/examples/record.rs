//! Records what the engine reads of a few markets, for the tests: each
//! market's `getMarket` `pools` section, the hub window cut to the pools
//! named, every account the router's modules read of them, and the `swap`
//! program's config and program-data length. Nothing is signed or sent.
//!
//! ```text
//! cargo run -p dad-desktop-engine --example record -- <out.json> <mint>... [--hub <pool>...]
//! ```

use std::time::Duration;

use base64::Engine as _;
use dad_desktop_engine::book::{Account, Book, MarketHub, MarketPools};
use dad_desktop_engine::rpc::Http;
use dad_desktop_engine::{Address, Connection};
use serde_json::{json, Value};

async fn call(url: &str, method: &str, params: Value) -> Result<Value, String> {
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let v: Value = reqwest::Client::new()
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    v.get("result").cloned().ok_or_else(|| format!("{method}: {v}"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (out, rest) = args.split_first().ok_or("usage: record <out.json> <mint>... [--hub <pool>...]")?;
    let at = rest.iter().position(|a| a == "--hub").unwrap_or(rest.len());
    let mints: Vec<Address> = rest[..at].iter().map(|m| m.parse().expect("a mint")).collect();
    let hub_pools: Vec<String> = rest.get(at + 1..).unwrap_or_default().to_vec();
    let url = Connection::saved().endpoint().http_url();
    let http = Http::new(url.clone());
    let mut book = Book::new();
    let mut wanted: Vec<Address> = Vec::new();
    let mut markets = serde_json::Map::new();
    for m in &mints {
        let page = call(&url, "getMarket", json!({"market": m.to_string(), "include": ["pools"], "poolsLimit": 128})).await?;
        let pools = page.get("pools").cloned().ok_or("no pools section")?;
        let typed: MarketPools = serde_json::from_value(pools.clone()).map_err(|e| e.to_string())?;
        wanted.extend(book.apply_snapshot(m, &typed).wanted);
        markets.insert(m.to_string(), pools);
    }
    let mut hub = Value::Null;
    if !hub_pools.is_empty() {
        let page = call(&url, "getMarket", json!({"market": dad_desktop_engine::WSOL.to_string(), "include": ["hub"], "hubAll": true})).await?;
        let mut h = page.get("hub").cloned().ok_or("no hub section")?;
        let pools: Vec<Value> = h["pools"].as_array().cloned().unwrap_or_default().into_iter()
            .filter(|p| hub_pools.iter().any(|k| p["pool"] == k.as_str()))
            .collect();
        let keys: Vec<String> = pools.iter().flat_map(|p| p["keys"].as_array().cloned().unwrap_or_default())
            .filter_map(|k| k.as_str().map(str::to_string)).collect();
        let keep = |list: &Value| -> Value {
            Value::Array(list.as_array().cloned().unwrap_or_default().into_iter()
                .filter(|a| a["pubkey"].as_str().is_some_and(|k| keys.iter().any(|x| x == k))).collect())
        };
        h["accounts"] = keep(&h["accounts"]);
        h["absent"] = keep(&h["absent"]);
        h["pools"] = Value::Array(pools);
        let typed: MarketHub = serde_json::from_value(h.clone()).map_err(|e| e.to_string())?;
        wanted.extend(book.hub_snapshot(&typed).map_err(|e| e.to_string())?.wanted);
        hub = h;
    }
    let config = Address::new_from_array(dad_desktop_engine::dad_wire::consts::CONFIG_PDA);
    wanted.extend(book.settle().wanted);
    wanted.extend([config, dad_desktop_engine::dad_token::address::RENT_SYSVAR]);
    for _ in 0..8 {
        if wanted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let got = http.accounts(&wanted).await?;
        wanted = book.set_accounts(got).wanted;
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let program_data = Address::new_from_array(dad_desktop_engine::dad_wire::consts::PROGRAM_DATA);
    let program_bytes = http.account_len(&program_data).await?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut accounts = serde_json::Map::new();
    let mut keys = book.account_keys();
    keys.sort();
    for k in keys {
        let v = match book.account(&k) {
            Some(Account::Present { slot, account }) => json!({
                "slot": slot, "owner": account.owner.to_string(), "lamports": account.lamports,
                "data": b64.encode(&account.data),
            }),
            Some(Account::Absent { slot }) => json!({"slot": slot, "absent": true}),
            None => continue,
        };
        accounts.insert(k.to_string(), v);
    }
    let doc = json!({"markets": markets, "hub": hub, "accounts": accounts, "programBytes": program_bytes});
    std::fs::write(out, serde_json::to_string_pretty(&doc).unwrap()).map_err(|e| e.to_string())?;
    println!("{} markets, {} accounts, hub {}, deploy {}", mints.len(), doc["accounts"].as_object().unwrap().len(),
        book.hub_live(), program_bytes.is_some());
    Ok(())
}
