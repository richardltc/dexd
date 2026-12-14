//! Peer reputation. Misbehaviour costs points; points come back slowly; too many lost points means a ban that
//! grows with every repeat. Pure code: the caller passes the time (seconds on any steady clock).

use crate::PeerId;
use std::collections::HashMap;

/// A peer at or below this score is banned.
pub const BAN_AT: i32 = -100;
/// A banned peer's first ban lasts this long; each repeat doubles it.
pub const FIRST_BAN_SECS: u64 = 3600;
pub const MAX_BAN_SECS: u64 = 24 * 3600;
/// One point is earned back this often.
const RECOVER_SECS: u64 = 30;
/// Peers tracked at most (the table must not grow without bound).
const MAX_TRACKED: usize = 4096;

#[derive(Default)]
pub struct Reputation {
    /// Score (zero or below) and when it was last updated.
    scores: HashMap<PeerId, (i32, u64)>,
    /// Ban expiry.
    bans: HashMap<PeerId, u64>,
    /// How many times a peer has been banned.
    strikes: HashMap<PeerId, u32>,
}

impl Reputation {
    pub fn new() -> Reputation {
        Reputation::default()
    }

    /// The current score: zero or below.
    pub fn score(&self, peer: &PeerId, now: u64) -> i32 {
        self.scores.get(peer).map_or(0, |(s, at)| (*s + (now.saturating_sub(*at) / RECOVER_SECS).min(1000) as i32).min(0))
    }

    /// Takes `points` off a peer. Returns the length of the ban in seconds if this got it banned.
    pub fn penalize(&mut self, peer: PeerId, points: i32, now: u64) -> Option<u64> {
        if self.is_banned(&peer, now) {
            return None;
        }
        let score = self.score(&peer, now) - points.max(0);
        if score <= BAN_AT {
            self.scores.remove(&peer);
            let strikes = self.strikes.entry(peer).or_insert(0);
            let secs = FIRST_BAN_SECS.saturating_mul(1u64 << (*strikes).min(10)).min(MAX_BAN_SECS);
            *strikes += 1;
            self.bans.insert(peer, now + secs);
            return Some(secs);
        }
        if self.scores.len() >= MAX_TRACKED && !self.scores.contains_key(&peer) {
            // make room: forget the peer whose score has recovered most
            let best = self.scores.keys().max_by_key(|p| self.score(p, now)).copied();
            if let Some(p) = best {
                self.scores.remove(&p);
            }
        }
        self.scores.insert(peer, (score, now));
        None
    }

    /// Bans a peer for `secs` (without touching its score history).
    pub fn ban(&mut self, peer: PeerId, secs: u64, now: u64) {
        self.bans.insert(peer, now + secs.min(MAX_BAN_SECS));
        self.scores.remove(&peer);
    }

    /// Lifts a ban and forgets the peer's record. Returns whether it was banned.
    pub fn unban(&mut self, peer: &PeerId) -> bool {
        self.scores.remove(peer);
        self.strikes.remove(peer);
        self.bans.remove(peer).is_some()
    }

    pub fn is_banned(&self, peer: &PeerId, now: u64) -> bool {
        self.bans.get(peer).is_some_and(|until| *until > now)
    }

    /// Removes expired bans and returns who they were.
    pub fn expire(&mut self, now: u64) -> Vec<PeerId> {
        let done: Vec<PeerId> = self.bans.iter().filter(|(_, u)| **u <= now).map(|(p, _)| *p).collect();
        for p in &done {
            self.bans.remove(p);
        }
        done
    }

    /// Active bans as `(peer, seconds left, times banned)`, for saving.
    pub fn export(&self, now: u64) -> Vec<(PeerId, u64, u32)> {
        let mut v: Vec<_> = self.bans.iter().filter(|(_, u)| **u > now).map(|(p, u)| (*p, *u - now, self.strikes.get(p).copied().unwrap_or(0))).collect();
        v.sort();
        v
    }

    /// Restores bans saved by `export` (the time left is counted from `now`). Lengths are capped, so a damaged or
    /// edited file can never ban anyone for longer than a normal ban.
    pub fn import(&mut self, entries: &[(PeerId, u64, u32)], now: u64) {
        for (peer, left, strikes) in entries.iter().take(MAX_TRACKED) {
            if *left == 0 {
                continue;
            }
            self.bans.insert(*peer, now + (*left).min(MAX_BAN_SECS));
            self.strikes.insert(*peer, (*strikes).min(11));
        }
    }

