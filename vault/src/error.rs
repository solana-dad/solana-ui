use std::fmt;

/// What went wrong, in words a trader reads: the window prints `to_string()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// No wallet file yet: create one first.
    NoVault,
    AlreadyExists,
    Locked,
    WrongPassword,
    WeakPassword,
    /// Not a key this app reads (base58 keypair, 32-byte seed, or a keygen JSON array).
    BadSecret,
    Duplicate(String),
    NotFound(String),
    TooMany,
    /// The file is there but is not a wallet file this build reads.
    Corrupt(String),
    Io(String),
    /// Bytes that are not a Solana transaction.
    BadTransaction(String),
    /// A transaction the signer will not sign: what it asked for.
    Refused(String),
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::NoVault => write!(f, "There is no wallet file yet. Create one first."),
            VaultError::AlreadyExists => write!(f, "A wallet file already exists on this computer."),
            VaultError::Locked => write!(f, "The wallets are locked. Unlock them with your password."),
            VaultError::WrongPassword => write!(f, "Wrong password."),
            VaultError::WeakPassword => write!(f, "Use a password of at least 8 characters."),
            VaultError::BadSecret => write!(
                f,
                "That is not a private key: paste the base58 key a wallet exports, or a keypair file's [..] array."
            ),
            VaultError::Duplicate(address) => write!(f, "Wallet {address} is already here."),
            VaultError::NotFound(address) => write!(f, "No wallet {address} here."),
            VaultError::TooMany => write!(f, "A wallet file holds at most {} wallets.", crate::store::MAX_WALLETS),
            VaultError::Corrupt(why) => write!(f, "The wallet file cannot be read: {why}."),
            VaultError::Io(why) => write!(f, "The wallet file could not be written: {why}."),
            VaultError::BadTransaction(why) => write!(f, "Not a transaction the signer reads: {why}."),
            VaultError::Refused(why) => write!(f, "Not signed: {why}."),
        }
    }
}

impl std::error::Error for VaultError {}
