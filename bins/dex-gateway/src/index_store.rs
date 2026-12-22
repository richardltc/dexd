//! Crash-safe `redb` persistence for `ScriptIndex`.
//!
//! Stores per-coin tips, unspent outputs, and bounded transaction history in `<datadir>/index.redb`
//! using compact binary encodings so gateway restarts resume from the exact last committed block
//! in milliseconds instead of re-syncing from an older checkpoint.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use dex_chain::OutPoint;
use crate::index::TxProof;
use dex_chain::params::Hash32;
use dex_chain::tx::Txid;
use dex_spv::header::BlockHeader;
use dex_types::{Amount, CoinId};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use thiserror::Error;

const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("index_meta");
const UTXOS_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_utxos");
const SCRIPT_UTXOS_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_script_utxos");
const HISTORY_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_history");
const WATCHED_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_watched");
/// Coin tag and txid to the transaction and its Merkle branch, for transactions with unspent outputs.
/// Phones check every coin against this, long after the block has left memory.
const PROOFS_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_proofs");

/// Coin tag and height to what that block changed, so a replaced block can be taken back out.
const UNDO_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("index_undo");

/// How many blocks can be taken back out. A replaced chain is a few blocks long at most.
pub const UNDO_DEPTH: u32 = 1000;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("index storage error: {0}")]
    Storage(String),
}

/// Compact UTXO row persisted to `redb`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredUtxo {
    pub outpoint: OutPoint,
    pub value: Amount,
    pub height: u32,
    pub coinbase: bool,
    pub script_pubkey: Vec<u8>,
}

/// Compact history row persisted to `redb`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredHistory {
    pub script_pubkey: Vec<u8>,
    pub txid: Txid,
    pub height: u32,
    pub delta_units: i128,
    pub timestamp: u32,
}

/// Incremental changes produced by applying one block, flushed in a single `redb` transaction.
#[derive(Clone, Debug, Default)]
pub struct BlockDelta {
    pub height: u32,
    pub header: Option<BlockHeader>,
    pub created_utxos: Vec<StoredUtxo>,
    /// Each output spent, with the transaction that spent it.
    pub spent_outpoints: Vec<(OutPoint, Txid)>,
    pub history_entries: Vec<StoredHistory>,
    pub proofs: Vec<(Txid, TxProof)>,
}

/// Snapshot loaded from `index.redb` on gateway startup for one coin.
#[derive(Clone, Debug, Default)]
pub struct CoinSnapshot {
    pub tip: Option<(u32, BlockHeader)>,
    pub utxos: Vec<StoredUtxo>,
    pub history: Vec<StoredHistory>,
}

fn coin_tag(coin: CoinId) -> u8 {
    match coin {
        CoinId::Btc => 1,
        CoinId::Ltc => 2,
        CoinId::Rdd => 3,
        CoinId::Divi => 4,
        CoinId::Pec => 5,
    }
}

fn proof_key(coin: CoinId, txid: &Txid) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[0] = coin_tag(coin);
    k[1..].copy_from_slice(&txid.0);
    k
}

/// height, tx_index, branch length, branch, transaction.
fn encode_proof(p: &TxProof) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + 32 * p.merkle_branch.len() + p.tx_raw.len());
    v.extend_from_slice(&p.height.to_le_bytes());
    v.extend_from_slice(&p.tx_index.to_le_bytes());
    v.extend_from_slice(&(p.merkle_branch.len() as u32).to_le_bytes());
    for h in &p.merkle_branch {
        v.extend_from_slice(h);
    }
    v.extend_from_slice(&p.tx_raw);
    v
}

