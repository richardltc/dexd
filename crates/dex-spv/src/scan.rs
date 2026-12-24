//! What the wallet owns on a chain, found by reading blocks (block scan): outputs paying watched scripts, and
//! the later spends of them. Pure state: the sync manager downloads the blocks and feeds them in here.

use crate::header::Block;
use bitcoin::ScriptBuf;
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint};
use dex_types::Amount;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utxo {
    pub value: Amount,
    pub script: ScriptBuf,
    pub height: u32,
    /// Created by a coinbase or coinstake transaction: not spendable until it has matured.
    pub coinbase: bool,
    /// The height of the block that spent it, if one did.
    pub spent: Option<u32>,
}

/// A coinbase has one input that spends nothing (all-zero txid, index 0xffffffff).
pub fn is_coinbase(tx: &dex_chain::Tx) -> bool {
    tx.inputs.len() == 1 && tx.inputs[0].prev.txid.0 == [0u8; 32] && tx.inputs[0].prev.vout == u32::MAX
}

/// A proof-of-stake reward transaction: it spends something but its first output is empty (value 0, no script).
pub fn is_coinstake(tx: &dex_chain::Tx) -> bool {
    tx.outputs.len() >= 2 && !tx.inputs.is_empty() && tx.inputs[0].prev.vout != u32::MAX && tx.outputs[0].value.0 == 0 && tx.outputs[0].script_pubkey.is_empty()
}

/// One transaction that touched the wallet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxRecord {
    pub txid: dex_chain::Txid,
    pub height: u32,
    /// Total paid to watched scripts.
    pub received: u64,
    /// Total value of the wallet's own outputs this transaction spent.
    pub sent: u64,
}

#[derive(Default)]
pub struct ScanState {
    watched: HashSet<ScriptBuf>,
    /// The watched scripts that are the wallet's own. The others are swap contracts: followed, but their coins are not
    /// the wallet's to count or spend.
    own: HashSet<ScriptBuf>,
    /// The contracts of swaps still open, with the lowest block each could have been paid in. From the lowest of these
    /// up every block is read whole.
    contracts: HashMap<ScriptBuf, u32>,
    /// Counts scripts added, so that a choice of blocks made for the old set is not used for the new one.
    scripts_version: u64,
    /// Blocks below this height are never scanned (the wallet cannot own anything older).
    pub from_height: u32,
    pub utxos: HashMap<OutPoint, Utxo>,
    /// The blocks scanned so far, in order: (height, hash). Heights are consecutive.
    scanned: Vec<(u32, Hash32)>,
    /// Transactions that touched the wallet, oldest first.
    history: Vec<TxRecord>,
    /// For each watched output a block has spent: the spending transaction and its block height.
    spends: HashMap<OutPoint, (dex_chain::Tx, u32)>,
    /// Watched scripts that a block read so far has paid (used to find how far into the wallet's addresses coins reach).
    paid: HashSet<ScriptBuf>,
    /// Counts every change, so a saver can tell cheaply whether there is anything new to write.
    generation: u64,
    /// The height of the first block this state has read (everything from here to the last scanned block is covered).
    origin: u32,
    /// After a restore only the newest blocks' hashes are kept: below this height a reorg cannot be undone
    /// block by block, and the state starts over instead. Zero while every hash is held.
    tail_floor: u32,
}

/// How many of the newest block hashes a saved state keeps. A reorg deeper than this starts the scan over.
const SNAPSHOT_TAIL: usize = 500;
const SNAPSHOT_MAGIC: &[u8; 4] = b"DXS1";

impl ScanState {
    /// Has any block been read? (A scan that has read nothing is not worth saving.)
    pub fn has_read(&self) -> bool {
        !self.scanned.is_empty()
    }

