//! Keeping offers open across a restart. An offer needs the wallet unlocked (dexd has to pay whoever takes it), so:
//!
//! - when dexd restarts itself, the unlocked wallet is handed to the new process (`wallet_handoff`, `wallet_resume`);
//! - the owner can let dexd unlock the wallet by itself when it starts (`auto_unlock_on`), off by default.
//!
//! For the second, a copy of the wallet is kept in `wallet.auto`, encrypted like the wallet file, under a random key
//! that only the system's password store holds (see `Vault`): neither is of use without the other. The key is mixed with
//! a hash of the wallet file, so a copy left from another wallet never opens.

use crate::{Node, unix_now};
use bitcoin::hashes::{Hash, sha256};
use dex_types::{DexError, ErrorCode};
use dex_wallet::{KdfParams, Keystore, Wallet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

const FILE: &str = "wallet.auto";
/// Windows only: the key, encrypted by Windows for this user.
const KEY_FILE: &str = "wallet.auto.key";
/// When to try at the start: the password store may only open once the desktop is up.
const TRIES: [u64; 5] = [0, 5, 20, 60, 180];

/// How often to say again that offers are hidden, and at most how often that someone tried to take one.
const REMIND_EVERY: Duration = Duration::from_secs(24 * 3600);
const MISSED_EVERY: Duration = Duration::from_secs(600);

/// Where the key is kept: the system's own store, which is locked while the user is logged out.
pub(crate) trait Vault: Send + Sync {
    fn put(&self, folder: &str, secret: &str) -> Result<(), String>;
    /// `None`: the store works but does not have it.
    fn get(&self, folder: &str) -> Result<Option<Zeroizing<String>>, String>;
    fn remove(&self, folder: &str);
}

/// The store of the system dexd runs on:
/// - Linux: GNOME Keyring, KWallet and others, through `secret-tool` (libsecret);
/// - macOS: the login keychain, through `security`;
/// - Windows: a file only this Windows user can decrypt (DPAPI).
///
/// The secret goes through pipes only, never on a command line, where other programs could read it.
pub(crate) struct SystemVault;

/// What the key is filed under: one per data folder.
fn name_of(folder: &str) -> String {
    format!("dexd-{}", &sha256::Hash::hash(folder.as_bytes()).to_string()[..16])
}

/// Runs a store's program with `input`. `None`: it ran, and said no.
fn ask(program: &str, args: &[&str], input: &str) -> Result<Option<Zeroizing<String>>, String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| match program {
        "secret-tool" => "the program secret-tool was not found (install libsecret-tools, or libsecret on Fedora)".to_string(),
        _ => format!("the program {program} was not found"),
    })?;
    let mut stdin = child.stdin.take().expect("piped");
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    // the store may be asking the user to open it: wait, but not for ever
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the system's password store did not answer".into());
            }
        }
    };
    let mut out = Zeroizing::new(String::new());
    let _ = child.stdout.take().expect("piped").read_to_string(&mut out);
    Ok(status.success().then(|| Zeroizing::new(out.trim().to_string())))
}

const REFUSED: &str = "the system's password store refused to keep the key";

impl Vault for SystemVault {
    fn put(&self, folder: &str, secret: &str) -> Result<(), String> {
        let name = name_of(folder);
        if cfg!(windows) {
            let sealed = dpapi::protect(secret.as_bytes()).ok_or(REFUSED)?;
            let path = std::path::Path::new(folder).join(KEY_FILE);
            return std::fs::write(&path, sealed).map_err(|e| format!("cannot write {}: {e}", path.display()));
        }
        let kept = if cfg!(target_os = "macos") {
            // commands on standard input, so the key is not on the command line
            let line = Zeroizing::new(format!("add-generic-password -U -a dexd -s {name} -w {secret}\n"));
            ask("/usr/bin/security", &["-i"], &line)?
        } else {
            ask("secret-tool", &["store", "--label=dexd wallet", "application", "dexd", "folder", &name], secret)?
        };
        kept.map(drop).ok_or_else(|| REFUSED.into())
    }

    fn get(&self, folder: &str) -> Result<Option<Zeroizing<String>>, String> {
        let name = name_of(folder);
        if cfg!(windows) {
            let Ok(sealed) = std::fs::read(std::path::Path::new(folder).join(KEY_FILE)) else { return Ok(None) };
            return Ok(dpapi::unprotect(&sealed).and_then(|v| String::from_utf8(v.to_vec()).ok()).map(Zeroizing::new));
        }
        let found = if cfg!(target_os = "macos") {
            ask("/usr/bin/security", &["find-generic-password", "-a", "dexd", "-s", &name, "-w"], "")?
        } else {
            ask("secret-tool", &["lookup", "application", "dexd", "folder", &name], "")?
        };
        Ok(found.filter(|s| !s.is_empty()))
    }

