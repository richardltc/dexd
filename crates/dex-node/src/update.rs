//! Finding out that a newer dexd exists, and installing it when the person says so. The checking, the signature
//! and the replacing are in `dex-update`; this holds the result, the schedule and the safety rules:
//! - it only looks on mainnet (a test network never phones home) and only when `[update] check` is on;
//! - it never installs while a swap is running;
//! - it never restarts dexd: the new program starts the next time dexd does.

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use dex_types::{DexError, ErrorCode, Network};
use dex_update::{Fetch, Https, Release, UpdateError};
use serde::Serialize;

use crate::Node;

/// First look this long after start (so the start-up work is done first), then this often.
const FIRST_LOOK: Duration = Duration::from_secs(45);
const LOOK_EVERY: Duration = Duration::from_secs(12 * 3600);

#[derive(Default)]
pub(crate) struct State {
    latest: Option<Release>,
    checked_at: Option<u64>,
    error: Option<String>,
    /// The version put in place by `update.install`, waiting for a restart.
    installed: Option<String>,
    /// Whether the person was already told (in the log) about this version.
    told: Option<String>,
}

/// What `update.status` returns.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UpdateStatus {
    /// Whether dexd looks for updates by itself (`[update] check` in dexd.toml; mainnet only).
    pub enabled: bool,
    /// The version running now.
    pub current: String,
    /// The newest release seen at the last look.
    pub latest: Option<String>,
    /// True when `latest` is newer than `current`.
    pub available: bool,
    /// The release page, with its notes.
    pub page: Option<String>,
    /// True when `update.install` can install `latest` here.
    pub can_install: bool,
    /// Unix time of the last look that worked.
    pub checked_at: Option<u64>,
    /// Why the last look failed, if it did.
    pub error: Option<String>,
    /// Set after an install: this version is in place and starts when dexd is restarted.
    pub installed: Option<String>,
    /// Plain English: what the person should do or why they cannot install from here.
    pub note: Option<String>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn agent() -> String {
    format!("dexd-updater/{}", dex_types::VERSION)
}

fn to_dex(e: UpdateError) -> DexError {
    match e {
        UpdateError::Unsupported(m) => DexError::new(ErrorCode::UpdateUnavailable, m),
        UpdateError::Network(m) | UpdateError::Rejected(m) | UpdateError::Io(m) => DexError::new(ErrorCode::UpdateFailed, m),
    }
}