fn decode_proof(v: &[u8]) -> Option<TxProof> {
    let word = |i: usize| v.get(i..i + 4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let (height, tx_index, n) = (word(0)?, word(4)?, word(8)? as usize);
    let end = 12usize.checked_add(n.checked_mul(32)?)?;
    let merkle_branch = v.get(12..end)?.chunks_exact(32).filter_map(|c| c.try_into().ok()).collect();
    Some(TxProof { tx_raw: v[end..].to_vec(), height, tx_index, merkle_branch })
}

fn utxo_key(coin: CoinId, outpoint: &OutPoint) -> [u8; 37] {
    let mut k = [0u8; 37];
    k[0] = coin_tag(coin);
    k[1..33].copy_from_slice(&outpoint.txid.0);
    k[33..37].copy_from_slice(&outpoint.vout.to_be_bytes());
    k
}

fn encode_utxo(u: &StoredUtxo) -> Vec<u8> {
    let mut v = Vec::with_capacity(13 + u.script_pubkey.len());
    v.extend_from_slice(&u.value.0.to_le_bytes());
    v.extend_from_slice(&u.height.to_le_bytes());
    v.push(u8::from(u.coinbase));
    v.extend_from_slice(&u.script_pubkey);
    v
}

fn decode_utxo(key: &[u8], val: &[u8]) -> Option<StoredUtxo> {
    if key.len() != 37 || val.len() < 13 {
        return None;
    }
    let txid: [u8; 32] = key[1..33].try_into().ok()?;
    let vout = u32::from_be_bytes(key[33..37].try_into().ok()?);
    let value = u64::from_le_bytes(val[0..8].try_into().ok()?);
    let height = u32::from_le_bytes(val[8..12].try_into().ok()?);
    let coinbase = val[12] != 0;
    let script_pubkey = val[13..].to_vec();
    Some(StoredUtxo {
        outpoint: OutPoint { txid: Txid(txid), vout },
        value: Amount(value),
        height,
        coinbase,
        script_pubkey,
    })
}

fn script_utxo_prefix(coin: CoinId, script_pubkey: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(1 + 2 + script_pubkey.len());
    k.push(coin_tag(coin));
    let slen = u16::try_from(script_pubkey.len()).unwrap_or(u16::MAX);
    k.extend_from_slice(&slen.to_be_bytes());
    k.extend_from_slice(&script_pubkey[..slen as usize]);
    k
}

fn script_utxo_key(coin: CoinId, script_pubkey: &[u8], outpoint: &OutPoint) -> Vec<u8> {
    let mut k = script_utxo_prefix(coin, script_pubkey);
    k.extend_from_slice(&outpoint.txid.0);
    k.extend_from_slice(&outpoint.vout.to_be_bytes());
    k
}

fn encode_script_utxo_val(u: &StoredUtxo) -> [u8; 13] {
    let mut v = [0u8; 13];
    v[0..8].copy_from_slice(&u.value.0.to_le_bytes());
    v[8..12].copy_from_slice(&u.height.to_le_bytes());
    v[12] = u8::from(u.coinbase);
    v
}

fn decode_script_utxo(key: &[u8], val: &[u8], prefix_len: usize) -> Option<StoredUtxo> {
    if key.len() != prefix_len + 36 || val.len() != 13 {
        return None;
    }
    let script_pubkey = key[3..prefix_len].to_vec();
    let txid: [u8; 32] = key[prefix_len..prefix_len + 32].try_into().ok()?;
    let vout = u32::from_be_bytes(key[prefix_len + 32..prefix_len + 36].try_into().ok()?);
    let value = u64::from_le_bytes(val[0..8].try_into().ok()?);
    let height = u32::from_le_bytes(val[8..12].try_into().ok()?);
    let coinbase = val[12] != 0;
    Some(StoredUtxo {
        outpoint: OutPoint { txid: Txid(txid), vout },
        value: Amount(value),
        height,
        coinbase,
        script_pubkey,
    })
}

fn history_key(coin: CoinId, h: &StoredHistory) -> Vec<u8> {
    let mut k = Vec::with_capacity(1 + 2 + h.script_pubkey.len() + 4 + 32);
    k.push(coin_tag(coin));
    let slen = u16::try_from(h.script_pubkey.len()).unwrap_or(u16::MAX);
    k.extend_from_slice(&slen.to_be_bytes());
    k.extend_from_slice(&h.script_pubkey[..slen as usize]);
    k.extend_from_slice(&h.height.to_be_bytes());
    k.extend_from_slice(&h.txid.0);
    k
}

fn encode_history(h: &StoredHistory) -> [u8; 20] {
    let mut v = [0u8; 20];
    v[0..16].copy_from_slice(&h.delta_units.to_le_bytes());
    v[16..20].copy_from_slice(&h.timestamp.to_le_bytes());
    v
}

fn decode_history(key: &[u8], val: &[u8]) -> Option<StoredHistory> {
    if key.len() < 3 + 4 + 32 || val.len() != 20 {
        return None;
    }
    let slen = u16::from_be_bytes(key[1..3].try_into().ok()?) as usize;
    if key.len() != 3 + slen + 4 + 32 {
        return None;
    }
    let script_pubkey = key[3..3 + slen].to_vec();
    let height = u32::from_be_bytes(key[3 + slen..3 + slen + 4].try_into().ok()?);
    let txid: [u8; 32] = key[3 + slen + 4..3 + slen + 36].try_into().ok()?;
    let delta_units = i128::from_le_bytes(val[0..16].try_into().ok()?);
    let timestamp = u32::from_le_bytes(val[16..20].try_into().ok()?);
    Some(StoredHistory {
        script_pubkey,
        txid: Txid(txid),
        height,
        delta_units,
        timestamp,
    })
}

fn encode_meta(height: u32, header: &BlockHeader) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + 80 + 32);
    v.extend_from_slice(&height.to_le_bytes());
    v.extend_from_slice(&header.version.to_le_bytes());
    v.extend_from_slice(&header.prev);
    v.extend_from_slice(&header.merkle_root);
    v.extend_from_slice(&header.time.to_le_bytes());
    v.extend_from_slice(&header.bits.to_le_bytes());
    v.extend_from_slice(&header.nonce.to_le_bytes());
    v.extend_from_slice(&header.accumulator.unwrap_or([0u8; 32]));
    v.push(u8::from(header.accumulator.is_some()));
    v
}

