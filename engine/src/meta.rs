//! A market's face and links, from the CDN ([`CDN`]): a token's logo by
//! its mint, a perp's by its
//! market, a WebP of [`FACE`] pixels a side; a token's links as its
//! deploy's metadata names them.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dad_token::address::{TOKEN_2022_PROGRAM as TOKEN_2022, TOKEN_PROGRAM as TOKEN};
use dad_venue::Address;
use serde::Deserialize;
use tokio::sync::Semaphore;

/// Metaplex's Token Metadata program: where a coin's name, symbol and links
/// are kept.
pub const METAPLEX: Address = Address::from_str_const("metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s");

/// The Metaplex metadata account of `mint`: `["metadata", program, mint]`.
pub fn metadata_address(mint: &Address) -> Address {
    dad_token::pda::find(&[b"metadata", METAPLEX.as_ref(), mint.as_ref()], &METAPLEX)
        .map(|(a, _)| a)
        .unwrap_or_default()
}

/// The side of the picture, in pixels: twice the largest card face.
pub const FACE: u32 = 128;
/// The CDN until a session names one.
pub const CDN: &str = "https://cdn.solana.dad";
/// What is read of any one file at most.
const MAX_BYTES: usize = 1 << 20;
/// Fetches at once: a board's worth of faces, not all of them together.
const AT_ONCE: usize = 12;

/// Whose logo.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Logo {
    /// A token's, by its mint.
    Token(String),
    /// A perp's, by its market, as `getMarket` names it.
    Perp(String),
}

impl Logo {
    /// The logo on the CDN.
    pub fn url(&self) -> String {
        self.url_on(CDN)
    }

    fn url_on(&self, cdn: &str) -> String {
        match self {
            Logo::Token(mint) => format!("{cdn}/t/{}/{FACE}.webp", mint.trim()),
            Logo::Perp(market) => format!("{cdn}/p/{}/{FACE}.webp", market.trim()),
        }
    }
}

/// The links a token's deploy names.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Links {
    pub twitter: Option<String>,
    pub website: Option<String>,
    pub telegram: Option<String>,
}

impl Links {
    pub fn any(&self) -> bool {
        self.twitter.is_some() || self.website.is_some() || self.telegram.is_some()
    }

    /// Each one as a web address the app may open, or dropped. A token's
    /// creator writes these: a `file:`, `smb:` or `ms-msdt:` link, or a
    /// Windows share path, handed to the system's opener runs whatever
    /// handler it names, so only `http` and `https` are kept. An `@handle`
    /// (X, Telegram) or a bare `domain.tld/path` becomes its https address.
    fn kept(self) -> Self {
        Links {
            twitter: self.twitter.and_then(|s| link_url(&s, "https://x.com/")),
            website: self.website.and_then(|s| link_url(&s, "")),
            telegram: self.telegram.and_then(|s| link_url(&s, "https://t.me/")),
        }
    }
}

/// `raw` as an http(s) address, or `None`: an `http://` or `https://` one as
/// written, `@name` under `handle_base` (none for a website), a bare
/// `domain.tld[/path]` with `https://` in front. Anything else (another
/// scheme, a path, spaces or control characters) is not opened.
pub fn link_url(raw: &str, handle_base: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 512 || s.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let url = if lower.starts_with("https://") || lower.starts_with("http://") {
        s.to_string()
    } else if let Some(name) = s.strip_prefix('@') {
        if handle_base.is_empty() || name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        format!("{handle_base}{name}")
    } else {
        // A scheme of its own (`file:`, `javascript:`, `ms-msdt:`) or no host.
        let host = s.split(['/', '?', '#']).next().unwrap_or("");
        if !host.contains('.') || host.contains(':') {
            return None;
        }
        format!("https://{s}")
    };
    let host = url.split_once("://")?.1.split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty() && !host.contains('@')).then_some(url)
}

/// Public on-chain mint facts, not a launch or a migration.
#[derive(Debug, Clone, Deserialize)]
pub struct MintFacts {
    pub name: Option<String>,
    pub symbol: Option<String>,
    pub supply: f64,
}

