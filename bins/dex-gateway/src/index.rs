//! Reorg-safe P2P script indexer for `dex-gateway`.
//!
//! Tracks block headers, UTXOs by `script_pubkey`, outpoint spends, and Merkle inclusion proofs
//! so thousands of mobile clients can query balances and verify funding/claim transactions without
//! Electrum or external coin daemons.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_spv::header::{Block, BlockHeader, merkle_branch, merkle_root, merkle_root_from_branch};
use dex_types::Amount;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default number of recent blocks retained with full reorg undo data and spend records.
/// Keeps `dex-gateway` lean on small VPS hosts while safely handling real chain reorgs.
pub const DEFAULT_MAX_REORG_BLOCKS: usize = 144;

/// Maximum confirmed history entries retained per script (bounds hot/faucet addresses).
const MAX_HISTORY_PER_SCRIPT: usize = 100;

#[derive(Debug, Error)]
pub enum IndexError {
    #[error("block height {got} does not match expected {expected}")]
    UnexpectedHeight { expected: u32, got: u32 },
    #[error("block does not connect to previous tip")]
    DisconnectedBlock,
    #[error("block merkle tree is invalid or mutated")]
    InvalidMerkleTree,
    #[error("reorg fork height {fork_height} is above current tip {tip}")]
    InvalidReorgHeight { fork_height: u32, tip: u32 },
}

/// Inclusion proof linking a transaction to a block header's merkle root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxProof {
    pub tx_raw: Vec<u8>,
    pub height: u32,
    pub tx_index: u32,
    /// Concatenated 32-byte sibling hashes from leaf to root.
    pub merkle_branch: Vec<Hash32>,
}

impl TxProof {
    /// Verifies that `tx_raw` hashes to `txid` and links via `merkle_branch` to `header.merkle_root`.
    pub fn verify(&self, params: &ChainParams, header: &BlockHeader) -> Option<Tx> {
        let (tx, used) = Tx::parse(&self.tx_raw, params).ok()?;
        if used != self.tx_raw.len() {
            return None;
        }
        let txid = tx.txid(params).0;
        let root = merkle_root_from_branch(&txid, self.tx_index, &self.merkle_branch)?;
        (root == header.merkle_root).then_some(tx)
    }
}

/// An unspent output paired with its funding proof when still inside the recent proof window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedUtxo {
    pub outpoint: OutPoint,
    pub value: Amount,
    pub script_pubkey: Vec<u8>,
    pub height: u32,
    pub confirmations: u32,
    pub coinbase: bool,
    pub proof: Option<TxProof>,
}

/// Confirmed transaction history entry affecting one or more watched scripts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRecord {
    pub txid: Txid,
    pub height: u32,
    pub confirmations: u32,
    /// Net value change for the queried script(s) in integer base units (`> 0` received, `< 0` sent).
    pub delta_units: i128,
    pub timestamp: u32,
}

#[derive(Clone, Debug)]
struct ScriptTxEntry {
    txid: Txid,
    height: u32,
    delta_units: i128,
    timestamp: u32,
}

/// Record of a spent output so a reorg can restore it cleanly.
#[derive(Clone, Debug)]
struct SpentUndo {
    outpoint: OutPoint,
    script_pubkey: Vec<u8>,
    value: Amount,
    created_height: u32,
    coinbase: bool,
}

#[derive(Clone, Debug)]
struct UtxoEntry {
    value: Amount,
    script_pubkey: Vec<u8>,
    height: u32,
    coinbase: bool,
}

#[derive(Clone, Debug)]
struct BlockUndo {
    height: u32,
    header_hash: Hash32,
    txids: Vec<Txid>,
    created_outpoints: Vec<OutPoint>,
    spent_outpoints: Vec<SpentUndo>,
    history_scripts: Vec<Vec<u8>>,
}

