//! Where dials come from. Every outgoing connection attempt is counted under the part of dexd that made it, so the
//! log shows which one is hammering a relay or a dead address. libp2p's own behaviours (the DHT, gossip peer exchange,
//! hole punching) dial too, and they show up as the source we did not label ourselves.

use libp2p::swarm::ConnectionId;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// The label for dials dexd did not start itself.
pub const LIBP2P: &str = "libp2p itself (DHT, gossip or hole punching)";
const EVERY: Duration = Duration::from_secs(60);

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub dials: u32,
    pub failed: u32,
    /// Of the failed ones, those that went through a relay.
    pub failed_relayed: u32,
}

pub struct DialStats {
    /// Dials we start, until libp2p reports them.
    ours: HashMap<ConnectionId, &'static str>,
    /// Dials under way, with who made them.
    running: HashMap<ConnectionId, &'static str>,
    counts: BTreeMap<&'static str, Counts>,
    since: Instant,
}

impl DialStats {
    pub fn new(now: Instant) -> Self {
        DialStats { ours: HashMap::new(), running: HashMap::new(), counts: BTreeMap::new(), since: now }
    }

    /// We are about to start this dial for `source`.
    pub fn ours(&mut self, id: ConnectionId, source: &'static str) {
        self.ours.insert(id, source);
    }

    /// libp2p reports a dial under way. Returns who made it.
    pub fn started(&mut self, id: ConnectionId) -> &'static str {
        let source = self.ours.remove(&id).unwrap_or(LIBP2P);
        self.running.insert(id, source);
        self.counts.entry(source).or_default().dials += 1;
        source
    }

    /// The dial ended in a connection.
    pub fn connected(&mut self, id: &ConnectionId) {
        self.running.remove(id);
    }

    /// The dial failed. Returns who made it.
    pub fn failed(&mut self, id: &ConnectionId, relayed: bool) -> &'static str {
        self.ours.remove(id);
        let source = self.running.remove(id).unwrap_or(LIBP2P);
        let c = self.counts.entry(source).or_default();
        c.failed += 1;
        if relayed {
            c.failed_relayed += 1;
        }
        source
    }

    /// A dial the gate refused before it began: it never ran, so it is not a dial or a failure.
    pub fn denied(&mut self, id: &ConnectionId) {
        self.ours.remove(id);
        self.running.remove(id);
    }

    /// Once a minute, if anything was dialled: one line with the counts, then they start again from zero. `stopped` is
    /// how many dials the gate refused since the last line.
    pub fn take_summary(&mut self, now: Instant, stopped: u32) -> Option<String> {
        if now.saturating_duration_since(self.since) < EVERY {
            return None;
        }
        self.since = now;
        let counts = std::mem::take(&mut self.counts);
        if counts.is_empty() && stopped == 0 {
            return None;
        }
        let parts: Vec<String> = counts
            .iter()
            .map(|(s, c)| format!("{s}: {} dials, {} failed ({} of those through a relay)", c.dials, c.failed, c.failed_relayed))
            .collect();
        let mut line = format!("dials in the last minute: {}", if parts.is_empty() { "none".to_string() } else { parts.join("; ") });
        if stopped > 0 {
            line.push_str(&format!("; the dial gate held back {stopped} more (peers that could not be reached a moment ago)"));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dials_are_counted_under_who_made_them() {
        let t = Instant::now();
        let mut d = DialStats::new(t);
        let (a, b, c) = (ConnectionId::new_unchecked(1), ConnectionId::new_unchecked(2), ConnectionId::new_unchecked(3));
        d.ours(a, "saved peers");
        assert_eq!(d.started(a), "saved peers");
        assert_eq!(d.started(b), LIBP2P, "a dial we did not label came from libp2p");
        assert_eq!(d.started(c), LIBP2P);
        assert_eq!(d.failed(&a, true), "saved peers");
        assert_eq!(d.failed(&b, true), LIBP2P);
        d.connected(&c);
        assert_eq!(d.take_summary(t + Duration::from_secs(30), 0), None, "not yet a minute");
        let s = d.take_summary(t + EVERY, 7).unwrap();
        assert!(s.contains("saved peers: 1 dials, 1 failed (1 of those through a relay)"), "{s}");
        assert!(s.contains("libp2p itself (DHT, gossip or hole punching): 2 dials, 1 failed (1 of those"), "{s}");
        assert!(s.contains("held back 7 more"), "{s}");
        assert_eq!(d.take_summary(t + EVERY * 2, 0), None, "nothing dialled since: no line");
    }
}
