//! What we know of unconfirmed transactions that spend outputs we watch. Only this: the light client has no
//! mempool of its own. A swap uses it to read the secret from the counterparty's claim as soon as it is announced,
//! instead of when it is mined, which can be many minutes sooner.
//!
//! Nothing here is trusted as final: an entry is dropped when its transaction is mined (the block scan then
//! records it properly) or after a day.
//!
//! Nothing here is checked either (no signatures, no scripts): any peer can announce a transaction that spends a
//! watched output. So a new one never replaces what other peers sent: each output keeps one spend per network group
//! that announced one (the newest from that group), up to `MAX_PER_OUTPUT`, and the reader picks the one it can use
//! (a swap: the one that reveals the right secret). One peer sending junk can only replace its own.

use bitcoin::ScriptBuf;
use dex_chain::address::{hash160, p2sh_script};
use dex_chain::{OutPoint, Tx, Txid};
use std::collections::HashMap;

/// Longest an unconfirmed spend is remembered, in seconds.
const KEEP_SECS: u64 = 24 * 3600;
/// Most outputs with spends remembered.
const MAX_TXS: usize = 5000;
/// Most spends remembered for one output (from different network groups); past it the oldest goes.
const MAX_PER_OUTPUT: usize = 8;

struct Seen {
    tx: Tx,
    txid: Txid,
    at: u64,
    /// The network group of the peer that announced it.
    group: u64,
}

#[derive(Default)]
pub struct MempoolView {
    spends: HashMap<OutPoint, Vec<Seen>>,
}

/// The P2SH script a spending input redeems: the last push of its `script_sig` is the redeem script.
pub fn redeemed_p2sh(script_sig: &ScriptBuf) -> Option<ScriptBuf> {
    let last = script_sig.instructions().filter_map(Result::ok).last()?;
    let bitcoin::script::Instruction::PushBytes(b) = last else { return None };
    if b.is_empty() {
        return None;
    }
    Some(p2sh_script(&hash160(b.as_bytes())))
}

impl MempoolView {
    pub fn len(&self) -> usize {
        self.spends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spends.is_empty()
    }

    /// Remembers `tx`, announced by a peer in network group `group`, if one of its inputs spends something we watch: an
    /// output we know (`known`), or a P2SH output whose script we watch (found from the redeem script in the input).
    /// It replaces only an earlier spend from the same group. Returns whether it was kept.
    pub fn consider(&mut self, tx: &Tx, txid: Txid, group: u64, watched: impl Fn(&ScriptBuf) -> bool, known: impl Fn(&OutPoint) -> bool, now: u64) -> bool {
        let mut kept = false;
        for input in &tx.inputs {
            let relevant = known(&input.prev) || redeemed_p2sh(&input.script_sig).is_some_and(|s| watched(&s));
            if !relevant {
                continue;
            }
            if self.spends.len() >= MAX_TXS && !self.spends.contains_key(&input.prev) {
                continue;
            }
            let list = self.spends.entry(input.prev).or_default();
            kept = true;
            if list.iter().any(|e| e.txid == txid) {
                continue; // already have it (perhaps from another group)
            }
            let entry = Seen { tx: tx.clone(), txid, at: now, group };
            if let Some(i) = list.iter().position(|e| e.group == group) {
                list[i] = entry;
            } else {
                if list.len() >= MAX_PER_OUTPUT
                    && let Some(i) = list.iter().enumerate().min_by_key(|(_, e)| e.at).map(|(i, _)| i)
                {
                    list.remove(i);
                }
                list.push(entry);
            }
        }
        kept
    }

    /// An unconfirmed transaction that spends `outpoint` (the first seen), if any.
    pub fn spend_of(&self, outpoint: &OutPoint) -> Option<&Tx> {
        self.spends.get(outpoint).and_then(|l| l.first()).map(|e| &e.tx)
    }

    /// Every unconfirmed transaction seen spending `outpoint`, first seen first.
    pub fn spends_of(&self, outpoint: &OutPoint) -> Vec<&Tx> {
        self.spends.get(outpoint).map(|l| l.iter().map(|e| &e.tx).collect()).unwrap_or_default()
    }

    /// Forgets transactions that have been mined.
    pub fn remove_txs(&mut self, ids: &[Txid]) {
        for list in self.spends.values_mut() {
            list.retain(|e| !ids.contains(&e.txid));
        }
        self.spends.retain(|_, l| !l.is_empty());
    }