fn text(data: &mut &[u8]) -> Option<String> {
    let (n, remaining) = data.split_at_checked(4)?;
    let len = u32::from_le_bytes(n.try_into().ok()?) as usize;
    let (s, remaining) = remaining.split_at_checked(len)?;
    *data = remaining;
    Some(std::str::from_utf8(s).ok()?.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_owned())
}

fn native_metadata<'a>(data: &'a [u8], mint: &Address) -> Option<&'a [u8]> {
    // Extended Token-2022 mints are padded to the account span, then have
    // AccountType::Mint (1) and a sequence of u16 type/u16 length TLVs.
    if *data.get(165)? != 1 { return None; }
    let mut tlv = data.get(166..)?;
    while let Some((header, rest)) = tlv.split_at_checked(4) {
        let tag = u16::from_le_bytes(header[..2].try_into().ok()?);
        let len = u16::from_le_bytes(header[2..].try_into().ok()?) as usize;
        let (value, rest) = rest.split_at_checked(len)?;
        if tag == 19 { // ExtensionType::TokenMetadata
            return (value.get(32..64)? == mint.as_ref()).then(|| &value[64..]);
        }
        if tag == 0 { break; }
        tlv = rest;
    }
    None
}

pub(crate) fn mint_facts(mint: &Address, owner: Address, data: &[u8], metadata: Option<(Address, &[u8])>) -> Option<MintFacts> {
    if (owner != TOKEN && owner != TOKEN_2022) || *data.get(45)? != 1 { return None; }
    // An initialized base mint is exactly 82 bytes, not a token account.
    if data.len() != 82 && (owner != TOKEN_2022 || data.get(165) != Some(&1)) { return None; }
    let atoms = u64::from_le_bytes(data.get(36..44)?.try_into().ok()?);
    let supply = atoms as f64 / 10f64.powi(i32::from(data[44]));
    let words = |mut raw| Some((text(&mut raw)?, text(&mut raw)?));
    let name_symbol = (owner == TOKEN_2022).then(|| native_metadata(data, mint)).flatten().and_then(words)
        .or_else(|| {
            let (program, raw) = metadata?;
            // MetadataV1: one key byte, update authority, then the mint.
            (program == METAPLEX && raw.first() == Some(&4) && raw.get(33..65)? == mint.as_ref())
                .then(|| raw.get(65..)).flatten().and_then(words)
        });
    let (name, symbol) = name_symbol.unwrap_or_default();
    Some(MintFacts { name: (!name.is_empty()).then_some(name), symbol: (!symbol.is_empty()).then_some(symbol), supply })
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .user_agent("solana-ui")
            .build()
            .unwrap_or_default()
    })
}

fn gate() -> &'static Semaphore {
    static GATE: OnceLock<Semaphore> = OnceLock::new();
    GATE.get_or_init(|| Semaphore::new(AT_ONCE))
}