    fn remove(&self, folder: &str) {
        let name = name_of(folder);
        if cfg!(windows) {
            let _ = std::fs::remove_file(std::path::Path::new(folder).join(KEY_FILE));
        } else if cfg!(target_os = "macos") {
            let _ = ask("/usr/bin/security", &["delete-generic-password", "-a", "dexd", "-s", &name], "");
        } else {
            let _ = ask("secret-tool", &["clear", "application", "dexd", "folder", &name], "");
        }
    }
}

/// Windows' own encryption for the user who is logged in.
#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
    use zeroize::{Zeroize, Zeroizing};

    fn run(data: &[u8], seal: bool) -> Option<Zeroizing<Vec<u8>>> {
        let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr().cast_mut() };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let null = std::ptr::null();
        // SAFETY: `input` points at `data`, which outlives the call and is only read. On success Windows sets `out` to
        // memory of its own of `cbData` bytes, which is copied, wiped and freed exactly once.
        unsafe {
            let ok = if seal {
                CryptProtectData(&input, null, null.cast(), null.cast(), null.cast(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), null.cast(), null.cast(), null.cast(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            };
            if ok == 0 || out.pbData.is_null() {
                return None;
            }
            let theirs = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let copy = Zeroizing::new(theirs.to_vec());
            theirs.zeroize();
            LocalFree(out.pbData.cast());
            Some(copy)
        }
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        run(data, true).map(|v| v.to_vec())
    }
    pub fn unprotect(data: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        run(data, false)
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_: &[u8]) -> Option<zeroize::Zeroizing<Vec<u8>>> {
        None
    }
}

fn unavailable(why: impl std::fmt::Display) -> DexError {
    DexError::new(ErrorCode::AutoUnlockUnavailable, format!("dexd cannot unlock the wallet by itself: {why}"))
}

impl Node {
    fn auto_file(&self) -> Keystore {
        Keystore::new(self.settings.data_dir.join(FILE), KdfParams::default())
    }

    /// Whether dexd unlocks the wallet by itself when it starts.
    pub fn auto_unlock_is_on(&self) -> bool {
        self.auto_file().exists()
    }

    fn auto_folder(&self) -> String {
        std::path::absolute(&self.settings.data_dir).unwrap_or_else(|_| self.settings.data_dir.clone()).display().to_string()
    }

    /// The password of `wallet.auto`: the key from the store and what the wallet file is now.
    fn auto_password(&self, key: &str) -> Result<Zeroizing<String>, DexError> {
        let file = std::fs::read(self.keystore.path()).map_err(|e| DexError::new(ErrorCode::Storage, format!("cannot read the wallet file: {e}")))?;
        Ok(Zeroizing::new(format!("{key}{}", sha256::Hash::hash(&file))))
    }

    /// From now on dexd unlocks the wallet by itself when it starts. Asks for the password, because it gives whoever can
    /// use this account the use of the coins.
    pub async fn auto_unlock_on(self: &Arc<Self>, mut password: String) -> Result<String, DexError> {
        let n = self.clone();
        tokio::task::spawn_blocking(move || {
            let wallet = n.keystore.unlock(&password);
            password.zeroize();
            let wallet = wallet?;
            n.auto_unlock_forget();
            let mut raw = Zeroizing::new([0u8; 32]);
            getrandom::fill(raw.as_mut()).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;
            let key = Zeroizing::new(hex::encode(*raw));
            let folder = n.auto_folder();
            n.vault.put(&folder, &key).map_err(unavailable)?;
            // read back what was kept, so that "on" means it will work
            let done = match n.vault.get(&folder) {
                Ok(Some(k)) if *k == *key => n.auto_password(&key).and_then(|p| n.auto_file().save_new(&wallet, &p)),
                Ok(_) => Err(unavailable("the system's password store did not keep the key")),
                Err(e) => Err(unavailable(e)),
            };
            if done.is_err() {
                n.auto_unlock_forget();
            }
            done
        })
        .await
        .map_err(|e| DexError::internal(e.to_string()))??;
        tracing::info!("the wallet will be unlocked by itself when dexd starts");
        Ok("dexd will unlock your wallet by itself when it starts. Anyone who can use this computer account can then use your coins.".into())
    }