    /// Current bans and their remaining seconds.
    pub fn bans(&self, now: u64) -> Vec<(PeerId, u64)> {
        let mut v: Vec<(PeerId, u64)> = self.bans.iter().filter(|(_, u)| **u > now).map(|(p, u)| (*p, *u - now)).collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;

    fn peer() -> PeerId {
        Keypair::generate_ed25519().public().to_peer_id()
    }

    #[test]
    fn points_add_up_to_a_ban_and_recover_with_time() {
        let (mut r, p) = (Reputation::new(), peer());
        assert_eq!(r.penalize(p, 20, 0), None);
        assert_eq!(r.score(&p, 0), -20);
        // 10 minutes later 20 points are back
        assert_eq!(r.score(&p, 600), 0);
        for _ in 0..4 {
            assert_eq!(r.penalize(p, 20, 1000), None);
        }
        assert_eq!(r.penalize(p, 20, 1000), Some(FIRST_BAN_SECS));
        assert!(r.is_banned(&p, 1001));
        assert!(!r.is_banned(&p, 1000 + FIRST_BAN_SECS));
        // while banned nothing more is counted
        assert_eq!(r.penalize(p, 500, 1002), None);
    }

    #[test]
    fn an_occasional_slip_is_never_a_ban() {
        let (mut r, p) = (Reputation::new(), peer());
        // 5 points every 150 seconds is earned back as fast as it is lost
        for i in 0..200u64 {
            assert_eq!(r.penalize(p, 5, i * 150), None);
        }
    }

    #[test]
    fn repeat_offenders_are_banned_for_longer() {
        let (mut r, p) = (Reputation::new(), peer());
        let mut now = 0;
        let mut lengths = vec![];
        for _ in 0..8 {
            let secs = r.penalize(p, 100, now).unwrap();
            lengths.push(secs);
            now += secs + 1;
            assert_eq!(r.expire(now), vec![p]);
        }
        assert_eq!(&lengths[..3], &[3600, 7200, 14400]);
        assert_eq!(*lengths.last().unwrap(), MAX_BAN_SECS);
    }

    #[test]
    fn manual_bans_and_unbans() {
        let (mut r, p) = (Reputation::new(), peer());
        r.ban(p, 100, 10);
        assert_eq!(r.bans(10), vec![(p, 100)]);
        assert!(r.is_banned(&p, 50));
        assert!(r.unban(&p));
        assert!(!r.is_banned(&p, 50));
        assert!(!r.unban(&p));
        // unbanning wipes the repeat count too
        r.penalize(p, 100, 0);
        r.unban(&p);
        assert_eq!(r.penalize(p, 100, 0), Some(FIRST_BAN_SECS));
    }

    #[test]
    fn bans_survive_a_save_and_load() {
        let (mut r, p, q) = (Reputation::new(), peer(), peer());
        r.penalize(p, 100, 0);
        r.ban(q, 500, 0);
        let saved = r.export(100);
        assert_eq!(saved.len(), 2);
        let mut fresh = Reputation::new();
        fresh.import(&saved, 0);
        assert!(fresh.is_banned(&p, FIRST_BAN_SECS - 101));
        assert!(!fresh.is_banned(&p, FIRST_BAN_SECS));
        assert!(fresh.is_banned(&q, 399));
        assert!(!fresh.is_banned(&q, 400));
        // a repeat offender keeps its count: the next ban is twice as long
        fresh.expire(FIRST_BAN_SECS);
        assert_eq!(fresh.penalize(p, 100, FIRST_BAN_SECS), Some(2 * FIRST_BAN_SECS));
        // absurd saved values are cut down
        let mut cut = Reputation::new();
        cut.import(&[(p, u64::MAX, u32::MAX)], 10);
        assert_eq!(cut.bans(10), vec![(p, MAX_BAN_SECS)]);
    }

    #[test]
    fn the_table_stays_bounded() {
        let mut r = Reputation::new();
        for _ in 0..MAX_TRACKED + 50 {
            r.penalize(peer(), 1, 0);
        }
        assert!(r.scores.len() <= MAX_TRACKED);
    }
}
