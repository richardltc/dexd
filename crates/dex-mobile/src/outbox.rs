//! Payments the phone sends itself, straight to each coin's network. A signed transaction is saved before it leaves,
//! sent again until the chain has it, and while it waits the coins it spends are held back, so they are not offered for
//! a second payment.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bitcoin::ScriptBuf;
use dex_chain::{ChainParams, Tx};
use dex_spv::SyncHandle;
use serde::{Deserialize, Serialize};

/// How long between attempts to send a payment that has not been confirmed (as dexd does).
pub const RETRY_SECS: u64 = 600;
/// For a payment no peer has taken yet.
const FIRST_RETRY_SECS: u64 = 30;
/// Nodes forget an unconfirmed transaction after two weeks; after that its coins are no longer held back.
const FORGET_SECS: u64 = 14 * 24 * 3600;
/// With no coin of the payment left anywhere this long, it has been mined even if this phone did not see the block.
const GONE_SECS: u64 = 3 * 24 * 3600;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sent {
    tx_raw: String,
    sent_at: u64,
    tried_at: u64,
    /// How many peers took it on the latest attempt that reached any.
    peers: usize,
}

#[derive(Debug, Deserialize)]
pub struct StateRequest {
    pub coin: String,
    /// The wallet's output scripts, hex, to recognise the change coming back.
    pub own_scripts: Vec<String>,
    /// Coins (`txid:vout`, the txid in the byte order of the wire) anything still lists as unspent. `None` when the
    /// caller has no list (a locked wallet): nothing is then concluded from a coin not being there.
    pub listed: Option<Vec<String>>,
}

#[derive(Debug, Default, Serialize)]
pub struct State {
    /// Coins (`txid:vout`) spent by a payment that is waiting.
    pub spent: Vec<String>,
    pub payments: Vec<Waiting>,
    /// What those payments send back to the wallet, in the smallest unit, as text.
    pub change_units: String,
    pub waiting: usize,
    /// Of those, how many no peer has taken yet.
    pub undelivered: usize,
}

/// One payment not yet confirmed, for the list of transactions.
#[derive(Debug, Serialize)]
pub struct Waiting {
    pub txid: String,
    /// What it pays to others (the fee not included).
    pub paid_units: String,
    pub sent_at: u64,
}

/// One reader and writer of the saved payments at a time.
static FILES: Mutex<()> = Mutex::new(());

fn file(dir: &Path, p: &ChainParams) -> PathBuf {
    dir.join(format!("outbox-{}-{}.json", p.coin.ticker(), p.network.name()))
}

/// A file that cannot be read is an error, never an empty list: writing over it would lose a payment.
fn load(dir: &Path, p: &ChainParams) -> Result<Vec<Sent>, String> {
    match std::fs::read(file(dir, p)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("the saved payments cannot be read: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("the saved payments cannot be read: {e}")),
    }
}

/// Written beside, synced and moved into place.
fn store(dir: &Path, p: &ChainParams, list: &[Sent]) -> Result<(), String> {
    use std::io::Write;
    let path = file(dir, p);
    let part = path.with_extension("part");
    let bytes = serde_json::to_vec(list).map_err(|e| e.to_string())?;
    std::fs::File::create(&part)
        .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&part, &path))
        .and_then(|()| std::fs::File::open(dir)?.sync_all())
        .map_err(|e| format!("the payment could not be saved, so it was not sent: {e}"))
}

fn parse(p: &ChainParams, tx_raw: &str) -> Option<Tx> {
    let bytes = hex::decode(tx_raw).ok()?;
    Tx::parse(&bytes, p).ok().filter(|(_, used)| *used == bytes.len()).map(|(tx, _)| tx)
}

/// Saves a signed payment. Nothing may be sent unless this succeeds.
pub fn record(dir: &Path, p: &ChainParams, tx_raw: &str, now: u64) -> Result<Tx, String> {
    let tx = parse(p, tx_raw).ok_or("that is not a transaction of this coin")?;
    let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = load(dir, p)?;
    if !list.iter().any(|s| s.tx_raw == tx_raw) {
        list.push(Sent { tx_raw: tx_raw.into(), sent_at: now, tried_at: now, peers: 0 });
        store(dir, p, &list)?;
    }
    Ok(tx)
}

