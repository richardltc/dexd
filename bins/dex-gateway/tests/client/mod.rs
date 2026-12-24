//! A client that trusts no gateway: it checks proofs and compares gateways. The phone app used it before it ran its own
//! dexd (docs/spec/09-phone-swaps.md); it is kept to test the gateway.
#![allow(dead_code)]

pub mod backend;
pub mod rpc_client;
pub mod transport;
pub mod verify;
