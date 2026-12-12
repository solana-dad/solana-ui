//! **Perp orders: what the signer signs besides a swap.**
//!
//! `buildPerp` puts one venue instruction in a transaction, on Jupiter Perps
//! or GMTrade, with the plumbing a swap has around it (the compute budget,
//! the wallet's token accounts, the wrap of its SOL) and, when the
//! collateral is paid in another token, one `swap` instruction in front of
//! it. A keeper executes what the venue instruction places: the position
//! opens or closes after the transaction lands.
//!
//! Unlike a swap's, the collateral does leave the wallet: into the venue's
//! request or order escrow, which only the venue's program moves. What the
//! signer holds the venue instruction to, read from its bytes with the
//! venue's IDL (Jupiter Perps' `createIncreasePositionMarketRequest`,
//! `createDecreasePositionMarketRequest`, `createDecreasePositionRequest2`,
//! `closePositionRequest2`; GMTrade's `prepare_user`, `prepare_position`,
//! `create_order_v2`, `update_order_v2`, `close_order_v2`):
//!
//! - the wallet is the owner, and every account the venue pays into (the
//!   receiver, the rent receiver, the account a decrease or a cancel pays
//!   out to) is the wallet or the wallet's own token account of the mint
//!   the instruction names;
//! - the collateral is taken from the wallet's own token account;
//! - no referral and no callback program: nobody else is named;
//! - GMTrade's keeper fee (`execution_lamports`, held by the order and
//!   refunded what the keeper does not use) is at most
//!   [`MAX_EXECUTION_LAMPORTS`];
//! - the order kinds are the trader's own (no swap order, no liquidation,
//!   no auto-deleveraging), and a GMTrade order names no swap path.
//!
//! What a venue instruction says (the action, the side, the collateral, the
//! size, the trigger) is [`PerpOrder`], which the device shows before it
//! signs. Whether the price is fair is the venue's oracle's: the keeper
//! fills at it, within the bound the order sets.

use dad_token::address::{TOKEN_2022_PROGRAM as TOKEN_2022, TOKEN_PROGRAM as TOKEN};
use serde::Serialize;
use solana_address::Address;

use crate::sign::{as_string, b58, refuse, Instruction, Wire};
use crate::VaultError;

pub const JUPITER_PERPS: Address = Address::from_str_const("PERPHjGBqRHArX4DySjwM6UJHiR3sWAatqfdBS2qQJu");
pub const GMTRADE_STORE: Address = Address::from_str_const("Gmso1uvJnLbawvw7yezdfCDcPydwW2s2iqG3w6MDucLo");

/// The most lamports a GMTrade order may hold for its keeper: 0.01 SOL,
/// thirty times what `buildPerp` asks (300,000).
pub const MAX_EXECUTION_LAMPORTS: u64 = 10_000_000;

/// Anchor's `sha256("global:<name>")[..8]`.
const JUP_INCREASE: [u8; 8] = [0xb8, 0x55, 0xc7, 0x18, 0x69, 0xab, 0x9c, 0x38];
const JUP_DECREASE: [u8; 8] = [0x4a, 0xc6, 0xc3, 0x56, 0xc1, 0x63, 0x01, 0x4f];
const JUP_DECREASE_2: [u8; 8] = [0x69, 0x40, 0xc9, 0x52, 0xfa, 0x0e, 0x6d, 0x4d];
const JUP_CLOSE_REQUEST_2: [u8; 8] = [0x79, 0x44, 0xa2, 0x1c, 0xd8, 0x2f, 0xc8, 0x42];
const GM_PREPARE_USER: [u8; 8] = [0xbe, 0xad, 0x8f, 0xc1, 0x8b, 0x50, 0xe7, 0x85];
const GM_PREPARE_POSITION: [u8; 8] = [0xb2, 0xd7, 0x37, 0x5a, 0x89, 0x0f, 0x6c, 0x0f];
const GM_CREATE_ORDER_V2: [u8; 8] = [0xc8, 0x9d, 0x03, 0xb6, 0x03, 0xa4, 0xa2, 0xf0];
const GM_UPDATE_ORDER_V2: [u8; 8] = [0xc3, 0xaf, 0xcf, 0x21, 0xab, 0xf6, 0x29, 0xb0];
const GM_CLOSE_ORDER_V2: [u8; 8] = [0xd5, 0xd9, 0x62, 0x64, 0xe1, 0xcd, 0x4c, 0xb8];

