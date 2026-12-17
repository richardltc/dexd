//! What a relay node is carrying, so that a refusal can be traced to the limit that caused it.
//!
//! libp2p-relay refuses a request with one status (`ResourceLimitExceeded`) whichever limit was hit: too many links in
//! all, too many for one peer, or a rate limit. Counting what is open lets the log say which one it was.

use libp2p::PeerId;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// The limits dexd gives its relay. They are the libp2p-relay defaults, named here so the log can compare against them.
pub const MAX_CIRCUITS: usize = 16;
pub const MAX_CIRCUITS_PER_PEER: usize = 4;
pub const MAX_RESERVATIONS: usize = 128;
pub const MAX_RESERVATIONS_PER_PEER: usize = 4;
pub const MAX_CIRCUIT_SECS: u64 = 120;
pub const MAX_CIRCUIT_BYTES: u64 = 128 * 1024;

#[derive(Default)]
pub struct RelayLoad {
    circuits: Vec<(PeerId, PeerId, Instant)>,
    reservations: HashSet<PeerId>,
    /// Counters since start, for the summary.
    pub accepted: u64,
    pub denied: u64,
    pub closed_by_limit: u64,
}

impl RelayLoad {
    pub fn reserved(&mut self, peer: PeerId) {
        self.reservations.insert(peer);
    }
    pub fn unreserved(&mut self, peer: &PeerId) {
        self.reservations.remove(peer);
    }
    pub fn opened(&mut self, src: PeerId, dst: PeerId, now: Instant) {
        self.accepted += 1;
        self.circuits.push((src, dst, now));
    }
    /// Returns how long the circuit lived, if we knew of it.
    pub fn closed(&mut self, src: &PeerId, dst: &PeerId, now: Instant) -> Option<Duration> {
        let i = self.circuits.iter().position(|(s, d, _)| s == src && d == dst)?;
        let (_, _, since) = self.circuits.swap_remove(i);
        Some(now.saturating_duration_since(since))
    }
    pub fn circuits(&self) -> usize {
        self.circuits.len()
    }
    pub fn reservations(&self) -> usize {
        self.reservations.len()
    }
    fn circuits_of(&self, p: &PeerId) -> usize {
        self.circuits.iter().filter(|(s, d, _)| s == p || d == p).count()
    }

    /// Says which limit a refused circuit most likely hit, with the numbers behind it.
    pub fn why_circuit_denied(&mut self, src: &PeerId, dst: &PeerId) -> String {
        self.denied += 1;
        let (all, from_src, to_dst) = (self.circuits(), self.circuits_of(src), self.circuits_of(dst));
        let cause = if all >= MAX_CIRCUITS {
            "the limit on links in all"
        } else if from_src >= MAX_CIRCUITS_PER_PEER {
            "the limit on links for the asking peer"
        } else if to_dst >= MAX_CIRCUITS_PER_PEER {
            "the limit on links for the peer asked for"
        } else {
            "a rate limit (too many new links from one peer or address in a short time), or the other peer is not reserved here"
        };
        format!(
            "{all} of {MAX_CIRCUITS} links open (asking peer {from_src}, peer asked for {to_dst}, each at most {MAX_CIRCUITS_PER_PEER}); likely cause: {cause}"
        )
    }

    pub fn why_reservation_denied(&mut self, src: &PeerId) -> String {
        self.denied += 1;
        let all = self.reservations();
        let cause = if all >= MAX_RESERVATIONS && !self.reservations.contains(src) {
            "the limit on peers using this relay"
        } else {
            "a rate limit, or the limit per peer"
        };
        format!("{all} of {MAX_RESERVATIONS} peers use this relay; likely cause: {cause}")
    }

    /// One line for the log: the load on the relay.
    pub fn summary(&self) -> String {
        format!(
            "relay load: {}/{} links open, {}/{} peers reserved; since start {} links made, {} refused, {} cut at the time or size limit",
            self.circuits(),
            MAX_CIRCUITS,
            self.reservations(),
            MAX_RESERVATIONS,
            self.accepted,
            self.denied,
            self.closed_by_limit
        )
    }

    /// A circuit that lived about as long as the limit was most likely cut by it (the size limit cannot be seen).
    pub fn was_cut_by_limit(lived: Duration) -> bool {
        lived.as_secs() + 2 >= MAX_CIRCUIT_SECS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> PeerId {
        PeerId::random()
    }

    #[test]
    fn it_names_the_limit_that_was_hit() {
        let mut l = RelayLoad::default();
        let t = Instant::now();
        let (a, b) = (p(), p());
        for _ in 0..MAX_CIRCUITS_PER_PEER {
            l.opened(a, p(), t);
        }
        assert!(l.why_circuit_denied(&a, &b).contains("asking peer"), "4 of 16 open, but all 4 are this peer's");
        assert!(l.why_circuit_denied(&p(), &p()).contains("rate limit"), "a stranger asking while the relay is nearly empty");
        for _ in 0..MAX_CIRCUITS {
            l.opened(p(), p(), t);
        }
        assert!(l.why_circuit_denied(&p(), &p()).contains("links in all"));
        assert_eq!(l.denied, 3);
    }

    #[test]
    fn it_counts_opens_and_closes() {
        let mut l = RelayLoad::default();
        let (a, b) = (p(), p());
        let t = Instant::now();
        l.opened(a, b, t);
        assert_eq!(l.circuits(), 1);
        let lived = l.closed(&a, &b, t + Duration::from_secs(120)).unwrap();
        assert!(RelayLoad::was_cut_by_limit(lived));
        assert_eq!(l.circuits(), 0);
        assert!(l.closed(&a, &b, t).is_none(), "a close we never saw open is not a crash");
        l.reserved(a);
        l.reserved(a);
        assert_eq!(l.reservations(), 1);
        l.unreserved(&a);
        assert_eq!(l.reservations(), 0);
    }
}
