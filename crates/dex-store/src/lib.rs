//! dexd's embedded database.
//!
//! redb is crash-safe (ACID, copy-on-write): a committed write survives a crash or power cut,
//! which the swap journal relies on. Tables are added here as later milestones need them.

use std::path::Path;

use dex_types::{DexError, ErrorCode};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};

/// Small key/value settings and flags (e.g. whether the wallet backup was confirmed).
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

/// Current state of each swap, keyed by swap id. The value is opaque to the store (the swap engine encodes it).
const SWAPS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("swaps");
/// Append-only history of each swap, keyed by swap id followed by a big-endian sequence number.
const SWAP_JOURNAL: TableDefinition<&[u8], &[u8]> = TableDefinition::new("swap_journal");

/// Other people's swaps this dexd watches for them, keyed by job. The value is opaque to the store.
const WATCH_JOBS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("watch_jobs");

/// Version of the database layout. Bump it, and add a migration, when tables change.
pub const SCHEMA_VERSION: u32 = 1;
const SCHEMA_KEY: &str = "schema_version";

/// A saved swap: its id and its encoded state.
pub type SwapRow = ([u8; 32], Vec<u8>);

pub struct Store {
    db: Database,
}

impl Store {
    /// Opens the database at `path`, creating it if needed.
    pub fn open(path: &Path) -> Result<Self, DexError> {
        let db = Database::create(path)
            .map_err(|e| storage(format!("cannot open database {}: {e}", path.display())))?;
        let store = Self { db };
        match store.get_meta(SCHEMA_KEY)? {
            None => store.set_meta(SCHEMA_KEY, &SCHEMA_VERSION.to_le_bytes())?,
            Some(v) => {
                let found = <[u8; 4]>::try_from(v.as_slice()).map(u32::from_le_bytes).unwrap_or(u32::MAX);
                if found != SCHEMA_VERSION {
                    return Err(storage(format!(
                        "database version {found} is not supported by this dexd (expects {SCHEMA_VERSION})"
                    )));
                }
            }
        }
        Ok(store)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<Vec<u8>>, DexError> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = match txn.open_table(META) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(storage(e)),
        };
        Ok(table.get(key).map_err(storage)?.map(|v| v.value().to_vec()))
    }

    /// Writes and durably commits one setting.
    pub fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), DexError> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut table = txn.open_table(META).map_err(storage)?;
            table.insert(key, value).map_err(storage)?;
        }
        txn.commit().map_err(storage)
    }

    /// Durably saves a swap's new state together with one journal entry, in a single transaction: either both
    /// are on disk or neither is. Returns the journal sequence number used. The caller must call this *before*
    /// performing any action the new state calls for.
    pub fn save_swap(&self, id: &[u8; 32], state: &[u8], journal: &[u8]) -> Result<u64, DexError> {
        let txn = self.db.begin_write().map_err(storage)?;
        let seq;
        {
            let mut journal_table = txn.open_table(SWAP_JOURNAL).map_err(storage)?;
            let next = {
                let upper = journal_key(id, u64::MAX);
                journal_table
                    .range(journal_key(id, 0).as_slice()..=upper.as_slice())
                    .map_err(storage)?
                    .next_back()
                    .transpose()
                    .map_err(storage)?
                    .map_or(0, |(k, _)| seq_of(k.value()) + 1)
            };
            seq = next;
            journal_table.insert(journal_key(id, seq).as_slice(), journal).map_err(storage)?;
            let mut swaps = txn.open_table(SWAPS).map_err(storage)?;
            swaps.insert(id.as_slice(), state).map_err(storage)?;
        }
        txn.commit().map_err(storage)?;
        Ok(seq)
    }

    pub fn load_swap(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, DexError> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = match txn.open_table(SWAPS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(storage(e)),
        };
        Ok(table.get(id.as_slice()).map_err(storage)?.map(|v| v.value().to_vec()))
    }

    /// All saved swaps as `(id, state)`.
    pub fn list_swaps(&self) -> Result<Vec<SwapRow>, DexError> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = match txn.open_table(SWAPS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(storage(e)),
        };
        let mut out = Vec::new();
        for row in table.iter().map_err(storage)? {
            let (k, v) = row.map_err(storage)?;
            if let Ok(id) = <[u8; 32]>::try_from(k.value()) {
                out.push((id, v.value().to_vec()));
            }
        }
        Ok(out)
    }

    /// The journal of one swap, oldest first, as `(sequence, entry)`.
    pub fn swap_journal(&self, id: &[u8; 32]) -> Result<Vec<(u64, Vec<u8>)>, DexError> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = match txn.open_table(SWAP_JOURNAL) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(storage(e)),
        };
        let (lo, hi) = (journal_key(id, 0), journal_key(id, u64::MAX));
        let mut out = Vec::new();
        for row in table.range(lo.as_slice()..=hi.as_slice()).map_err(storage)? {
            let (k, v) = row.map_err(storage)?;
            out.push((seq_of(k.value()), v.value().to_vec()));
        }
        Ok(out)
    }

    /// Durably saves a watch job (new or changed).
    pub fn save_watch_job(&self, key: &[u8; 32], job: &[u8]) -> Result<(), DexError> {
        let txn = self.db.begin_write().map_err(storage)?;
        txn.open_table(WATCH_JOBS).map_err(storage)?.insert(key.as_slice(), job).map_err(storage)?;
        txn.commit().map_err(storage)
    }

    pub fn remove_watch_job(&self, key: &[u8; 32]) -> Result<(), DexError> {
        let txn = self.db.begin_write().map_err(storage)?;
        txn.open_table(WATCH_JOBS).map_err(storage)?.remove(key.as_slice()).map_err(storage)?;
        txn.commit().map_err(storage)
    }

    pub fn list_watch_jobs(&self) -> Result<Vec<SwapRow>, DexError> {
        let txn = self.db.begin_read().map_err(storage)?;
        let table = match txn.open_table(WATCH_JOBS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(e) => return Err(storage(e)),
        };
        let mut out = Vec::new();
        for row in table.iter().map_err(storage)? {
            let (k, v) = row.map_err(storage)?;
            if let Ok(key) = <[u8; 32]>::try_from(k.value()) {
                out.push((key, v.value().to_vec()));
            }
        }
        Ok(out)
    }

    pub fn get_flag(&self, key: &str) -> Result<bool, DexError> {
        Ok(self.get_meta(key)?.is_some_and(|v| v == [1]))
    }

    pub fn set_flag(&self, key: &str, value: bool) -> Result<(), DexError> {
        self.set_meta(key, &[value as u8])
    }
}