    fn auto_unlock_forget(&self) {
        let _ = std::fs::remove_file(self.auto_file().path());
        self.vault.remove(&self.auto_folder());
    }

    pub async fn auto_unlock_off(self: &Arc<Self>) -> Result<String, DexError> {
        let n = self.clone();
        tokio::task::spawn_blocking(move || n.auto_unlock_forget()).await.map_err(|e| DexError::internal(e.to_string()))?;
        if self.auto_unlock_is_on() {
            return Err(DexError::new(ErrorCode::Storage, format!("cannot remove {}: delete it by hand", self.auto_file().path().display())));
        }
        tracing::info!("the wallet will stay locked when dexd starts");
        Ok("Your wallet will stay locked when dexd starts, until you type the password.".into())
    }

    /// Opens `wallet.auto`. `Ok(None)`: the store does not have the key (yet).
    fn auto_open(&self) -> Result<Option<Wallet>, DexError> {
        let Some(key) = self.vault.get(&self.auto_folder()).map_err(unavailable)? else { return Ok(None) };
        self.auto_file().unlock(&*self.auto_password(&key)?).map(Some)
    }

    /// At the start: unlocks the wallet if the owner chose that. Gives up when the wallet was unlocked by hand meanwhile.
    pub fn start_auto_unlock(self: &Arc<Self>) {
        if !self.auto_unlock_is_on() || !self.keystore.exists() {
            return;
        }
        let n = self.clone();
        tokio::spawn(async move {
            for wait in TRIES {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let m = n.clone();
                let opened = tokio::task::spawn_blocking(move || m.auto_open()).await;
                if n.wallet.lock().await.generation > 0 || !n.auto_unlock_is_on() {
                    return;
                }
                match opened {
                    Ok(Ok(Some(w))) => {
                        n.open(Arc::new(w), None).await;
                        tracing::info!("wallet unlocked at the start, as you chose in Settings");
                        return;
                    }
                    Ok(Ok(None)) => tracing::warn!("cannot unlock the wallet by itself yet: the system's password store does not give the key"),
                    Ok(Err(e)) => tracing::warn!("{}", e.message),
                    Err(e) => tracing::warn!("cannot unlock the wallet by itself: {e}"),
                }
            }
            tracing::warn!("the wallet stays locked: unlock it by hand");
        });
    }

    /// What the process that takes over from this one needs to carry on with the wallet unlocked, or `None` if it is
    /// locked: the time it locks itself (0: never) and the recovery words. Only ever put this in a pipe.
    pub async fn wallet_handoff(&self) -> Option<Zeroizing<String>> {
        let slot = self.wallet.lock().await;
        let words = slot.wallet.as_ref()?.recovery_words();
        Some(Zeroizing::new(format!("{}\n{}", slot.unlocked_until.unwrap_or(0), *words)))
    }

    /// The other end of `wallet_handoff`.
    pub async fn wallet_resume(self: &Arc<Self>, handed: &str) -> Result<(), DexError> {
        let bad = || DexError::internal("what the last dexd handed over cannot be read");
        let (until, words) = handed.split_once('\n').ok_or_else(bad)?;
        let until: u64 = until.parse().map_err(|_| bad())?;
        if !self.keystore.exists() {
            return Err(bad());
        }
        let timeout = match until {
            0 => None,
            t => match t.saturating_sub(unix_now()) {
                0 => return Ok(()), // its time was up during the restart
                left => Some(left),
            },
        };
        let wallet = Wallet::from_words(words)?;
        self.open(Arc::new(wallet), timeout).await;
        tracing::info!("wallet still unlocked after the restart");
        Ok(())
    }

    /// Restarts dexd: the same program with the same arguments, the wallet as it is now (locked or unlocked).
    pub fn restart_now(&self) -> Result<(), DexError> {
        if self.swaps_unfinished() > 0 {
            return Err(DexError::new(ErrorCode::UpdateBlocked, "a swap is still running: dexd does not restart while one is"));
        }
        self.restart.store(true, std::sync::atomic::Ordering::SeqCst);
        self.stop();
        Ok(())
    }

    /// How many of our "until cancelled" offers nobody can see any more, because the wallet is locked. They stay visible
    /// for some minutes after it is locked, until their signature runs out.
    async fn offers_out_of_sight(&self) -> usize {
        if self.wallet.lock().await.wallet.is_some() || self.own_offer_is_live(unix_now()) { 0 } else { self.own_lasting_offers() }
    }