/// In-memory script index with exact reorg undo history.
///
/// The index stores one entry per confirmed transaction output and spend, plus per-block undo
/// data so `reorg_to(fork_height)` restores the exact state at `fork_height`.
pub struct ScriptIndex {
    params: &'static ChainParams,
    headers: BTreeMap<u32, BlockHeader>,
    tx_proofs: HashMap<Txid, TxProof>,
    utxos: HashMap<OutPoint, UtxoEntry>,
    by_script: HashMap<Vec<u8>, HashSet<OutPoint>>,
    history_by_script: HashMap<Vec<u8>, Vec<ScriptTxEntry>>,
    spends: HashMap<OutPoint, Txid>,
    undo: VecDeque<BlockUndo>,
}

impl ScriptIndex {
    pub fn new(params: &'static ChainParams) -> Self {
        Self {
            params,
            headers: BTreeMap::new(),
            tx_proofs: HashMap::new(),
            utxos: HashMap::new(),
            by_script: HashMap::new(),
            history_by_script: HashMap::new(),
            spends: HashMap::new(),
            undo: VecDeque::new(),
        }
    }

    /// Current tip height and header, if any block has been indexed.
    pub fn tip(&self) -> Option<(u32, &BlockHeader)> {
        self.headers.last_key_value().map(|(h, hdr)| (*h, hdr))
    }

    pub fn header(&self, height: u32) -> Option<&BlockHeader> {
        self.headers.get(&height)
    }

    /// Applies a validated block at `height`, indexing all outputs, spends, and merkle branches.
    pub fn apply_block(&mut self, height: u32, block: &Block) -> Result<(), IndexError> {
        self.apply_block_with_delta(height, block).map(|_| ())
    }

