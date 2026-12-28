//! Paired devices: phones (or any other client) that control this dexd with a login of their own.
//!
//! The master token (`rpc.cookie`) stays for programs on this computer. A paired device gets its own random token,
//! which dexd keeps only as a SHA-256 hash, together with a name, a role and the time it was last seen. Tokens
//! survive restarts; each can be revoked at once. A role says what the device may call (`need`).
//!
//! Pairing: the desktop asks for a one-time code (`pair.start`); the phone sends the code and its name to
//! `POST /pair` and waits; the desktop user sees the request (`pair.pending`) and approves it (`pair.approve`);
//! only then does the phone get its token. A code works once, expires, and is dropped after a few wrong guesses.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bitcoin::hashes::{Hash, sha256};
use dex_node::{DeviceInfo, PairOffer, PendingPair};
use dex_store::Store;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

const KEY: &str = "devices.v1";
const MAX_DEVICES: usize = 16;
const MAX_OFFERS: usize = 3;
pub const CODE_LIFETIME: Duration = Duration::from_secs(120);
const MAX_NAME: usize = 40;
const SAVE_EVERY: u64 = 60;
/// Wrong codes tried within `GUESS_WINDOW` before every code is refused for the rest of it.
const MAX_GUESSES: u32 = 10;
const GUESS_WINDOW: Duration = Duration::from_secs(60);

/// What a paired device may do. Higher roles include the lower ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Look at balances, history, swaps, offers and the network.
    View,
    /// Also place and take offers and start swaps. Not available yet: it needs spending limits.
    Trade,
    /// Also send coins (always with the wallet password), unlock and lock the wallet, refund, manage peers.
    Full,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::View => "view",
            Role::Trade => "trade",
            Role::Full => "full",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s.trim().to_ascii_lowercase().as_str() {
            "view" => Some(Role::View),
            "trade" => Some(Role::Trade),
            "full" => Some(Role::Full),
            _ => None,
        }
    }
}

/// What a method needs from its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A paired device with at least this role, or a program on this computer.
    Role(Role),
    /// Only a program on this computer holding the master token.
    Local,
}

/// What each method needs. A method that is not listed needs `Local`, so a new method can never be reached by a
/// phone until somebody decides what role it takes (a test fails until the list is updated).
pub fn need(method: &str) -> Need {
    classified(method).unwrap_or(Need::Local)
}

/// The decided need of a method, or `None` for a method nobody has classified (it is then treated as local-only, and
/// the test `every_served_method_has_been_classified` fails until it is added here).
pub fn classified(method: &str) -> Option<Need> {
    let (view, trade, full) = (Need::Role(Role::View), Need::Role(Role::Trade), Need::Role(Role::Full));
    Some(match method {
        "book.get" | "book.pairs" | "book.subscribe" | "book.unsubscribe" | "book.unwatch" | "book.watch" | "coins.list" | "events.subscribe" | "events.unsubscribe" | "net.info" | "node.info" | "node.methods" | "orders.list" | "people.list" | "prices.get" | "swap.quote" | "swap.status" | "swaps.events" | "swaps.export" | "swaps.get" | "swaps.list" | "swaps.outbox" | "swaps.proposals" | "swaps.subscribe" | "swaps.unsubscribe" | "trades.recent" | "update.status" | "wallet.balance" | "wallet.new_address" | "wallet.status" | "wallet.transactions" | "watch.status" => view,
        "people.save" | "people.remove" | "people.only_saved" | "orders.create" | "orders.cancel" | "swap.start" | "swaps.take" | "swaps.accept" | "swaps.reject" | "swaps.propose" | "swaps.receive" | "swaps.abort" => trade,
        "wallet.send" | "wallet.unlock" | "wallet.lock" | "wallet.rescan" | "swaps.refund_now" | "net.connect" | "net.ban" | "net.unban" | "trades.announce" | "prices.enable" => full,
        // never from a device: they create or reveal secrets, stop dexd, or decide who may connect
        "update.check" | "update.install" | "update.restart" | "wallet.create" | "wallet.restore" | "wallet.backup_challenge" | "wallet.confirm_backup" | "wallet.auto_unlock_on" | "wallet.auto_unlock_off" | "people.id_backup" | "people.id_restore" | "node.stop" | "node.restart" | "node.start_at_login" | "pair.start" | "pair.pending" | "pair.approve" | "pair.reject" | "devices.list" | "devices.revoke" => Need::Local,
        _ => return None,
    })
}

