//! Public edge gateway for non-custodial mobile `dexd` clients (`docs/spec/08-mobile-gateway.md`).
//!
//! No wallet code or user private keys live here. The gateway provides:
//! - a reorg-safe P2P script indexer with Merkle inclusion proofs (`index`),
//! - a trustless watchtower for pre-signed claim and refund transactions (`watchtower`),
//! - relay rate limiting, 64 KiB CBOR caps, and zero-knowledge wake payloads (`relay`).

pub mod dexd_bridge;
pub mod index;
pub mod index_store;
pub mod market;
pub mod push;
pub mod relay;
pub mod server;
pub mod tls;
pub mod sync;
pub mod watchtower;