/// The body at `url`; `None` when it is not there (404).
async fn get(url: &str) -> Result<Option<Vec<u8>>, String> {
    let _turn = gate().acquire().await.map_err(|e| e.to_string())?;
    let resp = client().get(url).send().await.map_err(|e| format!("{url}: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let mut resp = resp.error_for_status().map_err(|e| format!("{url}: {e}"))?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("{url}: {e}"))? {
        out.extend_from_slice(&chunk);
        if out.len() > MAX_BYTES {
            return Err(format!("{url}: larger than {MAX_BYTES} bytes"));
        }
    }
    Ok(Some(out))
}

/// The logo, a WebP of `FACE` a side; `None` when the CDN has none.
pub async fn logo(logo: &Logo) -> Result<Option<Arc<Vec<u8>>>, String> {
    Ok(get(&logo.url()).await?.map(Arc::new))
}

/// A token's links; none when the CDN knows of none.
pub async fn links(mint: &str) -> Result<Links, String> {
    let url = format!("{CDN}/t/{}/links.json", mint.trim());
    let Some(body) = get(&url).await? else {
        return Ok(Links::default());
    };
    let links: Links = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
    Ok(links.kept())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlaunched_mints_use_metaplex_or_token_2022_metadata() {
        let mint = Address::new_from_array([12; 32]);
        let mut data = vec![0; 82];
        data[36..44].copy_from_slice(&12_345_u64.to_le_bytes());
        data[44] = 2;
        data[45] = 1;
        let words = |name: &[u8], symbol: &[u8]| {
            let mut out = Vec::new();
            for s in [name, symbol] {
                out.extend((s.len() as u32).to_le_bytes());
                out.extend(s);
            }
            out
        };
        let mut metaplex = vec![0; 33];
        metaplex[0] = 4;
        metaplex.extend(mint.as_ref());
        metaplex.extend(words(b"Unlaunched\0\0", b"OLD"));
        let facts = mint_facts(&mint, TOKEN, &data, Some((METAPLEX, &metaplex))).unwrap();
        assert_eq!((facts.name.as_deref(), facts.symbol.as_deref(), facts.supply), (Some("Unlaunched"), Some("OLD"), 123.45));
        let truncated = mint_facts(&mint, TOKEN, &data, Some((METAPLEX, &metaplex[..70]))).unwrap();
        assert_eq!((truncated.name, truncated.supply), (None, 123.45));
        assert!(mint_facts(&mint, METAPLEX, &data, None).is_none());

        data.resize(166, 0);
        data[165] = 1;
        let mut tlv = vec![0; 32];
        tlv.extend(mint.as_ref());
        tlv.extend(words(b"New Standard", b"NEW"));
        data.extend(19_u16.to_le_bytes());
        data.extend((tlv.len() as u16).to_le_bytes());
        data.extend(tlv);
        let facts = mint_facts(&mint, TOKEN_2022, &data, Some((METAPLEX, &metaplex))).unwrap();
        assert_eq!((facts.name.as_deref(), facts.symbol.as_deref()), (Some("New Standard"), Some("NEW")));
    }

    #[test]
    fn logos_are_asked_of_the_cdn() {
        assert_eq!(
            Logo::Token("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into()).url_on(CDN),
            "https://cdn.solana.dad/t/EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v/128.webp"
        );
        assert_eq!(Logo::Perp("M1".into()).url_on(CDN), "https://cdn.solana.dad/p/M1/128.webp");
    }

    #[test]
    fn only_web_addresses_are_kept() {
        let l: Links = serde_json::from_str(r#"{"twitter": "@maker_1", "website": "example.com/coin", "telegram": "https://t.me/coin"}"#).unwrap();
        let l = l.kept();
        assert_eq!(l.twitter.as_deref(), Some("https://x.com/maker_1"));
        assert_eq!(l.website.as_deref(), Some("https://example.com/coin"));
        assert_eq!(l.telegram.as_deref(), Some("https://t.me/coin"));
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=x&crumb=location:\\\\host\\share",
            "smb://host/share/run.exe",
            "\\\\host\\share\\run.exe",
            "ipfs://bafkreickaajpwvz55dkbjo3jdka5thpzyfhsbdi7u527yyiprx35ft7hbi",
            "httos://example.com",
            "/usr/bin/xcalc",
            "x-apple.systempreferences:com.apple.preference",
            "https://user@evil.example",
            "Giftpot: every coin plays for a gift",
        ] {
            let l: Links = serde_json::from_value(serde_json::json!({ "website": bad, "twitter": bad, "telegram": bad })).unwrap();
            assert!(!l.kept().any(), "{bad}");
        }
    }

    #[test]
    fn empty_links_are_none() {
        let l: Links = serde_json::from_str(r#"{"twitter": "https://x.com/a", "website": "", "telegram": " "}"#).unwrap();
        let l = l.kept();
        assert_eq!(l.twitter.as_deref(), Some("https://x.com/a"));
        assert_eq!((l.website, l.telegram), (None, None));
        let l: Links = serde_json::from_str("{}").unwrap();
        assert!(!l.kept().any());
    }

    /// Over the network: `cargo test -p dad-desktop-engine cdn -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn the_cdn_answers() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let usdc = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let webp = logo(&Logo::Token(usdc.into())).await.unwrap().expect("USDC's logo");
        assert_eq!(&webp[8..12], b"WEBP");
        let none = "11111111111111111111111111111111";
        assert!(logo(&Logo::Token(none.into())).await.unwrap().is_none());
        assert_eq!(links(usdc).await.unwrap(), Links::default());
        assert_eq!(links(none).await.unwrap(), Links::default());
    }
}
