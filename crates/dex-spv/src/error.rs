use dex_chain::ChainError;
use dex_types::{DexError, ErrorCode};

#[derive(Debug, thiserror::Error)]
pub enum SpvError {
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("the peer closed the connection")]
    Closed,
    #[error("the peer did not answer in time ({0})")]
    Timeout(&'static str),
    #[error("the peer sent data for another network (wrong magic bytes)")]
    BadMagic,
    #[error("a message from the peer is larger than allowed ({0} bytes)")]
    TooLarge(usize),
    #[error("a message from the peer has a bad checksum")]
    BadChecksum,
    #[error("the peer sent a malformed message: {0}")]
    Malformed(&'static str),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("the peer's data is not valid for this chain: {0}")]
    Invalid(String),
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error("no peers are available for {0}")]
    NoPeers(&'static str),
    /// The transaction itself was given to nobody, so nobody can know what is in it.
    #[error("no {0} peer took the transaction")]
    NotSent(&'static str),
}

impl From<SpvError> for DexError {
    fn from(e: SpvError) -> Self {
        let code = match e {
            SpvError::Chain(ref c) => return DexError::from(c.clone()),
            _ => ErrorCode::ChainUnavailable,
        };
        DexError::new(code, e.to_string())
    }
}