/// GMTrade's USD values carry 20 decimals; the summary's, 6.
const GM_USD_TO_E6: u128 = 100_000_000_000_000;

/// Where a perp order goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PerpVenue {
    Jupiter,
    Gmtrade,
}

impl PerpVenue {
    pub fn of(program: &[u8; 32]) -> Option<PerpVenue> {
        if *program == JUPITER_PERPS.to_bytes() {
            Some(PerpVenue::Jupiter)
        } else if *program == GMTRADE_STORE.to_bytes() {
            Some(PerpVenue::Gmtrade)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PerpVenue::Jupiter => "Jupiter Perps",
            PerpVenue::Gmtrade => "GMTrade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PerpSide {
    Long,
    Short,
}

/// What the order does once a keeper executes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PerpAction {
    /// Opens or adds size at the mark, within the order's price bound.
    Increase,
    /// Opens or adds size once the price reaches the trigger (GMTrade).
    LimitIncrease,
    /// Adds collateral, no size.
    AddCollateral,
    /// Closes size at the mark.
    Decrease,
    /// Takes collateral out, no size.
    RemoveCollateral,
    /// Closes size once the price crosses the trigger (Jupiter: the
    /// direction is [`PerpOrder::trigger_above`]).
    Trigger,
    /// GMTrade's limit decrease.
    TakeProfit,
    /// GMTrade's stop-loss decrease.
    StopLoss,
    /// Moves a resting order's trigger or size (GMTrade).
    Update,
    /// Closes a resting request or order: its collateral and fee back.
    Cancel,
}

impl PerpAction {
    /// Collateral goes into the venue.
    pub fn takes_collateral(self) -> bool {
        matches!(self, PerpAction::Increase | PerpAction::LimitIncrease | PerpAction::AddCollateral)
    }
}

/// **A perp order, as its venue instruction says it.** Amounts are atoms of
/// `mint`; USD figures carry six decimals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpOrder {
    pub venue: PerpVenue,
    pub action: PerpAction,
    /// When the bytes say it: an increase's, a GMTrade order's.
    pub side: Option<PerpSide>,
    /// The collateral's mint: what the order takes in, or what a decrease
    /// pays out in.
    pub mint: Option<String>,
    /// Atoms of `mint` the order takes from the wallet (an increase), or
    /// takes out of the position (a GMTrade decrease).
    #[serde(serialize_with = "as_string")]
    pub collateral_atoms: u64,
    /// The collateral a Jupiter decrease takes out of the position, USD.
    #[serde(serialize_with = "as_string")]
    pub collateral_usd_e6: u64,
    /// The size the order adds or closes, USD.
    #[serde(serialize_with = "as_string")]
    pub size_usd_e6: u64,
    /// It closes the whole position.
    pub entire: bool,
    /// Jupiter's trigger, USD. A GMTrade trigger is in the index token's
    /// atoms, which the bytes do not name: `None`.
    pub trigger_price_e6: Option<u64>,
    pub trigger_above: Option<bool>,
    /// The worst price the keeper may fill at (Jupiter's `priceSlippage`).
    pub price_limit_e6: Option<u64>,
    /// GMTrade's keeper fee, held by the order: what is not used comes back.
    #[serde(serialize_with = "as_string")]
    pub execution_lamports: u64,
    /// The request or order account the transaction places or closes.
    pub order: String,
    pub position: Option<String>,
}

/// What one venue instruction is.
pub(crate) enum Read {
    /// GMTrade's `prepare_user` / `prepare_position`: the wallet's own
    /// accounts on the store, paid by it, in front of an order.
    Prepare,
    Order(PerpOrder),
}