/// Who is calling: put into each request by the login check, read by the guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A program on this computer with the master token.
    Local,
    /// A paired device.
    Device { id: String, role: Role },
}

impl Caller {
    /// Whether this caller may use `method`.
    pub fn allows(&self, method: &str) -> bool {
        match (need(method), self) {
            (_, Caller::Local) => true,
            (Need::Local, _) => false,
            (Need::Role(r), Caller::Device { role, .. }) => role >= &r,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Device {
    id: String,
    name: String,
    role: Role,
    created_at: u64,
    last_seen: u64,
    /// SHA-256 of the token, hex.
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// The code is wrong, used or expired. Deliberately one answer for all three.
    BadCode,
    TooManyTries,
    Rejected,
    Expired,
    Invalid(String),
}

impl std::fmt::Display for PairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairError::BadCode => f.write_str("this pairing code is wrong, already used or expired"),
            PairError::TooManyTries => f.write_str("too many wrong codes: wait a minute and try again"),
            PairError::Rejected => f.write_str("the owner declined this device"),
            PairError::Expired => f.write_str("nobody approved this device in time"),
            PairError::Invalid(m) => f.write_str(m),
        }
    }
}

struct Offer {
    role: Role,
    expires: Instant,
    request: Option<Request>,
}

struct Request {
    name: String,
    answer: oneshot::Sender<Result<String, PairError>>,
}

#[derive(Default)]
struct Guesses {
    window_start: Option<Instant>,
    wrong: u32,
}

