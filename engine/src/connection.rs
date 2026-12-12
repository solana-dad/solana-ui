//! **Where the engine connects**, as solana.dad's open router does it.
//!
//! - **Free** (no key, the default): solana.dad's public endpoint,
//!   `https://solana.dad/`. JSON-RPC over HTTP alone, solana.dad's methods
//!   included, one call a second per address (a burst of five). No socket:
//!   the engine asks the markets again every few seconds instead of
//!   following their streams, and the live tapes are off.
//! - **A solana.dad key**: `rpc.solana.dad`, the key in the path of
//!   `https://` and `wss://`. Every stream, at the rates of the key's plan.
//! - **An RPC of the trader's own** (either way, optional): the standard
//!   Solana calls go there instead (the send, its status, the blockhash,
//!   the balances and accounts); solana.dad's own methods never do.
//!
//! Kept in `desktop.json` as `dad`. The key is never in a `Debug` print.

use serde::{Deserialize, Serialize};

use crate::engine::{settings_path, Endpoint};

/// solana.dad's public endpoint: no key, one call a second.
pub const FREE_HOST: &str = "solana.dad";
/// solana.dad's paid endpoint: the key in the path.
pub const PAID_HOST: &str = "rpc.solana.dad";
/// Where a key is made and its plan chosen.
pub const DASHBOARD: &str = "https://solana.dad";

/// The trader's choice: a key or none, an RPC of their own or none.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Connection {
    /// A solana.dad key. None: the free endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// An RPC of the trader's own, `https://…`, for the standard calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpc: Option<String>,
    /// For development, no window shows it: another host for solana.dad.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("key", &self.key.as_ref().map(|_| ".."))
            .field("rpc", &self.rpc.as_deref().map(mask_url))
            .field("host", &self.host)
            .finish()
    }
}

impl Connection {
    /// What [`settings_path`] says (`dad`), for the examples.
    pub fn saved() -> Connection {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Settings {
            dad: Connection,
        }
        std::fs::read(settings_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(|s| s.dad)
            .unwrap_or_default()
    }

    /// As typed, cleaned: a key without spaces or slashes, an RPC that is an
    /// `http(s)://` address, a host without its scheme. What does not read
    /// is none.
    pub fn clean(self) -> Connection {
        Connection {
            key: self.key.as_deref().and_then(clean_key),
            rpc: self.rpc.as_deref().and_then(clean_rpc),
            host: self.host.as_deref().and_then(clean_host),
        }
    }

    /// The free endpoint, or the paid one with the key.
    pub fn endpoint(&self) -> Endpoint {
        let key = self.key.as_deref().and_then(clean_key);
        let host = self.host.as_deref().and_then(clean_host);
        Endpoint {
            host: host.unwrap_or_else(|| if key.is_some() { PAID_HOST } else { FREE_HOST }.to_string()),
            key,
        }
    }

    /// The trader's own RPC, when one reads.
    pub fn rpc_url(&self) -> Option<String> {
        self.rpc.as_deref().and_then(clean_rpc)
    }

    pub fn is_free(&self) -> bool {
        self.key.as_deref().and_then(clean_key).is_none()
    }
}

/// A key as pasted: a whole `https://rpc.solana.dad/<key>` gives its key.
pub fn clean_key(s: &str) -> Option<String> {
    let s = s.trim();
    let s = s.rsplit('/').find(|p| !p.is_empty()).unwrap_or("");
    (!s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .then(|| s.to_string())
}

/// An RPC address: `http://` or `https://`, no spaces.
pub fn clean_rpc(s: &str) -> Option<String> {
    let s = s.trim();
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"))?;
    (!rest.is_empty() && !s.contains(char::is_whitespace)).then(|| s.to_string())
}

/// A web page's address: `https://` (or `http://`), something after it.
pub fn web_url(u: &str) -> bool {
    let u = u.trim();
    ["https://", "http://"]
        .iter()
        .any(|p| u.strip_prefix(p).is_some_and(|r| !r.is_empty() && !r.contains(char::is_whitespace)))
}

/// A host as typed: a pasted `https://…/` loses its scheme and slashes.
pub fn clean_host(s: &str) -> Option<String> {
    let s = s.trim();
    let s = ["https://", "http://", "wss://", "ws://"]
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .unwrap_or(s)
        .trim_end_matches('/');
    (!s.is_empty() && !s.contains(['/', ' '])).then(|| s.to_string())
}

/// An address with what a provider may hide a key in left out: its scheme
/// and host only.
pub fn mask_url(u: &str) -> String {
    let (scheme, rest) = u.split_once("://").unwrap_or(("", u));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let tail = if rest.len() > host.len() { "/***" } else { "" };
    format!("{scheme}://{host}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_is_the_free_endpoint_and_a_key_the_paid_one() {
        let free = Connection::default();
        assert!(free.is_free());
        assert_eq!(free.endpoint().http_url(), "https://solana.dad/");
        assert_eq!(free.endpoint().ws_url(), None);
        let paid = Connection { key: Some(" abc-123 ".into()), ..Connection::default() };
        assert!(!paid.is_free());
        assert_eq!(paid.endpoint().http_url(), "https://rpc.solana.dad/abc-123");
        assert_eq!(paid.endpoint().ws_url().as_deref(), Some("wss://rpc.solana.dad/abc-123"));
    }

    #[test]
    fn only_web_pages_open() {
        assert!(web_url("https://solana.dad"));
        assert!(!web_url("file:///etc/passwd"));
        assert!(!web_url("https://"));
    }

    #[test]
    fn a_pasted_address_gives_its_key_and_junk_is_none() {
        assert_eq!(clean_key("https://rpc.solana.dad/k_1/").as_deref(), Some("k_1"));
        assert_eq!(clean_key("   "), None);
        assert_eq!(clean_key("a b"), None);
    }

    #[test]
    fn an_rpc_must_be_http_and_is_masked_in_prints() {
        assert_eq!(clean_rpc(" https://node.example/abc ").as_deref(), Some("https://node.example/abc"));
        assert_eq!(clean_rpc("node.example"), None);
        assert_eq!(clean_rpc("https://"), None);
        assert_eq!(mask_url("https://user:pw@node.example/secret?x=1"), "https://node.example/***");
        let c = Connection { key: Some("secret".into()), rpc: Some("https://n.example/k".into()), host: None };
        let printed = format!("{c:?}");
        assert!(!printed.contains("secret") && !printed.contains("/k"), "{printed}");
    }
}