    /// Applies a validated block and returns its incremental [`crate::index_store::BlockDelta`]
    /// so `IndexStore` can commit a batch of blocks atomically to `redb`.
    pub fn apply_block_with_delta(
        &mut self,
        height: u32,
        block: &Block,
    ) -> Result<crate::index_store::BlockDelta, IndexError> {
        if let Some((tip_h, tip_hdr)) = self.tip() {
            let expected = tip_h.saturating_add(1);
            if height != expected {
                return Err(IndexError::UnexpectedHeight { expected, got: height });
            }
            if block.header.prev != tip_hdr.hash() {
                return Err(IndexError::DisconnectedBlock);
            }
        }

        let txids: Vec<Txid> = block.txs.iter().map(|t| t.txid(self.params)).collect();
        let raw_ids: Vec<Hash32> = txids.iter().map(|t| t.0).collect();
        match merkle_root(&raw_ids) {
            Some(root) if root == block.header.merkle_root => {}
            _ => return Err(IndexError::InvalidMerkleTree),
        }

        // Precompute all proofs before mutating index state.
        let mut proofs = Vec::with_capacity(block.txs.len());
        for (i, tx) in block.txs.iter().enumerate() {
            let branch = merkle_branch(&raw_ids, i).ok_or(IndexError::InvalidMerkleTree)?;
            proofs.push(TxProof {
                tx_raw: tx.serialize(self.params),
                height,
                tx_index: u32::try_from(i).map_err(|_| IndexError::InvalidMerkleTree)?,
                merkle_branch: branch,
            });
        }

        let mut created_outpoints = Vec::new();
        let mut spent_outpoints = Vec::new();
        let mut history_scripts = Vec::new();
        let mut delta = crate::index_store::BlockDelta {
            height,
            header: Some(block.header.clone()),
            ..Default::default()
        };
        let block_time = block.header.time;

        for (i, tx) in block.txs.iter().enumerate() {
            let txid = txids[i];
            let coinbase = i == 0;
            let mut tx_deltas: HashMap<Vec<u8>, i128> = HashMap::new();

            // Record spends first (a later tx in the same block may spend an earlier tx's output).
            if !coinbase {
                for input in &tx.inputs {
                    self.spends.insert(input.prev, txid);
                    if let Some(prev_utxo) = self.utxos.remove(&input.prev) {
                        if let Some(set) = self.by_script.get_mut(&prev_utxo.script_pubkey) {
                            set.remove(&input.prev);
                            if set.is_empty() {
                                self.by_script.remove(&prev_utxo.script_pubkey);
                            }
                        }
                        *tx_deltas.entry(prev_utxo.script_pubkey.clone()).or_insert(0) -= prev_utxo.value.0 as i128;
                        delta.spent_outpoints.push(input.prev);
                        spent_outpoints.push(SpentUndo {
                            outpoint: input.prev,
                            script_pubkey: prev_utxo.script_pubkey,
                            value: prev_utxo.value,
                            created_height: prev_utxo.height,
                            coinbase: prev_utxo.coinbase,
                        });
                    }
                }
            }

            // Record outputs.
            for (vout, out) in tx.outputs.iter().enumerate() {
                let Ok(vout_u32) = u32::try_from(vout) else { continue };
                let outpoint = OutPoint { txid, vout: vout_u32 };
                let script = out.script_pubkey.as_bytes().to_vec();
                *tx_deltas.entry(script.clone()).or_insert(0) += out.value.0 as i128;
                delta.created_utxos.push(crate::index_store::StoredUtxo {
                    outpoint,
                    value: out.value,
                    height,
                    coinbase,
                    script_pubkey: script.clone(),
                });
                self.by_script.entry(script.clone()).or_default().insert(outpoint);
                self.utxos.insert(
                    outpoint,
                    UtxoEntry { value: out.value, script_pubkey: script, height, coinbase },
                );
                created_outpoints.push(outpoint);
            }

            for (script, delta_units) in tx_deltas {
                let entries = self.history_by_script.entry(script.clone()).or_default();
                entries.push(ScriptTxEntry {
                    txid,
                    height,
                    delta_units,
                    timestamp: block_time,
                });
                if entries.len() > MAX_HISTORY_PER_SCRIPT {
                    let excess = entries.len() - MAX_HISTORY_PER_SCRIPT;
                    entries.drain(0..excess);
                }
                delta.history_entries.push(crate::index_store::StoredHistory {
                    script_pubkey: script.clone(),
                    txid,
                    height,
                    delta_units,
                    timestamp: block_time,
                });
                history_scripts.push(script);
            }

            self.tx_proofs.insert(txid, proofs[i].clone());
            delta.proofs.push((txid, proofs[i].clone()));
        }

        self.headers.insert(height, block.header.clone());
        self.undo.push_back(BlockUndo {
            height,
            header_hash: block.header.hash(),
            txids,
            created_outpoints,
            spent_outpoints,
            history_scripts,
        });
        Ok(delta)
    }

    /// Loads a persisted `CoinSnapshot` from `index.redb` on startup.
    pub fn load_snapshot(&mut self, snap: crate::index_store::CoinSnapshot) {
        if let Some((h, hdr)) = snap.tip {
            self.headers.insert(h, hdr);
        }
        for u in snap.utxos {
            self.by_script
                .entry(u.script_pubkey.clone())
                .or_default()
                .insert(u.outpoint);
            self.utxos.insert(
                u.outpoint,
                UtxoEntry {
                    value: u.value,
                    script_pubkey: u.script_pubkey,
                    height: u.height,
                    coinbase: u.coinbase,
                },
            );
        }
        for h in snap.history {
            let entries = self.history_by_script.entry(h.script_pubkey).or_default();
            entries.push(ScriptTxEntry {
                txid: h.txid,
                height: h.height,
                delta_units: h.delta_units,
                timestamp: h.timestamp,
            });
            if entries.len() > MAX_HISTORY_PER_SCRIPT {
                let excess = entries.len() - MAX_HISTORY_PER_SCRIPT;
                entries.drain(0..excess);
            }
        }
    }

