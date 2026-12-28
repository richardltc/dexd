//! dexd's peer network (M5, first step): authenticated, encrypted connections between dexd instances (libp2p:
//! TCP + Noise + Yamux) that carry swap messages as opaque bytes. Discovery, the order book and NAT traversal are
//! added on top of this later.
//!
//! * The identity is an ed25519 key in `p2p.key`, separate from the wallet, so the network identity can never be
//!   linked to the funds.
//! * Every protocol name contains the network (`/dex/mainnet/...`), and a peer that speaks another network's
//!   protocol is disconnected, so a regtest dexd and a mainnet dexd never talk.
//! * A message is delivered once the other side has acknowledged it.

mod codec;
mod identity;
mod dialgate;
mod dialstats;
mod node;
mod portmap;
mod publiconly;
mod relayload;
pub mod book;
pub mod order;
pub mod reputation;

pub use identity::{code_of, key_bytes, load_or_create_key, parse_code, replace_key};
pub use libp2p::{Multiaddr, PeerId};
pub use portmap::{Router, RouterInfo};
pub use node::{default_seeds, parse_address, with_peer_id, BookRequest, Channels, GossipIn, Incoming, NetConfig, NetInfo, P2p, PeerEvent, PeerInfo, Verdict};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    #[error("cannot start the peer network: {0}")]
    Start(String),
    #[error("cannot reach the peer: {0}")]
    Unreachable(String),
    #[error("the peer did not acknowledge the message: {0}")]
    NotDelivered(String),
    #[error("the address is not valid: {0}")]
    BadAddress(String),
    #[error("the peer network has stopped")]
    Stopped,
}

/// Protocol names for a network, e.g. `/dex/regtest/swap/1`.
pub fn protocol(network: dex_types::Network, name: &str) -> String {
    format!("/dex/{}/{name}/1", network.name())
}