    /// Changes whenever anything a snapshot holds changes.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_idle(&self) -> bool {
        self.watched.is_empty()
    }

    /// The first block this scan reads (the wallet's start, or the chain's base if that is later).
    pub fn first_height(&self, chain_base: u32) -> u32 {
        self.from_height.max(chain_base)
    }

    pub fn watched_count(&self) -> usize {
        self.watched.len()
    }

    /// Adds scripts to watch. When `rescan` is set and any script is new, everything scanned so far is forgotten, because
    /// the new scripts may have been paid in blocks already read. Returns whether a rescan was started.
    pub fn watch(&mut self, scripts: &[ScriptBuf], from_height: u32, rescan: bool) -> bool {
        let before = self.watched.len();
        self.watched.extend(scripts.iter().cloned());
        self.own.extend(scripts.iter().cloned());
        self.generation += 1;
        let grew = self.watched.len() > before;
        self.scripts_version += u64::from(grew);
        let lowered = from_height < self.from_height || before == 0;
        if before == 0 || from_height < self.from_height {
            self.from_height = from_height;
        }
        if rescan && (grew || lowered) {
            self.scanned.clear();
            self.utxos.clear();
            self.history.clear();
            self.spends.clear();
            self.paid.clear();
            return true;
        }
        false
    }

    /// Adds contract scripts (an HTLC) that cannot have been paid before `from_height`. Blocks read before are not read
    /// again, except those from `from_height` up: they may hold the payment (or the spend) of a swap that was running
    /// before a restart, so the scan steps back to there and reads them again for all scripts.
    pub fn watch_contract(&mut self, scripts: &[ScriptBuf], from_height: u32) {
        let before = self.watched.len();
        self.watched.extend(scripts.iter().cloned());
        self.generation += 1;
        self.scripts_version += u64::from(self.watched.len() > before);
        for script in scripts {
            let from = self.contracts.entry(script.clone()).or_insert(from_height);
            *from = (*from).min(from_height);
        }
        if before == 0 || from_height < self.from_height {
            self.from_height = from_height;
        }
        if self.watched.len() > before && self.last_scanned().is_some_and(|(h, _)| from_height <= h) {
            match from_height.checked_sub(1) {
                Some(fork) => {
                    self.rollback(fork);
                }
                None => {
                    self.scanned.clear();
                    self.utxos.clear();
                    self.history.clear();
                    self.spends.clear();
            self.paid.clear();
                }
            }
        }
    }

    /// Forgets everything read, keeping the watched scripts: the next blocks read start again from the floor.
    pub fn reset(&mut self) {
        self.generation += 1;
        self.tail_floor = 0;
        self.scanned.clear();
        self.utxos.clear();
        self.history.clear();
        self.spends.clear();
        self.paid.clear();
    }

    /// Forgets the wallet's own scripts and everything read. Swap contracts stay watched, and are read again.
    pub fn forget_wallet(&mut self) {
        let own = std::mem::take(&mut self.own);
        self.watched.retain(|s| !own.contains(s));
        self.scripts_version += 1;
        self.reset();
    }

    pub fn own_scripts(&self) -> Vec<ScriptBuf> {
        self.own.iter().cloned().collect()
    }

    /// The swaps these contracts belong to have ended: blocks no longer have to be read whole for them. They stay
    /// watched, so a late payment to one is still seen.
    pub fn release_contract(&mut self, scripts: &[ScriptBuf]) {
        for script in scripts {
            self.contracts.remove(script);
        }
    }

    /// The lowest block that could hold an open swap's contract.
    pub fn contract_floor(&self) -> Option<u32> {
        self.contracts.values().min().copied()
    }

    pub fn scripts_version(&self) -> u64 {
        self.scripts_version
    }

    /// Every script a block has to be looked at for.
    pub fn watched_scripts(&self) -> Vec<ScriptBuf> {
        self.watched.iter().cloned().collect()
    }

    /// Watched scripts that some block read so far has paid.
    pub fn paid_scripts(&self) -> &HashSet<ScriptBuf> {
        &self.paid
    }

    pub fn last_scanned(&self) -> Option<(u32, Hash32)> {
        self.scanned.last().copied()
    }

    /// The next height to read, given the lowest height the chain can give us.
    pub fn next_height(&self, chain_base: u32) -> u32 {
        match self.scanned.last() {
            Some((h, _)) => h + 1,
            None => self.from_height.max(chain_base),
        }
    }

    /// Reads one block (the next in order) and records what it pays to and spends from the wallet.
    pub fn apply_block(&mut self, height: u32, hash: Hash32, block: &Block, params: &ChainParams) -> Vec<dex_chain::Txid> {
        let mut touched = Vec::new();
        for tx in &block.txs {
            let txid = tx.txid(params);
            let coinbase = is_coinbase(tx) || is_coinstake(tx);
            let (mut sent, mut received, mut followed) = (0u64, 0u64, false);
            for input in &tx.inputs {
                if let Some(u) = self.utxos.get_mut(&input.prev)
                    && u.spent.is_none()
                {
                    u.spent = Some(height);
                    if self.own.contains(&u.script) {
                        sent += u.value.0;
                    }
                    followed = true;
                    self.spends.insert(input.prev, (tx.clone(), height));
                }
            }
            for (vout, out) in tx.outputs.iter().enumerate() {
                if self.watched.contains(&out.script_pubkey) {
                    if self.own.contains(&out.script_pubkey) {
                        received += out.value.0;
                    }
                    followed = true;
                    self.paid.insert(out.script_pubkey.clone());
                    self.utxos.insert(OutPoint { txid, vout: vout as u32 }, Utxo { value: out.value, script: out.script_pubkey.clone(), height, coinbase, spent: None });
                }
            }
            if sent > 0 || received > 0 {
                self.history.push(TxRecord { txid, height, received, sent });
            }
            if followed {
                touched.push(txid);
            }
        }
        self.note_read(height, hash);
        touched
    }

    fn note_read(&mut self, height: u32, hash: Hash32) {
        if self.scanned.is_empty() {
            self.origin = height;
        }
        self.scanned.push((height, hash));
        self.generation += 1;
    }

    /// Marks a block as read without reading it: the genesis block, whose outputs can never be spent or owned.
    pub fn skip_block(&mut self, height: u32, hash: Hash32) {
        self.note_read(height, hash);
    }

    /// Forgets everything above `fork_height` (a reorg removed those blocks): their outputs, and spends made in them.
    pub fn rollback(&mut self, fork_height: u32) -> Vec<dex_chain::Txid> {
        if fork_height < self.tail_floor {
            // a restored state does not hold the hashes down there: it cannot say what the removed blocks held
            let removed = self.history.iter().map(|r| r.txid).collect();
            self.reset();
            return removed;
        }
        self.generation += 1;
        let removed = self.history.iter().filter(|r| r.height > fork_height).map(|r| r.txid).collect();
        self.scanned.retain(|(h, _)| *h <= fork_height);
        self.utxos.retain(|_, u| u.height <= fork_height);
        self.history.retain(|r| r.height <= fork_height);
        self.spends.retain(|_, (_, h)| *h <= fork_height);
        for u in self.utxos.values_mut() {
            if u.spent.is_some_and(|s| s > fork_height) {
                u.spent = None;
            }
        }
        removed
    }

    /// The transaction that spent a watched output, and its height, if a block we read contains one.
    pub fn spend_of(&self, outpoint: &OutPoint) -> Option<&(dex_chain::Tx, u32)> {
        self.spends.get(outpoint)
    }

    pub fn history(&self) -> &[TxRecord] {
        &self.history
    }

    pub fn is_watched(&self, script: &ScriptBuf) -> bool {
        self.watched.contains(script)
    }

    /// Every output paying a watched script that a block held, spent or not.
    pub fn outputs(&self) -> impl Iterator<Item = (&OutPoint, &Utxo)> {
        self.utxos.iter()
    }

    /// Is this one of the wallet's own scripts (not a swap contract)?
    pub fn is_own(&self, script: &ScriptBuf) -> bool {
        self.own.contains(script)
    }

    /// The wallet's own unspent outputs: what it can count and spend.
    pub fn own_unspent(&self) -> impl Iterator<Item = (&OutPoint, &Utxo)> {
        self.unspent().filter(|(_, u)| self.own.contains(&u.script))
    }

    /// Unspent outputs with their heights.
    pub fn unspent(&self) -> impl Iterator<Item = (&OutPoint, &Utxo)> {
        self.utxos.iter().filter(|(_, u)| u.spent.is_none())
    }
}