    /// Tells the user with `notify` when their offers are hidden because the wallet is locked, and when someone tried to
    /// take one. Call once, after the start.
    pub fn start_reminders(self: &Arc<Self>, notify: crate::Notify) {
        if self.notify.set(notify).is_err() {
            return;
        }
        // time to unlock by hand, or for dexd to do it
        let grace = Duration::from_secs(if self.auto_unlock_is_on() { 300 } else { 30 });
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let mut said = None;
            while let Some(n) = node.upgrade() {
                let hidden = n.offers_out_of_sight().await;
                if remind(&mut said, hidden, Instant::now()) {
                    let text = format!("{} hidden from other people until you unlock your wallet.", if hidden == 1 { "Your offer is".into() } else { format!("Your {hidden} offers are") });
                    tracing::warn!("{text} Open the page with `dex-cli ui`.");
                    n.tell("dexd: your wallet is locked", &text);
                }
                drop(n);
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
    }

    fn tell(&self, title: &str, text: &str) {
        if let Some(f) = self.notify.get() {
            f(title, text);
        }
    }

    /// Someone asked for a swap that fits one of our offers, and the locked wallet made it impossible.
    pub(crate) fn missed_take(&self) {
        let mut m = self.missed.lock().unwrap_or_else(|e| e.into_inner());
        m.0 = m.0.saturating_add(1);
        // others decide how often they ask, so this must not become a way to flood the user
        if m.1.is_none_or(|t| t.elapsed() >= MISSED_EVERY) {
            m.1 = Some(Instant::now());
            drop(m);
            tracing::warn!("someone tried to take an offer of yours, but the wallet is locked");
            self.tell("dexd: someone wants to swap with you", "They tried to take your offer, but your wallet is locked. No coins moved. Unlock it so the next one works.");
        }
    }

    pub(crate) fn missed_takes(&self) -> u32 {
        self.missed.lock().unwrap_or_else(|e| e.into_inner()).0
    }

    /// The wallet is unlocked again: count from zero.
    pub(crate) fn missed_takes_seen(&self) {
        self.missed.lock().unwrap_or_else(|e| e.into_inner()).0 = 0;
    }
}

/// Whether to say now that `hidden` offers are out of sight: at once when it begins, then once a day.
fn remind(said: &mut Option<Instant>, hidden: usize, now: Instant) -> bool {
    if hidden == 0 {
        *said = None;
        return false;
    }
    let due = said.is_none_or(|t| now.duration_since(t) >= REMIND_EVERY);
    if due {
        *said = Some(now);
    }
    due
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeSettings;
    use dex_store::Store;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<(Option<String>, bool)>>);
    impl Vault for Fake {
        fn put(&self, _: &str, s: &str) -> Result<(), String> {
            let mut v = self.0.lock().unwrap();
            if v.1 {
                return Err("no store".into());
            }
            v.0 = Some(s.into());
            Ok(())
        }
        fn get(&self, _: &str) -> Result<Option<Zeroizing<String>>, String> {
            Ok(self.0.lock().unwrap().0.clone().map(Zeroizing::new))
        }
        fn remove(&self, _: &str) {
            self.0.lock().unwrap().0 = None;
        }
    }

    const PW: &str = "a-test-password";

