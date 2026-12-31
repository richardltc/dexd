//! A gate in front of every outgoing dial, whoever starts it (our own loop, the DHT, gossip, hole punching).
//!
//! A peer behind a home router is reached through a relay. When it goes away its relayed address goes stale, and every
//! try at it costs the relay a link request, which counts against a rate limit that real links need too. The DHT and
//! gossip dial on their own timers and know nothing of our backoff, so one stale address turned into bursts of over a
//! hundred refused requests. A dexd that was switched off for good is the same with a plain address: it was dialled about
//! a hundred times an hour for as long as others still named it. The gate remembers which peers just failed and refuses
//! new dials to them until a growing wait is over, and spends from a small budget when it lets one through.
//!
//! Dials we are asked to make by the user or for a swap are never held back (`allow_next`).

use libp2p::core::Endpoint;
use libp2p::core::transport::PortUse;
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent, THandlerOutEvent, ToSwarm, dummy,
};
use libp2p::{Multiaddr, PeerId};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// The first wait after a dial to a peer fails. It doubles with each failure.
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// Tries at peers that are due again, in all: a burst this big, then one more every `REFILL`.
const BURST: f64 = 5.0;
const REFILL: Duration = Duration::from_secs(6);
/// Peers remembered at most.
const MAX_TRACKED: usize = 4096;

struct Inner {
    failed: HashMap<PeerId, (u32, Instant)>,
    tokens: f64,
    last_refill: Instant,
    bypass: HashSet<ConnectionId>,
    blocked: u32,
}

/// The handle `dexd` keeps; the behaviour in the swarm shares it.
#[derive(Clone)]
pub struct Gate(Arc<Mutex<Inner>>);

impl Gate {
    pub fn new(now: Instant) -> Self {
        Gate(Arc::new(Mutex::new(Inner { failed: HashMap::new(), tokens: BURST, last_refill: now, bypass: HashSet::new(), blocked: 0 })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // the data is plain counters: carry on if another thread panicked
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The dial with this id was asked for by the user or a swap: let it through.
    pub fn allow_next(&self, id: ConnectionId) {
        self.lock().bypass.insert(id);
    }

    /// A dial to `peer` failed: make the wait for it longer.
    pub fn failure(&self, peer: PeerId, now: Instant) {
        let mut g = self.lock();
        if g.failed.len() >= MAX_TRACKED && !g.failed.contains_key(&peer) {
            // forget the one due soonest: it has waited longest
            if let Some(oldest) = g.failed.iter().min_by_key(|(_, (_, t))| *t).map(|(p, _)| *p) {
                g.failed.remove(&oldest);
            }
        }
        let fails = g.failed.get(&peer).map_or(0, |(n, _)| *n).saturating_add(1);
        let wait = FIRST_WAIT.saturating_mul(1u32 << (fails - 1).min(6)).min(LONGEST_WAIT);
        g.failed.insert(peer, (fails, now + wait));
    }

    /// We are connected to `peer`: whatever failed before no longer counts.
    pub fn connected(&self, peer: &PeerId) {
        self.lock().failed.remove(peer);
    }

    /// Dials stopped since the last call.
    pub fn take_blocked(&self) -> u32 {
        std::mem::take(&mut self.lock().blocked)
    }

    /// Why a dial to `peer` is held back now, or `None` if it may go ahead.
    fn check(&self, id: ConnectionId, peer: Option<PeerId>, now: Instant) -> Option<&'static str> {
        let mut g = self.lock();
        if g.bypass.remove(&id) {
            return None;
        }
        let peer = peer?;
        let (_, next) = *g.failed.get(&peer)?;
        if now < next {
            g.blocked += 1;
            return Some("it could not be reached a moment ago; waiting before trying again");
        }
        let gained = now.saturating_duration_since(g.last_refill).as_secs_f64() / REFILL.as_secs_f64();
        g.tokens = (g.tokens + gained).min(BURST);
        g.last_refill = now;
        if g.tokens < 1.0 {
            g.blocked += 1;
            return Some("too many tries at peers that failed before in a short time");
        }
        g.tokens -= 1.0;
        None
    }
}

/// The part that sits in the swarm.
pub struct GateBehaviour(Gate);

impl GateBehaviour {
    pub fn new(gate: Gate) -> Self {
        GateBehaviour(gate)
    }
}

impl NetworkBehaviour for GateBehaviour {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_established_inbound_connection(&mut self, _: ConnectionId, _: PeerId, _: &Multiaddr, _: &Multiaddr) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(dummy::ConnectionHandler)
    }

    fn handle_pending_outbound_connection(&mut self, id: ConnectionId, peer: Option<PeerId>, _: &[Multiaddr], role: Endpoint) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        // hole punching dials as the other side of the connection: never hold that back
        if role == Endpoint::Dialer
            && let Some(why) = self.0.check(id, peer, Instant::now())
        {
            return Err(ConnectionDenied::new(why));
        }
        Ok(vec![])
    }

