use dex_types::{DexError, ErrorCode};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainError {
    #[error("the transaction data is damaged or incomplete ({0})")]
    Malformed(&'static str),
    #[error("{0} unexpected bytes follow the end of the transaction")]
    TrailingBytes(usize),
    #[error("this transaction carries Litecoin MWEB (privacy extension) data, which dexd does not read")]
    Mweb,
    #[error("this coin's transactions cannot carry witness data")]
    UnexpectedWitness,
    #[error("an output of {value} base units is below the dust limit of {limit}")]
    Dust { value: u64, limit: u64 },
    #[error("the fee of {fee} would be more than 10% of the amount ({amount})")]
    FeeTooHigh { fee: u64, amount: u64 },
    #[error("the amount of {amount} does not cover the fee of {fee}")]
    AmountBelowFee { amount: u64, fee: u64 },
    #[error("not enough funds: {have} available, {need} needed including the fee")]
    InsufficientFunds { have: u64, need: u64 },
    #[error("invalid address: {0}")]
    Address(String),
    #[error("the HTLC data is not valid: {0}")]
    Htlc(&'static str),
    #[error("signing failed")]
    Signing,
}

impl From<ChainError> for DexError {
    fn from(e: ChainError) -> Self {
        let code = match e {
            ChainError::Malformed(_) | ChainError::TrailingBytes(_) | ChainError::Mweb | ChainError::UnexpectedWitness => ErrorCode::InvalidTransaction,
            ChainError::Dust { .. } | ChainError::AmountBelowFee { .. } => ErrorCode::InvalidAmount,
            ChainError::FeeTooHigh { .. } => ErrorCode::FeeTooHigh,
            ChainError::InsufficientFunds { .. } => ErrorCode::InsufficientFunds,
            ChainError::Address(_) => ErrorCode::InvalidAddress,
            ChainError::Htlc(_) | ChainError::Signing => ErrorCode::Internal,
        };
        DexError::new(code, e.to_string())
    }
}
