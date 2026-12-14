//! What we know of unconfirmed transactions that spend outputs we watch. Only this: the light client has no
//! mempool of its own. A swap uses it to read the secret from the counterparty's claim as soon as it is announced,
//! instead of when it is mined, which can be many minutes sooner.
//!
//! Nothing here is trusted as final: an entry is dropped when its transaction is mined (the block scan then
//! records it properly) or after a day.

use bitcoin::ScriptBuf;
use dex_chain::address::{hash160, p2sh_script};
use dex_chain::{OutPoint, Tx, Txid};
use std::collections::HashMap;

/// Longest an unconfirmed spend is remembered, in seconds.
const KEEP_SECS: u64 = 24 * 3600;
/// Most transactions remembered.
const MAX_TXS: usize = 5000;

#[derive(Default)]
pub struct MempoolView {
    spends: HashMap<OutPoint, (Tx, Txid, u64)>,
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

    /// Remembers `tx` if one of its inputs spends something we watch: an output we know (`known`), or a P2SH output
    /// whose script we watch (found from the redeem script in the input). Returns whether it was kept.
    pub fn consider(&mut self, tx: &Tx, txid: Txid, watched: impl Fn(&ScriptBuf) -> bool, known: impl Fn(&OutPoint) -> bool, now: u64) -> bool {
        let mut kept = false;
        for input in &tx.inputs {
            let relevant = known(&input.prev) || redeemed_p2sh(&input.script_sig).is_some_and(|s| watched(&s));
            if relevant {
                if self.spends.len() >= MAX_TXS && !self.spends.contains_key(&input.prev) {
                    continue;
                }
                self.spends.insert(input.prev, (tx.clone(), txid, now));
                kept = true;
            }
        }
        kept
    }

    /// The unconfirmed transaction that spends `outpoint`, if one was seen.
    pub fn spend_of(&self, outpoint: &OutPoint) -> Option<&Tx> {
        self.spends.get(outpoint).map(|(t, _, _)| t)
    }

    /// Forgets transactions that have been mined.
    pub fn remove_txs(&mut self, ids: &[Txid]) {
        self.spends.retain(|_, (_, id, _)| !ids.contains(id));
    }

    /// Forgets what is older than a day.
    pub fn expire(&mut self, now: u64) {
        self.spends.retain(|_, (_, _, seen)| now.saturating_sub(*seen) < KEEP_SECS);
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
        assert!(m.consider(&tx, Txid([9; 32]), |s| *s == contract, |_| false, 100));
        assert_eq!(m.spend_of(&op(1)), Some(&tx));
        // something else is ignored
        let other = spend(op(2), sig_with_redeem(&[1, 2, 3, 4]));
        assert!(!m.consider(&other, Txid([8; 32]), |s| *s == contract, |_| false, 100));
        assert!(m.spend_of(&op(2)).is_none());
        // a spend of an output we know is kept whatever its script
        assert!(m.consider(&other, Txid([8; 32]), |_| false, |o| *o == op(2), 100));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn mined_and_old_transactions_are_forgotten() {
        let mut m = MempoolView::default();
        m.consider(&spend(op(1), ScriptBuf::new()), Txid([1; 32]), |_| false, |_| true, 0);
        m.consider(&spend(op(2), ScriptBuf::new()), Txid([2; 32]), |_| false, |_| true, 50_000);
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
}
