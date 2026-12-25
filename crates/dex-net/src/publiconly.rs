//! Keeps a behaviour from making us dial addresses that cannot work.
//!
//! DHT answers carry whatever addresses other peers have saved, private and VPN ones included. The DHT looks for peers
//! on its own timers, so each of those was tried again and again. Dials to addresses the user gave, to saved peers and
//! to dexds on the local network name their address themselves (or get it from mDNS) and do not pass through here.

use libp2p::core::Endpoint;
use libp2p::core::transport::PortUse;
use libp2p::swarm::{ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent, THandlerOutEvent, ToSwarm};
use libp2p::{Multiaddr, PeerId};
use std::ops::{Deref, DerefMut};
use std::task::{Context, Poll};

/// The behaviour `inner`, but of the addresses it offers for a dial only those that pass `keep`.
pub struct PublicOnly<B> {
    inner: B,
    keep: fn(&Multiaddr) -> bool,
}

impl<B> PublicOnly<B> {
    pub fn new(inner: B, keep: fn(&Multiaddr) -> bool) -> Self {
        PublicOnly { inner, keep }
    }
}

impl<B> Deref for PublicOnly<B> {
    type Target = B;
    fn deref(&self) -> &B {
        &self.inner
    }
}

impl<B> DerefMut for PublicOnly<B> {
    fn deref_mut(&mut self) -> &mut B {
        &mut self.inner
    }
}

impl<B: NetworkBehaviour> NetworkBehaviour for PublicOnly<B> {
    type ConnectionHandler = B::ConnectionHandler;
    type ToSwarm = B::ToSwarm;

    fn handle_pending_outbound_connection(&mut self, id: ConnectionId, peer: Option<PeerId>, addrs: &[Multiaddr], role: Endpoint) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        let mut found = self.inner.handle_pending_outbound_connection(id, peer, addrs, role)?;
        found.retain(self.keep);
        Ok(found)
    }

    fn handle_pending_inbound_connection(&mut self, id: ConnectionId, local: &Multiaddr, remote: &Multiaddr) -> Result<(), ConnectionDenied> {
        self.inner.handle_pending_inbound_connection(id, local, remote)
    }

    fn handle_established_inbound_connection(&mut self, id: ConnectionId, peer: PeerId, local: &Multiaddr, remote: &Multiaddr) -> Result<THandler<Self>, ConnectionDenied> {
        self.inner.handle_established_inbound_connection(id, peer, local, remote)
    }

    fn handle_established_outbound_connection(&mut self, id: ConnectionId, peer: PeerId, addr: &Multiaddr, role: Endpoint, port: PortUse) -> Result<THandler<Self>, ConnectionDenied> {
        self.inner.handle_established_outbound_connection(id, peer, addr, role, port)
    }

    fn on_swarm_event(&mut self, event: FromSwarm) {
        self.inner.on_swarm_event(event);
    }

    fn on_connection_handler_event(&mut self, peer: PeerId, id: ConnectionId, event: THandlerOutEvent<Self>) {
        self.inner.on_connection_handler_event(peer, id, event);
    }

    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        self.inner.poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::kad::{self, store::MemoryStore};

    #[test]
    fn the_dht_offers_only_addresses_that_can_work() {
        let (me, p) = (PeerId::random(), PeerId::random());
        let a = |s: &str| -> Multiaddr { s.parse().unwrap() };
        let offered = |keep: fn(&Multiaddr) -> bool, addrs: &[&str]| {
            let mut k = PublicOnly::new(kad::Behaviour::new(me, MemoryStore::new(me)), keep);
            for s in addrs {
                k.add_address(&p, a(s));
            }
            let found = k.handle_pending_outbound_connection(ConnectionId::new_unchecked(1), Some(p), &[], Endpoint::Dialer).unwrap();
            found.iter().map(|m| m.to_string().split("/p2p/").next().unwrap().to_string()).collect::<Vec<_>>()
        };
        let all = ["/ip4/100.122.70.26/tcp/7651", "/ip4/192.168.1.5/tcp/7651", "/ip4/8.8.8.8/tcp/7651"];
        assert_eq!(offered(|a| crate::node::usable(a, false), &all), ["/ip4/8.8.8.8/tcp/7651"]);
        assert!(offered(|a| crate::node::usable(a, false), &all[..2]).is_empty(), "nothing left: no dial at all");
        assert_eq!(offered(|a| crate::node::usable(a, true), &all).len(), 3, "regtest keeps local ones");
    }
}
