//! The phone's own list of the wallet's coins, found by reading the chain (compact filters where
//! peers serve them, whole blocks otherwise), so that a gateway cannot leave one out.
//!
//! Reading starts at the wallet's date, carries on from where it was saved, and only confirmed
//! coins are seen: unconfirmed payments are the gateway's to report.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use bitcoin::ScriptBuf;
use dex_chain::ChainParams;
use dex_spv::SyncHandle;
use dex_types::{CoinId, Network};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
pub struct ScanRequest {
    pub coin: String,
    /// The wallet's output scripts, hex: receive and change addresses, with the unused ones to watch ahead.
    pub scripts: Vec<String>,
    /// Nothing was paid to this wallet before this time (seconds since 1970).
    pub since: u64,
    /// Coins already held (`txid:vout`): their transactions are not fetched again.
    #[serde(default)]
    pub known: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OwnCoin {
    pub txid: String,
    pub vout: u32,
    pub value_units: String,
    pub confirmations: u32,
    pub height: u32,
    pub script: String,
    /// Mined or staked: may not be spendable yet.
    pub coinbase: bool,
    /// The whole transaction, hex, needed to spend the coin. Empty while it is still being fetched, and for coins the
    /// caller said it knows.
    pub tx_raw: String,
}

/// A transaction that paid the wallet or spent its coins, as read from a block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OwnTx {
    /// In the byte order of the wire, like `OwnCoin::txid`.
    pub txid: String,
    pub height: u32,
    pub confirmations: u32,
    /// What the wallet gained (or, negative, lost, the fee included), in the smallest unit.
    pub delta_units: String,
    /// The block's time; 0 if its header is not held.
    pub time: u32,
}

/// The most transactions handed over for one coin, newest first.
const MAX_HISTORY: usize = 25;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScanResult {
    /// `starting`, `reading`, `done`, or `unsure` (peers disagree about the chain).
    pub state: &'static str,
    /// How much of the chain since the start has been read, 0 to 100.
    pub percent: u8,
    pub coins: Vec<OwnCoin>,
    /// Empty until the state is `done` (or `unsure`): a half-read chain would show wrong amounts.
    pub history: Vec<OwnTx>,
    /// The newest block of the chain this phone accepts, and its time, so it can be shown without a gateway.
    pub tip_height: u32,
    pub tip_time: u32,
    /// The first block read: the phone says nothing about coins mined before it.
    pub from_height: u32,
    /// The wallet's date is older than this app reads back to: older coins are not seen.
    pub older_not_read: bool,
}

impl ScanResult {
    pub(crate) fn starting() -> ScanResult {
        ScanResult { state: "starting", percent: 0, coins: Vec::new(), history: Vec::new(), tip_height: 0, tip_time: 0, from_height: 0, older_not_read: false }
    }
}

struct Tracking {
    handle: SyncHandle,
    scripts: HashSet<ScriptBuf>,
    since: u64,
    from: u32,
    older_not_read: bool,
    saved_generation: u64,
}

static TRACKING: LazyLock<Mutex<HashMap<(PathBuf, CoinId), Tracking>>> = LazyLock::new(Default::default);
/// Transactions fetched for coins the caller did not know, by txid.
static RAW: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
static FETCHING: LazyLock<Mutex<HashSet<(CoinId, u32)>>> = LazyLock::new(Default::default);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn file(dir: &Path, coin: CoinId, network: Network) -> PathBuf {
    dir.join(format!("scan-{}-{}.bin", coin.ticker(), network.name()))
}

fn save(dir: &Path, coin: CoinId, network: Network, t: &mut Tracking) {
    if t.handle.scan_generation() == t.saved_generation {
        return;
    }
    let Some((generation, bytes)) = t.handle.scan_snapshot() else { return };
    let path = file(dir, coin, network);
    let part = path.with_extension("part");
    // written beside and moved into place: a half-written file is never read
    if std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, &path)).is_ok() {
        t.saved_generation = generation;
    }
}

/// Saves what has been read, before the connections are dropped.
pub fn stop(dir: &Path, network: Network) {
    let mut tracking = lock(&TRACKING);
    for ((d, coin), t) in tracking.iter_mut() {
        if d == dir {
            save(dir, *coin, network, t);
        }
    }
    tracking.retain(|(d, _), _| d != dir);
}

/// Fetches the block at `height` and keeps its transactions, for coins found there.
pub async fn remember_block(handle: &SyncHandle, height: u32) {
    let coin = handle.coin();
    if !lock(&FETCHING).insert((coin, height)) {
        return;
    }
    if let Ok(block) = handle.fetch_block(height).await {
        let p = handle.chain_params();
        let mut raw = lock(&RAW);
        for tx in &block.txs {
            let txid = tx.txid(p);
            if handle.outputs().iter().any(|u| u.outpoint.txid == txid) {
                raw.insert(hex::encode(txid.0), hex::encode(tx.serialize(p)));
            }
        }
    }
    lock(&FETCHING).remove(&(coin, height));
}

