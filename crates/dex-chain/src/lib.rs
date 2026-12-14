//! Chain rules for dexd: parameters, transactions, addresses and the HTLC. Pure code: no networking, no clocks.
//!
//! Enabled so far: BTC, LTC, RDD and DIVI (P2SH wrapper, legacy sighash). PEC (P2WSH wrapper, BIP143) has testnet and
//! regtest parameters, addresses, signing and the contract here; its wallet keys, light client and swap wiring follow.

pub mod address;
pub mod error;
pub mod htlc;
pub mod params;
pub mod payment;
pub mod tx;

pub use address::Address;
pub use error::ChainError;
pub use params::{ChainParams, HeaderFormat, params};
pub use tx::{OutPoint, Tx, TxIn, TxOut, Txid};