/// The params of a venue instruction, after its eight bytes.
struct Params<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Params<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], VaultError> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.data.len());
        let end = end.ok_or_else(|| refuse("its params end early"))?;
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, VaultError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, VaultError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> Result<u64, VaultError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }

    fn u128(&mut self) -> Result<u128, VaultError> {
        Ok(u128::from_le_bytes(self.take(16)?.try_into().expect("16 bytes")))
    }

    fn bool(&mut self) -> Result<bool, VaultError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(refuse("a flag of its params is neither 0 nor 1")),
        }
    }

    /// Borsh's `Option`: a tag, then the value when it is 1.
    fn option<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, VaultError>) -> Result<Option<T>, VaultError> {
        if self.bool()? {
            f(self).map(Some)
        } else {
            Ok(None)
        }
    }

    fn end(&self) -> Result<(), VaultError> {
        if self.at == self.data.len() {
            Ok(())
        } else {
            Err(refuse("bytes follow its params"))
        }
    }
}

/// The instruction's accounts, read as static keys.
struct Accounts<'t, 'a> {
    tx: &'t Wire<'a>,
    ix: &'t Instruction<'a>,
    program: [u8; 32],
}

impl Accounts<'_, '_> {
    fn key(&self, j: usize) -> Result<[u8; 32], VaultError> {
        if j >= self.ix.accounts.len() {
            return Err(refuse(format!("it names {} accounts, fewer than the venue's", self.ix.accounts.len())));
        }
        self.tx
            .account(self.ix, j)
            .copied()
            .ok_or_else(|| refuse("it names an account from a lookup table"))
    }

    /// An optional account Anchor sets to the program itself when absent.
    fn absent(&self, j: usize) -> Result<bool, VaultError> {
        Ok(self.key(j)? == self.program)
    }

    fn must_be(&self, j: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        let k = self.key(j)?;
        if k != *payer {
            return Err(refuse(format!("its {what} is {}, not this wallet", b58(&k))));
        }
        Ok(())
    }

    fn must_be_absent(&self, j: usize, what: &str) -> Result<(), VaultError> {
        if !self.absent(j)? {
            return Err(refuse(format!("it names a {what}, {}", b58(&self.key(j)?))));
        }
        Ok(())
    }

    /// Account `j` is the wallet's own token account of the mint at `mint`.
    fn own_account(&self, j: usize, mint: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        let (k, m) = (self.key(j)?, self.key(mint)?);
        if !own_ata(payer, &m, &k) {
            return Err(refuse(format!(
                "its {what} {} is not this wallet's token account of {}",
                b58(&k),
                b58(&m)
            )));
        }
        Ok(())
    }

    fn own_or_absent(&self, j: usize, mint: usize, payer: &[u8; 32], what: &str) -> Result<(), VaultError> {
        if self.absent(j)? {
            return Ok(());
        }
        if self.absent(mint)? {
            return Err(refuse(format!("its {what} names no mint")));
        }
        self.own_account(j, mint, payer, what)
    }
}

/// `account` is `owner`'s associated token account of `mint`, under either
/// token program.
fn own_ata(owner: &[u8; 32], mint: &[u8; 32], account: &[u8; 32]) -> bool {
    let (o, m) = (Address::from(*owner), Address::from(*mint));
    [TOKEN, TOKEN_2022]
        .iter()
        .any(|tp| crate::venues::ata(&o, tp, &m) == Some(*account))
}

/// USD with 20 decimals as USD with 6.
fn gm_usd(v: u128) -> u64 {
    u64::try_from(v / GM_USD_TO_E6).unwrap_or(u64::MAX)
}

/// One venue instruction of `tx`, which `payer` signs.
pub(crate) fn judge(payer: &[u8; 32], tx: &Wire<'_>, ix: &Instruction<'_>, venue: PerpVenue) -> Result<Read, VaultError> {
    let program = match venue {
        PerpVenue::Jupiter => JUPITER_PERPS,
        PerpVenue::Gmtrade => GMTRADE_STORE,
    }
    .to_bytes();
    let a = Accounts { tx, ix, program };
    let disc: [u8; 8] = ix
        .data
        .get(..8)
        .and_then(|d| d.try_into().ok())
        .ok_or_else(|| refuse(format!("a {} instruction without its eight bytes", venue.name())))?;
    let mut p = Params { data: ix.data, at: 8 };
    match venue {
        PerpVenue::Jupiter => jupiter(payer, &a, disc, &mut p),
        PerpVenue::Gmtrade => gmtrade(payer, &a, disc, &mut p),
    }
}