    /// Exports the current index state for `IndexStore::replace_coin` (used after rare reorgs).
    pub fn export_snapshot(&self) -> crate::index_store::CoinSnapshot {
        let tip = self.tip().map(|(h, hdr)| (h, hdr.clone()));
        let utxos = self
            .utxos
            .iter()
            .map(|(op, e)| crate::index_store::StoredUtxo {
                outpoint: *op,
                value: e.value,
                height: e.height,
                coinbase: e.coinbase,
                script_pubkey: e.script_pubkey.clone(),
            })
            .collect();
        let mut history = Vec::new();
        for (spk, entries) in &self.history_by_script {
            for e in entries {
                history.push(crate::index_store::StoredHistory {
                    script_pubkey: spk.clone(),
                    txid: e.txid,
                    height: e.height,
                    delta_units: e.delta_units,
                    timestamp: e.timestamp,
                });
            }
        }
        crate::index_store::CoinSnapshot { tip, utxos, history }
    }

    /// Returns the proof for `txid`, if still inside the recent proof window.
    pub fn tx_proof(&self, txid: &Txid) -> Option<&TxProof> {
        self.tx_proofs.get(txid)
    }

    /// Loads only the persisted tip header (leaving UTXOs/history on disk in `index.redb`).
    pub fn load_tip(&mut self, height: u32, header: BlockHeader) {
        self.headers.insert(height, header);
    }

    /// Drops undo history, old raw `tx_proofs`, spent records, AND (when `drop_old_utxos` is true
    /// because `redb` serves queries from disk) old in-memory UTXOs/history so RAM stays tiny.
    ///
    /// Returns the number of pruned blocks.
    pub fn prune_with_mode(&mut self, max_reorg_blocks: usize, drop_old_utxos: bool) -> usize {
        if self.undo.len() <= max_reorg_blocks {
            return 0;
        }
        let mut pruned = 0usize;
        while self.undo.len() > max_reorg_blocks {
            let Some(oldest) = self.undo.pop_front() else { break };
            for spent in oldest.spent_outpoints {
                self.spends.remove(&spent.outpoint);
            }
            for txid in oldest.txids {
                self.tx_proofs.remove(&txid);
            }
            if drop_old_utxos {
                for op in oldest.created_outpoints {
                    if let Some(entry) = self.utxos.remove(&op)
                        && let Some(set) = self.by_script.get_mut(&entry.script_pubkey)
                    {
                        set.remove(&op);
                        if set.is_empty() {
                            self.by_script.remove(&entry.script_pubkey);
                        }
                    }
                }
                for script in oldest.history_scripts {
                    self.history_by_script.remove(&script);
                }
            }
            pruned += 1;
        }
        if pruned > 0 {
            self.tx_proofs.shrink_to_fit();
            self.spends.shrink_to_fit();
            self.undo.shrink_to_fit();
            if drop_old_utxos {
                self.utxos.shrink_to_fit();
                self.by_script.shrink_to_fit();
                self.history_by_script.shrink_to_fit();
            }
        }
        pruned
    }

    /// Drops undo history, old raw `tx_proofs`, and spent-outpoint records older than
    /// `max_reorg_blocks` so long-running mainnet sync stays strictly bounded in RAM.
    /// Older unspent outputs remain indexed so wallet balances stay accurate.
    ///
    /// Returns the number of pruned blocks.
    pub fn prune(&mut self, max_reorg_blocks: usize) -> usize {
        self.prune_with_mode(max_reorg_blocks, false)
    }