// ---- saving and restoring (the caller encrypts and stores the bytes; see dex-node) ----

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("the saved scan ends too early".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }
    fn hash(&mut self) -> Result<Hash32, String> {
        Ok(self.take(32)?.try_into().expect("32 bytes"))
    }
    /// An item count, refused if the rest of the data could not possibly hold that many items.
    fn count(&mut self, min_item: usize) -> Result<usize, String> {
        let n = self.u32()? as usize;
        if n.checked_mul(min_item).is_none_or(|b| b > self.0.len()) {
            return Err("the saved scan has an impossible count".into());
        }
        Ok(n)
    }
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

impl ScanState {
    /// Everything needed to carry on reading after a restart. Contains addresses and balances: encrypt before storing.
    pub fn snapshot(&self, params: &ChainParams) -> Vec<u8> {
        let mut o = SNAPSHOT_MAGIC.to_vec();
        o.extend_from_slice(&self.origin.to_le_bytes());
        let mut watched: Vec<&ScriptBuf> = self.watched.iter().collect();
        watched.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        o.extend_from_slice(&(watched.len() as u32).to_le_bytes());
        for w in watched {
            put_bytes(&mut o, w.as_bytes());
        }
        let tail = &self.scanned[self.scanned.len().saturating_sub(SNAPSHOT_TAIL)..];
        o.extend_from_slice(&(tail.len() as u32).to_le_bytes());
        for (h, hash) in tail {
            o.extend_from_slice(&h.to_le_bytes());
            o.extend_from_slice(hash);
        }
        let mut utxos: Vec<_> = self.utxos.iter().collect();
        utxos.sort_by_key(|(op, _)| (op.txid, op.vout));
        o.extend_from_slice(&(utxos.len() as u32).to_le_bytes());
        for (op, u) in utxos {
            o.extend_from_slice(&op.txid.0);
            o.extend_from_slice(&op.vout.to_le_bytes());
            o.extend_from_slice(&u.value.0.to_le_bytes());
            put_bytes(&mut o, u.script.as_bytes());
            o.extend_from_slice(&u.height.to_le_bytes());
            o.push(u8::from(u.coinbase));
            match u.spent {
                Some(h) => {
                    o.push(1);
                    o.extend_from_slice(&h.to_le_bytes());
                }
                None => o.push(0),
            }
        }
        o.extend_from_slice(&(self.history.len() as u32).to_le_bytes());
        for r in &self.history {
            o.extend_from_slice(&r.txid.0);
            o.extend_from_slice(&r.height.to_le_bytes());
            o.extend_from_slice(&r.received.to_le_bytes());
            o.extend_from_slice(&r.sent.to_le_bytes());
        }
        let mut spends: Vec<_> = self.spends.iter().collect();
        spends.sort_by_key(|(op, _)| (op.txid, op.vout));
        o.extend_from_slice(&(spends.len() as u32).to_le_bytes());
        for (op, (tx, h)) in spends {
            o.extend_from_slice(&op.txid.0);
            o.extend_from_slice(&op.vout.to_le_bytes());
            o.extend_from_slice(&h.to_le_bytes());
            put_bytes(&mut o, &tx.serialize(params));
        }
        let mut paid: Vec<&ScriptBuf> = self.paid.iter().collect();
        paid.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        o.extend_from_slice(&(paid.len() as u32).to_le_bytes());
        for p in paid {
            put_bytes(&mut o, p.as_bytes());
        }
        o
    }