fn jupiter(payer: &[u8; 32], a: &Accounts<'_, '_>, disc: [u8; 8], p: &mut Params<'_>) -> Result<Read, VaultError> {
    let order = |action, mint: usize, request: usize, position: usize| -> Result<PerpOrder, VaultError> {
        Ok(PerpOrder {
            venue: PerpVenue::Jupiter,
            action,
            side: None,
            mint: Some(b58(&a.key(mint)?)),
            collateral_atoms: 0,
            collateral_usd_e6: 0,
            size_usd_e6: 0,
            entire: false,
            trigger_price_e6: None,
            trigger_above: None,
            price_limit_e6: None,
            execution_lamports: 0,
            order: b58(&a.key(request)?),
            position: Some(b58(&a.key(position)?)),
        })
    };
    match disc {
        // owner, fundingAccount, perpetuals, pool, position, positionRequest,
        // positionRequestAta, custody, collateralCustody, inputMint,
        // referral, ...
        JUP_INCREASE => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 9, payer, "funding account")?;
            a.must_be_absent(10, "referral")?;
            let size = p.u64()?;
            let collateral = p.u64()?;
            let side = match p.u8()? {
                1 => PerpSide::Long,
                2 => PerpSide::Short,
                _ => return Err(refuse("its side is neither long nor short")),
            };
            let limit = p.u64()?;
            let _jupiter_minimum_out = p.option(Params::u64)?;
            let _counter = p.u64()?;
            p.end()?;
            if collateral == 0 && size == 0 {
                return Err(refuse("the increase adds nothing"));
            }
            let action = if size == 0 { PerpAction::AddCollateral } else { PerpAction::Increase };
            Ok(Read::Order(PerpOrder {
                side: Some(side),
                collateral_atoms: collateral,
                size_usd_e6: size,
                price_limit_e6: Some(limit),
                ..order(action, 9, 5, 4)?
            }))
        }
        // owner, receivingAccount, perpetuals, pool, position,
        // positionRequest, positionRequestAta, custody, collateralCustody,
        // desiredMint, referral, ...
        JUP_DECREASE => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 9, payer, "receiving account")?;
            a.must_be_absent(10, "referral")?;
            let collateral_usd = p.u64()?;
            let size = p.u64()?;
            let limit = p.u64()?;
            let _jupiter_minimum_out = p.option(Params::u64)?;
            let entire = p.option(Params::bool)?.unwrap_or(false);
            let _counter = p.u64()?;
            p.end()?;
            let action = if size == 0 && !entire { PerpAction::RemoveCollateral } else { PerpAction::Decrease };
            Ok(Read::Order(PerpOrder {
                collateral_usd_e6: collateral_usd,
                size_usd_e6: size,
                entire,
                price_limit_e6: Some(limit),
                ..order(action, 9, 5, 4)?
            }))
        }
        // owner, receivingAccount, perpetuals, pool, position,
        // positionRequest, positionRequestAta, custody, custodyDoves,
        // custodyPythnet, collateralCustody, desiredMint, referral, ...
        JUP_DECREASE_2 => {
            a.must_be(0, payer, "owner")?;
            a.own_account(1, 11, payer, "receiving account")?;
            a.must_be_absent(12, "referral")?;
            let collateral_usd = p.u64()?;
            let size = p.u64()?;
            let trigger = match p.u8()? {
                0 => false,
                1 => true,
                _ => return Err(refuse("its request type is neither market nor trigger")),
            };
            let limit = p.option(Params::u64)?;
            let _jupiter_minimum_out = p.option(Params::u64)?;
            let trigger_price = p.option(Params::u64)?;
            let above = p.option(Params::bool)?;
            let entire = p.option(Params::bool)?.unwrap_or(false);
            let _counter = p.u64()?;
            p.end()?;
            if trigger && trigger_price.is_none() {
                return Err(refuse("its trigger has no price"));
            }
            let action = match (trigger, size == 0 && !entire) {
                (true, _) => PerpAction::Trigger,
                (false, true) => PerpAction::RemoveCollateral,
                (false, false) => PerpAction::Decrease,
            };
            Ok(Read::Order(PerpOrder {
                collateral_usd_e6: collateral_usd,
                size_usd_e6: size,
                entire,
                trigger_price_e6: trigger_price,
                trigger_above: above,
                price_limit_e6: limit,
                ..order(action, 11, 5, 4)?
            }))
        }
        // keeper (absent), owner, ownerAta, pool, positionRequest,
        // positionRequestAta, position, mint, ...
        JUP_CLOSE_REQUEST_2 => {
            if !a.absent(0)? {
                a.must_be(0, payer, "keeper")?;
            }
            a.must_be(1, payer, "owner")?;
            a.own_or_absent(2, 7, payer, "refund account")?;
            p.end()?;
            Ok(Read::Order(order(PerpAction::Cancel, 7, 4, 6)?))
        }
        d => Err(refuse(format!(
            "it is Jupiter Perps instruction {}, which this signer does not sign",
            hex(&d)
        ))),
    }
}

