//! dexd's light client: follows each coin by speaking its own peer-to-peer protocol, with no full node
//! and no Electrum server. This crate grows over milestone M3; so far it has the wire protocol, headers,
//! blocks, a single-peer connection and the `ChainBackend` trait.

pub mod backend;
pub mod cache;
pub mod mempool;
pub mod chain;
pub mod error;
pub mod filter;
pub mod header;
pub mod peer;
pub mod pow;
pub mod scan;
pub mod sync;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod wire;

pub use backend::{SpvBackend, BackendStatus, ChainBackend, ChainEvent, ChainTip, ChainUtxo, ScanStrategy, SeenTx};
pub use chain::{ChainUpdate, HeaderChain, Reorg};
pub use error::SpvError;
pub use header::{Block, BlockHeader};
pub use peer::{Peer, PeerInfo};
pub use scan::TxRecord;
pub use sync::{SyncConfig, SyncHandle, SyncStatus};
