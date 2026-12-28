//! The people behind other dexds. Each dexd has an identity key that signs its offers, and a short code made from it
//! (`dex_net::code_of`). The user can give a code a name of their own, see how many swaps they have done with it, and use
//! only offers from people they have saved. Everything here is this dexd's own: nothing of it is sent to anyone, and a
//! known name changes nothing about how a swap is checked.

use crate::swaps::SwapHub;
use crate::Node;
use dex_net::PeerId;
use dex_types::{DexError, ErrorCode};
use dex_wallet::{KdfParams, keystore};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, MutexGuard};

const NAMES_KEY: &str = "people.names.v1";
const ONLY_SAVED_KEY: &str = "people.only_saved";
const MAX_NAMES: usize = 1000;
const MAX_NAME: usize = 40;
const BACKUP_MAGIC: &[u8; 4] = b"DEXI";
const BACKUP_START: &str = "dexd-id:";

#[derive(Default)]
pub(crate) struct People {
    /// Code to name. Read from the store once.
    names: Mutex<Option<BTreeMap<String, String>>>,
    /// Code to completed swaps. Counted again after a swap has begun or ended.
    done: Mutex<Option<HashMap<String, u32>>>,
    only_saved: std::sync::atomic::AtomicBool,
}

impl People {
    pub(crate) fn load(store: &dex_store::Store) -> People {
        let p = People::default();
        p.only_saved.store(store.get_flag(ONLY_SAVED_KEY).unwrap_or(false), Relaxed);
        p
    }

