//! Keypairs in and out: the formats wallets export, and a fresh one.

use ed25519_dalek::SigningKey;
use zeroize::Zeroizing;

use crate::VaultError;

/// A new keypair from the operating system's randomness.
pub fn generate() -> SigningKey {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(seed.as_mut()).expect("the operating system has no randomness");
    SigningKey::from_bytes(&seed)
}

/// The wallet's address: its public key in base58.
pub fn address(key: &SigningKey) -> String {
    bs58::encode(key.verifying_key().as_bytes()).into_string()
}

/// An address's 32 bytes, when `address` is base58 of exactly 32.
pub fn decode_address(address: &str) -> Option<[u8; 32]> {
    bs58::decode(address.trim())
        .into_vec()
        .ok()
        .and_then(|b| b.try_into().ok())
}

/// A private key as wallets hand it out:
/// - base58 of the 64-byte keypair (what Solana wallets export);
/// - a JSON array of 64 numbers (a `solana-keygen` file);
/// - base58 of a 32-byte seed.
///
/// A 64-byte keypair whose second half is not the first half's public key is
/// refused: a truncated or edited paste signs for nobody.
pub fn parse_secret(input: &str) -> Result<SigningKey, VaultError> {
    let text = input.trim();
    let bytes: Zeroizing<Vec<u8>> = if text.starts_with('[') {
        Zeroizing::new(serde_json::from_str::<Vec<u8>>(text).map_err(|_| VaultError::BadSecret)?)
    } else {
        Zeroizing::new(
            bs58::decode(text)
                .into_vec()
                .map_err(|_| VaultError::BadSecret)?,
        )
    };
    match bytes.len() {
        64 => {
            let mut pair = Zeroizing::new([0u8; 64]);
            pair.copy_from_slice(&bytes);
            SigningKey::from_keypair_bytes(&pair).map_err(|_| VaultError::BadSecret)
        }
        32 => {
            let mut seed = Zeroizing::new([0u8; 32]);
            seed.copy_from_slice(&bytes);
            Ok(SigningKey::from_bytes(&seed))
        }
        _ => Err(VaultError::BadSecret),
    }
}

/// The 64-byte keypair in base58: what [`parse_secret`] reads back, and what
/// Solana wallets import.
pub fn export(key: &SigningKey) -> Zeroizing<String> {
    let pair = Zeroizing::new(key.to_keypair_bytes());
    Zeroizing::new(bs58::encode(pair.as_ref()).into_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_reads_back_as_the_same_key() {
        let key = generate();
        let back = parse_secret(&export(&key)).unwrap();
        assert_eq!(address(&key), address(&back));
        assert_eq!(key.to_bytes(), back.to_bytes());
    }

    #[test]
    fn keygen_array_and_seed_are_read() {
        let key = generate();
        let array = serde_json::to_string(&key.to_keypair_bytes().to_vec()).unwrap();
        assert_eq!(address(&parse_secret(&array).unwrap()), address(&key));
        let seed = bs58::encode(key.to_bytes()).into_string();
        assert_eq!(
            address(&parse_secret(&format!("  {seed}\n")).unwrap()),
            address(&key)
        );
    }

    #[test]
    fn a_keypair_whose_halves_disagree_is_refused() {
        let mut pair = generate().to_keypair_bytes();
        pair[40] ^= 1;
        let text = bs58::encode(pair).into_string();
        assert_eq!(parse_secret(&text).err(), Some(VaultError::BadSecret));
    }

    #[test]
    fn junk_is_refused() {
        for junk in ["", "hello", "[1,2,3]", "0OIl", "[999]"] {
            assert_eq!(
                parse_secret(junk).err(),
                Some(VaultError::BadSecret),
                "{junk}"
            );
        }
    }
}