impl Node {
    /// Starts the background look for updates (45 seconds after start, then every 12 hours), if `check` is on and this
    /// is mainnet. Call once, inside the runtime.
    pub fn configure_updates(self: &Arc<Self>, check: bool) {
        if !check || self.settings.network != Network::Mainnet {
            return;
        }
        self.update_on.store(true, SeqCst);
        if let Some(exe) = std::env::current_exe().ok() {
            dex_update::clean_leftovers(&exe);
        }
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(FIRST_LOOK).await;
            loop {
                let Some(n) = node.upgrade() else { break };
                let _ = n.look_for_update(&Https { user_agent: agent() }).await;
                drop(n);
                tokio::time::sleep(LOOK_EVERY).await;
            }
        });
    }

    /// Asks `fetch` for the latest release and records what it found.
    pub(crate) async fn look_for_update<F: Fetch>(&self, fetch: &F) -> Result<(), UpdateError> {
        let found = dex_update::latest(fetch).await;
        let mut st = self.update.lock().unwrap_or_else(|e| e.into_inner());
        match found {
            Ok(rel) => {
                st.checked_at = Some(unix_now());
                st.error = None;
                if dex_update::is_newer(dex_types::VERSION, &rel.version) && st.told.as_deref() != Some(&rel.version) {
                    tracing::info!(
                        "dexd {} is available (this is {}). Install it from the Settings page, or run `dex-cli update`. Notes: {}",
                        rel.version,
                        dex_types::VERSION,
                        rel.page
                    );
                    st.told = Some(rel.version.clone());
                }
                st.latest = Some(rel);
                Ok(())
            }
            Err(e) => {
                tracing::debug!("update check failed: {e}");
                st.error = Some(e.to_string());
                Err(e)
            }
        }
    }

    pub fn update_status(&self) -> UpdateStatus {
        let st = self.update.lock().unwrap_or_else(|e| e.into_inner());
        let current = dex_types::VERSION.to_string();
        let latest = st.latest.as_ref();
        let available = latest.is_some_and(|r| dex_update::is_newer(&current, &r.version));
        let has_key = !dex_update::release_keys().is_empty();
        let has_build = dex_update::asset_name("dexd", "0.0.0").is_some();
        let waiting = st.installed.is_some();
        let can_install = available && has_key && has_build && !waiting;
        let page = latest.map(|r| r.page.clone());
        let note = if let Some(v) = &st.installed {
            Some(format!("dexd {v} is installed. Restart dexd to start using it (you will need to unlock your wallet again)."))
        } else if available && !has_key {
            Some(format!("This dexd cannot install updates by itself (it has no release key). Download the new version from {}.", page.clone().unwrap_or_default()))
        } else if available && !has_build {
            Some(format!("There is no automatic update for this system. Download the new version from {}.", page.clone().unwrap_or_default()))
        } else {
            None
        };
        UpdateStatus {
            enabled: self.update_on.load(SeqCst),
            current,
            latest: latest.map(|r| r.version.clone()),
            available,
            page,
            can_install,
            checked_at: st.checked_at,
            error: st.error.clone(),
            installed: st.installed.clone(),
            note,
        }
    }

    /// Stops dexd so that it starts again as the installed version. Only after `update.install`, and never while a
    /// swap is running (the same rule as installing: a swap resumes after a restart, but it is never interrupted by us).
    pub fn update_restart(&self) -> Result<String, DexError> {
        let Some(version) = self.update.lock().unwrap_or_else(|e| e.into_inner()).installed.clone() else {
            return Err(DexError::new(ErrorCode::UpdateUnavailable, "no update is installed, so there is nothing to restart into (install one with update.install)"));
        };
        if self.swaps_unfinished() > 0 {
            return Err(DexError::new(ErrorCode::UpdateBlocked, "a swap is still running: dexd does not restart while one is"));
        }
        self.restart.store(true, SeqCst);
        self.stop();
        Ok(format!("dexd is restarting as {version}. Unlock your wallet again when it is back."))
    }

    /// Looks now (whether or not the background look is on) and returns the result.
    pub async fn update_check(&self) -> Result<UpdateStatus, DexError> {
        self.look_for_update(&Https { user_agent: agent() }).await.map_err(to_dex)?;
        Ok(self.update_status())
    }

    /// Installs the newest release if it is newer, signed by the release key and no swap is running.
    pub async fn update_install(&self) -> Result<UpdateStatus, DexError> {
        let exe = std::env::current_exe().map_err(|e| DexError::new(ErrorCode::UpdateFailed, format!("cannot tell where dexd is installed: {e}")))?;
        self.install_update(&Https { user_agent: agent() }, &dex_update::release_keys(), &exe).await
    }

    pub(crate) async fn install_update<F: Fetch>(&self, fetch: &F, keys: &[[u8; 32]], exe: &std::path::Path) -> Result<UpdateStatus, DexError> {
        if self.update.lock().unwrap_or_else(|e| e.into_inner()).installed.is_some() {
            return Err(DexError::new(ErrorCode::UpdateUnavailable, "an update is already installed: restart dexd to use it"));
        }
        if self.swaps_unfinished() > 0 {
            return Err(DexError::new(ErrorCode::UpdateBlocked, "a swap is still running: dexd does not update while one is"));
        }
        if self.update_busy.swap(true, SeqCst) {
            return Err(DexError::new(ErrorCode::UpdateFailed, "an update is already being installed"));
        }
        let result = async {
            // ask again, so what is installed is what is newest now, not what was seen hours ago
            self.look_for_update(fetch).await.map_err(to_dex)?;
            let rel = self.update.lock().unwrap_or_else(|e| e.into_inner()).latest.clone();
            let Some(rel) = rel.filter(|r| dex_update::is_newer(dex_types::VERSION, &r.version)) else {
                return Err(DexError::new(ErrorCode::UpdateUnavailable, "dexd is already the newest version"));
            };
            tracing::info!("installing dexd {} (signed by the release key, checked before anything is replaced)", rel.version);
            let done = dex_update::install(fetch, &rel, dex_types::VERSION, keys, exe).await.map_err(to_dex)?;
            tracing::info!("dexd {} is installed (the old program is kept as {}). Restart dexd to use it.", done.version, done.previous.display());
            self.update.lock().unwrap_or_else(|e| e.into_inner()).installed = Some(done.version);
            Ok(())
        }
        .await;
        self.update_busy.store(false, SeqCst);
        result.map(|()| self.update_status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake(HashMap<String, Vec<u8>>);
    impl Fetch for Fake {
        async fn get(&self, url: &str, _max: usize, _accept: &str) -> Result<Vec<u8>, UpdateError> {
            self.0.get(url).cloned().ok_or_else(|| UpdateError::Network(format!("404 {url}")))
        }
    }
    fn node() -> (Arc<Node>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(dex_store::Store::open(&dir.path().join("t.redb")).unwrap());
        let ks = dex_wallet::Keystore::new(dir.path().join("w"), dex_wallet::KdfParams::default());
        (Node::new(crate::NodeSettings { data_dir: dir.path().into(), rpc_listen: "x".into(), network: Network::Regtest }, ks, store), dir)
    }
    fn api(tag: &str) -> Fake {
        let mut m = HashMap::new();
        m.insert(format!("https://api.github.com/repos/{}/releases/latest", dex_update::REPO), format!(r#"{{"tag_name":"{tag}","draft":false,"prerelease":false}}"#).into_bytes());
        Fake(m)
    }

    #[tokio::test]
    async fn a_newer_release_is_reported_and_an_older_one_is_not() {
        let (n, _d) = node();
        assert!(!n.update_status().available && n.update_status().latest.is_none());
        n.look_for_update(&api("v99.0.0")).await.unwrap();
        let s = n.update_status();
        assert!(s.available && s.latest.as_deref() == Some("99.0.0") && s.checked_at.is_some() && s.error.is_none());
        assert!(!s.can_install || !dex_update::release_keys().is_empty(), "no key built in: it must say it cannot install");
        n.look_for_update(&api("v0.0.1")).await.unwrap();
        assert!(!n.update_status().available, "an old release is never an update");
    }

    #[tokio::test]
    async fn a_failed_look_is_remembered_and_changes_nothing_else() {
        let (n, _d) = node();
        n.look_for_update(&api("v99.0.0")).await.unwrap();
        assert!(n.look_for_update(&Fake(HashMap::new())).await.is_err());
        let s = n.update_status();
        assert!(s.error.is_some() && s.available, "the earlier finding stays");
    }

    #[tokio::test]
    async fn no_key_means_no_install_and_nothing_is_touched() {
        let (n, d) = node();
        let exe = d.path().join("dexd");
        std::fs::write(&exe, b"old").unwrap();
        let e = n.install_update(&api("v99.0.0"), &[], &exe).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateUnavailable);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(n.update_status().installed.is_none());
    }

    #[tokio::test]
    async fn a_running_swap_blocks_the_install() {
        let (n, d) = node();
        let exe = d.path().join("dexd");
        std::fs::write(&exe, b"old").unwrap();
        n.swaps.unfinished.store(1, SeqCst);
        let e = n.install_update(&api("v99.0.0"), &[[1; 32]], &exe).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateBlocked);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    #[tokio::test]
    async fn nothing_to_install_when_already_newest() {
        let (n, d) = node();
        let exe = d.path().join("dexd");
        std::fs::write(&exe, b"old").unwrap();
        let e = n.install_update(&api("v0.0.1"), &[[1; 32]], &exe).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateUnavailable);
    }

    #[test]
    fn a_restart_needs_an_installed_update_and_no_running_swap() {
        let (n, _d) = node();
        let e = n.update_restart().unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateUnavailable);
        assert!(!n.restart_requested());

        n.update.lock().unwrap().installed = Some("99.0.0".into());
        n.swaps.unfinished.store(1, SeqCst);
        let e = n.update_restart().unwrap_err();
        assert_eq!(e.code, ErrorCode::UpdateBlocked);
        assert!(!n.restart_requested(), "a refused restart must not stop dexd");
        let stop = n.shutdown_requested(); // dexd's main holds one, as here
        assert!(!*stop.borrow());

        n.swaps.unfinished.store(0, SeqCst);
        let msg = n.update_restart().unwrap();
        assert!(msg.contains("99.0.0"));
        assert!(n.restart_requested() && *stop.borrow());
    }
}