    /// Number of blocks currently retained with full reorg undo data.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Rewinds the index cleanly back to `fork_height`, removing blocks above it and restoring
    /// any UTXOs those blocks had spent.
    pub fn reorg_to(&mut self, fork_height: u32) -> Result<Vec<Hash32>, IndexError> {
        let Some((tip_h, _)) = self.tip() else {
            return Ok(Vec::new());
        };
        if fork_height > tip_h {
            return Err(IndexError::InvalidReorgHeight { fork_height, tip: tip_h });
        }
        let mut removed_hashes = Vec::new();
        while let Some(top) = self.undo.back() {
            if top.height <= fork_height {
                break;
            }
            let block_undo = self.undo.pop_back().expect("checked non-empty above");
            removed_hashes.push(block_undo.header_hash);
            self.headers.remove(&block_undo.height);

            // Reverse outputs created in this block.
            for outpoint in block_undo.created_outpoints.into_iter().rev() {
                if let Some(entry) = self.utxos.remove(&outpoint)
                    && let Some(set) = self.by_script.get_mut(&entry.script_pubkey)
                {
                    set.remove(&outpoint);
                    if set.is_empty() {
                        self.by_script.remove(&entry.script_pubkey);
                    }
                }
            }

            // Restore outputs spent in this block.
            for spent in block_undo.spent_outpoints.into_iter().rev() {
                self.spends.remove(&spent.outpoint);
                self.by_script.entry(spent.script_pubkey.clone()).or_default().insert(spent.outpoint);
                self.utxos.insert(
                    spent.outpoint,
                    UtxoEntry {
                        value: spent.value,
                        script_pubkey: spent.script_pubkey,
                        height: spent.created_height,
                        coinbase: spent.coinbase,
                    },
                );
            }

            // Drop history entries recorded for this block.
            for script in block_undo.history_scripts.into_iter().rev() {
                if let Some(entries) = self.history_by_script.get_mut(&script) {
                    entries.pop();
                    if entries.is_empty() {
                        self.history_by_script.remove(&script);
                    }
                }
            }

            // Drop tx proofs and any remaining spend entries from this block's txs.
            let txid_set: HashSet<Txid> = block_undo.txids.into_iter().collect();
            for txid in &txid_set {
                self.tx_proofs.remove(txid);
            }
            self.spends.retain(|_, spender| !txid_set.contains(spender));
        }
        Ok(removed_hashes)
    }

    /// Returns all confirmed UTXOs matching any script in `scripts`, each with its inclusion proof.
    pub fn utxos_with_proofs(&self, scripts: &[&[u8]]) -> Vec<IndexedUtxo> {
        let Some((tip_h, _)) = self.tip() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for script in scripts {
            let Some(outpoints) = self.by_script.get(*script) else { continue };
            for outpoint in outpoints {
                let Some(entry) = self.utxos.get(outpoint) else {
                    continue;
                };
                out.push(IndexedUtxo {
                    outpoint: *outpoint,
                    value: entry.value,
                    script_pubkey: entry.script_pubkey.clone(),
                    height: entry.height,
                    confirmations: tip_h.saturating_sub(entry.height).saturating_add(1),
                    coinbase: entry.coinbase,
                    proof: self.tx_proofs.get(&outpoint.txid).cloned(),
                });
            }
        }
        out
    }

    /// Returns the spending transaction proof for `outpoint`, if spent in an indexed block.
    pub fn spend_of_with_proof(&self, outpoint: &OutPoint) -> Option<TxProof> {
        let spender = self.spends.get(outpoint)?;
        self.tx_proofs.get(spender).cloned()
    }

    /// Returns confirmed transaction history touching any script in `scripts`, newest first.
    /// When a transaction touches multiple queried scripts (e.g. change back to the same wallet),
    /// their deltas are summed into one net entry per `txid`.
    pub fn history(&self, scripts: &[&[u8]], limit: usize) -> Vec<HistoryRecord> {
        let Some((tip_h, _)) = self.tip() else {
            return Vec::new();
        };
        let mut by_tx: HashMap<Txid, (u32, i128, u32)> = HashMap::new();
        for script in scripts {
            let Some(entries) = self.history_by_script.get(*script) else { continue };
            for e in entries {
                let agg = by_tx.entry(e.txid).or_insert((e.height, 0, e.timestamp));
                agg.1 += e.delta_units;
            }
        }
        let mut out: Vec<HistoryRecord> = by_tx
            .into_iter()
            .map(|(txid, (height, delta_units, timestamp))| HistoryRecord {
                txid,
                height,
                confirmations: tip_h.saturating_sub(height).saturating_add(1),
                delta_units,
                timestamp,
            })
            .collect();
        out.sort_by(|a, b| b.height.cmp(&a.height).then_with(|| b.txid.0.cmp(&a.txid.0)));
        out.truncate(limit);
        out
    }