fn gmtrade(payer: &[u8; 32], a: &Accounts<'_, '_>, disc: [u8; 8], p: &mut Params<'_>) -> Result<Read, VaultError> {
    match disc {
        // owner, store, user / market, position, system_program
        GM_PREPARE_USER | GM_PREPARE_POSITION => {
            a.must_be(0, payer, "owner")?;
            Ok(Read::Prepare)
        }
        // owner, receiver, store, market, user, order, position,
        // initial_collateral_token, final_output_token, long_token,
        // short_token, four escrows, initial_collateral_token_source,
        // system, token, associated token, callback_authority,
        // callback_program, ...
        GM_CREATE_ORDER_V2 => {
            a.must_be(0, payer, "owner")?;
            a.must_be(1, payer, "receiver")?;
            a.own_or_absent(15, 7, payer, "collateral source")?;
            a.must_be_absent(20, "callback program")?;
            let _nonce = p.take(32)?;
            let kind = p.u8()?;
            let _decrease_swap = p.option(Params::u8)?;
            let execution = p.u64()?;
            let swap_path = p.u8()?;
            let collateral = p.u64()?;
            let size = p.u128()?;
            let long = p.bool()?;
            let _collateral_long = p.bool()?;
            let _min_output = p.option(Params::u128)?;
            let trigger = p.option(Params::u128)?;
            let _acceptable = p.option(Params::u128)?;
            let _unwrap = p.bool()?;
            let _valid_from = p.option(Params::u64)?;
            let callback = p.option(Params::u8)?;
            p.end()?;
            if callback.is_some() {
                return Err(refuse("it asks for a callback"));
            }
            if swap_path != 0 {
                return Err(refuse("the order swaps through other markets"));
            }
            if execution > MAX_EXECUTION_LAMPORTS {
                return Err(refuse(format!(
                    "it holds {execution} lamports for the keeper, over the {MAX_EXECUTION_LAMPORTS} the signer allows"
                )));
            }
            let action = match kind {
                3 if size == 0 => PerpAction::AddCollateral,
                3 => PerpAction::Increase,
                4 if size == 0 => PerpAction::RemoveCollateral,
                4 => PerpAction::Decrease,
                6 => PerpAction::LimitIncrease,
                7 => PerpAction::TakeProfit,
                8 => PerpAction::StopLoss,
                k => return Err(refuse(format!("it is order kind {k}, not one a trader places"))),
            };
            if matches!(action, PerpAction::LimitIncrease | PerpAction::TakeProfit | PerpAction::StopLoss) && trigger.is_none() {
                return Err(refuse("its trigger has no price"));
            }
            // An increase takes the initial collateral; a decrease pays the
            // final output token.
            let mint = if action.takes_collateral() { 7 } else { 8 };
            let mint = (!a.absent(mint)?).then(|| a.key(mint)).transpose()?;
            Ok(Read::Order(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action,
                side: Some(if long { PerpSide::Long } else { PerpSide::Short }),
                mint: mint.as_ref().map(b58),
                collateral_atoms: collateral,
                collateral_usd_e6: 0,
                size_usd_e6: gm_usd(size),
                entire: false,
                trigger_price_e6: None,
                trigger_above: None,
                price_limit_e6: None,
                execution_lamports: execution,
                order: b58(&a.key(5)?),
                position: (!a.absent(6)?).then(|| a.key(6).map(|k| b58(&k))).transpose()?,
            }))
        }
        // owner, store, market, order, callback_authority, callback_program, ...
        GM_UPDATE_ORDER_V2 => {
            a.must_be(0, payer, "owner")?;
            a.must_be_absent(5, "callback program")?;
            let size = p.option(Params::u128)?;
            let _acceptable = p.option(Params::u128)?;
            let _trigger = p.option(Params::u128)?;
            let _min_output = p.option(Params::u128)?;
            let _valid_from = p.option(Params::u64)?;
            p.end()?;
            Ok(Read::Order(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action: PerpAction::Update,
                side: None,
                mint: None,
                collateral_atoms: 0,
                collateral_usd_e6: 0,
                size_usd_e6: size.map_or(0, gm_usd),
                entire: false,
                trigger_price_e6: None,
                trigger_above: None,
                price_limit_e6: None,
                execution_lamports: 0,
                order: b58(&a.key(3)?),
                position: None,
            }))
        }
        // executor, store, store_wallet, owner, receiver, rent_receiver,
        // user, referrer_user, order, four tokens, four escrows, the four
        // accounts they are paid back to, ..., callback_authority,
        // callback_program, ...
        GM_CLOSE_ORDER_V2 => {
            a.must_be(0, payer, "executor")?;
            a.must_be(3, payer, "owner")?;
            a.must_be(4, payer, "receiver")?;
            a.must_be(5, payer, "rent receiver")?;
            for (j, mint) in (17..21).zip(9..13) {
                a.own_or_absent(j, mint, payer, "refund account")?;
            }
            a.must_be_absent(25, "callback program")?;
            let reason = p.u32()? as usize;
            p.take(reason)?;
            p.end()?;
            Ok(Read::Order(PerpOrder {
                venue: PerpVenue::Gmtrade,
                action: PerpAction::Cancel,
                side: None,
                mint: None,
                collateral_atoms: 0,
                collateral_usd_e6: 0,
                size_usd_e6: 0,
                entire: false,
                trigger_price_e6: None,
                trigger_above: None,
                price_limit_e6: None,
                execution_lamports: 0,
                order: b58(&a.key(8)?),
                position: None,
            }))
        }
        d => Err(refuse(format!("it is GMTrade instruction {}, which this signer does not sign", hex(&d)))),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anchor's discriminators, from the instructions' names.
    #[test]
    fn the_discriminators_are_the_idls() {
        fn global(name: &str) -> [u8; 8] {
            use sha2::Digest;
            sha2::Sha256::digest(format!("global:{name}").as_bytes())[..8].try_into().unwrap()
        }
        assert_eq!(JUP_INCREASE, global("create_increase_position_market_request"));
        assert_eq!(JUP_DECREASE, global("create_decrease_position_market_request"));
        assert_eq!(JUP_DECREASE_2, global("create_decrease_position_request2"));
        assert_eq!(JUP_CLOSE_REQUEST_2, global("close_position_request2"));
        assert_eq!(GM_PREPARE_USER, global("prepare_user"));
        assert_eq!(GM_PREPARE_POSITION, global("prepare_position"));
        assert_eq!(GM_CREATE_ORDER_V2, global("create_order_v2"));
        assert_eq!(GM_UPDATE_ORDER_V2, global("update_order_v2"));
        assert_eq!(GM_CLOSE_ORDER_V2, global("close_order_v2"));
    }

    use crate::sign::{inspect, Policy};
    use base64::Engine as _;

    const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
    const WSOL: &str = "So11111111111111111111111111111111111111112";

    /// What `buildPerp` answered, mainnet, 2026-10-11: one build of every
    /// operation of both venues.
    struct Build {
        name: String,
        wallet: [u8; 32],
        wire: Vec<u8>,
        quote: serde_json::Value,
        accounts: serde_json::Value,
    }

    fn builds() -> Vec<Build> {
        let v: Vec<serde_json::Value> = serde_json::from_str(include_str!("../tests/fixtures/perp_builds.json")).unwrap();
        v.into_iter()
            .map(|b| Build {
                name: b["name"].as_str().unwrap().to_string(),
                wallet: crate::keys::decode_address(b["wallet"].as_str().unwrap()).unwrap(),
                wire: base64::engine::general_purpose::STANDARD.decode(b["transaction"].as_str().unwrap()).unwrap(),
                quote: b["quote"].clone(),
                accounts: b["accounts"].clone(),
            })
            .collect()
    }

    fn build(name: &str) -> Build {
        builds().into_iter().find(|b| b.name == name).unwrap()
    }

    fn order(b: &Build) -> PerpOrder {
        inspect(&b.wallet, &b.wire, &Policy::default())
            .unwrap_or_else(|e| panic!("{}: {e}", b.name))
            .perp
            .unwrap()
    }

    #[test]
    fn every_build_is_read_as_its_operation() {
        use PerpAction::*;
        let want = [
            ("jupiter_open", Increase),
            ("gmtrade_open_funded", Increase),
            ("jupiter_close", Decrease),
            ("jupiter_deposit", AddCollateral),
            ("jupiter_withdraw", RemoveCollateral),
            ("jupiter_take_profit", Trigger),
            ("jupiter_stop_loss", Trigger),
            ("gmtrade_close", Decrease),
            ("gmtrade_limit", LimitIncrease),
            ("gmtrade_take_profit", TakeProfit),
            ("gmtrade_stop_loss", StopLoss),
            ("gmtrade_deposit", AddCollateral),
            ("gmtrade_withdraw", RemoveCollateral),
            ("jupiter_cancel", Cancel),
            ("gmtrade_cancel", Cancel),
        ];
        assert_eq!(builds().len(), want.len());
        for b in builds() {
            let o = order(&b);
            let (_, action) = want.iter().find(|(n, _)| *n == b.name).unwrap();
            assert_eq!(o.action, *action, "{}", b.name);
            let venue = if b.name.starts_with("jupiter") { PerpVenue::Jupiter } else { PerpVenue::Gmtrade };
            assert_eq!(o.venue, venue, "{}", b.name);
            assert_eq!(o.order, b.accounts["order"].as_str().unwrap(), "{}: the order the build names", b.name);
        }
    }

    #[test]
    fn an_open_says_its_collateral_and_size() {
        let b = build("jupiter_open");
        let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
        let o = s.perp.clone().unwrap();
        let atoms: u64 = b.quote["collateralAmount"].as_str().unwrap().parse().unwrap();
        assert_eq!((o.side, o.mint.as_deref(), o.collateral_atoms), (Some(PerpSide::Long), Some(WSOL), atoms));
        assert_eq!(o.size_usd_e6, b.quote["notionalUsdE6"].as_u64().unwrap());
        // Over the mark: the most a long pays.
        assert!(o.price_limit_e6.unwrap() > b.quote["mark"]["priceE6"].as_u64().unwrap());
        assert_eq!((s.spend_mint.as_deref(), s.spend_max), (Some(WSOL), atoms));
        assert_eq!(s.venues, vec!["Jupiter Perps".to_string()]);

        // Funded: the swap pays SOL for exactly the USDC the order takes.
        let b = build("gmtrade_open_funded");
        let s = inspect(&b.wallet, &b.wire, &Policy::default()).unwrap();
        let o = s.perp.clone().unwrap();
        assert_eq!(s.version, crate::sign::Version::V1);
        assert_eq!((s.spend_mint.as_deref(), s.receive_mint.as_deref(), o.mint.as_deref()), (Some(WSOL), Some(USDC), Some(USDC)));
        assert_eq!(o.collateral_atoms, b.quote["collateralAmount"].as_str().unwrap().parse::<u64>().unwrap());
        assert!(s.receive_at_least >= o.collateral_atoms);
        assert_eq!(o.size_usd_e6, 20_000_000);
        assert_eq!(o.execution_lamports, 300_000);
        assert_eq!(s.venues.last().map(String::as_str), Some("GMTrade"));
        assert!(s.creates >= 2, "the user and the position prepared, the token accounts created");
    }

    #[test]
    fn a_trigger_says_its_price() {
        let o = order(&build("jupiter_take_profit"));
        assert_eq!((o.trigger_price_e6, o.trigger_above, o.entire), (Some(200_000_000), Some(true), true));
        let o = order(&build("jupiter_stop_loss"));
        assert_eq!((o.trigger_price_e6, o.trigger_above), (Some(50_000_000), Some(false)));
    }

    #[test]
    fn another_wallet_signs_none_of_them() {
        let stranger = crate::keys::decode_address("B63AfSbthvDfR62VQ2pFG8k12c2nN7zztLgWKrRyALeH").unwrap();
        for b in builds() {
            assert!(matches!(inspect(&stranger, &b.wire, &Policy::default()), Err(VaultError::Refused(_))), "{}", b.name);
        }
    }

    /// `b`'s wire with the `j`th account of its venue instruction pointed at
    /// another static key: one that is neither the wallet nor a program.
    fn repoint(b: &Build, j: usize) -> Vec<u8> {
        let tx = Wire::parse(&b.wire).unwrap();
        let ix = tx
            .instructions
            .iter()
            .filter(|ix| PerpVenue::of(&tx.keys[ix.program]).is_some())
            .last()
            .unwrap();
        let at = ix.accounts.as_ptr() as usize - b.wire.as_ptr() as usize + j;
        // Not a program, not the account there now, not a token account the
        // transaction creates for the wallet.
        let mut taken: Vec<usize> = tx.instructions.iter().map(|ix| ix.program).collect();
        taken.push(ix.accounts[j] as usize);
        taken.extend(tx.instructions.iter().filter(|ix| ix.data == [1]).map(|ix| ix.accounts[1] as usize));
        let other = (1..tx.keys.len()).find(|k| tx.keys[*k] != b.wallet && !taken.contains(k)).unwrap();
        let mut wire = b.wire.clone();
        wire[at] = other as u8;
        wire
    }

    fn refused(name: &str, wire: impl FnOnce(&Build) -> Vec<u8>, words: &str) {
        let b = build(name);
        match inspect(&b.wallet, &wire(&b), &Policy::default()) {
            Err(VaultError::Refused(why)) => assert!(why.contains(words), "{name}: {why}"),
            other => panic!("{name}: signed {other:?}"),
        }
    }

    #[test]
    fn nobody_else_is_paid() {
        refused("jupiter_close", |b| repoint(b, 1), "receiving account");
        refused("jupiter_open", |b| repoint(b, 1), "funding account");
        refused("jupiter_open", |b| repoint(b, 10), "referral");
        refused("jupiter_cancel", |b| repoint(b, 2), "refund account");
        refused("gmtrade_limit", |b| repoint(b, 1), "receiver");
        refused("gmtrade_limit", |b| repoint(b, 20), "callback program");
        refused("gmtrade_cancel", |b| repoint(b, 5), "rent receiver");
        refused("gmtrade_cancel", |b| repoint(b, 18), "refund account");
    }

    #[test]
    fn a_keeper_fee_over_the_cap_is_refused() {
        refused(
            "gmtrade_limit",
            |b| {
                let tx = Wire::parse(&b.wire).unwrap();
                let ix = tx.instructions.iter().find(|ix| ix.data.starts_with(&GM_CREATE_ORDER_V2)).unwrap();
                // The discriminator, the nonce, the kind, no swap type: the lamports.
                let at = ix.data.as_ptr() as usize - b.wire.as_ptr() as usize + 8 + 32 + 1 + 1;
                let mut wire = b.wire.clone();
                wire[at..at + 8].copy_from_slice(&(MAX_EXECUTION_LAMPORTS + 1).to_le_bytes());
                wire
            },
            "for the keeper",
        );
    }
}