/// Sends a saved payment once. Returns how many peers asked for it (0: none, it is tried again later).
pub async fn deliver(dir: &Path, p: &'static ChainParams, handle: &SyncHandle, tx: &Tx) -> usize {
    let peers = handle.broadcast(tx).await.unwrap_or(0);
    if peers > 0 {
        let raw = hex::encode(tx.serialize(p));
        let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(mut list) = load(dir, p)
            && let Some(s) = list.iter_mut().find(|s| s.tx_raw == raw)
        {
            s.peers = peers;
            let _ = store(dir, p, &list);
        }
    }
    peers
}

/// Whether any payment of this coin is waiting (so there is a reason to connect).
pub fn any(dir: &Path, p: &ChainParams) -> bool {
    let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    !load(dir, p).is_ok_and(|list| list.is_empty())
}

/// What is still waiting. Drops the payments the chain has, and hands those due another attempt to `retry`.
pub fn state(dir: &Path, p: &ChainParams, handle: Option<&SyncHandle>, req: &StateRequest, now: u64, retry: impl Fn(Tx)) -> Result<State, String> {
    let own: Vec<ScriptBuf> = req.own_scripts.iter().filter_map(|s| hex::decode(s).ok()).map(ScriptBuf::from_bytes).collect();
    let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = load(dir, p)?;
    if list.is_empty() {
        return Ok(State { change_units: "0".into(), ..State::default() });
    }
    let outputs = handle.map(|h| h.outputs()).unwrap_or_default();
    let tip = handle.map_or(0, |h| h.verified_tip().0);
    let mut state = State::default();
    let mut change = 0u64;
    let mut kept = Vec::new();
    let mut changed = false;
    for mut s in list.drain(..) {
        let Some(tx) = parse(p, &s.tx_raw) else {
            kept.push(s);
            continue;
        };
        let txid = tx.txid(p);
        let spent: Vec<String> = tx.inputs.iter().map(|i| format!("{}:{}", hex::encode(i.prev.txid.0), i.prev.vout)).collect();
        // seen in a block, deep enough to stay there: by what it pays us, or by what it spends
        let mined = outputs.iter().any(|u| u.outpoint.txid == txid && u.confirmations >= p.min_confirmations)
            || handle.is_some_and(|h| tx.inputs.iter().any(|i| h.spend_of(&i.prev).is_some_and(|(by, height)| by.txid(p) == txid && tip.saturating_sub(height) + 1 >= p.min_confirmations)));
        let age = now.saturating_sub(s.sent_at);
        let gone = age >= GONE_SECS && req.listed.as_ref().is_some_and(|listed| !spent.iter().any(|c| listed.contains(c)));
        if mined || gone || age >= FORGET_SECS {
            changed = true;
            continue;
        }
        // only once there is someone to send to; one that nobody has taken yet is tried again much sooner
        let due = if s.peers == 0 { FIRST_RETRY_SECS } else { RETRY_SECS };
        if handle.is_some_and(|h| h.status().peers > 0) && now.saturating_sub(s.tried_at) >= due {
            s.tried_at = now;
            changed = true;
            retry(tx.clone());
        }
        change = tx.outputs.iter().filter(|o| own.contains(&o.script_pubkey)).fold(change, |t, o| t.saturating_add(o.value.0));
        let paid = tx.outputs.iter().filter(|o| !own.contains(&o.script_pubkey)).fold(0u64, |t, o| t.saturating_add(o.value.0));
        state.payments.push(Waiting { txid: hex::encode(txid.0), paid_units: paid.to_string(), sent_at: s.sent_at });
        state.spent.extend(spent);
        state.waiting += 1;
        state.undelivered += usize::from(s.peers == 0);
        kept.push(s);
    }
    if changed {
        store(dir, p, &kept)?;
    }
    state.change_units = change.to_string();
    Ok(state)
}