    /// Returns `true` if `outpoint` is currently tracked as unspent in the index.
    pub fn is_unspent(&self, outpoint: &OutPoint) -> bool {
        self.utxos.contains_key(outpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::ScriptBuf;
    use dex_chain::{TxIn, TxOut, params};
    use dex_types::{CoinId, Network};

    fn test_params() -> &'static ChainParams {
        params::params(CoinId::Ltc, Network::Regtest).expect("ltc regtest params exist")
    }

    fn make_block(params: &ChainParams, prev: Hash32, txs: Vec<Tx>) -> Block {
        let ids: Vec<Hash32> = txs.iter().map(|t| t.txid(params).0).collect();
        let root = merkle_root(&ids).expect("valid merkle root");
        Block {
            header: BlockHeader {
                version: 1,
                prev,
                merkle_root: root,
                time: 1_700_000_000,
                bits: 0x207fffff,
                nonce: 0,
                accumulator: None,
            },
            txs,
            trailer: Vec::new(),
        }
    }

    fn coinbase(script: ScriptBuf, value: u64, nonce_tag: u8) -> Tx {
        Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn {
                prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX },
                script_sig: ScriptBuf::from_bytes(vec![nonce_tag, 0x01, 0x02]),
                sequence: u32::MAX,
                witness: Vec::new(),
            }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: script }],
            lock_time: 0,
        }
    }

    fn spend(prev: OutPoint, script: ScriptBuf, value: u64) -> Tx {
        Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev, script_sig: ScriptBuf::new(), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: script }],
            lock_time: 0,
        }
    }

    #[test]
    fn indexes_utxos_and_verifies_merkle_proofs() {
        let params = test_params();
        let mut idx = ScriptIndex::new(params);
        let script_a = ScriptBuf::from_bytes(vec![0x51, 0x01, 0xaa]);
        let script_b = ScriptBuf::from_bytes(vec![0x51, 0x01, 0xbb]);

        let cb1 = coinbase(script_a.clone(), 50_000, 1);
        let tx1 = spend(OutPoint { txid: cb1.txid(params), vout: 0 }, script_b.clone(), 49_000);
        let blk1 = make_block(params, [0; 32], vec![cb1.clone(), tx1.clone()]);
        idx.apply_block(1, &blk1).expect("apply block 1");

        // script_a was spent inside block 1, so only script_b is unspent.
        assert!(idx.utxos_with_proofs(&[script_a.as_bytes()]).is_empty());
        let utxos = idx.utxos_with_proofs(&[script_b.as_bytes()]);
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].value, Amount(49_000));
        assert_eq!(utxos[0].confirmations, 1);
        let proof = utxos[0].proof.as_ref().expect("recent proof present");
        assert!(proof.verify(params, idx.header(1).unwrap()).is_some());

        // spend_of_with_proof returns tx1 and verifies against block 1's header.
        let spend_proof = idx
            .spend_of_with_proof(&OutPoint { txid: cb1.txid(params), vout: 0 })
            .expect("spend proof present");
        let parsed = spend_proof.verify(params, idx.header(1).unwrap()).expect("proof valid");
        assert_eq!(parsed.txid(params), tx1.txid(params));

        // Tampering with merkle branch must fail verification.
        let mut bad = proof.clone();
        bad.merkle_branch[0][0] ^= 0xff;
        assert!(bad.verify(params, idx.header(1).unwrap()).is_none());
    }

    #[test]
    fn reorg_restores_spent_utxos_and_removes_orphaned_txs() {
        let params = test_params();
        let mut idx = ScriptIndex::new(params);
        let script_a = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0a]);
        let script_b = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0b]);

        let cb1 = coinbase(script_a.clone(), 100_000, 1);
        let cb1_out = OutPoint { txid: cb1.txid(params), vout: 0 };
        let blk1 = make_block(params, [0; 32], vec![cb1]);
        idx.apply_block(1, &blk1).expect("apply block 1");

        let cb2 = coinbase(script_b.clone(), 100_000, 2);
        let tx2 = spend(cb1_out, script_b.clone(), 99_000);
        let blk2 = make_block(params, blk1.header.hash(), vec![cb2, tx2]);
        idx.apply_block(2, &blk2).expect("apply block 2");

        assert!(idx.utxos_with_proofs(&[script_a.as_bytes()]).is_empty());
        assert!(idx.spend_of_with_proof(&cb1_out).is_some());

        // Reorg back to block 1: cb1_out must reappear and blk2's spends must vanish.
        let removed = idx.reorg_to(1).expect("reorg to 1");
        assert_eq!(removed, vec![blk2.header.hash()]);
        let restored = idx.utxos_with_proofs(&[script_a.as_bytes()]);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].outpoint, cb1_out);
        assert!(idx.utxos_with_proofs(&[script_b.as_bytes()]).is_empty());
        assert!(idx.spend_of_with_proof(&cb1_out).is_none());
    }

    #[test]
    fn history_tracks_deltas_and_unwinds_on_reorg() {
        let params = test_params();
        let mut idx = ScriptIndex::new(params);
        let script_a = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0a]);
        let script_b = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0b]);

        let cb1 = coinbase(script_a.clone(), 100_000, 1);
        let cb1_out = OutPoint { txid: cb1.txid(params), vout: 0 };
        let blk1 = make_block(params, [0; 32], vec![cb1.clone()]);
        idx.apply_block(1, &blk1).expect("apply block 1");

        let cb2 = coinbase(script_b.clone(), 100_000, 2);
        let tx2 = spend(cb1_out, script_b.clone(), 99_000);
        let blk2 = make_block(params, blk1.header.hash(), vec![cb2, tx2.clone()]);
        idx.apply_block(2, &blk2).expect("apply block 2");

        let hist_a = idx.history(&[script_a.as_bytes()], 10);
        assert_eq!(hist_a.len(), 2);
        assert_eq!(hist_a[0].txid, tx2.txid(params));
        assert_eq!(hist_a[0].delta_units, -100_000);
        assert_eq!(hist_a[0].confirmations, 1);
        assert_eq!(hist_a[1].txid, cb1.txid(params));
        assert_eq!(hist_a[1].delta_units, 100_000);
        assert_eq!(hist_a[1].confirmations, 2);

        // Reorg back to block 1: tx2 vanishes from script_a's history.
        idx.reorg_to(1).expect("reorg to 1");
        let after = idx.history(&[script_a.as_bytes()], 10);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].txid, cb1.txid(params));
        assert_eq!(after[0].confirmations, 1);
    }

    #[test]
    fn prune_bounds_undo_and_drops_spent_proofs() {
        let params = test_params();
        let mut idx = ScriptIndex::new(params);
        let script_a = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0a]);
        let script_b = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0b]);

        let cb1 = coinbase(script_a.clone(), 100_000, 1);
        let cb1_out = OutPoint { txid: cb1.txid(params), vout: 0 };
        let blk1 = make_block(params, [0; 32], vec![cb1]);
        idx.apply_block(1, &blk1).expect("apply block 1");

        let cb2 = coinbase(script_b.clone(), 100_000, 2);
        let tx2 = spend(cb1_out, script_b.clone(), 99_000);
        let blk2 = make_block(params, blk1.header.hash(), vec![cb2, tx2]);
        idx.apply_block(2, &blk2).expect("apply block 2");

        let cb3 = coinbase(script_b.clone(), 100_000, 3);
        let blk3 = make_block(params, blk2.header.hash(), vec![cb3]);
        idx.apply_block(3, &blk3).expect("apply block 3");

        assert_eq!(idx.undo_len(), 3);
        let pruned = idx.prune(2);
        assert_eq!(pruned, 1);
        assert_eq!(idx.undo_len(), 2);
        // Unspent outputs from recent blocks stay intact.
        assert_eq!(idx.utxos_with_proofs(&[script_b.as_bytes()]).len(), 3);
    }
}
