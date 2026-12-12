//! One error type for every `mirage-extras` subsystem.
//!
//! Variants are deliberately typed: callers must be able to distinguish a
//! wrong vault passphrase from a corrupted file, and a missing AI key from a
//! network failure, without string matching.

use thiserror::Error;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ExtrasError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid configuration: {0}")]
    Config(String),

    #[error("vault is locked")]
    Locked,

    #[error("wrong password or corrupted vault")]
    BadPassword,

    #[error("vault file is malformed: {0}")]
    VaultFormat(String),

    #[error("crypto failure: {0}")]
    Crypto(String),

    #[error("userscript error: {0}")]
    Userscript(String),

    #[error("reader extraction failed: {0}")]
    Reader(String),

    #[error("vim engine error: {0}")]
    Vim(String),

    #[error("no API key configured for provider")]
    NoApiKey,

    #[error("ai request failed: {0}")]
    Ai(String),
}

pub type ExtrasResult<T> = Result<T, ExtrasError>;