fn decode_meta(val: &[u8]) -> Option<(u32, BlockHeader)> {
    if val.len() != 117 {
        return None;
    }
    let height = u32::from_le_bytes(val[0..4].try_into().ok()?);
    let version = i32::from_le_bytes(val[4..8].try_into().ok()?);
    let prev: Hash32 = val[8..40].try_into().ok()?;
    let merkle_root: Hash32 = val[40..72].try_into().ok()?;
    let time = u32::from_le_bytes(val[72..76].try_into().ok()?);
    let bits = u32::from_le_bytes(val[76..80].try_into().ok()?);
    let nonce = u32::from_le_bytes(val[80..84].try_into().ok()?);
    let acc: Hash32 = val[84..116].try_into().ok()?;
    let has_acc = val[116] != 0;
    Some((
        height,
        BlockHeader {
            version,
            prev,
            merkle_root,
            time,
            bits,
            nonce,
            accumulator: has_acc.then_some(acc),
        },
    ))
}

fn undo_key(coin: CoinId, height: u32) -> [u8; 5] {
    let mut k = [0u8; 5];
    k[0] = coin_tag(coin);
    k[1..].copy_from_slice(&height.to_be_bytes());
    k
}

/// What one block changed.
#[derive(Default)]
struct Undo {
    /// The meta row (height and header) before the block; empty if there was none.
    previous_tip: Vec<u8>,
    created: Vec<Vec<u8>>,
    /// Outputs the block spent: key and row.
    spent: Vec<(Vec<u8>, Vec<u8>)>,
    history: Vec<Vec<u8>>,
    proofs_added: Vec<Vec<u8>>,
    /// Proofs dropped because their last output was spent: key and row.
    proofs_removed: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Undo {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let put = |out: &mut Vec<u8>, b: &[u8]| {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(&mut out, &self.previous_tip);
        for list in [&self.created, &self.history, &self.proofs_added] {
            out.extend_from_slice(&(list.len() as u32).to_le_bytes());
            list.iter().for_each(|b| put(&mut out, b));
        }
        for list in [&self.spent, &self.proofs_removed] {
            out.extend_from_slice(&(list.len() as u32).to_le_bytes());
            for (k, v) in list {
                put(&mut out, k);
                put(&mut out, v);
            }
        }
        out
    }

    fn decode(mut v: &[u8]) -> Option<Undo> {
        fn count(v: &mut &[u8]) -> Option<usize> {
            let (n, rest) = v.split_first_chunk::<4>()?;
            *v = rest;
            Some(u32::from_le_bytes(*n) as usize)
        }
        fn bytes(v: &mut &[u8]) -> Option<Vec<u8>> {
            let n = count(v)?;
            let (b, rest) = v.split_at_checked(n)?;
            *v = rest;
            Some(b.to_vec())
        }
        let v = &mut v;
        let previous_tip = bytes(v)?;
        let list = |v: &mut &[u8]| (0..count(v)?).map(|_| bytes(v)).collect::<Option<Vec<_>>>();
        let pairs = |v: &mut &[u8]| (0..count(v)?).map(|_| Some((bytes(v)?, bytes(v)?))).collect::<Option<Vec<_>>>();
        Some(Undo { previous_tip, created: list(v)?, history: list(v)?, proofs_added: list(v)?, spent: pairs(v)?, proofs_removed: pairs(v)? })
    }
}

fn storage(e: impl std::fmt::Display) -> StoreError {
    StoreError::Storage(e.to_string())
}

/// Persistent `redb`-backed store for all coins' script indexes.
pub struct IndexStore {
    db: Database,
}

impl IndexStore {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let db = Database::builder()
            .set_cache_size(32 * 1024 * 1024) // 32 MiB cap (redb defaults to 1 GiB)
            .create(path)
            .map_err(|e| StoreError::Storage(e.to_string()))?;
        let txn = db.begin_write().map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(META_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(UTXOS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(SCRIPT_UTXOS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(HISTORY_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(WATCHED_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(PROOFS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let _ = txn.open_table(UNDO_TABLE).map_err(storage)?;
        txn.commit().map_err(|e| StoreError::Storage(e.to_string()))?;
        Ok(Self { db })
    }

    /// Persists watched script pubkeys for `coin` (used by `--watch-only` mode).
    pub fn add_watched_scripts(&self, coin: CoinId, scripts: &[&[u8]]) -> Result<(), StoreError> {
        if scripts.is_empty() {
            return Ok(());
        }
        let tag = coin_tag(coin);
        let txn = self.db.begin_write().map_err(|e| StoreError::Storage(e.to_string()))?;
        {
            let mut watched = txn
                .open_table(WATCHED_TABLE)
                .map_err(|e| StoreError::Storage(e.to_string()))?;
            for script in scripts {
                let mut key = Vec::with_capacity(1 + script.len());
                key.push(tag);
                key.extend_from_slice(script);
                watched
                    .insert(key.as_slice(), &[][..])
                    .map_err(|e| StoreError::Storage(e.to_string()))?;
            }
        }
        txn.commit().map_err(|e| StoreError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Loads all persisted watched script pubkeys grouped by coin.
    pub fn load_watched_scripts(&self, coins: &[CoinId]) -> Result<HashMap<CoinId, HashSet<Vec<u8>>>, StoreError> {
        let mut tag_to_coin = HashMap::new();
        let mut out = HashMap::new();
        for &coin in coins {
            tag_to_coin.insert(coin_tag(coin), coin);
            out.insert(coin, HashSet::new());
        }
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let watched = txn
            .open_table(WATCHED_TABLE)
            .map_err(|e| StoreError::Storage(e.to_string()))?;
        for row in watched.iter().map_err(|e| StoreError::Storage(e.to_string()))? {
            let (k, _) = row.map_err(|e| StoreError::Storage(e.to_string()))?;
            let kb = k.value();
            if let Some(&coin) = kb.first().and_then(|t| tag_to_coin.get(t))
                && let Some(set) = out.get_mut(&coin)
            {
                set.insert(kb[1..].to_vec());
            }
        }
        Ok(out)
    }

    /// Loads only the tiny per-coin tip headers (~117 bytes each) — zero UTXO/history RAM bloat.
    pub fn load_tips(&self, coins: &[CoinId]) -> Result<HashMap<CoinId, (u32, BlockHeader)>, StoreError> {
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let meta = txn.open_table(META_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let mut out = HashMap::new();
        for &coin in coins {
            if let Some(tip) = meta
                .get(coin.ticker())
                .map_err(|e| StoreError::Storage(e.to_string()))?
                .and_then(|v| decode_meta(v.value()))
            {
                out.insert(coin, tip);
            }
        }
        Ok(out)
    }

    /// Range-queries unspent outputs matching `scripts` directly from `redb` (microseconds, ~0 RAM).
    pub fn utxos_for_scripts(&self, coin: CoinId, scripts: &[&[u8]]) -> Result<Vec<StoredUtxo>, StoreError> {
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let table = txn.open_table(SCRIPT_UTXOS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for script in scripts {
            let prefix = script_utxo_prefix(coin, script);
            let mut upper = prefix.clone();
            if let Some(last) = upper.last_mut() {
                if *last < u8::MAX {
                    *last += 1;
                } else {
                    upper.push(0xFF);
                }
            }
            for row in table
                .range(prefix.as_slice()..upper.as_slice())
                .map_err(|e| StoreError::Storage(e.to_string()))?
            {
                let (k, v) = row.map_err(|e| StoreError::Storage(e.to_string()))?;
                if k.value().starts_with(&prefix)
                    && let Some(u) = decode_script_utxo(k.value(), v.value(), prefix.len())
                {
                    out.push(u);
                }
            }
        }
        Ok(out)
    }

    /// The stored proof for `txid`, while it has an unspent output.
    pub fn tx_proof(&self, coin: CoinId, txid: &Txid) -> Result<Option<TxProof>, StoreError> {
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let table = txn.open_table(PROOFS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let row = table.get(proof_key(coin, txid).as_slice()).map_err(|e| StoreError::Storage(e.to_string()))?;
        Ok(row.and_then(|v| decode_proof(v.value())))
    }

    /// Range-queries confirmed history entries matching `scripts` directly from `redb` (~0 RAM).
    pub fn history_for_scripts(
        &self,
        coin: CoinId,
        scripts: &[&[u8]],
        limit: usize,
    ) -> Result<Vec<StoredHistory>, StoreError> {
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let table = txn.open_table(HISTORY_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for script in scripts {
            let prefix = script_utxo_prefix(coin, script);
            let mut upper = prefix.clone();
            if let Some(last) = upper.last_mut() {
                if *last < u8::MAX {
                    *last += 1;
                } else {
                    upper.push(0xFF);
                }
            }
            for row in table
                .range(prefix.as_slice()..upper.as_slice())
                .map_err(|e| StoreError::Storage(e.to_string()))?
            {
                let (k, v) = row.map_err(|e| StoreError::Storage(e.to_string()))?;
                if k.value().starts_with(&prefix)
                    && let Some(h) = decode_history(k.value(), v.value())
                {
                    out.push(h);
                }
            }
        }
        out.sort_by(|a, b| b.height.cmp(&a.height).then_with(|| b.txid.0.cmp(&a.txid.0)));
        out.truncate(limit);
        Ok(out)
    }

    /// Loads the persisted snapshot for every coin in `coins`.
    pub fn load_all(&self, coins: &[CoinId]) -> Result<HashMap<CoinId, CoinSnapshot>, StoreError> {
        let txn = self.db.begin_read().map_err(|e| StoreError::Storage(e.to_string()))?;
        let meta = txn.open_table(META_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let utxos = txn.open_table(UTXOS_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;
        let history = txn.open_table(HISTORY_TABLE).map_err(|e| StoreError::Storage(e.to_string()))?;

        let mut tag_to_coin = HashMap::new();
        let mut out = HashMap::new();
        for &coin in coins {
            tag_to_coin.insert(coin_tag(coin), coin);
            let tip = meta
                .get(coin.ticker())
                .map_err(|e| StoreError::Storage(e.to_string()))?
                .and_then(|v| decode_meta(v.value()));
            out.insert(coin, CoinSnapshot { tip, utxos: Vec::new(), history: Vec::new() });
        }

        for row in utxos.iter().map_err(|e| StoreError::Storage(e.to_string()))? {
            let (k, v) = row.map_err(|e| StoreError::Storage(e.to_string()))?;
            let kb = k.value();
            if let Some(&coin) = kb.first().and_then(|t| tag_to_coin.get(t))
                && let Some(u) = decode_utxo(kb, v.value())
                && let Some(snap) = out.get_mut(&coin)
            {
                snap.utxos.push(u);
            }
        }

        for row in history.iter().map_err(|e| StoreError::Storage(e.to_string()))? {
            let (k, v) = row.map_err(|e| StoreError::Storage(e.to_string()))?;
            let kb = k.value();
            if let Some(&coin) = kb.first().and_then(|t| tag_to_coin.get(t))
                && let Some(h) = decode_history(kb, v.value())
                && let Some(snap) = out.get_mut(&coin)
            {
                snap.history.push(h);
            }
        }

        Ok(out)
    }

    /// Atomically commits a batch of block deltas for `coin` in a single write transaction, with
    /// what is needed to take each block back out.
    pub fn commit_deltas(&self, coin: CoinId, deltas: &[BlockDelta]) -> Result<(), StoreError> {
        if deltas.is_empty() {
            return Ok(());
        }
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut meta = txn.open_table(META_TABLE).map_err(storage)?;
            let mut utxos = txn.open_table(UTXOS_TABLE).map_err(storage)?;
            let mut script_utxos = txn.open_table(SCRIPT_UTXOS_TABLE).map_err(storage)?;
            let mut history = txn.open_table(HISTORY_TABLE).map_err(storage)?;
            let mut proofs = txn.open_table(PROOFS_TABLE).map_err(storage)?;
            let mut undos = txn.open_table(UNDO_TABLE).map_err(storage)?;

            for d in deltas {
                let mut undo = Undo {
                    previous_tip: meta.get(coin.ticker()).map_err(storage)?.map(|v| v.value().to_vec()).unwrap_or_default(),
                    ..Default::default()
                };
                for (txid, proof) in &d.proofs {
                    let k = proof_key(coin, txid);
                    proofs.insert(k.as_slice(), encode_proof(proof).as_slice()).map_err(storage)?;
                    undo.proofs_added.push(k.to_vec());
                }
                // outputs first: a block may spend what it creates
                for u in &d.created_utxos {
                    let k = utxo_key(coin, &u.outpoint);
                    utxos.insert(k.as_slice(), encode_utxo(u).as_slice()).map_err(storage)?;
                    let sk = script_utxo_key(coin, &u.script_pubkey, &u.outpoint);
                    script_utxos.insert(sk.as_slice(), encode_script_utxo_val(u).as_slice()).map_err(storage)?;
                    undo.created.push(k.to_vec());
                }
                for h in &d.history_entries {
                    let k = history_key(coin, h);
                    history.insert(k.as_slice(), encode_history(h).as_slice()).map_err(storage)?;
                    undo.history.push(k);
                }
                let timestamp = d.header.as_ref().map_or(0, |h| h.time);
                for (op, spender) in &d.spent_outpoints {
                    let k = utxo_key(coin, op);
                    let Some(row) = utxos.remove(k.as_slice()).map_err(storage)?.map(|v| v.value().to_vec()) else {
                        continue;
                    };
                    let Some(prev) = decode_utxo(&k, &row) else { continue };
                    let sk = script_utxo_key(coin, &prev.script_pubkey, op);
                    script_utxos.remove(sk.as_slice()).map_err(storage)?;
                    undo.spent.push((k.to_vec(), row));

                    let mut entry = StoredHistory { script_pubkey: prev.script_pubkey, txid: *spender, height: d.height, delta_units: 0, timestamp };
                    let hk = history_key(coin, &entry);
                    let before = history.get(hk.as_slice()).map_err(storage)?.and_then(|v| decode_history(&hk, v.value()));
                    match before {
                        Some(h) => entry.delta_units = h.delta_units,
                        None => undo.history.push(hk.clone()),
                    }
                    entry.delta_units -= i128::from(prev.value.0);
                    history.insert(hk.as_slice(), encode_history(&entry).as_slice()).map_err(storage)?;
                }
                for (op, _) in &d.spent_outpoints {
                    let first = utxo_key(coin, &OutPoint { txid: op.txid, vout: 0 });
                    let last = utxo_key(coin, &OutPoint { txid: op.txid, vout: u32::MAX });
                    let unspent_left = utxos.range(first.as_slice()..=last.as_slice()).map_err(storage)?.next().is_some();
                    if !unspent_left {
                        let k = proof_key(coin, &op.txid);
                        if let Some(row) = proofs.remove(k.as_slice()).map_err(storage)? {
                            undo.proofs_removed.push((k.to_vec(), row.value().to_vec()));
                        }
                    }
                }
                if let Some(ref hdr) = d.header {
                    meta.insert(coin.ticker(), encode_meta(d.height, hdr).as_slice()).map_err(storage)?;
                    undos.insert(undo_key(coin, d.height).as_slice(), undo.encode().as_slice()).map_err(storage)?;
                    if let Some(old) = d.height.checked_sub(UNDO_DEPTH) {
                        undos.remove(undo_key(coin, old).as_slice()).map_err(storage)?;
                    }
                }
            }
        }
        txn.commit().map_err(storage)?;
        Ok(())
    }

    /// Takes the newest block of `coin` back out, in one write transaction. Returns the tip that
    /// leaves (`Some(None)`: nothing indexed any more), or `None` if there is no record to do it
    /// with, in which case nothing changes.
    #[allow(clippy::type_complexity)]
    pub fn undo_tip(&self, coin: CoinId) -> Result<Option<Option<(u32, BlockHeader)>>, StoreError> {
        let txn = self.db.begin_write().map_err(storage)?;
        let previous = {
            let mut meta = txn.open_table(META_TABLE).map_err(storage)?;
            let mut utxos = txn.open_table(UTXOS_TABLE).map_err(storage)?;
            let mut script_utxos = txn.open_table(SCRIPT_UTXOS_TABLE).map_err(storage)?;
            let mut history = txn.open_table(HISTORY_TABLE).map_err(storage)?;
            let mut proofs = txn.open_table(PROOFS_TABLE).map_err(storage)?;
            let mut undos = txn.open_table(UNDO_TABLE).map_err(storage)?;

            let tip = meta.get(coin.ticker()).map_err(storage)?.and_then(|v| decode_meta(v.value()));
            let Some((height, _)) = tip else { return Ok(None) };
            let key = undo_key(coin, height);
            let Some(undo) = undos.remove(key.as_slice()).map_err(storage)?.and_then(|v| Undo::decode(v.value())) else {
                return Ok(None);
            };
            for k in &undo.history {
                history.remove(k.as_slice()).map_err(storage)?;
            }
            // put back what was spent, then remove what was created (which may include some of it)
            for (k, row) in &undo.spent {
                let Some(u) = decode_utxo(k, row) else { continue };
                utxos.insert(k.as_slice(), row.as_slice()).map_err(storage)?;
                let sk = script_utxo_key(coin, &u.script_pubkey, &u.outpoint);
                script_utxos.insert(sk.as_slice(), encode_script_utxo_val(&u).as_slice()).map_err(storage)?;
            }
            for k in &undo.created {
                let Some(row) = utxos.remove(k.as_slice()).map_err(storage)?.map(|v| v.value().to_vec()) else {
                    continue;
                };
                if let Some(u) = decode_utxo(k, &row) {
                    let sk = script_utxo_key(coin, &u.script_pubkey, &u.outpoint);
                    script_utxos.remove(sk.as_slice()).map_err(storage)?;
                }
            }
            for (k, row) in &undo.proofs_removed {
                proofs.insert(k.as_slice(), row.as_slice()).map_err(storage)?;
            }
            for k in &undo.proofs_added {
                proofs.remove(k.as_slice()).map_err(storage)?;
            }
            let previous = decode_meta(&undo.previous_tip);
            match previous {
                Some(_) => meta.insert(coin.ticker(), undo.previous_tip.as_slice()).map_err(storage)?,
                None => meta.remove(coin.ticker()).map_err(storage)?,
            };
            previous
        };
        txn.commit().map_err(storage)?;
        Ok(Some(previous))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_reloads_tip_utxos_and_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.redb");
        let hdr = BlockHeader {
            version: 4,
            prev: [1; 32],
            merkle_root: [2; 32],
            time: 1_700_000_000,
            bits: 0x1d00ffff,
            nonce: 42,
            accumulator: Some([3; 32]),
        };
        let op = OutPoint { txid: Txid([9; 32]), vout: 1 };
        let utxo = StoredUtxo {
            outpoint: op,
            value: Amount(123_456),
            height: 100,
            coinbase: false,
            script_pubkey: vec![0x76, 0xa9, 0x14],
        };
        let hist = StoredHistory {
            script_pubkey: vec![0x76, 0xa9, 0x14],
            txid: Txid([9; 32]),
            height: 100,
            delta_units: 123_456,
            timestamp: 1_700_000_000,
        };

        {
            let store = IndexStore::open(&path).expect("open store");
            store
                .commit_deltas(
                    CoinId::Divi,
                    &[BlockDelta {
                        proofs: Vec::new(),
                        height: 100,
                        header: Some(hdr.clone()),
                        created_utxos: vec![utxo.clone()],
                        spent_outpoints: vec![],
                        history_entries: vec![hist.clone()],
                    }],
                )
                .expect("commit");
        }

        let reopened = IndexStore::open(&path).expect("reopen");
        let loaded = reopened.load_all(&[CoinId::Divi]).expect("load");
        let snap = loaded.get(&CoinId::Divi).unwrap();
        assert_eq!(snap.tip, Some((100, hdr)));
        assert_eq!(snap.utxos, vec![utxo]);
        assert_eq!(snap.history, vec![hist]);
    }

    #[test]
    fn a_proof_is_kept_until_the_last_output_of_its_transaction_is_spent() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexStore::open(&dir.path().join("index.redb")).unwrap();
        let txid = Txid([4; 32]);
        let out = |vout| StoredUtxo { outpoint: OutPoint { txid, vout }, value: Amount(5), height: 9, coinbase: false, script_pubkey: vec![0x51] };
        let proof = TxProof { tx_raw: vec![1, 2, 3], height: 9, tx_index: 1, merkle_branch: vec![[7; 32], [8; 32]] };
        let created = BlockDelta { height: 9, created_utxos: vec![out(0), out(1)], proofs: vec![(txid, proof.clone())], ..Default::default() };
        store.commit_deltas(CoinId::Ltc, &[created]).unwrap();
        assert_eq!(store.tx_proof(CoinId::Ltc, &txid).unwrap().map(|p| (p.tx_raw, p.height, p.tx_index, p.merkle_branch)), Some((proof.tx_raw, 9, 1, proof.merkle_branch)));
        assert!(store.tx_proof(CoinId::Rdd, &txid).unwrap().is_none());

        let spend = |vout| BlockDelta { height: 10, spent_outpoints: vec![(OutPoint { txid, vout }, Txid([9; 32]))], ..Default::default() };
        store.commit_deltas(CoinId::Ltc, &[spend(0)]).unwrap();
        assert!(store.tx_proof(CoinId::Ltc, &txid).unwrap().is_some(), "one output is still unspent");
        store.commit_deltas(CoinId::Ltc, &[spend(1)]).unwrap();
        assert!(store.tx_proof(CoinId::Ltc, &txid).unwrap().is_none());
    }
}
