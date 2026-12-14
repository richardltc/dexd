//! Telling front ends *that* something changed, so they ask for the new state instead of polling on a timer.
//!
//! Every subscriber computes fingerprints of what the pages show (wallet and balances, coin sync, network, payment
//! history, swaps) twice a second and is told which topics changed. The notice carries no data, only the topic: the
//! front end then calls the ordinary RPC method, so there is one source of truth and nothing to keep in step. Nothing
//! runs while nobody is subscribed, and a burst of changes is at most two notices a second.

use crate::Node;
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What can change. A front end maps these to the RPC calls that read them:
/// `wallet` (wallet.status, wallet.balance), `coins` (coins.list), `network` (net.info),
/// `history` (wallet.transactions), `swaps` (swaps.list), `trades` (trades.recent).
pub const TOPICS: [&str; 6] = ["wallet", "coins", "network", "history", "swaps", "trades"];

/// One notification of `events.subscribe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangeNotice {
    /// `hello` first (everything should be read once: it is also what a reconnect gets), then `changed`.
    pub kind: String,
    pub topics: Vec<String>,
}

/// Remembers the last fingerprints of one subscriber and says what changed.
#[derive(Default)]
pub struct ChangeTracker {
    last: Option<Vec<u64>>,
}

impl ChangeTracker {
    /// Feed the current fingerprints (in `TOPICS` order). Returns the notice to send, if any.
    pub fn update(&mut self, marks: Vec<u64>) -> Option<ChangeNotice> {
        debug_assert_eq!(marks.len(), TOPICS.len());
        let notice = match &self.last {
            None => Some(ChangeNotice { kind: "hello".into(), topics: TOPICS.iter().map(|t| t.to_string()).collect() }),
            Some(old) => {
                let topics: Vec<String> = TOPICS.iter().zip(old.iter().zip(&marks)).filter(|(_, (a, b))| a != b).map(|(t, _)| t.to_string()).collect();
                (!topics.is_empty()).then_some(ChangeNotice { kind: "changed".into(), topics })
            }
        };
        self.last = Some(marks);
        notice
    }
}

fn fingerprint(parts: &[&str]) -> u64 {
    let mut h = DefaultHasher::new();
    for p in parts {
        p.hash(&mut h);
    }
    h.finish()
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

impl Node {
    /// A fingerprint per topic, in `TOPICS` order: the same value if what a page would show is the same.
    pub async fn change_marks(&self) -> Vec<u64> {
        let status = self.wallet_status().await.map(|s| json(&s)).unwrap_or_else(|e| e.message);
        let balance = self.wallet_balance(None).map(|b| json(&b)).unwrap_or_else(|e| e.message);
        let coins = json(&self.coins_list());
        let network = self.net_info().await.map(|n| json(&n)).unwrap_or_else(|e| e.message);
        let swaps = self.swaps_list().map(|s| json(&s)).unwrap_or_else(|e| e.message);
        let mut history = String::new();
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            if let Ok(t) = self.wallet_transactions(h.params.coin, None, None) {
                history.push_str(&json(&t));
            }
        }
        vec![fingerprint(&[&status, &balance]), fingerprint(&[&coins]), fingerprint(&[&network]), fingerprint(&[&history]), fingerprint(&[&swaps]), fingerprint(&[&self.trades_mark()])]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_look_says_hello_with_every_topic_then_only_what_changed() {
        let mut t = ChangeTracker::default();
        let n = t.update(vec![1, 2, 3, 4, 5, 6]).unwrap();
        assert_eq!((n.kind.as_str(), n.topics), ("hello", TOPICS.iter().map(|t| t.to_string()).collect::<Vec<_>>()));
        assert_eq!(t.update(vec![1, 2, 3, 4, 5, 6]), None, "nothing changed: nothing is sent");
        let n = t.update(vec![1, 9, 3, 4, 7, 6]).unwrap();
        assert_eq!((n.kind.as_str(), n.topics), ("changed", vec!["coins".to_string(), "swaps".to_string()]));
        assert_eq!(t.update(vec![1, 9, 3, 4, 7, 6]), None, "told once");
        let n = t.update(vec![0, 9, 3, 4, 7, 6]).unwrap();
        assert_eq!(n.topics, vec!["wallet".to_string()]);
    }

    #[test]
    fn fingerprints_differ_for_different_text_and_not_for_the_same() {
        assert_eq!(fingerprint(&["a", "b"]), fingerprint(&["a", "b"]));
        assert_ne!(fingerprint(&["a", "b"]), fingerprint(&["ab", ""]), "the split between parts matters");
        assert_ne!(fingerprint(&["a"]), fingerprint(&["b"]));
    }
}