    pub(crate) fn count_again(&self) {
        *lock(&self.done) = None;
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The dexd behind an offer or a swap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Person {
    /// The short code of its identity, such as `K7QF-2M9X-4TRB-8WHC`. Only the dexd that holds the identity can make offers
    /// under it.
    pub code: String,
    /// The name you gave it with `people.save`. Never one it chose itself.
    pub name: Option<String>,
    /// How many swaps you have completed with it.
    pub swaps_done: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeopleView {
    /// Your own code, for others to save. `null` when the peer network is switched off.
    pub code: Option<String>,
    /// Only offers from people you saved are listed and used.
    pub only_saved: bool,
    /// Those you saved, by name, then the others you have completed swaps with (`name` is `null`), most swaps first.
    pub people: Vec<Person>,
}

#[derive(Clone, Debug, Serialize)]
pub struct IdBackup {
    pub code: String,
    /// The identity, encrypted with the password: one line of text to keep in a file or a password manager.
    pub backup: String,
}

fn bad(msg: impl Into<String>) -> DexError {
    DexError::new(ErrorCode::InvalidParams, msg)
}

/// Letters that change how text around them is shown, or cannot be seen, could make one name look like another.
fn invisible(c: char) -> bool {
    c.is_control() || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn tidy_name(name: &str) -> Result<String, DexError> {
    let name = name.chars().filter(|c| !invisible(*c) || c.is_whitespace()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    match name.chars().count() {
        0 => Err(bad("write a name for this person")),
        1..=MAX_NAME => Ok(name),
        _ => Err(bad(format!("the name is too long: use at most {MAX_NAME} characters"))),
    }
}

fn read_code(code: &str) -> Result<String, DexError> {
    dex_net::parse_code(code).ok_or_else(|| bad("this is not a dexd code, or it has a typing mistake: it looks like K7QF-2M9X-4TRB-8WHC"))
}

/// The bytes of a backup, wherever it stands in `text` and however it was wrapped.
fn find_backup(text: &str) -> Option<Vec<u8>> {
    let from = text.find(BACKUP_START)? + BACKUP_START.len();
    let digits: String = text[from..].chars().filter(|c| !c.is_whitespace()).take_while(char::is_ascii_hexdigit).collect();
    hex::decode(digits).ok()
}

impl Node {
    fn with_names<T>(&self, f: impl FnOnce(&mut BTreeMap<String, String>) -> T) -> Result<T, DexError> {
        let mut names = lock(&self.people.names);
        if names.is_none() {
            let saved = self.store.get_meta(NAMES_KEY)?;
            *names = Some(match saved {
                Some(b) => serde_json::from_slice(&b).map_err(|e| DexError::new(ErrorCode::Storage, format!("the saved people cannot be read: {e}")))?,
                None => BTreeMap::new(),
            });
        }
        Ok(f(names.get_or_insert_default()))
    }

    /// Changes the names, on disk first.
    fn change_names<T>(&self, f: impl FnOnce(&mut BTreeMap<String, String>) -> Result<T, DexError>) -> Result<T, DexError> {
        self.with_names(|names| {
            let mut new = names.clone();
            let out = f(&mut new)?;
            let bytes = serde_json::to_vec(&new).map_err(|e| DexError::internal(e.to_string()))?;
            self.store.set_meta(NAMES_KEY, &bytes)?;
            *names = new;
            Ok(out)
        })?
    }

    /// Completed swaps per code, from the swaps on disk.
    fn count_done(&self) -> HashMap<String, u32> {
        let mut done = HashMap::new();
        for (id, bytes) in self.store.list_swaps().unwrap_or_default() {
            if dex_swap::exec::decode_record(&bytes).is_ok_and(|r| r.state.phase == dex_swap::Phase::Completed)
                && let Some(peer) = self.swap_peer(&id)
            {
                *done.entry(dex_net::code_of(&peer)).or_default() += 1;
            }
        }
        done
    }

    fn with_done<T>(&self, f: impl FnOnce(&HashMap<String, u32>) -> T) -> T {
        let mut done = lock(&self.people.done);
        f(done.get_or_insert_with(|| self.count_done()))
    }

    /// Who the other side of a swap is, also long after it ended.
    pub(crate) fn swap_peer(&self, id: &[u8; 32]) -> Option<PeerId> {
        let saved = self.store.get_meta(&SwapHub::peer_key(id)).ok()??;
        std::str::from_utf8(&saved).ok()?.parse().ok()
    }

    pub fn person(&self, peer: &PeerId) -> Person {
        self.person_of(dex_net::code_of(peer))
    }

    fn person_of(&self, code: String) -> Person {
        let name = self.with_names(|n| n.get(&code).cloned()).unwrap_or_default();
        let swaps_done = self.with_done(|d| d.get(&code).copied().unwrap_or(0));
        Person { code, name, swaps_done }
    }

    /// Are this dexd's offers listed and used? Always, unless the user wants only those of people they saved.
    pub(crate) fn is_wanted(&self, maker: &PeerId) -> bool {
        !self.only_saved() || self.with_names(|n| n.contains_key(&dex_net::code_of(maker))).unwrap_or(false)
    }

    pub fn only_saved(&self) -> bool {
        self.people.only_saved.load(Relaxed)
    }

    fn my_code(&self) -> Option<String> {
        self.p2p.get().map(|p| dex_net::code_of(&p.peer_id()))
    }

    pub fn people_list(&self) -> Result<PeopleView, DexError> {
        let names = self.with_names(|n| n.clone())?;
        let mut done = self.with_done(|d| d.clone());
        let mut people: Vec<Person> = names.into_iter().map(|(code, name)| Person { swaps_done: done.remove(&code).unwrap_or(0), code, name: Some(name) }).collect();
        people.sort_by_cached_key(|p| p.name.as_ref().map(|n| n.to_lowercase()));
        let mut others: Vec<Person> = done.into_iter().map(|(code, swaps_done)| Person { code, name: None, swaps_done }).collect();
        others.sort_by(|a, b| b.swaps_done.cmp(&a.swaps_done).then_with(|| a.code.cmp(&b.code)));
        people.extend(others);
        Ok(PeopleView { code: self.my_code(), only_saved: self.only_saved(), people })
    }

    /// Gives the dexd with this code (or whole peer id) a name, or another one.
    pub fn people_save(&self, code: &str, name: &str) -> Result<Person, DexError> {
        let (code, name) = (read_code(code)?, tidy_name(name)?);
        if self.my_code().as_ref() == Some(&code) {
            return Err(bad("this is your own code: save the codes other people give you"));
        }
        self.change_names(|names| {
            if names.iter().any(|(c, n)| *c != code && n.to_lowercase() == name.to_lowercase()) {
                return Err(bad(format!("you have already saved someone else as {name}: choose another name, such as \"{name} 2\"")));
            }
            if names.len() >= MAX_NAMES && !names.contains_key(&code) {
                return Err(bad(format!("you have saved {MAX_NAMES} people, which is the most: remove one first")));
            }
            names.insert(code.clone(), name);
            Ok(())
        })?;
        Ok(self.person_of(code))
    }

    /// Forgets the name. True when there was one.
    pub fn people_remove(&self, code: &str) -> Result<bool, DexError> {
        let code = read_code(code)?;
        self.change_names(|names| Ok(names.remove(&code).is_some()))
    }

    pub fn people_only_saved(&self, enabled: bool) -> Result<PeopleView, DexError> {
        self.store.set_flag(ONLY_SAVED_KEY, enabled)?;
        self.people.only_saved.store(enabled, Relaxed);
        self.people_list()
    }

    /// This dexd's identity, encrypted with `password`.
    pub async fn id_backup(&self, password: String) -> Result<IdBackup, DexError> {
        let password = zeroize::Zeroizing::new(password);
        let p2p = self.p2p()?;
        let key = dex_net::key_bytes(p2p.identity()).map_err(|e| DexError::internal(e.to_string()))?;
        let sealed = tokio::task::spawn_blocking(move || keystore::seal(BACKUP_MAGIC, &key, &password, KdfParams::default())).await.map_err(|e| DexError::internal(e.to_string()))??;
        Ok(IdBackup { code: dex_net::code_of(&p2p.peer_id()), backup: format!("{BACKUP_START}{}", hex::encode(sealed)) })
    }

    /// Puts the identity of a backup in place of this dexd's. It is used from the next start on, which the caller must see
    /// to at once. Not while a swap or an offer still belongs to the identity there is now.
    pub async fn id_restore(&self, backup: String, password: String) -> Result<String, DexError> {
        let password = zeroize::Zeroizing::new(password);
        let sealed = find_backup(&backup).ok_or_else(|| bad(format!("this is not a backup of a dexd ID: it is one line that starts with {BACKUP_START}")))?;
        let key = tokio::task::spawn_blocking(move || keystore::unseal(BACKUP_MAGIC, &sealed, &password)).await.map_err(|e| DexError::internal(e.to_string()))?.map_err(|e| match e {
            keystore::Unsealed::WrongPassword => DexError::new(ErrorCode::WrongPassword, "wrong password, or the backup is damaged"),
            keystore::Unsealed::Newer => bad("this backup was made by a newer dexd: update this one first"),
            _ => bad("this backup of a dexd ID is damaged or not complete"),
        })?;
        // a swap that begins in between would be lost sight of by the other side
        let active = self.swaps.active.lock().await;
        if !active.is_empty() {
            return Err(DexError::new(ErrorCode::SwapsActive, "a swap is still running under the ID you have now: wait until it is done"));
        }
        if !self.orders_list().is_empty() {
            return Err(bad("your offers are signed with the ID you have now: cancel them first, and make them again afterwards"));
        }
        let new = dex_net::replace_key(self.p2p()?.key_path(), &key).map_err(|e| DexError::new(ErrorCode::Storage, e.to_string()))?;
        drop(active);
        let code = dex_net::code_of(&new);
        tracing::info!("the dexd ID was restored from a backup: {code}");
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_store::Store;
    use dex_types::Network;
    use dex_wallet::Keystore;
    use std::sync::Arc;

    fn node_in(dir: &std::path::Path) -> Arc<Node> {
        let store = Arc::new(Store::open(&dir.join("db.redb")).unwrap());
        let keystore = Keystore::new(dir.join("w"), KdfParams::insecure_for_tests());
        Node::new(crate::NodeSettings { data_dir: dir.to_path_buf(), rpc_listen: String::new(), network: Network::Regtest }, keystore, store)
    }

    fn online(dir: &std::path::Path) -> Arc<Node> {
        let node = node_in(dir);
        let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
        net.mdns = false;
        node.start_p2p(net).unwrap();
        node
    }

    fn someone() -> String {
        let dir = tempfile::tempdir().unwrap();
        dex_net::code_of(&dex_net::load_or_create_key(&dir.path().join("k")).unwrap().public().to_peer_id())
    }

    #[test]
    fn names_are_kept_and_each_belongs_to_one_person() {
        let dir = tempfile::tempdir().unwrap();
        let (kay, tamas) = (someone(), someone());
        {
            let node = node_in(dir.path());
            assert_eq!(node.people_save(&kay.to_lowercase(), "  Kay\u{202e} \n P ").unwrap().name.as_deref(), Some("Kay P"));
            assert!(node.people_save(&tamas, "kay p").unwrap_err().message.contains("already saved"), "another person may not look like Kay");
            node.people_save(&tamas, "Tamas").unwrap();
            node.people_save(&kay, "Kay").unwrap();
            for (code, name) in [("K7QF", "x"), (kay.as_str(), " \u{200b} "), (kay.as_str(), &"x".repeat(41))] {
                assert_eq!(node.people_save(code, name).unwrap_err().code, ErrorCode::InvalidParams, "{name}");
            }
            assert!(node.people_only_saved(true).unwrap().only_saved);
        }
        let node = node_in(dir.path());
        let view = node.people_list().unwrap();
        assert_eq!(view.people.iter().map(|p| p.name.as_deref().unwrap()).collect::<Vec<_>>(), ["Kay", "Tamas"]);
        assert!(view.only_saved, "the choice is kept over a restart");
        assert!(node.people_remove(&kay).unwrap() && !node.people_remove(&kay).unwrap());
        assert_eq!(node.person_of(kay).name, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_id_moves_to_another_dexd_with_its_password_only() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let node = online(one.path());
        let mine = node.people_list().unwrap().code.unwrap();
        assert!(node.people_save(&mine, "me").unwrap_err().message.contains("your own code"));
        assert_eq!(node.id_backup("short".into()).await.unwrap_err().code, ErrorCode::WeakPassword);
        let made = node.id_backup("correct horse".into()).await.unwrap();
        assert_eq!(made.code, mine);
        let secret = hex::encode(&*dex_net::key_bytes(node.p2p().unwrap().identity()).unwrap());
        assert!(!made.backup.contains(&secret[8..40]));

        let other = online(two.path());
        let before = other.people_list().unwrap().code.unwrap();
        assert_eq!(other.id_restore(made.backup.clone(), "wrong horse!".into()).await.unwrap_err().code, ErrorCode::WrongPassword);
        assert!(other.id_restore("abandon abandon".into(), "correct horse".into()).await.is_err());
        assert!(other.id_restore(made.backup[..90].into(), "correct horse".into()).await.is_err());
        assert_eq!(other.people_list().unwrap().code.unwrap(), before);
        // as a messenger may have wrapped it
        let wrapped = format!("My dexd ID:\n{}\n", made.backup.as_bytes().chunks(60).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("\n"));
        assert_eq!(other.id_restore(wrapped, "correct horse".into()).await.unwrap(), mine);
        assert_eq!(dex_net::code_of(&dex_net::load_or_create_key(&two.path().join("p2p.key")).unwrap().public().to_peer_id()), mine);
        assert!(two.path().join(format!("p2p.key.{before}")).exists(), "the ID there was is kept");
    }
}