    fn handle_established_outbound_connection(&mut self, _: ConnectionId, _: PeerId, _: &Multiaddr, _: Endpoint, _: PortUse) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(dummy::ConnectionHandler)
    }

    fn on_swarm_event(&mut self, _: FromSwarm) {}

    fn on_connection_handler_event(&mut self, _: PeerId, _: ConnectionId, event: THandlerOutEvent<Self>) {
        match event {}
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: usize) -> ConnectionId {
        ConnectionId::new_unchecked(n)
    }

    #[test]
    fn a_peer_that_never_failed_is_not_held_back() {
        let g = Gate::new(Instant::now());
        let t = Instant::now();
        for i in 0..50 {
            assert_eq!(g.check(id(i), Some(PeerId::random()), t), None);
        }
        assert_eq!(g.check(id(99), None, t), None, "a dial to an unknown peer id");
        assert_eq!(g.take_blocked(), 0);
    }

    #[test]
    fn a_failed_peer_waits_and_the_wait_doubles() {
        let t = Instant::now();
        let g = Gate::new(t);
        let p = PeerId::random();
        g.failure(p, t);
        assert!(g.check(id(1), Some(p), t + Duration::from_secs(59)).is_some(), "still waiting after 59 s");
        assert!(g.check(id(2), Some(p), t + Duration::from_secs(60)).is_none(), "due after the first minute");
        g.failure(p, t + Duration::from_secs(60));
        assert!(g.check(id(3), Some(p), t + Duration::from_secs(60 + 119)).is_some(), "the second wait is two minutes");
        assert!(g.check(id(4), Some(p), t + Duration::from_secs(60 + 120)).is_none());
        for i in 0..20 {
            g.failure(p, t + Duration::from_secs(10_000));
            let _ = i;
        }
        assert!(g.check(id(5), Some(p), t + Duration::from_secs(10_000 + 3599)).is_some(), "never longer than an hour");
        assert!(g.check(id(6), Some(p), t + Duration::from_secs(10_000 + 3600)).is_none());
    }

    #[test]
    fn a_peer_that_connects_is_forgotten() {
        let t = Instant::now();
        let g = Gate::new(t);
        let p = PeerId::random();
        g.failure(p, t);
        g.connected(&p);
        assert!(g.check(id(1), Some(p), t).is_none());
    }

    #[test]
    fn dials_the_user_asked_for_are_never_held_back() {
        let t = Instant::now();
        let g = Gate::new(t);
        let p = PeerId::random();
        g.failure(p, t);
        g.allow_next(id(7));
        assert!(g.check(id(7), Some(p), t).is_none());
        assert!(g.check(id(8), Some(p), t).is_some(), "the next one is");
    }

    #[test]
    fn peers_that_are_due_share_a_small_budget() {
        let t = Instant::now();
        let g = Gate::new(t);
        let peers: Vec<PeerId> = (0..20).map(|_| PeerId::random()).collect();
        for p in &peers {
            g.failure(*p, t);
        }
        let due = t + FIRST_WAIT;
        let allowed = peers.iter().enumerate().filter(|(i, p)| g.check(id(*i), Some(**p), due).is_none()).count();
        assert_eq!(allowed, BURST as usize, "20 peers come due at once: only the burst gets through");
        assert_eq!(g.take_blocked(), 15);
        let later = due + REFILL * 2;
        assert!(g.check(id(100), Some(peers[10]), later).is_none(), "the budget fills again with time");
    }
}
