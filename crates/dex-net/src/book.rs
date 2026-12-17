//! The order book a dexd keeps: the live signed orders it has seen, per pair. It checks every order before keeping it
//! (signature, times, limits) and forgets orders when they expire, go unseen for too long, or are cancelled.

use crate::PeerId;
use crate::order::{Cancel, OrderError, SignedOrder};
use std::collections::{HashMap, VecDeque};

/// Orders not seen again (makers re-announce every 10 minutes) for this long are dropped.
pub const STALE_AFTER: u64 = 30 * 60;
/// Live orders one maker may have in this book.
pub const MAX_PER_MAKER: usize = 50;
/// Orders in the whole book: a ceiling so a flood cannot use up memory.
pub const MAX_TOTAL: usize = 20_000;
/// A peer may send this many orders in a minute before the rest are ignored. A node that holds a lot of orders sends
/// them in one go when it renews them or meets us, and a neighbour forwards everyone's orders on a pair, not only its own
/// (orders live about ten minutes and are renewed before that, so a book of N orders is N/8 a minute through one
/// neighbour). Checking a signature takes microseconds, so this only has to stop a flood, not a busy market.
pub const PEER_ORDERS_PER_MINUTE: usize = 3000;
/// Going over the limit costs a peer points at most this often, however many orders it sent over it.
pub const OVER_LIMIT_PENALTY_EVERY: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inserted {
    /// First time we see it.
    New,
    /// We had it: its freshness is renewed.
    Refreshed,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BookError {
    #[error("{0}")]
    Invalid(#[from] OrderError),
    #[error("the maker already has the most orders allowed")]
    TooManyFromMaker,
    #[error("the book is full")]
    Full,
    #[error("the order was cancelled")]
    Cancelled,
}

impl BookError {
    /// True when the sender should be held responsible (it sent something invalid), as opposed to a limit we have.
    pub fn is_sender_fault(&self) -> bool {
        matches!(self, BookError::Invalid(e) if *e != OrderError::Expired)
    }
}

struct Entry {
    order: SignedOrder,
    last_seen: u64,
    /// Loaded from disk at start-up and not heard of from the network since. It is shown with a note, and not passed on.
    restored: bool,
}

/// Two signed orders that offer the same thing: the same maker, pair, side, amounts and price (a renewal differs only in
/// its times and nonce).
fn same_terms(a: &SignedOrder, b: &SignedOrder) -> bool {
    let (x, y) = (&a.body, &b.body);
    x.maker == y.maker && x.pair == y.pair && x.side == y.side && x.base_amount == y.base_amount && x.min_base_amount == y.min_base_amount && x.price_num == y.price_num && x.price_den == y.price_den
}

#[derive(Default)]
pub struct OrderBook {
    orders: HashMap<[u8; 32], Entry>,
    /// Cancelled orders and until when the cancellation is remembered, so a late re-announcement cannot bring them back.
    cancelled: HashMap<[u8; 32], u64>,
}

impl OrderBook {
    pub fn new() -> OrderBook {
        OrderBook::default()
    }

    pub fn len(&self) -> usize {
        self.orders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.orders.is_empty()
    }

    /// Checks and stores an order. `now` is Unix seconds.
    pub fn insert(&mut self, order: SignedOrder, now: u64) -> Result<Inserted, BookError> {
        self.put(order, now, false)
    }

    /// Like `insert`, for an order loaded from disk: the same checks, but it stays marked as not yet confirmed by the
    /// network until an `insert` of the same order (a peer sent it again) clears the mark. Returns whether it was added.
    pub fn restore(&mut self, order: SignedOrder, now: u64) -> Result<bool, BookError> {
        self.put(order, now, true).map(|r| r == Inserted::New)
    }

    fn put(&mut self, order: SignedOrder, now: u64, restored: bool) -> Result<Inserted, BookError> {
        order.check(now)?;
        let id = order.id();
        if self.cancelled.contains_key(&id) {
            return Err(BookError::Cancelled);
        }
        if let Some(e) = self.orders.get_mut(&id) {
            if !restored {
                e.last_seen = now;
                e.restored = false;
            }
            return Ok(Inserted::Refreshed);
        }
        if restored {
            // a newer copy of the same offer is already here (the maker signed it again): the saved one is out of date
            if self.orders.values().any(|e| !e.restored && same_terms(&e.order, &order) && e.order.body.created_at >= order.body.created_at) {
                return Ok(Inserted::Refreshed);
            }
        } else {
            // a maker signs an offer again every few minutes and cancels the old copy; if that cancel was missed while dexd
            // was off, the saved old copy would sit next to the new one. The new copy replaces one saved copy.
            let old = self.orders.iter().find(|(_, e)| e.restored && same_terms(&e.order, &order) && e.order.body.created_at < order.body.created_at).map(|(k, _)| *k);
            if let Some(k) = old {
                self.orders.remove(&k);
            }
        }
        if self.orders.len() >= MAX_TOTAL {
            return Err(BookError::Full);
        }
        if self.orders.values().filter(|e| e.order.body.maker == order.body.maker).count() >= MAX_PER_MAKER {
            return Err(BookError::TooManyFromMaker);
        }
        self.orders.insert(id, Entry { order, last_seen: now, restored });
        Ok(Inserted::New)
    }

    /// Remembers a cancellation read from disk (see `cancel`), if it still matters.
    pub fn restore_cancelled(&mut self, id: [u8; 32], until: u64, now: u64) {
        if until > now {
            self.cancelled.insert(id, until);
        }
    }

    /// Everything worth saving: the orders, and the cancellations still remembered with their end times.
    pub fn export(&self) -> (Vec<SignedOrder>, Vec<([u8; 32], u64)>) {
        let mut orders: Vec<SignedOrder> = self.orders.values().map(|e| e.order.clone()).collect();
        orders.sort_by_key(|o| (o.body.created_at, o.id()));
        let mut cancelled: Vec<([u8; 32], u64)> = self.cancelled.iter().map(|(k, v)| (*k, *v)).collect();
        cancelled.sort();
        (orders, cancelled)
    }

    /// True if the order was loaded from disk and no peer has confirmed it since.
    pub fn is_restored(&self, id: &[u8; 32]) -> bool {
        self.orders.get(id).is_some_and(|e| e.restored)
    }

    /// The ids for which `is_restored` is true.
    pub fn restored_ids(&self) -> std::collections::HashSet<[u8; 32]> {
        self.orders.iter().filter(|(_, e)| e.restored).map(|(id, _)| *id).collect()
    }

    /// Applies a cancellation. Returns whether we knew the order. A cancel for an order we have not seen is
    /// remembered too, so the order is refused if it arrives afterwards.
    pub fn cancel(&mut self, c: &Cancel, now: u64) -> Result<bool, BookError> {
        let maker = c.check()?;
        let until = now + crate::order::MAX_LIFETIME;
        match self.orders.get(&c.order_id) {
            Some(e) if e.order.maker_id().ok() != Some(maker) => Err(BookError::Invalid(OrderError::BadSignature)),
            Some(e) => {
                let until = e.order.body.expires_at.max(now);
                self.orders.remove(&c.order_id);
                self.cancelled.insert(c.order_id, until);
                Ok(true)
            }
            None => {
                self.cancelled.insert(c.order_id, until);
                Ok(false)
            }
        }
    }

    /// Drops what is expired or stale. Returns how many orders were removed.
    pub fn expire(&mut self, now: u64) -> usize {
        let before = self.orders.len();
        self.orders.retain(|_, e| e.order.body.expires_at > now && now.saturating_sub(e.last_seen) < STALE_AFTER);
        self.cancelled.retain(|_, until| *until > now);
        before - self.orders.len()
    }

    pub fn get(&self, id: &[u8; 32]) -> Option<&SignedOrder> {
        self.orders.get(id).map(|e| &e.order)
    }

    pub fn remove(&mut self, id: &[u8; 32]) -> Option<SignedOrder> {
        self.orders.remove(id).map(|e| e.order)
    }

    /// The live orders of one pair, oldest first (then by id), at most `limit`.
    pub fn by_pair(&self, pair: &str, limit: usize) -> Vec<SignedOrder> {
        let mut v: Vec<&Entry> = self.orders.values().filter(|e| e.order.body.pair == pair).collect();
        v.sort_by_key(|e| (e.order.body.created_at, e.order.id()));
        v.into_iter().take(limit).map(|e| e.order.clone()).collect()
    }

    /// Orders of one maker.
    pub fn by_maker(&self, maker: &PeerId) -> Vec<SignedOrder> {
        let bytes = maker.to_bytes();
        let mut v: Vec<SignedOrder> = self.orders.values().filter(|e| e.order.body.maker == bytes).map(|e| e.order.clone()).collect();
        v.sort_by_key(|o| (o.body.created_at, o.id()));
        v
    }

    /// Pairs with at least one order, and how many.
    pub fn pairs(&self) -> Vec<(String, usize)> {
        let mut m: HashMap<&str, usize> = HashMap::new();
        for e in self.orders.values() {
            *m.entry(e.order.body.pair.as_str()).or_default() += 1;
        }
        let mut v: Vec<(String, usize)> = m.into_iter().map(|(k, n)| (k.to_string(), n)).collect();
        v.sort();
        v
    }
}

/// Limits how many orders one peer may send per minute.
#[derive(Default)]
pub struct RateLimiter {
    seen: HashMap<PeerId, VecDeque<u64>>,
    last_penalty: HashMap<PeerId, u64>,
}

impl RateLimiter {
    /// True if this peer may send another order now (and counts it).
    pub fn allow(&mut self, peer: PeerId, now: u64) -> bool {
        let q = self.seen.entry(peer).or_default();
        while q.front().is_some_and(|t| now.saturating_sub(*t) >= 60) {
            q.pop_front();
        }
        if q.len() >= PEER_ORDERS_PER_MINUTE {
            return false;
        }
        q.push_back(now);
        true
    }

    /// True if a peer that went over the limit should lose points now: once a minute, not once per surplus order.
    pub fn penalty_due(&mut self, peer: PeerId, now: u64) -> bool {
        match self.last_penalty.get(&peer) {
            Some(t) if now.saturating_sub(*t) < OVER_LIMIT_PENALTY_EVERY => false,
            _ => {
                self.last_penalty.insert(peer, now);
                true
            }
        }
    }

    /// Forgets peers with nothing recent, so the table cannot grow without bound.
    pub fn prune(&mut self, now: u64) {
        self.seen.retain(|_, q| q.back().is_some_and(|t| now.saturating_sub(*t) < 60));
        self.last_penalty.retain(|_, t| now.saturating_sub(*t) < OVER_LIMIT_PENALTY_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::{OrderBody, Side};
    use libp2p::identity::Keypair;

    const NOW: u64 = 1_800_000_000;

    fn order(k: &Keypair, nonce: u64, pair: &str) -> SignedOrder {
        SignedOrder::sign(k, OrderBody { maker: vec![], pair: pair.into(), side: Side::Sell, base_amount: 10_000_000, min_base_amount: 100_000, price_num: 50, price_den: 1, created_at: NOW, expires_at: NOW + 3600, nonce }).unwrap()
    }

    #[test]
    fn a_restored_order_is_marked_until_the_network_sends_it_again() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let o = order(&k, 1, "LTC-RDD");
        assert_eq!(b.restore(o.clone(), NOW), Ok(true));
        assert!(b.is_restored(&o.id()) && b.restored_ids().len() == 1);
        // restoring it again changes nothing; a peer sending it clears the mark
        assert_eq!(b.restore(o.clone(), NOW + 1), Ok(false));
        assert!(b.is_restored(&o.id()));
        assert_eq!(b.insert(o.clone(), NOW + 2), Ok(Inserted::Refreshed));
        assert!(!b.is_restored(&o.id()));
    }

    #[test]
    fn a_renewed_offer_replaces_the_saved_copy_of_the_old_one() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let old = order(&k, 1, "LTC-RDD");
        // the maker signed it again a few minutes later: same terms, newer times, new nonce (so a new id)
        let mut body = old.body.clone();
        body.created_at += 300;
        body.expires_at += 300;
        body.nonce = 2;
        let renewed = SignedOrder::sign(&k, body).unwrap();
        assert_ne!(old.id(), renewed.id());
        b.restore(old.clone(), NOW + 301).unwrap();
        assert_eq!(b.insert(renewed.clone(), NOW + 301), Ok(Inserted::New));
        assert_eq!(b.by_pair("LTC-RDD", 10), vec![renewed.clone()], "only the new copy is left");
        // the other way round: the saved copy is not added next to a newer one that is already here
        let mut c = OrderBook::new();
        c.insert(renewed.clone(), NOW + 301).unwrap();
        assert_eq!(c.restore(old, NOW + 301), Ok(false));
        assert_eq!(c.by_pair("LTC-RDD", 10), vec![renewed]);
        // a second, separate offer with the same terms from the same maker is not swallowed
        let mut d = OrderBook::new();
        let twin = order(&k, 9, "LTC-RDD");
        d.restore(order(&k, 1, "LTC-RDD"), NOW).unwrap();
        d.restore(twin, NOW).unwrap();
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn a_restored_order_is_checked_like_any_other() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let o = order(&k, 1, "LTC-RDD");
        // expired by the time it is loaded
        assert!(b.restore(o.clone(), NOW + 7200).is_err());
        // cancelled before the restart: the cancellation is saved and loaded first
        let (orders, _) = {
            let mut a = OrderBook::new();
            a.insert(o.clone(), NOW).unwrap();
            a.cancel(&crate::order::Cancel::sign(&k, o.id()).unwrap(), NOW).unwrap();
            a.export()
        };
        assert!(orders.is_empty(), "a cancelled order is not exported");
        let mut c = OrderBook::new();
        c.restore_cancelled(o.id(), NOW + 3600, NOW);
        assert_eq!(c.restore(o, NOW), Err(BookError::Cancelled));
    }

    #[test]
    fn stores_refreshes_and_lists_by_pair() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let o = order(&k, 1, "LTC-RDD");
        assert_eq!(b.insert(o.clone(), NOW), Ok(Inserted::New));
        assert_eq!(b.insert(o.clone(), NOW + 10), Ok(Inserted::Refreshed));
        b.insert(order(&k, 2, "DIVI-LTC"), NOW).unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b.by_pair("LTC-RDD", 10), vec![o.clone()]);
        assert_eq!(b.pairs(), vec![("DIVI-LTC".to_string(), 1), ("LTC-RDD".to_string(), 1)]);
        assert_eq!(b.by_maker(&k.public().to_peer_id()).len(), 2);
        assert_eq!(b.get(&o.id()), Some(&o));
    }

    #[test]
    fn refuses_invalid_and_limits_a_maker() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let mut bad = order(&k, 1, "LTC-RDD");
        bad.body.base_amount += 1;
        let e = b.insert(bad, NOW).unwrap_err();
        assert!(e.is_sender_fault());
        assert!(matches!(b.insert(order(&k, 1, "LTC-RDD"), NOW + 5000), Err(BookError::Invalid(OrderError::Expired))));
        assert!(!BookError::Invalid(OrderError::Expired).is_sender_fault(), "an order that expired on the way is nobody's fault");
        for n in 0..MAX_PER_MAKER as u64 {
            b.insert(order(&k, 100 + n, "LTC-RDD"), NOW).unwrap();
        }
        assert_eq!(b.insert(order(&k, 999, "LTC-RDD"), NOW), Err(BookError::TooManyFromMaker));
        assert!(!BookError::TooManyFromMaker.is_sender_fault());
        // another maker is not affected
        b.insert(order(&Keypair::generate_ed25519(), 1, "LTC-RDD"), NOW).unwrap();
    }

    #[test]
    fn orders_expire_and_go_stale() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let o = order(&k, 1, "LTC-RDD");
        b.insert(o.clone(), NOW).unwrap();
        assert_eq!(b.expire(NOW + STALE_AFTER - 1), 0);
        b.insert(o.clone(), NOW + 600).unwrap(); // re-announced: fresh again
        assert_eq!(b.expire(NOW + 600 + STALE_AFTER - 1), 0);
        assert_eq!(b.expire(NOW + 600 + STALE_AFTER), 1, "30 minutes without a re-announcement");
        b.insert(o, NOW + 3000).unwrap();
        assert_eq!(b.expire(NOW + 3600), 1, "past its own expiry");
    }

    #[test]
    fn a_cancel_removes_the_order_and_keeps_it_away() {
        let (mut b, k) = (OrderBook::new(), Keypair::generate_ed25519());
        let o = order(&k, 1, "LTC-RDD");
        b.insert(o.clone(), NOW).unwrap();
        // somebody else cannot cancel it
        let thief = Keypair::generate_ed25519();
        assert!(b.cancel(&Cancel::sign(&thief, o.id()).unwrap(), NOW).is_err());
        assert_eq!(b.len(), 1);
        assert_eq!(b.cancel(&Cancel::sign(&k, o.id()).unwrap(), NOW), Ok(true));
        assert!(b.is_empty());
        assert_eq!(b.insert(o.clone(), NOW + 1), Err(BookError::Cancelled), "a late re-announcement does not bring it back");
        // a cancel that arrives before the order is remembered too
        let o2 = order(&k, 2, "LTC-RDD");
        assert_eq!(b.cancel(&Cancel::sign(&k, o2.id()).unwrap(), NOW), Ok(false));
        assert_eq!(b.insert(o2, NOW), Err(BookError::Cancelled));
        // and is forgotten once the order could no longer be live
        b.expire(NOW + crate::order::MAX_LIFETIME + 1);
        assert!(b.cancelled.is_empty());
    }

    #[test]
    fn going_over_the_limit_costs_points_once_a_minute_not_once_per_order() {
        let mut r = RateLimiter::default();
        let a = Keypair::generate_ed25519().public().to_peer_id();
        assert!(r.penalty_due(a, NOW), "the first time");
        for i in 1..OVER_LIMIT_PENALTY_EVERY {
            assert!(!r.penalty_due(a, NOW + i), "not again within the minute");
        }
        assert!(r.penalty_due(a, NOW + OVER_LIMIT_PENALTY_EVERY), "a minute later, if it is still going");
    }

    #[test]
    fn the_rate_limit_is_per_peer_and_per_minute() {
        let mut r = RateLimiter::default();
        let (a, b) = (Keypair::generate_ed25519().public().to_peer_id(), Keypair::generate_ed25519().public().to_peer_id());
        for _ in 0..PEER_ORDERS_PER_MINUTE {
            assert!(r.allow(a, NOW));
        }
        assert!(!r.allow(a, NOW + 30));
        assert!(r.allow(b, NOW + 30), "another peer is unaffected");
        assert!(r.allow(a, NOW + 61), "a minute later it may send again");
        r.prune(NOW + 1000);
        assert!(r.seen.is_empty());
    }
}