    /// A dexd over `dir`, as after a start.
    fn node(dir: &std::path::Path, vault: &Fake) -> Arc<Node> {
        let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
        let store = Arc::new(Store::open(&dir.join("d.redb")).unwrap());
        let mut n = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: String::new(), network: dex_types::Network::Regtest }, keystore, store);
        Arc::get_mut(&mut n).expect("nobody else has it yet").vault = Box::new(vault.clone());
        n
    }

    async fn unlocked(n: &Arc<Node>) -> bool {
        n.wallet_status().await.unwrap().unlocked
    }

    async fn soon_unlocked(n: &Arc<Node>) -> bool {
        for _ in 0..100 {
            if unlocked(n).await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn the_wallet_opens_by_itself_only_when_chosen() {
        let (dir, vault) = (tempfile::tempdir().unwrap(), Fake::default());
        let n = node(dir.path(), &vault);
        n.wallet_create(PW.into(), Some(12)).await.unwrap();
        let words = n.wallet_handoff().await.unwrap();
        assert_eq!(n.auto_unlock_on("not-the-password".into()).await.unwrap_err().code, ErrorCode::WrongPassword);
        assert!(!n.auto_unlock_is_on() && vault.0.lock().unwrap().0.is_none());
        n.auto_unlock_on(PW.into()).await.unwrap();
        // neither the file nor the store gives anything away by itself
        let file = std::fs::read(dir.path().join(FILE)).unwrap();
        let key = vault.0.lock().unwrap().0.clone().unwrap();
        for w in words.split_once('\n').unwrap().1.split(' ').filter(|w| w.len() > 3) {
            assert!(!file.windows(w.len()).any(|x| x == w.as_bytes()) && !key.contains(w));
        }
        drop(n);

        let n = node(dir.path(), &vault);
        assert!(!unlocked(&n).await);
        n.start_auto_unlock();
        assert!(soon_unlocked(&n).await);
        assert_eq!(*n.wallet_handoff().await.unwrap(), *words, "the same wallet");
        n.auto_unlock_off().await.unwrap();
        assert!(!dir.path().join(FILE).exists() && vault.0.lock().unwrap().0.is_none());
        drop(n);

        let n = node(dir.path(), &vault);
        n.start_auto_unlock();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!unlocked(&n).await, "off again");
    }

    #[tokio::test]
    async fn a_copy_left_from_another_wallet_never_opens() {
        let (dir, vault) = (tempfile::tempdir().unwrap(), Fake::default());
        let n = node(dir.path(), &vault);
        n.wallet_create(PW.into(), Some(12)).await.unwrap();
        n.auto_unlock_on(PW.into()).await.unwrap();
        drop(n);
        std::fs::remove_file(dir.path().join("wallet.dexw")).unwrap();
        let n = node(dir.path(), &vault);
        n.wallet_create(PW.into(), Some(12)).await.unwrap();
        assert!(n.auto_open().is_err());
    }

    #[tokio::test]
    async fn without_a_store_nothing_is_kept() {
        let (dir, vault) = (tempfile::tempdir().unwrap(), Fake::default());
        vault.0.lock().unwrap().1 = true;
        let n = node(dir.path(), &vault);
        n.wallet_create(PW.into(), Some(12)).await.unwrap();
        assert_eq!(n.auto_unlock_on(PW.into()).await.unwrap_err().code, ErrorCode::AutoUnlockUnavailable);
        assert!(!dir.path().join(FILE).exists());
    }

    #[tokio::test]
    async fn an_unlocked_wallet_is_handed_over_with_its_time_limit() {
        let (dir, vault) = (tempfile::tempdir().unwrap(), Fake::default());
        let n = node(dir.path(), &vault);
        n.wallet_create(PW.into(), Some(12)).await.unwrap();
        let handed = n.wallet_handoff().await.unwrap();
        n.wallet_lock().await.unwrap();
        assert!(n.wallet_handoff().await.is_none(), "a locked wallet stays locked");
        n.wallet_unlock(PW.into(), Some(1000)).await.unwrap();
        let limited = n.wallet_handoff().await.unwrap();
        drop(n);

        let n = node(dir.path(), &vault);
        for bad in ["", "0", "x\nabandon", "0\nnot recovery words"] {
            assert!(n.wallet_resume(bad).await.is_err());
        }
        n.wallet_resume(&format!("1\n{}", handed.split_once('\n').unwrap().1)).await.unwrap();
        assert!(!unlocked(&n).await, "the time was up");
        n.wallet_resume(&limited).await.unwrap();
        let until = n.wallet_status().await.unwrap().unlocked_until.unwrap();
        assert!((990..=1001).contains(&until.saturating_sub(unix_now())));
        n.wallet_resume(&handed).await.unwrap();
        assert_eq!(*n.wallet_handoff().await.unwrap(), *handed);
    }

    #[test]
    fn hidden_offers_are_mentioned_at_once_and_then_daily() {
        let (t, mut said) = (Instant::now(), None);
        let after = |h: u64| t + Duration::from_secs(h * 3600);
        assert!(!remind(&mut said, 0, t));
        assert!(remind(&mut said, 21, t));
        assert!(!remind(&mut said, 21, after(23)));
        assert!(remind(&mut said, 21, after(24)));
        assert!(!remind(&mut said, 0, after(25)), "unlocked");
        assert!(remind(&mut said, 21, after(26)), "locked again");
    }

    /// The real store of this computer: `cargo test -p dex-node real_store -- --ignored`
    #[test]
    #[ignore = "uses this computer's own password store"]
    fn the_real_store_keeps_and_forgets_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_str().unwrap();
        assert!(SystemVault.get(folder).unwrap().is_none());
        SystemVault.put(folder, "0123456789abcdef").unwrap();
        assert_eq!(SystemVault.get(folder).unwrap().as_deref().map(String::as_str), Some("0123456789abcdef"));
        SystemVault.remove(folder);
        assert!(SystemVault.get(folder).unwrap().is_none());
    }
}