    /// Loads a saved scan into this (empty, already watching the wallet's scripts) state, but only if it is certain to
    /// be complete and still true:
    /// - it watched every script we watch now (otherwise a payment to a new address could be in blocks it read),
    /// - it started reading no later than we would (`chain_base` is the lowest height the chain can give us),
    /// - its newest blocks are still on the best chain (`hash_at`); blocks a reorg has removed are undone.
    /// On any doubt it returns an error and changes nothing: the caller reads the blocks again.
    /// Returns the height the scan carries on from.
    pub fn restore(&mut self, bytes: &[u8], params: &ChainParams, chain_base: u32, hash_at: impl Fn(u32) -> Option<Hash32>) -> Result<u32, String> {
        if !self.scanned.is_empty() || !self.utxos.is_empty() || !self.history.is_empty() {
            return Err("the scan has already started".into());
        }
        let mut r = Reader(bytes);
        if r.take(4)? != SNAPSHOT_MAGIC {
            return Err("not a saved scan of this version".into());
        }
        let origin = r.u32()?;
        let mut watched = HashSet::new();
        for _ in 0..r.count(4)? {
            watched.insert(ScriptBuf::from_bytes(r.bytes()?.to_vec()));
        }
        let mut tail: Vec<(u32, Hash32)> = Vec::new();
        for _ in 0..r.count(36)? {
            let (h, hash) = (r.u32()?, r.hash()?);
            if tail.last().is_some_and(|(p, _)| p.checked_add(1) != Some(h)) {
                return Err("the saved blocks are not consecutive".into());
            }
            tail.push((h, hash));
        }
        let mut utxos = HashMap::new();
        for _ in 0..r.count(54)? {
            let op = OutPoint { txid: dex_chain::Txid(r.hash()?), vout: r.u32()? };
            let value = Amount(r.u64()?);
            let script = ScriptBuf::from_bytes(r.bytes()?.to_vec());
            let height = r.u32()?;
            let coinbase = match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err("bad flag in the saved scan".into()),
            };
            let spent = match r.u8()? {
                0 => None,
                1 => Some(r.u32()?),
                _ => return Err("bad flag in the saved scan".into()),
            };
            utxos.insert(op, Utxo { value, script, height, coinbase, spent });
        }
        let mut history = Vec::new();
        for _ in 0..r.count(52)? {
            history.push(TxRecord { txid: dex_chain::Txid(r.hash()?), height: r.u32()?, received: r.u64()?, sent: r.u64()? });
        }
        let mut spends = HashMap::new();
        for _ in 0..r.count(44)? {
            let op = OutPoint { txid: dex_chain::Txid(r.hash()?), vout: r.u32()? };
            let h = r.u32()?;
            let raw = r.bytes()?;
            let (tx, used) = dex_chain::Tx::parse(raw, params).map_err(|e| format!("a saved transaction is not valid: {e}"))?;
            if used != raw.len() {
                return Err("a saved transaction has extra bytes".into());
            }
            spends.insert(op, (tx, h));
        }
        let mut paid = HashSet::new();
        for _ in 0..r.count(4)? {
            paid.insert(ScriptBuf::from_bytes(r.bytes()?.to_vec()));
        }
        if !r.0.is_empty() {
            return Err("the saved scan has extra bytes".into());
        }

        // is it complete for what we watch now?
        if !self.watched.is_subset(&watched) {
            return Err("the wallet's addresses are not all covered by the saved scan".into());
        }
        if origin > self.from_height.max(chain_base) {
            return Err("the saved scan starts later than this version of dexd would read".into());
        }
        let Some(&(last, _)) = tail.last() else { return Err("the saved scan has read nothing".into()) };
        if utxos.values().any(|u| u.height > last || u.spent.is_some_and(|s| s > last)) || history.iter().any(|t| t.height > last) || spends.values().any(|(_, h)| *h > last) {
            return Err("the saved scan refers to blocks it has not read".into());
        }
        // where does it still agree with the best chain?
        let Some(keep) = tail.iter().rposition(|(h, hash)| hash_at(*h) == Some(*hash)) else {
            return Err("none of the saved blocks are on the chain any more".into());
        };

        self.watched = watched;
        self.origin = origin;
        self.tail_floor = tail[0].0;
        self.scanned = tail;
        self.utxos = utxos;
        self.history = history;
        self.spends = spends;
        self.paid = paid;
        self.generation += 1;
        let fork = self.scanned[keep].0;
        if keep + 1 < self.scanned.len() {
            self.rollback(fork);
        }
        Ok(fork)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::BlockHeader;
    use dex_chain::address::p2pkh_script;
    use dex_chain::{Tx, TxIn, TxOut, Txid};
    use dex_types::{CoinId, Network};