/// Looks after the reading of one coin and returns what is known so far. Never waits for the network: `restart` is
/// asked to follow the chain from further back, and `fetch` to get a block, when that is needed.
#[allow(clippy::too_many_arguments)]
pub fn scan(p: &'static ChainParams, handle: &SyncHandle, dir: &Path, floor: u32, now: u64, req: &ScanRequest, restart: impl Fn(u32), fetch: impl Fn(u32)) -> Result<ScanResult, String> {
    let scripts: HashSet<ScriptBuf> = req.scripts.iter().map(|s| hex::decode(s).map(ScriptBuf::from_bytes)).collect::<Result<_, _>>().map_err(|_| "a script is not hex")?;
    if scripts.is_empty() {
        return Err("no scripts to look for".into());
    }
    let key = (dir.to_path_buf(), p.coin);
    let mut tracking = lock(&TRACKING);
    // a different wallet, or an older start: read again
    if tracking.get(&key).is_some_and(|t| req.since < t.since || !t.scripts.is_subset(&scripts)) {
        tracking.remove(&key);
        handle.rescan();
        let _ = std::fs::remove_file(file(dir, p.coin, p.network));
    }
    let status = handle.status();
    if !tracking.contains_key(&key) {
        // the date can only be turned into a height once the headers reach the present
        if status.state != "synced" {
            return Ok(ScanResult::starting());
        }
        let wanted = p.height_before_date(handle.verified_tip().0, now, req.since);
        let from = wanted.max(floor);
        if from < handle.base_height() {
            restart(from);
            return Ok(ScanResult::starting());
        }
        let list: Vec<ScriptBuf> = scripts.iter().cloned().collect();
        let saved = std::fs::read(file(dir, p.coin, p.network)).ok();
        if let Some(Err(why)) = handle.track_from(&list, from, saved.as_deref()) {
            tracing::debug!("{}: the saved scan is not used: {why}", p.coin.ticker());
        }
        tracking.insert(key.clone(), Tracking { handle: handle.clone(), scripts: scripts.clone(), since: req.since, from, older_not_read: wanted < floor, saved_generation: 0 });
    }
    let t = tracking.get_mut(&key).ok_or("not tracking")?;
    // addresses given out since: nothing can have paid them yet, so nothing is read again
    let new: Vec<ScriptBuf> = scripts.difference(&t.scripts).cloned().collect();
    if !new.is_empty() {
        handle.watch(&new, t.from, false);
        t.scripts.extend(new);
    }
    let verified = handle.verified_tip().0;
    let done = handle.scan_caught_up();
    let percent = if done {
        100
    } else {
        let all = u64::from(verified.saturating_sub(t.from)) + 1;
        let read = status.scanned_height.map_or(0, |h| u64::from(h.saturating_sub(t.from)) + 1);
        u8::try_from(read.min(all) * 100 / all).unwrap_or(0).min(99)
    };
    // on proof-of-stake coins a disagreement between peers means the headers cannot be relied on
    let unsure = p.pow.is_none() && status.swaps_paused;
    let known: HashSet<&str> = req.known.iter().map(String::as_str).collect();
    let mut wanted_blocks = HashSet::new();
    let raw = lock(&RAW);
    let coins = handle
        .utxos()
        .into_iter()
        .filter(|u| scripts.contains(&u.script_pubkey))
        .map(|u| {
            // in the byte order of the wire, as the gateway and the payment builder write them
            let txid = hex::encode(u.outpoint.txid.0);
            let unknown = !known.contains(format!("{txid}:{}", u.outpoint.vout).as_str());
            let tx_raw = if unknown { raw.get(&txid).cloned().unwrap_or_default() } else { String::new() };
            if unknown && tx_raw.is_empty() {
                wanted_blocks.extend(u.height);
            }
            OwnCoin { txid, vout: u.outpoint.vout, value_units: u.value.0.to_string(), confirmations: u.confirmations, height: u.height.unwrap_or(0), script: hex::encode(u.script_pubkey.as_bytes()), coinbase: u.coinbase, tx_raw }
        })
        .collect();
    drop(raw);
    let history = if done {
        handle
            .history()
            .iter()
            .rev()
            .take(MAX_HISTORY)
            .map(|r| OwnTx {
                txid: hex::encode(r.txid.0),
                height: r.height,
                confirmations: verified.saturating_sub(r.height) + 1,
                delta_units: (i128::from(r.received) - i128::from(r.sent)).to_string(),
                time: handle.header_at(r.height).map_or(0, |h| h.time),
            })
            .collect()
    } else {
        Vec::new()
    };
    let tip_time = handle.header_at(verified).map_or(0, |h| h.time);
    if done {
        save(dir, p.coin, p.network, t);
    }
    let (from_height, older_not_read) = (t.from, t.older_not_read);
    drop(tracking);
    for height in wanted_blocks {
        fetch(height);
    }
    Ok(ScanResult { state: if unsure { "unsure" } else if done { "done" } else { "reading" }, percent, coins, history, tip_height: verified, tip_time, from_height, older_not_read })
}