pub struct Devices {
    store: Arc<Store>,
    /// Where paired devices reach this dexd over the network, and the certificate's fingerprint, once that is on.
    remote: std::sync::OnceLock<(String, String)>,
    list: Mutex<Vec<Device>>,
    /// When each device was last written to the database (seconds since epoch).
    saved: Mutex<HashMap<String, u64>>,
    offers: Mutex<HashMap<String, Offer>>,
    guesses: Mutex<Guesses>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn hash_hex(text: &str) -> String {
    hex::encode(sha256::Hash::hash(text.as_bytes()).to_byte_array())
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("the operating system's random numbers are available");
    hex::encode(b)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// A name a person can read: printable, no control characters, at most 40 characters.
fn clean_name(name: &str) -> Result<String, PairError> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    if name.is_empty() { Err(PairError::Invalid("the device needs a name".into())) } else { Ok(name) }
}

impl Devices {
    pub fn open(store: Arc<Store>) -> Arc<Self> {
        let list = match store.get_meta(KEY) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                // Refuse nobody's access by guessing: an unreadable list means no device is trusted.
                tracing::error!("the list of paired devices could not be read ({e}): no device is trusted until it is paired again");
                Vec::new()
            }),
            _ => Vec::new(),
        };
        Arc::new(Self { store, remote: std::sync::OnceLock::new(), list: Mutex::new(list), saved: Mutex::new(HashMap::new()), offers: Mutex::new(HashMap::new()), guesses: Mutex::new(Guesses::default()) })
    }

    fn persist(&self, list: &[Device]) -> Result<(), dex_types::DexError> {
        self.store.set_meta(KEY, &serde_json::to_vec(list).expect("devices serialise"))
    }

    /// The device that owns `token`, if any. Notes that it was seen (saved to disk at most once a minute).
    pub fn lookup(&self, token: &str) -> Option<Caller> {
        if token.len() < 32 || token.len() > 128 {
            return None;
        }
        let h = hash_hex(token);
        let mut list = lock(&self.list);
        let now = now_secs();
        let mut found = None;
        for d in list.iter_mut() {
            // compare every entry, so the time does not show where a match was
            if ct_eq(&d.hash, &h) {
                d.last_seen = now;
                found = Some(Caller::Device { id: d.id.clone(), role: d.role });
            }
        }
        if let Some(Caller::Device { id, .. }) = &found {
            let mut saved = lock(&self.saved);
            if saved.get(id).is_none_or(|t| now.saturating_sub(*t) >= SAVE_EVERY) {
                saved.insert(id.clone(), now);
                let _ = self.persist(&list);
            }
        }
        found
    }

    /// Whether this device still exists (a revoked one is refused on its open connections too).
    pub fn is_active(&self, id: &str) -> bool {
        lock(&self.list).iter().any(|d| d.id == id)
    }

    pub fn list(&self) -> Vec<DeviceInfo> {
        lock(&self.list).iter().map(|d| DeviceInfo { id: d.id.clone(), name: d.name.clone(), role: d.role.as_str().into(), created_at: d.created_at, last_seen: d.last_seen }).collect()
    }

    /// Removes a device. Its token stops working at once.
    pub fn revoke(&self, id: &str) -> Result<bool, dex_types::DexError> {
        let mut list = lock(&self.list);
        let before = list.len();
        let mut next = list.clone();
        next.retain(|d| d.id != id);
        if next.len() == before {
            return Ok(false);
        }
        // saved first: if that fails, the device stays and the caller is told
        self.persist(&next)?;
        *list = next;
        lock(&self.saved).remove(id);
        Ok(true)
    }

    /// Tells pairing where devices reach this dexd (`https://192.168.1.20:7652`) and the certificate's fingerprint.
    pub fn set_remote(&self, url: String, fingerprint: String) {
        let _ = self.remote.set((url, fingerprint));
    }

    /// Makes a one-time code for a new device with `role`.
    pub fn start(&self, role: Role) -> Result<PairOffer, PairError> {
        if role == Role::Trade {
            return Err(PairError::Invalid("the trade role is not available yet (it needs spending limits): choose view or full".into()));
        }
        if lock(&self.list).len() >= MAX_DEVICES {
            return Err(PairError::Invalid(format!("{MAX_DEVICES} devices are paired already: revoke one first")));
        }
        let mut offers = lock(&self.offers);
        let now = Instant::now();
        offers.retain(|_, o| o.expires > now);
        if offers.len() >= MAX_OFFERS {
            return Err(PairError::Invalid("pairing is already open: finish it or wait two minutes".into()));
        }
        let code = random_hex(16);
        offers.insert(hash_hex(&code), Offer { role, expires: now + CODE_LIFETIME, request: None });
        let url = self.remote.get().map(|(base, _)| format!("{base}/ui/#pair={code}"));
        let fingerprint = self.remote.get().map(|(_, f)| f.clone());
        Ok(PairOffer { code, role: role.as_str().into(), expires_in_secs: CODE_LIFETIME.as_secs(), url, fingerprint, qr: None })
    }

    /// A phone presents its code and name. Returns the channel on which the token will arrive after approval.
    pub fn request(&self, code: &str, name: &str) -> Result<oneshot::Receiver<Result<String, PairError>>, PairError> {
        {
            let mut g = lock(&self.guesses);
            let now = Instant::now();
            if g.window_start.is_none_or(|t| now.duration_since(t) > GUESS_WINDOW) {
                *g = Guesses { window_start: Some(now), wrong: 0 };
            }
            if g.wrong >= MAX_GUESSES {
                return Err(PairError::TooManyTries);
            }
        }
        let name = clean_name(name)?;
        let key = hash_hex(code.trim());
        let mut offers = lock(&self.offers);
        let now = Instant::now();
        offers.retain(|_, o| o.expires > now);
        match offers.get_mut(&key) {
            Some(o) if o.request.is_none() => {
                let (tx, rx) = oneshot::channel();
                o.request = Some(Request { name, answer: tx });
                Ok(rx)
            }
            _ => {
                drop(offers);
                lock(&self.guesses).wrong += 1;
                Err(PairError::BadCode)
            }
        }
    }

    /// Requests waiting for the desktop user.
    pub fn pending(&self) -> Vec<PendingPair> {
        let now = Instant::now();
        lock(&self.offers).iter().filter_map(|(k, o)| {
            let r = o.request.as_ref()?;
            (o.expires > now).then(|| PendingPair { id: k[..8].to_string(), name: r.name.clone(), role: o.role.as_str().into(), expires_in_secs: o.expires.saturating_duration_since(now).as_secs() })
        }).collect()
    }

    fn take_pending(&self, id: &str) -> Option<(Role, Request)> {
        let mut offers = lock(&self.offers);
        let now = Instant::now();
        let key = offers.iter().find(|(k, o)| k.starts_with(id) && o.request.is_some() && o.expires > now).map(|(k, _)| k.clone())?;
        let o = offers.remove(&key)?;
        o.request.map(|r| (o.role, r))
    }

    /// The desktop user approves: the device is created and its token goes to the waiting phone.
    pub fn approve(&self, id: &str) -> Result<DeviceInfo, PairError> {
        if id.len() < 6 {
            return Err(PairError::BadCode);
        }
        let (role, request) = self.take_pending(id).ok_or(PairError::BadCode)?;
        let token = random_hex(32);
        let now = now_secs();
        let device = Device { id: random_hex(8), name: request.name, role, created_at: now, last_seen: now, hash: hash_hex(&token) };
        let info = DeviceInfo { id: device.id.clone(), name: device.name.clone(), role: role.as_str().into(), created_at: now, last_seen: now };
        {
            let mut list = lock(&self.list);
            let mut next = list.clone();
            next.push(device);
            // saved before the phone hears about it
            if let Err(e) = self.persist(&next) {
                let _ = request.answer.send(Err(PairError::Invalid("dexd could not save the device".into())));
                return Err(PairError::Invalid(e.message));
            }
            *list = next;
        }
        if request.answer.send(Ok(token)).is_err() {
            // the phone gave up waiting: do not leave a device nobody holds
            let _ = self.revoke(&info.id);
            return Err(PairError::Expired);
        }
        Ok(info)
    }

    pub fn reject(&self, id: &str) -> Result<(), PairError> {
        let (_, request) = self.take_pending(id).ok_or(PairError::BadCode)?;
        let _ = request.answer.send(Err(PairError::Rejected));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devices() -> (Arc<Devices>, Arc<Store>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
        (Devices::open(store.clone()), store, dir)
    }

    async fn pair(d: &Arc<Devices>, role: Role, name: &str) -> String {
        let offer = d.start(role).unwrap();
        let rx = d.request(&offer.code, name).unwrap();
        let id = d.pending().remove(0).id;
        d.approve(&id).unwrap();
        rx.await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_phone_gets_a_token_only_after_approval_and_it_works_once_paired() {
        let (d, _s, _dir) = devices();
        let offer = d.start(Role::Full).unwrap();
        let rx = d.request(&offer.code, "Alice's phone").unwrap();
        // waiting: no device yet
        assert!(d.list().is_empty());
        let pending = d.pending();
        assert_eq!((pending.len(), pending[0].name.as_str(), pending[0].role.as_str()), (1, "Alice's phone", "full"));
        d.approve(&pending[0].id).unwrap();
        let token = rx.await.unwrap().unwrap();
        assert_eq!(token.len(), 64);
        let caller = d.lookup(&token).unwrap();
        assert!(matches!(&caller, Caller::Device { role: Role::Full, .. }));
        assert_eq!(d.list().len(), 1);
        // the list never shows the token or its hash
        let shown = serde_json::to_string(&d.list()).unwrap();
        assert!(!shown.contains(&token) && !shown.contains(&hash_hex(&token)));
    }

    #[tokio::test]
    async fn a_code_works_once_and_a_wrong_one_never() {
        let (d, _s, _dir) = devices();
        let offer = d.start(Role::View).unwrap();
        assert_eq!(d.request("00000000000000000000000000000000", "x").unwrap_err(), PairError::BadCode);
        let _rx = d.request(&offer.code, "first").unwrap();
        // the same code a second time (before or after approval) is refused
        assert_eq!(d.request(&offer.code, "second").unwrap_err(), PairError::BadCode);
        let id = d.pending()[0].id.clone();
        d.approve(&id).unwrap();
        assert_eq!(d.request(&offer.code, "third").unwrap_err(), PairError::BadCode);
    }

    #[tokio::test]
    async fn rejecting_tells_the_phone_and_creates_nothing() {
        let (d, _s, _dir) = devices();
        let offer = d.start(Role::View).unwrap();
        let rx = d.request(&offer.code, "stranger").unwrap();
        let id = d.pending()[0].id.clone();
        d.reject(&id).unwrap();
        assert_eq!(rx.await.unwrap().unwrap_err(), PairError::Rejected);
        assert!(d.list().is_empty() && d.pending().is_empty());
    }

    #[tokio::test]
    async fn guessing_codes_is_stopped() {
        let (d, _s, _dir) = devices();
        let offer = d.start(Role::View).unwrap();
        for i in 0..MAX_GUESSES {
            assert_eq!(d.request(&format!("{i:032}"), "x").unwrap_err(), PairError::BadCode);
        }
        // even the right code is refused now, until the window passes
        assert_eq!(d.request(&offer.code, "me").unwrap_err(), PairError::TooManyTries);
    }

    #[tokio::test]
    async fn revoking_stops_the_token_at_once_and_survives_a_restart() {
        let (d, store, _dir) = devices();
        let token = pair(&d, Role::Full, "phone").await;
        let other = pair(&d, Role::View, "tablet").await;
        let Some(Caller::Device { id, .. }) = d.lookup(&token) else { panic!() };
        // devices come back after a restart
        let again = Devices::open(store.clone());
        assert!(again.lookup(&token).is_some() && again.lookup(&other).is_some());
        assert!(d.revoke(&id).unwrap());
        assert!(d.lookup(&token).is_none() && !d.is_active(&id));
        assert!(d.lookup(&other).is_some(), "other devices are untouched");
        assert!(!d.revoke(&id).unwrap(), "already gone");
        assert!(Devices::open(store).lookup(&token).is_none(), "and it stays revoked after a restart");
    }

    #[test]
    fn tokens_that_are_not_ours_are_refused() {
        let (d, _s, _dir) = devices();
        assert!(d.lookup("").is_none() && d.lookup("short").is_none() && d.lookup(&"a".repeat(64)).is_none() && d.lookup(&"a".repeat(500)).is_none());
    }

    #[test]
    fn the_trade_role_and_too_many_devices_are_refused() {
        let (d, _s, _dir) = devices();
        assert!(matches!(d.start(Role::Trade), Err(PairError::Invalid(_))));
        for _ in 0..MAX_OFFERS {
            d.start(Role::View).unwrap();
        }
        assert!(matches!(d.start(Role::View), Err(PairError::Invalid(_))), "only a few codes at a time");
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Phone\n\u{7}  ").unwrap(), "Phone");
        assert_eq!(clean_name(&"x".repeat(100)).unwrap().len(), MAX_NAME);
        assert!(clean_name("  \n ").is_err());
    }

    #[test]
    fn a_phone_that_gave_up_leaves_no_device() {
        let (d, _s, _dir) = devices();
        let offer = d.start(Role::View).unwrap();
        let rx = d.request(&offer.code, "gone").unwrap();
        drop(rx);
        let id = d.pending()[0].id.clone();
        assert_eq!(d.approve(&id).unwrap_err(), PairError::Expired);
        assert!(d.list().is_empty());
    }

    #[test]
    fn roles_decide_what_a_caller_may_call() {
        let view = Caller::Device { id: "a".into(), role: Role::View };
        let full = Caller::Device { id: "b".into(), role: Role::Full };
        for m in ["wallet.balance", "swaps.list", "events.subscribe", "swap.quote"] {
            assert!(view.allows(m) && full.allows(m) && Caller::Local.allows(m), "{m}");
        }
        for m in ["wallet.send", "wallet.unlock", "orders.create", "swap.start"] {
            assert!(!view.allows(m), "view must not call {m}");
        }
        assert!(full.allows("wallet.send") && full.allows("orders.create"));
        // never from a device, whatever its role
        for m in ["wallet.create", "wallet.restore", "wallet.backup_challenge", "wallet.confirm_backup", "node.stop", "pair.start", "pair.approve", "devices.list", "devices.revoke", "no.such.method"] {
            assert!(!full.allows(m) && !view.allows(m) && Caller::Local.allows(m), "{m}");
        }
    }
}