    fn params() -> &'static ChainParams {
        dex_chain::params(CoinId::Rdd, Network::Regtest).unwrap()
    }

    #[test]
    fn adding_scripts_without_rescan_keeps_what_was_read() {
        let mut s = ScanState::default();
        s.watch(&[p2pkh_script(&[1; 20])], 0, true);
        s.scanned.push((5, [0; 32]));
        // a swap contract: it cannot have been paid in blocks already read, so nothing is forgotten
        assert!(!s.watch(&[p2pkh_script(&[2; 20])], 7, false));
        assert_eq!(s.last_scanned(), Some((5, [0; 32])));
        assert_eq!(s.watched_count(), 2);
        // new wallet addresses may have been paid in old blocks: that does start over
        assert!(s.watch(&[p2pkh_script(&[3; 20])], 0, true));
        assert_eq!(s.last_scanned(), None);
    }

    fn pay(to: &ScriptBuf, value: u64, spending: Option<OutPoint>, tag: u8) -> Tx {
        let prev = spending.unwrap_or(OutPoint { txid: Txid([tag; 32]), vout: 0xffff_ffff });
        Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev, script_sig: ScriptBuf::new(), sequence: 0xffff_ffff, witness: vec![] }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: to.clone() }],
            lock_time: 0,
        }
    }

    fn block(txs: Vec<Tx>) -> Block {
        Block { header: BlockHeader { version: 4, prev: [0; 32], merkle_root: [0; 32], time: 1, bits: 1, nonce: 0, accumulator: None }, txs, trailer: vec![] }
    }

    fn mine() -> ScriptBuf {
        p2pkh_script(&[1; 20])
    }
    fn other() -> ScriptBuf {
        p2pkh_script(&[2; 20])
    }

    #[test]
    fn finds_payments_and_spends() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 10, true);
        let t1 = pay(&mine(), 5_000, None, 1);
        let t1_out = OutPoint { txid: t1.txid(p), vout: 0 };
        s.apply_block(10, [10; 32], &block(vec![t1, pay(&other(), 9, None, 2)]), p);
        assert_eq!(s.unspent().map(|(_, u)| u.value.0).sum::<u64>(), 5_000, "only the payment to a watched script counts");
        // a later block spends it, paying 4_000 back to us as change
        let t2 = pay(&mine(), 4_000, Some(t1_out), 3);
        let t2_out = OutPoint { txid: t2.txid(p), vout: 0 };
        s.apply_block(11, [11; 32], &block(vec![t2]), p);
        let unspent: Vec<_> = s.unspent().collect();
        assert_eq!(unspent.len(), 1);
        assert_eq!(*unspent[0].0, t2_out);
        assert_eq!(s.utxos[&t1_out].spent, Some(11));
    }

    #[test]
    fn spend_inside_the_same_block_is_seen() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        let t1 = pay(&mine(), 5_000, None, 1);
        let t2 = pay(&other(), 4_000, Some(OutPoint { txid: t1.txid(p), vout: 0 }), 2);
        s.apply_block(5, [5; 32], &block(vec![t1, t2]), p);
        assert_eq!(s.unspent().count(), 0, "paid and spent within one block");
    }

    #[test]
    fn rollback_undoes_a_reorged_payment_and_a_reorged_spend() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 10, true);
        let t1 = pay(&mine(), 5_000, None, 1);
        let t1_out = OutPoint { txid: t1.txid(p), vout: 0 };
        s.apply_block(10, [10; 32], &block(vec![t1]), p);
        s.apply_block(11, [11; 32], &block(vec![pay(&other(), 4_000, Some(t1_out), 2)]), p);
        assert_eq!(s.unspent().count(), 0);
        s.rollback(10); // block 11 is gone: the coin is ours again
        assert_eq!(s.unspent().count(), 1);
        assert_eq!(s.last_scanned(), Some((10, [10; 32])));
        s.rollback(9); // block 10 is gone too
        assert_eq!(s.unspent().count(), 0);
        assert_eq!(s.last_scanned(), None);
    }

    #[test]
    fn new_scripts_force_a_rescan_and_next_height_respects_the_floor() {
        let p = params();
        let mut s = ScanState::default();
        assert!(s.is_idle());
        s.watch(&[mine()], 5, true);
        assert_eq!(s.next_height(100), 100, "never below what the chain can give us");
        assert_eq!(s.next_height(0), 5);
        s.apply_block(5, [5; 32], &block(vec![pay(&mine(), 1, None, 1)]), p);
        assert_eq!(s.next_height(0), 6);
        assert!(!s.watch(&[mine()], 5, true), "nothing new: no rescan");
        assert!(!s.watch(&[other()], 5, false), "no-rescan watch just adds the script");
        assert_eq!(s.next_height(0), 6);
        assert!(s.watch(&[p2pkh_script(&[3; 20])], 5, true), "a new script may have been paid in blocks already read");
        assert_eq!((s.next_height(0), s.unspent().count()), (5, 0));
        assert!(s.watch(&[mine()], 2, true), "a lower start also rescans");
        assert_eq!(s.next_height(0), 2);
    }

    #[test]
    fn a_contract_added_after_its_blocks_were_read_is_found_by_reading_them_again() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        let contract = p2pkh_script(&[7; 20]);
        let pay_c = pay(&contract, 900, None, 5);
        let c_out = OutPoint { txid: pay_c.txid(p), vout: 0 };
        let blocks = [
            (8u32, block(vec![pay(&other(), 1, None, 1)])),
            (9, block(vec![pay_c.clone()])),
            (10, block(vec![pay(&other(), 2, Some(c_out), 6)])),
            (11, block(vec![pay(&mine(), 3, None, 4)])),
        ];
        for (h, b) in &blocks {
            s.apply_block(*h, [*h as u8; 32], b, p);
        }
        assert_eq!(s.unspent().count(), 1);
        // the swap started at height 9, so blocks 9.. are read again; the wallet's own coin in block 11 comes back too
        s.watch_contract(std::slice::from_ref(&contract), 9);
        assert_eq!(s.next_height(0), 9);
        for (h, b) in &blocks[1..] {
            s.apply_block(*h, [*h as u8; 32], b, p);
        }
        assert!(s.spend_of(&c_out).is_some(), "the spend of the contract is seen");
        assert_eq!(s.unspent().count(), 1, "the wallet's own coin is back");
        // watching a contract that is newer than everything read changes nothing
        let next = s.next_height(0);
        s.watch_contract(&[p2pkh_script(&[8; 20])], 50);
        assert_eq!(s.next_height(0), next);
    }

    #[test]
    fn blocks_that_could_hold_a_swap_contract_are_marked_for_reading_whole() {
        let mut s = ScanState::default();
        s.watch(&[mine()], 100, false);
        assert_eq!(s.contract_floor(), None);
        let version = s.scripts_version();
        s.watch_contract(&[other()], 500);
        assert_eq!(s.contract_floor(), Some(500));
        assert!(s.scripts_version() > version);
        s.watch_contract(&[ScriptBuf::from_bytes(vec![0x52])], 300);
        assert_eq!(s.contract_floor(), Some(300), "the oldest contract decides");
        s.reset();
        assert_eq!(s.contract_floor(), Some(300), "a rescan does not forget the contracts");
        s.release_contract(&[ScriptBuf::from_bytes(vec![0x52])]);
        assert_eq!(s.contract_floor(), Some(500), "the other swap is still open");
        s.release_contract(&[other()]);
        assert_eq!(s.contract_floor(), None);
        assert!(s.is_watched(&other()), "an ended swap's contract is still followed");
    }

    #[test]
    fn coins_in_a_swap_contract_are_not_the_wallets_own() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        let contract = p2pkh_script(&[7; 20]);
        s.watch_contract(std::slice::from_ref(&contract), 1);
        // someone else's contract is funded: followed, but not money received
        let theirs = pay(&contract, 900, Some(OutPoint { txid: Txid([5; 32]), vout: 0 }), 0);
        let got = s.apply_block(1, [1; 32], &block(vec![theirs.clone()]), p);
        assert_eq!(got.len(), 1, "the contract is still noticed");
        assert_eq!((s.unspent().count(), s.own_unspent().count(), s.history().len()), (1, 0, 0));
        // claiming it pays the wallet: that is money received, and nothing of the wallet's was sent
        let claim = pay(&mine(), 800, Some(OutPoint { txid: theirs.txid(p), vout: 0 }), 0);
        s.apply_block(2, [2; 32], &block(vec![claim.clone()]), p);
        assert_eq!((s.history()[0].received, s.history()[0].sent), (800, 0));
        // funding a contract of our own sends the coin away
        let fund = pay(&contract, 700, Some(OutPoint { txid: claim.txid(p), vout: 0 }), 0);
        s.apply_block(3, [3; 32], &block(vec![fund]), p);
        assert_eq!((s.history()[1].received, s.history()[1].sent), (0, 800));
        assert_eq!(s.own_unspent().count(), 0);
    }

    #[test]
    fn coinbase_and_coinstake_outputs_are_marked() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        let mut cb = pay(&mine(), 50, None, 0);
        cb.inputs[0].prev = OutPoint { txid: Txid([0; 32]), vout: u32::MAX };
        let mut stake = pay(&mine(), 60, Some(OutPoint { txid: Txid([7; 32]), vout: 1 }), 0);
        stake.outputs.insert(0, TxOut { value: Amount(0), script_pubkey: ScriptBuf::new() });
        let normal = pay(&mine(), 70, Some(OutPoint { txid: Txid([8; 32]), vout: 0 }), 0);
        s.apply_block(1, [1; 32], &block(vec![cb, stake, normal]), p);
        let mut flags: Vec<(u64, bool)> = s.unspent().map(|(_, u)| (u.value.0, u.coinbase)).collect();
        flags.sort();
        assert_eq!(flags, vec![(50, true), (60, true), (70, false)]);
    }

    #[test]
    fn history_records_what_came_in_and_went_out() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        let t1 = pay(&mine(), 5_000, None, 1);
        let t1_out = OutPoint { txid: t1.txid(p), vout: 0 };
        s.apply_block(3, [3; 32], &block(vec![t1.clone(), pay(&other(), 9, None, 2)]), p);
        let mut t2 = pay(&other(), 1_000, Some(t1_out), 3);
        t2.outputs.push(TxOut { value: Amount(3_900), script_pubkey: mine() });
        s.apply_block(4, [4; 32], &block(vec![t2.clone()]), p);
        assert_eq!(
            s.history(),
            &[
                TxRecord { txid: t1.txid(p), height: 3, received: 5_000, sent: 0 },
                TxRecord { txid: t2.txid(p), height: 4, received: 3_900, sent: 5_000 },
            ]
        );
        s.rollback(3);
        assert_eq!(s.history().len(), 1, "a reorged transaction leaves the history");
    }

    // ---- saved scans ----

    fn bh(h: u32) -> Hash32 {
        let mut x = [0u8; 32];
        x[..4].copy_from_slice(&h.to_le_bytes());
        x[31] = 0xAB;
        x
    }

    /// Blocks 10..=19: 10 pays `mine` 5000 (op A); 12 spends A to `other`; 14 pays `mine` 700; the rest are empty.
    fn scanned_state() -> (ScanState, OutPoint) {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine(), other()], 0, true);
        let t1 = pay(&mine(), 5000, None, 1);
        let a = OutPoint { txid: t1.txid(p), vout: 0 };
        let t2 = pay(&other(), 4000, Some(a), 2);
        let t3 = pay(&mine(), 700, None, 3);
        for h in 10..20u32 {
            let txs = match h {
                10 => vec![t1.clone()],
                12 => vec![t2.clone()],
                14 => vec![t3.clone()],
                _ => vec![],
            };
            s.apply_block(h, bh(h), &block(txs), p);
        }
        (s, a)
    }

    fn same(a: &ScanState, b: &ScanState) {
        assert_eq!(a.watched, b.watched);
        assert_eq!(a.origin, b.origin);
        assert_eq!(a.scanned, b.scanned);
        assert_eq!(a.utxos, b.utxos);
        assert_eq!(a.history, b.history);
        assert_eq!(a.spends, b.spends);
        assert_eq!(a.paid, b.paid);
    }

    fn fresh() -> ScanState {
        let mut s = ScanState::default();
        s.watch(&[mine(), other()], 0, true);
        s
    }

    #[test]
    fn a_saved_scan_comes_back_exactly_and_carries_on_the_same_way() {
        let p = params();
        let (s, _) = scanned_state();
        let bytes = s.snapshot(p);
        assert_eq!(bytes, s.snapshot(p), "the snapshot is deterministic");
        let mut r = fresh();
        assert_eq!(r.restore(&bytes, p, 10, |h| Some(bh(h))), Ok(19));
        same(&s, &r);
        assert_eq!(r.next_height(0), 20);
        // both read the next block, which spends the second coin
        let (mut s, mut r) = (s, r);
        let op = *s.utxos.iter().find(|(_, u)| u.value.0 == 700).unwrap().0;
        let next = block(vec![pay(&other(), 600, Some(op), 4)]);
        s.apply_block(20, bh(20), &next, p);
        r.apply_block(20, bh(20), &next, p);
        same(&s, &r);
        assert_eq!(r.unspent().count(), 2, "the 4000 paid to the second address, and the 600");
    }

    #[test]
    fn a_forgotten_wallet_leaves_nothing_behind_but_the_swaps() {
        let p = params();
        let (s, _) = scanned_state();
        let bytes = s.snapshot(p);
        let contract = ScriptBuf::from_bytes(vec![9; 23]);
        let mut shown = fresh();
        shown.restore(&bytes, p, 10, |h| Some(bh(h))).unwrap();
        shown.watch_contract(std::slice::from_ref(&contract), 12);
        shown.forget_wallet();
        assert!(!shown.has_read() && shown.history().is_empty() && shown.utxos.is_empty() && shown.own_scripts().is_empty());
        assert_eq!(shown.watched_scripts(), vec![contract.clone()]);
        assert_eq!(shown.contract_floor(), Some(12));
        // and it can start again from a saved scan, as an unlock does
        let mut other_wallet = ScanState::default();
        other_wallet.watch(&[mine()], 0, true);
        other_wallet.forget_wallet();
        other_wallet.watch(&[mine(), other()], 0, true);
        other_wallet.restore(&bytes, p, 10, |h| Some(bh(h))).unwrap();
        same(&other_wallet, &s);
    }

    #[test]
    fn a_saved_scan_is_refused_when_it_does_not_fit_and_nothing_changes() {
        let p = params();
        let (s, _) = scanned_state();
        let good = s.snapshot(p);
        let on_chain = |h: u32| Some(bh(h));
        // the wallet watches an address the saved scan never looked for
        let mut r = fresh();
        r.watch(&[p2pkh_script(&[9; 20])], 0, false);
        assert!(r.restore(&good, p, 10, on_chain).unwrap_err().contains("addresses"));
        assert!(r.scanned.is_empty() && r.utxos.is_empty());
        // it started reading later than this dexd would
        assert!(fresh().restore(&good, p, 12, on_chain).is_ok(), "a scan that started earlier than needed is fine");
        assert!(fresh().restore(&good, p, 10, on_chain).is_ok());
        assert!(fresh().restore(&good, p, 5, on_chain).unwrap_err().contains("later"), "blocks 5..10 were never read");
        // none of its blocks are on the chain (or the headers are missing)
        assert!(fresh().restore(&good, p, 10, |_| None).unwrap_err().contains("chain"));
        assert!(fresh().restore(&good, p, 10, |h| Some(bh(h + 1))).is_err());
        // a scan that has already begun is never overwritten
        let mut started = fresh();
        started.apply_block(10, bh(10), &block(vec![]), p);
        assert!(started.restore(&good, p, 10, on_chain).is_err());
        // damaged data: every cut, a wrong first byte, extra bytes
        for n in 0..good.len() {
            assert!(fresh().restore(&good[..n], p, 10, on_chain).is_err(), "cut at {n}");
        }
        let mut extra = good.clone();
        extra.push(0);
        assert!(fresh().restore(&extra, p, 10, on_chain).is_err());
        let mut magic = good.clone();
        magic[0] = b'X';
        assert!(fresh().restore(&magic, p, 10, on_chain).is_err());
        // an output "found" in a block the scan says it has not read
        let mut liar = scanned_state().0;
        liar.utxos.values_mut().next().unwrap().height = 99;
        assert!(fresh().restore(&liar.snapshot(p), p, 10, on_chain).unwrap_err().contains("not read"));
    }

    #[test]
    fn random_damage_never_panics() {
        let p = params();
        let good = scanned_state().0.snapshot(p);
        let mut seed = 0x1234_5678_9abc_def0u64;
        for _ in 0..3000 {
            let mut bytes = good.clone();
            for _ in 0..1 + seed % 4 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let i = (seed >> 33) as usize % bytes.len();
                bytes[i] = (seed >> 20) as u8;
            }
            let _ = fresh().restore(&bytes, p, 10, |h| Some(bh(h)));
        }
    }

    #[test]
    fn blocks_a_reorg_removed_while_dexd_was_off_are_undone_on_restore() {
        let p = params();
        let (s, _) = scanned_state();
        let bytes = s.snapshot(p);
        // blocks 15..=19 changed: the chain now agrees up to 14 only
        let mut r = fresh();
        assert_eq!(r.restore(&bytes, p, 10, |h| Some(if h <= 14 { bh(h) } else { bh(h + 1000) })), Ok(14));
        assert_eq!(r.last_scanned(), Some((14, bh(14))));
        assert_eq!(r.next_height(0), 15);
        assert_eq!(r.unspent().count(), 2, "the 4000 from block 12 and the 700 paid at 14");
        // the chain agrees only up to 13: the payment at 14 is undone
        let mut r = fresh();
        assert_eq!(r.restore(&bytes, p, 10, |h| Some(if h <= 13 { bh(h) } else { bh(h + 1000) })), Ok(13));
        assert_eq!(r.unspent().count(), 1, "only the 4000 from block 12: the 700 paid at 14 is undone");
        assert_eq!(r.history().len(), 2);
    }

    #[test]
    fn a_reorg_deeper_than_the_saved_blocks_starts_the_scan_over() {
        let p = params();
        let mut s = ScanState::default();
        s.watch(&[mine()], 0, true);
        s.apply_block(1, bh(1), &block(vec![pay(&mine(), 1000, None, 7)]), p);
        for h in 2..=700u32 {
            s.skip_block(h, bh(h));
        }
        let bytes = s.snapshot(p);
        let mut r = ScanState::default();
        r.watch(&[mine()], 0, true);
        assert_eq!(r.restore(&bytes, p, 1, |h| Some(bh(h))), Ok(700));
        assert_eq!(r.scanned.len(), SNAPSHOT_TAIL, "only the newest blocks' hashes are kept");
        assert_eq!(r.unspent().count(), 1, "the coin paid at block 1 is kept");
        // a reorg at 100 cannot be undone block by block (the hashes below 201 are gone): everything is read again
        let removed = r.rollback(100);
        assert_eq!(removed.len(), 1);
        assert!(r.scanned.is_empty() && r.utxos.is_empty() && r.history.is_empty());
        assert_eq!(r.next_height(0), 0);
        // a reorg inside the kept blocks is the normal case
        let mut r2 = ScanState::default();
        r2.watch(&[mine()], 0, true);
        r2.restore(&bytes, p, 1, |h| Some(bh(h))).unwrap();
        r2.rollback(650);
        assert_eq!(r2.last_scanned(), Some((650, bh(650))));
        assert_eq!(r2.unspent().count(), 1);
    }

    #[test]
    fn the_generation_changes_with_every_change() {
        let p = params();
        let mut s = ScanState::default();
        let mut last = s.generation();
        let mut moved = |s: &ScanState, what: &str| {
            assert_ne!(s.generation(), last, "{what}");
            last = s.generation();
        };
        s.watch(&[mine()], 0, true);
        moved(&s, "watch");
        s.apply_block(1, bh(1), &block(vec![]), p);
        moved(&s, "block");
        s.skip_block(2, bh(2));
        moved(&s, "skip");
        s.watch_contract(&[other()], 1);
        moved(&s, "contract");
        s.rollback(1);
        moved(&s, "rollback");
        s.reset();
        moved(&s, "reset");
    }

}
