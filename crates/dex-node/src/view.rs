//! What the wallet holds, shown while it is locked: for the phone app, where a glance at the balance should not need the
//! password. Off unless a front end asks for it (`keep_view`); a desktop dexd keeps nothing readable.
//!
//! The scan is saved in the clear, so it holds addresses, balances and history, but no key. It cannot be proved to be what
//! dexd wrote, so it is only ever shown: unlocking drops it and carries on from the copy sealed with the wallet's key
//! (`track_wallet`), and no coin is chosen before that.

use super::*;
use bitcoin::hashes::{Hash, sha256};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Default)]
pub(crate) struct View {
    dir: std::sync::OnceLock<PathBuf>,
    /// The coins whose scan came from here, until the wallet is unlocked.
    shown: std::sync::Mutex<std::collections::HashSet<CoinId>>,
}

impl View {
    pub(crate) fn is_kept(&self) -> bool {
        self.dir.get().is_some()
    }
}

fn encode(scripts: &[ScriptBuf], scan: &[u8]) -> Vec<u8> {
    let mut body = (scripts.len() as u32).to_le_bytes().to_vec();
    for s in scripts {
        body.extend_from_slice(&(s.len() as u32).to_le_bytes());
        body.extend_from_slice(s.as_bytes());
    }
    body.extend_from_slice(scan);
    let mut out = sha256::Hash::hash(&body).to_byte_array().to_vec();
    out.extend_from_slice(&body);
    out
}

/// The wallet's scripts and the scan. `None` if anything is damaged.
fn decode(bytes: &[u8]) -> Option<(Vec<ScriptBuf>, &[u8])> {
    let (sum, body) = bytes.split_at_checked(32)?;
    if sha256::Hash::hash(body).to_byte_array() != sum {
        return None;
    }
    let number = |b: &mut &[u8]| {
        let (n, rest) = b.split_at_checked(4)?;
        *b = rest;
        Some(u32::from_le_bytes(n.try_into().ok()?) as usize)
    };
    let mut rest = body;
    let count = number(&mut rest)?;
    let mut scripts = Vec::new();
    for _ in 0..count {
        let len = number(&mut rest)?;
        let (s, after) = rest.split_at_checked(len)?;
        scripts.push(ScriptBuf::from_bytes(s.to_vec()));
        rest = after;
    }
    Some((scripts, rest))
}

/// All or nothing, readable by the owner only. Losing the newest one in a power cut costs nothing.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    dex_wallet::fsutil::open_owner_only(&tmp)?.write_all(bytes)?;
    std::fs::rename(&tmp, path)
}

impl Node {
    /// Keeps the view in `dir` from now on, and shows the one kept there before. Call once, right after the chains are
    /// started, inside the runtime.
    pub fn keep_view(self: &Arc<Self>, dir: &Path) {
        let _ = self.view.dir.set(dir.to_path_buf());
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            let coin = h.params.coin;
            let Some(path) = self.view_path(coin) else { return };
            if !self.keystore.exists() {
                let _ = std::fs::remove_file(path); // another wallet's
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Some((scripts, scan)) = decode(&bytes) else {
                tracing::info!("{coin}: the balance kept for showing is damaged: it is shown again after the next unlock");
                continue;
            };
            match h.track_from(&scripts, self.scan_floor_for(coin), Some(scan)) {
                Some(Ok(_)) => {
                    self.view.shown.lock().unwrap_or_else(|e| e.into_inner()).insert(coin);
                    self.tracked.store(true, Relaxed);
                }
                _ => h.forget_wallet(),
            }
        }
        self.start_scan_saver();
    }

    fn view_path(&self, coin: CoinId) -> Option<PathBuf> {
        Some(self.view.dir.get()?.join(format!("view-{}-{}.bin", coin.ticker(), self.settings.network.name())))
    }

    /// Can this coin's balance and history be shown now, locked or not?
    pub fn wallet_shown(&self, coin: CoinId) -> bool {
        let shown = self.view.shown.lock().unwrap_or_else(|e| e.into_inner());
        self.tracked.load(Relaxed) && (shown.is_empty() || shown.contains(&coin))
    }

    /// For unlocking: drops what was only shown. The caller watches the wallet's own scripts next.
    pub(crate) fn drop_view(&self) {
        let shown = std::mem::take(&mut *self.view.shown.lock().unwrap_or_else(|e| e.into_inner()));
        for h in shown.into_iter().filter_map(|c| self.handle(c).ok()) {
            h.forget_wallet();
        }
    }

    pub(crate) fn save_view(&self, h: &SyncHandle, scan: &[u8]) {
        let coin = h.params.coin;
        if !self.wallet_shown(coin) {
            return;
        }
        let Some(path) = self.view_path(coin) else { return };
        if let Err(e) = replace(&path, &encode(&h.own_scripts(), scan)) {
            tracing::warn!("{coin}: cannot keep the balance for showing: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_comes_back_whole_or_not_at_all() {
        let scripts = vec![ScriptBuf::from_bytes(vec![1, 2, 3]), ScriptBuf::new()];
        let bytes = encode(&scripts, b"scan");
        assert_eq!(decode(&bytes), Some((scripts, &b"scan"[..])));
        for i in 0..bytes.len() {
            assert!(decode(&bytes[..i]).is_none());
            let mut bad = bytes.clone();
            bad[i] ^= 1;
            assert!(decode(&bad).is_none(), "byte {i}");
        }
    }
}