fn journal_key(id: &[u8; 32], seq: u64) -> [u8; 40] {
    let mut k = [0u8; 40];
    k[..32].copy_from_slice(id);
    k[32..].copy_from_slice(&seq.to_be_bytes());
    k
}

fn seq_of(key: &[u8]) -> u64 {
    key.get(32..40).and_then(|b| <[u8; 8]>::try_from(b).ok()).map_or(0, u64::from_be_bytes)
}

fn storage(e: impl std::fmt::Display) -> DexError {
    DexError::new(ErrorCode::Storage, format!("database error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dexd.redb");
        {
            let s = Store::open(&path).unwrap();
            assert!(!s.get_flag("x").unwrap());
            s.set_flag("x", true).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert!(s.get_flag("x").unwrap());
        assert_eq!(s.get_meta(SCHEMA_KEY).unwrap().unwrap(), SCHEMA_VERSION.to_le_bytes());
    }

    #[test]
    fn rejects_unknown_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dexd.redb");
        Store::open(&path).unwrap().set_meta(SCHEMA_KEY, &99u32.to_le_bytes()).unwrap();
        assert!(Store::open(&path).is_err());
    }

    #[test]
    fn watch_jobs_persist_until_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dexd.redb");
        {
            let s = Store::open(&path).unwrap();
            assert!(s.list_watch_jobs().unwrap().is_empty());
            s.save_watch_job(&[1; 32], b"one").unwrap();
            s.save_watch_job(&[2; 32], b"two").unwrap();
            s.save_watch_job(&[1; 32], b"changed").unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.list_watch_jobs().unwrap(), vec![([1; 32], b"changed".to_vec()), ([2; 32], b"two".to_vec())]);
        s.remove_watch_job(&[1; 32]).unwrap();
        assert_eq!(s.list_watch_jobs().unwrap().len(), 1);
    }

    #[test]
    fn swaps_and_journal_persist_in_order() {
        let dir = std::env::temp_dir().join(format!("dex-store-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.redb");
        let (a, b) = ([1u8; 32], [2u8; 32]);
        {
            let s = Store::open(&path).unwrap();
            assert_eq!(s.save_swap(&a, b"s0", b"e0").unwrap(), 0);
            assert_eq!(s.save_swap(&a, b"s1", b"e1").unwrap(), 1);
            assert_eq!(s.save_swap(&b, b"t0", b"f0").unwrap(), 0, "each swap has its own sequence");
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.load_swap(&a).unwrap().unwrap(), b"s1");
        assert_eq!(s.load_swap(&[9; 32]).unwrap(), None);
        assert_eq!(s.swap_journal(&a).unwrap(), vec![(0, b"e0".to_vec()), (1, b"e1".to_vec())]);
        assert_eq!(s.swap_journal(&b).unwrap().len(), 1);
        assert_eq!(s.list_swaps().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
