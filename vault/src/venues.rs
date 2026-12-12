//! **The venues the app trades on**: the router's modules, one each. The
//! engine quotes and builds on them, and the signer accepts a `swap` step
//! that calls one of their programs and no other.

use dad_venue::{Address, Venue};

/// Every venue, in the order of the router's folders.
pub static ALL: [&'static dyn Venue; 13] = [
    &dad_venue_heaven::MODULE,
    &dad_venue_meteora_damm_v1::MODULE,
    &dad_venue_meteora_damm_v2::MODULE,
    &dad_venue_meteora_dbc::MODULE,
    &dad_venue_meteora_dlmm::MODULE,
    &dad_venue_moonit::MODULE,
    &dad_venue_orca_whirlpool::MODULE,
    &dad_venue_pumpfun::MODULE,
    &dad_venue_pumpswap::MODULE,
    &dad_venue_raydium_clmm::MODULE,
    &dad_venue_raydium_cpmm::MODULE,
    &dad_venue_raydium_launchlab::MODULE,
    &dad_venue_raydium_v4::MODULE,
];

/// The venue whose program is `program`.
pub fn of_program(program: &Address) -> Option<&'static dyn Venue> {
    ALL.iter().copied().find(|v| v.info().program == *program)
}

/// `owner`'s associated token account of `mint` under `token_program`, as
/// bytes; `None` where the derivation has no address.
pub(crate) fn ata(owner: &Address, token_program: &Address, mint: &Address) -> Option<[u8; 32]> {
    dad_token::pda::ata(owner, token_program, mint).map(|a| a.to_bytes())
}