    /// Forgets what is older than a day.
    pub fn expire(&mut self, now: u64) {
        for list in self.spends.values_mut() {
            list.retain(|e| now.saturating_sub(e.at) < KEEP_SECS);
        }
        self.spends.retain(|_, l| !l.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::opcodes::all::OP_PUSHNUM_1;
    use bitcoin::script::PushBytesBuf;
    use dex_chain::{TxIn, TxOut};
    use dex_types::Amount;

    fn spend(prev: OutPoint, script_sig: ScriptBuf) -> Tx {
        Tx { version: 1, time: None, inputs: vec![TxIn { prev, script_sig, sequence: 0xffff_ffff, witness: vec![] }], outputs: vec![TxOut { value: Amount(1), script_pubkey: ScriptBuf::new() }], lock_time: 0 }
    }

    fn sig_with_redeem(redeem: &[u8]) -> ScriptBuf {
        let mut b = bitcoin::script::Builder::new().push_slice([7u8; 32]);
        b = b.push_slice(PushBytesBuf::try_from(redeem.to_vec()).unwrap());
        b.into_script()
    }

    fn op(n: u8) -> OutPoint {
        OutPoint { txid: Txid([n; 32]), vout: 0 }
    }

    #[test]
    fn a_spend_of_a_watched_contract_is_found_by_its_redeem_script() {
        let redeem = vec![0x51u8, 0x52, 0x93];
        let contract = p2sh_script(&hash160(&redeem));
        let mut m = MempoolView::default();
        let tx = spend(op(1), sig_with_redeem(&redeem));
        assert!(m.consider(&tx, Txid([9; 32]), 1, |s| *s == contract, |_| false, 100));
        assert_eq!(m.spend_of(&op(1)), Some(&tx));
        // something else is ignored
        let other = spend(op(2), sig_with_redeem(&[1, 2, 3, 4]));
        assert!(!m.consider(&other, Txid([8; 32]), 1, |s| *s == contract, |_| false, 100));
        assert!(m.spend_of(&op(2)).is_none());
        // a spend of an output we know is kept whatever its script
        assert!(m.consider(&other, Txid([8; 32]), 1, |_| false, |o| *o == op(2), 100));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn mined_and_old_transactions_are_forgotten() {
        let mut m = MempoolView::default();
        m.consider(&spend(op(1), ScriptBuf::new()), Txid([1; 32]), 1, |_| false, |_| true, 0);
        m.consider(&spend(op(2), ScriptBuf::new()), Txid([2; 32]), 1, |_| false, |_| true, 50_000);
        m.remove_txs(&[Txid([1; 32])]);
        assert!(m.spend_of(&op(1)).is_none() && m.spend_of(&op(2)).is_some());
        m.expire(50_000 + KEEP_SECS);
        assert!(m.is_empty());
    }

    #[test]
    fn empty_or_odd_scripts_do_not_matter() {
        assert!(redeemed_p2sh(&ScriptBuf::new()).is_none());
        let only_opcodes = bitcoin::script::Builder::new().push_opcode(OP_PUSHNUM_1).into_script();
        assert!(redeemed_p2sh(&only_opcodes).is_none());
    }

    #[test]
    fn junk_from_one_peer_never_hides_a_spend_another_peer_sent() {
        let mut m = MempoolView::default();
        let real = spend(op(1), sig_with_redeem(&[1, 1, 1]));
        assert!(m.consider(&real, Txid([1; 32]), 10, |_| false, |_| true, 0));
        // a peer in another group sends conflicting junk, again and again
        for i in 0..20u8 {
            let junk = spend(op(1), sig_with_redeem(&[2, i]));
            assert!(m.consider(&junk, Txid([100 + i; 32]), 20, |_| false, |_| true, 1 + i as u64));
        }
        let all = m.spends_of(&op(1));
        assert_eq!(all.len(), 2, "one spend per group: the junk only replaced its own");
        assert_eq!(all[0], &real, "the real one is still there, and still first");
        assert_eq!(m.spend_of(&op(1)), Some(&real));
        // the same transaction from another group is not stored twice
        assert!(m.consider(&real, Txid([1; 32]), 30, |_| false, |_| true, 50));
        assert_eq!(m.spends_of(&op(1)).len(), 2);
        // a group's newer spend (say, a fee bump) replaces its older one
        let bumped = spend(op(1), sig_with_redeem(&[1, 1, 2]));
        m.consider(&bumped, Txid([2; 32]), 10, |_| false, |_| true, 60);
        assert_eq!(m.spends_of(&op(1)), vec![&bumped, m.spends_of(&op(1))[1]]);
        // mining one spend forgets only that one
        m.remove_txs(&[Txid([2; 32])]);
        assert_eq!(m.spends_of(&op(1)).len(), 1);
    }

    #[test]
    fn many_groups_are_capped_and_the_oldest_goes() {
        let mut m = MempoolView::default();
        for g in 0..12u8 {
            m.consider(&spend(op(1), sig_with_redeem(&[g])), Txid([g + 1; 32]), g as u64, |_| false, |_| true, g as u64);
        }
        let all = m.spends_of(&op(1));
        assert_eq!(all.len(), MAX_PER_OUTPUT);
        assert_eq!(all.last().unwrap(), &&spend(op(1), sig_with_redeem(&[11])), "the newest is kept");
        assert!(!all.contains(&&spend(op(1), sig_with_redeem(&[0]))), "the oldest went");
    }
}
