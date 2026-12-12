//! **dad-desktop-engine**: the desktop's swap, routed and built on this
//! machine.
//!
//! The server streams what changes (`poolSubscribe`, `hubSubscribe`) and
//! serves the snapshots they follow (`getMarket`'s `pools` and `hub`
//! sections); everything else happens here, with the crates the solana.dad server uses for
//! `getQuote` and `buildSwap`:
//!
//! - [`book`]: the pools, accounts and hub window held, applied by the pool
//!   map's rules;
//! - [`route`]: `getQuote`'s routing on the book (`dad_quote`'s arithmetic);
//! - [`build`]: `buildSwap`'s steps on the book (`dad_swapbuild`);
//! - [`engine`]: the runtime that keeps the book and sends the swaps, signed
//!   on the device (`dad_vault::Device`), which never hands a key out;
//! - [`wallets`]: the wallets' balances, streamed on the same socket;
//! - [`perp`]: the perp orders `buildPerp` builds, signed and sent the same
//!   way;
//! - [`transfer`]: SOL or a token sent to another wallet, or a token burned,
//!   built here and signed on the device by its own rules;
//! - [`catchup`]: what tracked wallets did while the app was closed or the
//!   socket down, asked of DAD's history;
//! - [`connection`]: where it connects: solana.dad's free endpoint (HTTP,
//!   one call a second), a solana.dad key's (every stream), and an RPC of
//!   the trader's own for the standard calls.
//!
//! The pages around the swap read the DAD methods ([`api`]) through a cache
//! that fetches again what is on screen, and the tape through the same
//! socket ([`query`]).
//!
//! What the key's plan sells is learned from the server's answers
//! ([`plan`]), never written here: every call waits on it, and the window
//! shows what it does not sell as such.

pub mod api;
pub mod book;
pub mod build;
pub mod catchup;
pub mod connection;
pub mod engine;
pub mod meta;
pub mod perp;
pub mod plan;
pub mod query;
pub mod route;
pub mod rpc;
pub mod transfer;
pub mod wallets;

pub use connection::Connection;
pub use dad_quote::Direction;
pub use dad_swapbuild::Address;
pub use catchup::{CatchUp, Missed, Since};
pub use dad_vault;
pub use engine::{settings_path, Config, Endpoint, Engine, Link, MarketSync, Progress, Status, FREE_NO_TAPE};
pub use perp::{PerpAsk, PerpOp, PerpSide, PerpWatch, Placed, Trigger};
pub use plan::{Access, Lane, PlanView};
pub use query::{Query, Snapshot, Tape};
pub use route::{Ask, NoRoute, Route, Step};
pub use transfer::SendAsk;

/// wSOL: the SOL side of every route.
pub const WSOL: Address = dad_signals::pubkeys::WSOL_MINT;
pub const USDC: Address = dad_signals::pubkeys::USDC;
pub const USDT: Address = dad_signals::pubkeys::USDT;

/// Where a swap is, as [`Engine::swap`] reports it: `borrow()` reads it
/// without waiting.
pub type SwapWatch = tokio::sync::watch::Receiver<Progress>;

/// The channel the engine's answers come back on.
pub use tokio::sync::watch;
