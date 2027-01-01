//! Follows one coin's chain with several peers at once.
//!
//! * A manager keeps up to `target_peers` outbound connections, each in a different network group (/16 for
//!   IPv4, /32 for IPv6), found from the coin's DNS seeds.
//! * Every peer task feeds the headers it receives into one shared, validated `HeaderChain`.
//! * Proof-of-work coins (LTC) verify work themselves, so the tip is verified as soon as it is validated.
//! * Proof-of-stake coins (RDD, DIVI) cannot verify stake. A block counts as **verified** only when at least
//!   `quorum` peers in distinct network groups have delivered a chain that contains it. If a peer shows a
//!   different chain at least as long as ours that forks deeper than the confirmation depth, swaps on the coin are
//!   paused until it resolves. Length means nothing without proof of work, so the best chain is the branch the most
//!   network groups serve, and a peer that serves a deep fork no one else backs, while our chain has a quorum, is dropped.

use crate::backend::{ChainEvent, ChainUtxo};
use crate::chain::HeaderChain;
use crate::scan::{ScanState, TxRecord};
use bitcoin::ScriptBuf;
use dex_types::CoinId;
use crate::error::SpvError;
use crate::filter::{FilterHashes, MAX_FILTERS, agreed, is_the_filter, may_touch};
use crate::peer::Peer;
use dex_chain::ChainParams;
use dex_chain::params::Hash32;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const REQUEST_WAIT: Duration = Duration::from_secs(20);
/// Wallet scan: connections used side by side, and blocks asked for in one request on each.
const SCAN_PEERS: usize = 4;
const SCAN_CHUNK: usize = 8;
/// RDD and DIVI blocks are a few hundred bytes and there are about 1,440 a day, so the wait for the network is the whole
/// cost: many are asked for at once. Measured on mainnet, 128 reads them 7 to 10 times faster than 8.
const SCAN_CHUNK_SMALL: usize = 128;

/// How many blocks one peer is asked for in one request.
fn scan_chunk(coin: CoinId) -> usize {
    match coin {
        CoinId::Rdd | CoinId::Divi => SCAN_CHUNK_SMALL,
        _ => SCAN_CHUNK,
    }
}
/// How often peers that serve compact filters are looked for while there are too few, how many are tried at once, and
/// how long one has to answer.
const FILTER_SEARCH: Duration = Duration::from_secs(60);
const FILTER_CANDIDATES: usize = 8;
const FILTER_CONNECT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(15) };
/// Peers watched for unconfirmed spends at the same time, each in a different network group, so one that relays nothing
/// (or only junk) cannot blind us.
const MEMPOOL_PEERS: usize = 2;
/// How often the mempool watcher looks whether a contract is still open.
const CONTRACT_POLL: Duration = Duration::from_secs(5);
/// The most a broadcast waits for any one peer (connecting, greeting, sending and the pong after it).
const BROADCAST_WAIT: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(30) };

#[derive(Clone, Debug)]
pub struct SyncConfig {
    /// Outbound connections to keep (default 8).
    pub target_peers: usize,
    /// Peers in distinct network groups that must agree on a block before it counts as verified on proof-of-stake chains.
    pub quorum: usize,
    /// Peers to use instead of the DNS seeds (for a regtest node, or a trusted node of your own).
    pub connect: Vec<SocketAddr>,
    /// Where to keep the header chain between runs (`None`: start from the checkpoint every time).
    pub cache_path: Option<std::path::PathBuf>,
    /// Read from the newest checkpoint at or below this block height (the newest checkpoint when `None`). Going further
    /// back downloads more headers and reads more blocks, so it is only for a wallet whose coins may be older.
    pub start_height: Option<u32>,
    /// While a swap's contract is open, watch announced, unconfirmed transactions for the spend that shows its secret.
    /// It downloads much of the network's mempool, so a phone leaves it off.
    pub mempool: bool,
}

impl SyncConfig {
    /// Mainnet and testnet: 8 peers, quorum 3. Regtest has one local node, so quorum 1.
    pub fn for_network(network: dex_types::Network) -> SyncConfig {
        match network {
            dex_types::Network::Regtest => SyncConfig { target_peers: 2, quorum: 1, connect: vec![], cache_path: None, start_height: None, mempool: true },
            _ => SyncConfig { target_peers: 8, quorum: 3, connect: vec![], cache_path: None, start_height: None, mempool: true },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SyncStatus {
    /// "starting", "connecting", "syncing" or "synced"
    pub state: &'static str,
    pub peers: usize,
    pub tip_height: u32,
    /// Highest block we treat as verified (see the module docs).
    pub verified_height: u32,
    /// The highest chain height a connected peer reports.
    pub peer_height: u32,
    pub progress: f32,
    /// True while peers disagree deeply: no new swaps on this coin.
    pub swaps_paused: bool,
    /// Highest block the wallet scan has read (None until it has started).
    pub scanned_height: Option<u32>,
    /// The first block the wallet scan reads, and whether a scan is running at all (it needs a wallet that has been
    /// unlocked since dexd started). With `scanned_height` and `verified_height` this gives the scan's progress.
    pub scan_from: u32,
    pub scan_active: bool,
    pub warnings: Vec<String>,
}

/// A running sync for one coin.
#[derive(Clone)]
pub struct SyncHandle {
    pub params: &'static ChainParams,
    shared: Arc<Shared>,
}

impl SyncHandle {
    /// Moves the clock this chain follower uses for header times ("not more than 2 hours ahead") and mempool expiry
    /// forward by `secs`. For tests that need a real chain to pass a timelock without waiting hours; dexd never calls it.
    pub fn advance_clock(&self, secs: u32) {
        self.shared.clock_skew.fetch_add(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// For each connected peer: its address and its clock minus ours (seconds), from its greeting. Used to notice a
    /// wrong clock on this computer.
    pub fn peer_clock_offsets(&self) -> Vec<(IpAddr, i64)> {
        lock(&self.shared.peers).iter().map(|(a, v)| (a.ip(), v.time_offset)).collect()
    }

    /// `scanned_height` is always the scan's own, now: the scan can step back at any moment (new addresses, a wallet opened
    /// again), and a kept value would then vouch for a wallet that looks empty or misses its latest coins.
    pub fn status(&self) -> SyncStatus {
        let mut st = self.shared.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        st.scanned_height = lock(&self.shared.scan).last_scanned().map(|(h, _)| h);
        st
    }

    /// Starts watching scripts (the wallet's addresses). `from_height` is the oldest block that can pay them; it is
    /// raised to the chain's checkpoint if lower. With `rescan` new scripts are searched for in blocks already
    /// read; without it only later blocks are (use that for an address just handed out).
    pub fn watch(&self, scripts: &[ScriptBuf], from_height: u32, rescan: bool) {
        lock(&self.shared.scan).watch(scripts, from_height, rescan);
    }

    /// Like `watch(scripts, 0, true)`, then carries on from a saved scan (`ScanState::snapshot`) if it is complete and still
    /// on the best chain. Both happen under one lock, so the scan cannot read a block in between. Returns the height the
    /// scan carries on from, or why the saved scan was not used (the chain is then read from the start).
    pub fn track(&self, scripts: &[ScriptBuf], saved: Option<&[u8]>) -> Option<Result<u32, String>> {
        let chain = lock(&self.shared.chain);
        let mut scan = lock(&self.shared.scan);
        scan.watch(scripts, 0, true);
        saved.map(|bytes| scan.restore(bytes, self.params, chain.base_height(), |h| chain.hash_at(h)))
    }

    /// The scan as bytes to save, with the generation it was taken at (see `ScanState::generation`). `None` while it
    /// has read nothing.
    /// `track` for a wallet known to hold nothing below `from_height`.
    pub fn track_from(&self, scripts: &[ScriptBuf], from_height: u32, saved: Option<&[u8]>) -> Option<Result<u32, String>> {
        let chain = lock(&self.shared.chain);
        let mut scan = lock(&self.shared.scan);
        scan.watch(scripts, from_height, true);
        saved.map(|bytes| scan.restore(bytes, self.params, chain.base_height(), |h| chain.hash_at(h)))
    }

    pub fn scan_snapshot(&self) -> Option<(u64, Vec<u8>)> {
        let scan = lock(&self.shared.scan);
        scan.has_read().then(|| (scan.generation(), scan.snapshot(self.params)))
    }

    /// Forgets the wallet's scripts and all that was read (see `ScanState::forget_wallet`).
    pub fn forget_wallet(&self) {
        lock(&self.shared.scan).forget_wallet();
    }

    /// The wallet's own scripts being watched.
    pub fn own_scripts(&self) -> Vec<ScriptBuf> {
        lock(&self.shared.scan).own_scripts()
    }

    /// Changes whenever the scan's state does.
    pub fn scan_generation(&self) -> u64 {
        lock(&self.shared.scan).generation()
    }

    /// Unspent watched outputs with their confirmation counts.
    /// Adds contract scripts that cannot have been paid before `from_height` (see `ScanState::watch_contract`).
    pub fn watch_contract(&self, scripts: &[ScriptBuf], from_height: u32) {
        lock(&self.shared.scan).watch_contract(scripts, from_height);
        self.shared.contract_opened.notify_waiters();
    }

    /// The swaps these contracts belong to have ended (see `ScanState::release_contract`).
    pub fn release_contract(&self, scripts: &[ScriptBuf]) {
        lock(&self.shared.scan).release_contract(scripts);
    }

    /// Has the scan read every block up to the verified tip? (Live, not the cached status: right after a rescan starts it is false.)
    /// Were the last blocks chosen by compact filters (otherwise every block is read)?
    pub fn using_filters(&self) -> bool {
        self.shared.using_filters.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn scan_caught_up(&self) -> bool {
        let verified = self.verified_tip().0;
        self.shared.status.lock().map(|s| s.state == "synced").unwrap_or(false) && lock(&self.shared.scan).last_scanned().is_some_and(|(h, _)| h >= verified)
    }

    /// Reads the chain again from the start for the watched scripts.
    pub fn rescan(&self) {
        lock(&self.shared.scan).reset();
    }

    /// Follows the chain from the newest checkpoint at or below `start` (the newest of all for `None`) and reads it
    /// again for the watched scripts. A different checkpoint means the headers from it are downloaded and every header
    /// is checked again, which takes a while on a long chain. Returns the block it now starts from.
    pub fn restart_from(&self, start: Option<u32>) -> u32 {
        let (height, hash) = start_checkpoint(self.params, start);
        let mut chain = lock(&self.shared.chain);
        if chain.base_height() != height {
            *chain = chain_from(self.params, height, hash, self.shared.cfg.cache_path.as_deref());
        }
        // same order as `track`: the chain, then the scan
        lock(&self.shared.scan).reset();
        // nothing on the new chain is verified yet: the old height must not vouch for its headers
        {
            let mut status = lock(&self.shared.status);
            status.verified_height = height;
            status.tip_height = chain.tip_height();
            status.state = "syncing";
        }
        height
    }

    /// Saves the headers now instead of at the next 20-second look, for a program about to stop following.
    pub fn save(&self) {
        self.shared.save_headers();
    }

    pub fn coin(&self) -> dex_types::CoinId {
        self.params.coin
    }

    pub fn chain_params(&self) -> &'static ChainParams {
        self.params
    }

    /// The height of the checkpoint the header chain starts from.
    pub fn base_height(&self) -> u32 {
        lock(&self.shared.chain).base_height()
    }

    /// Watched scripts that blocks read so far have paid.
    pub fn paid_scripts(&self) -> HashSet<ScriptBuf> {
        lock(&self.shared.scan).paid_scripts().clone()
    }

    /// Confirmations are counted from the verified tip, never from blocks peers have not agreed on (on proof-of-stake
    /// coins one peer could otherwise inflate them with invented blocks). The scan reads only verified blocks, so every
    /// output is at or below it.
    pub fn utxos(&self) -> Vec<ChainUtxo> {
        let tip = self.verified_tip().0;
        lock(&self.shared.scan)
            .unspent()
            .map(|(op, u)| ChainUtxo { outpoint: *op, value: u.value, script_pubkey: u.script.clone(), height: Some(u.height), confirmations: tip.saturating_sub(u.height) + 1, coinbase: u.coinbase })
            .collect()
    }

    /// The unspent outputs that are the wallet's own, without those in swap contracts.
    pub fn wallet_utxos(&self) -> Vec<ChainUtxo> {
        let tip = self.verified_tip().0;
        lock(&self.shared.scan)
            .own_unspent()
            .map(|(op, u)| ChainUtxo { outpoint: *op, value: u.value, script_pubkey: u.script.clone(), height: Some(u.height), confirmations: tip.saturating_sub(u.height) + 1, coinbase: u.coinbase })
            .collect()
    }

    /// Is this one of the wallet's own scripts (not a swap contract)?
    pub fn is_own(&self, script: &ScriptBuf) -> bool {
        lock(&self.shared.scan).is_own(script)
    }

    /// Like `utxos`, but with the spent outputs too.
    pub fn outputs(&self) -> Vec<ChainUtxo> {
        let tip = self.verified_tip().0;
        lock(&self.shared.scan)
            .outputs()
            .map(|(op, u)| ChainUtxo { outpoint: *op, value: u.value, script_pubkey: u.script.clone(), height: Some(u.height), confirmations: tip.saturating_sub(u.height) + 1, coinbase: u.coinbase })
            .collect()
    }

    /// Transactions that touched the wallet, oldest first.
    pub fn history(&self) -> Vec<TxRecord> {
        lock(&self.shared.scan).history().to_vec()
    }

    /// Is this output one of the wallet's, and not yet spent in a block we have read?
    pub fn is_unspent(&self, outpoint: &dex_chain::OutPoint) -> bool {
        lock(&self.shared.scan).utxos.get(outpoint).is_some_and(|u| u.spent.is_none())
    }

    /// The value of a wallet output we have seen (spent or not).
    pub fn value_of(&self, outpoint: &dex_chain::OutPoint) -> Option<u64> {
        lock(&self.shared.scan).utxos.get(outpoint).map(|u| u.value.0)
    }

    pub fn is_watched(&self, script: &ScriptBuf) -> bool {
        lock(&self.shared.scan).is_watched(script)
    }

    /// The best tip's height, verified or not: for progress, never for confirmations (see `confirmations_at`).
    pub fn tip_height(&self) -> u32 {
        lock(&self.shared.chain).tip_height()
    }

    /// Confirmations of a block at `height`, counted from the verified tip (0 if it is above it).
    pub fn confirmations_at(&self, height: u32) -> u32 {
        (self.verified_tip().0 + 1).saturating_sub(height)
    }

    /// The best-chain header at `height`, if this client holds it.
    pub fn header_at(&self, height: u32) -> Option<crate::BlockHeader> {
        lock(&self.shared.chain).header_at(height)
    }

    /// The height of the block that paid a watched output (spent or not), if the scan has read it.
    pub fn output_height(&self, outpoint: &dex_chain::OutPoint) -> Option<u32> {
        lock(&self.shared.scan).utxos.get(outpoint).map(|u| u.height)
    }

    /// A connection of its own to one of the connected peers, to download many blocks over (ask for
    /// hashes from `header_at`; `Peer::get_blocks` checks each block against its hash). `skip` moves
    /// on to other peers after one has failed.
    pub async fn block_peer(&self, skip: usize) -> Result<Peer, SpvError> {
        let mut addrs: Vec<SocketAddr> = lock(&self.shared.peers).keys().copied().collect();
        addrs.sort_unstable();
        let mut last = SpvError::NoPeers(self.params.coin.ticker());
        for i in 0..addrs.len().min(3) {
            match Peer::connect(addrs[(skip + i) % addrs.len()], self.params, REQUEST_WAIT).await {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Downloads the best-chain block at `height` from a connected peer (a few are tried). The block is checked against
    /// the header we hold: same hash, and its transactions hash to the header's merkle root.
    pub async fn fetch_block(&self, height: u32) -> Result<crate::Block, SpvError> {
        let hash = lock(&self.shared.chain).hash_at(height).ok_or_else(|| SpvError::Invalid("that block is not on our chain".into()))?;
        let addrs: Vec<SocketAddr> = lock(&self.shared.peers).keys().copied().take(3).collect();
        let mut last = SpvError::Invalid("no peer to ask".into());
        for addr in addrs {
            match Peer::connect(addr, self.params, REQUEST_WAIT).await {
                Ok(mut p) => match p.get_block(hash).await {
                    Ok(b) => return Ok(b),
                    Err(e) => last = e,
                },
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Chain events: new tips, reorgs, and wallet or watched transactions confirmed or removed by a reorg.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ChainEvent> {
        self.shared.events.subscribe()
    }

    /// The best tip as (height, hash, chain time for timelocks).
    pub fn tip(&self) -> (u32, Hash32, u32) {
        let c = lock(&self.shared.chain);
        (c.tip_height(), c.tip_hash(), c.chain_time())
    }

    /// The block dexd trusts for decisions: the best block at the verified height (on proof-of-stake coins, one that
    /// enough different peers delivered), as (height, hash, chain time).
    pub fn verified_tip(&self) -> (u32, Hash32, u32) {
        let verified = lock(&self.shared.status).verified_height;
        let c = lock(&self.shared.chain);
        let height = verified.clamp(c.base_height(), c.tip_height());
        let hash = c.hash_at(height).unwrap_or_else(|| c.tip_hash());
        (height, hash, c.chain_time_at(&hash).unwrap_or(0))
    }

    /// How many peers are announcing unconfirmed transactions to us now (none while no swap is open).
    pub fn mempool_peers(&self) -> usize {
        self.shared.mempool_peers.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// An unconfirmed transaction that spends a watched output, if the mempool watcher saw one. Never final: it may be
    /// replaced or dropped.
    pub fn mempool_spend_of(&self, outpoint: &dex_chain::OutPoint) -> Option<dex_chain::Tx> {
        lock(&self.shared.mempool).spend_of(outpoint).cloned()
    }

    /// Every unconfirmed transaction seen spending a watched output (more than one when peers announced different ones).
    pub fn mempool_spends_of(&self, outpoint: &dex_chain::OutPoint) -> Vec<dex_chain::Tx> {
        lock(&self.shared.mempool).spends_of(outpoint).into_iter().cloned().collect()
    }

    /// The confirmed transaction that spent a watched output, with its height.
    pub fn spend_of(&self, outpoint: &dex_chain::OutPoint) -> Option<(dex_chain::Tx, u32)> {
        lock(&self.shared.scan).spend_of(outpoint).cloned()
    }

    /// Announces a transaction to up to four connected peers at the same time. Returns how many asked for it.
    /// Fails if none did (no peers, or all refused or timed out).
    ///
    /// `NoPeers` and `NotSent` mean that it certainly reached nobody; with any other error it may have.
    pub async fn broadcast(&self, tx: &dex_chain::Tx) -> Result<usize, SpvError> {
        let addrs: Vec<SocketAddr> = lock(&self.shared.peers).keys().copied().take(4).collect();
        if addrs.is_empty() {
            return Err(SpvError::NoPeers(self.params.coin.ticker()));
        }
        let mut set = tokio::task::JoinSet::new();
        let handed_over = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for addr in addrs {
            let (params, tx, handed_over) = (self.params, tx.clone(), handed_over.clone());
            // one overall limit per peer: a slow or stalling peer must never hold up a claim or refund
            set.spawn(async move {
                let send = async {
                    let mut peer = Peer::connect(addr, params, Duration::from_secs(10)).await?;
                    peer.announce_tx_noting(&tx, &handed_over).await
                };
                tokio::time::timeout(BROADCAST_WAIT, send).await.map_err(|_| SpvError::Timeout("the transaction request"))?
            });
        }
        let mut ok = 0;
        while let Some(r) = set.join_next().await {
            if matches!(r, Ok(Ok(()))) {
                ok += 1;
            }
        }
        match ok {
            0 if handed_over.load(std::sync::atomic::Ordering::SeqCst) => Err(SpvError::Timeout("any peer confirming the transaction")),
            0 => Err(SpvError::NotSent(self.params.coin.ticker())),
            n => Ok(n),
        }
    }

    /// Listens for unconfirmed payments to `scripts` until the result is dropped. It downloads what the network is
    /// announcing, so it is for while someone is waiting for a payment. Payments announced before are not seen. Must be
    /// called inside the runtime.
    pub fn listen(&self, scripts: Vec<bitcoin::ScriptBuf>) -> Listening {
        let heard = Arc::new(Heard::default());
        let scripts = Arc::new(scripts.into_iter().collect::<HashSet<_>>());
        let mut tasks = tokio::task::JoinSet::new();
        for slot in 0..LISTEN_PEERS {
            tasks.spawn(listen_worker(self.shared.clone(), heard.clone(), scripts.clone(), slot));
        }
        Listening { heard, _tasks: tasks }
    }

    /// The lowest block the scan can read: the chain's checkpoint.
    pub fn scan_floor(&self) -> u32 {
        lock(&self.shared.chain).base_height()
    }
}

struct PeerView {
    group: u64,
    height: u32,
    /// The newest block this peer has delivered or confirmed it has.
    served_tip: Option<Hash32>,
    /// The peer's clock minus ours when it greeted us (seconds).
    time_offset: i64,
    /// The peer says it serves compact filters.
    filters: bool,
}

struct Shared {
    params: &'static ChainParams,
    /// Seconds added to this computer's clock when judging header times, so a test can move time forward (see
    /// `SyncHandle::advance_clock`). Zero in dexd itself.
    clock_skew: std::sync::atomic::AtomicU32,
    cfg: SyncConfig,
    chain: Mutex<HeaderChain>,
    /// The block up to which the headers are in the cache file, once this run has written it.
    saved_to: Mutex<Option<(u32, Hash32)>>,
    peers: Mutex<HashMap<SocketAddr, PeerView>>,
    /// Groups with a connection or a connection attempt in progress.
    busy_groups: Mutex<HashSet<u64>>,
    status: Mutex<SyncStatus>,
    scan: Mutex<ScanState>,
    /// Unconfirmed spends of watched outputs, from the mempool watcher.
    mempool: Mutex<crate::mempool::MempoolView>,
    /// Peers the mempool watcher is connected to now.
    mempool_peers: std::sync::atomic::AtomicUsize,
    /// Wakes the mempool watcher when a swap's contract starts to be watched.
    contract_opened: tokio::sync::Notify,
    events: tokio::sync::broadcast::Sender<ChainEvent>,
    /// Peers turned away because their software is older than the chain's minimum (`ChainParams::min_peer_software`).
    refused_software: std::sync::atomic::AtomicUsize,
    /// The last blocks were chosen by compact filters rather than all read.
    using_filters: std::sync::atomic::AtomicBool,
    /// The wallet scan has stopped moving (see `StallWatch`): shown as a warning.
    scan_stalled: std::sync::atomic::AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Network group: /16 for IPv4, /32 for IPv6.
pub fn netgroup(ip: IpAddr) -> u64 {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            ((o[0] as u64) << 8) | o[1] as u64
        }
        IpAddr::V6(a) => {
            let o = a.octets();
            (1 << 40) | u32::from_be_bytes([o[0], o[1], o[2], o[3]]) as u64
        }
    }
}

fn now_secs() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0)
}

/// Where the chain is followed from: the newest checkpoint at or below `start`, or the newest checkpoint of all.
fn start_checkpoint(params: &ChainParams, start: Option<u32>) -> (u32, Hash32) {
    start.map_or_else(|| params.newest_checkpoint(), |h| params.checkpoint_at_or_below(h))
}

/// A header chain rooted at the checkpoint, with the headers saved for that checkpoint (if any) added back.
fn chain_from(params: &'static ChainParams, base_height: u32, base_hash: Hash32, cache: Option<&std::path::Path>) -> HeaderChain {
    let mut chain = HeaderChain::new(params, base_height, base_hash);
    if let Some(path) = cache {
        let saved = crate::cache::load(path, params, &base_hash);
        let n = saved.len();
        // every saved header is checked again as if a peer had sent it
        for batch in saved.chunks(2000) {
            if let Err(e) = chain.add_saved_headers(batch, now_secs()) {
                tracing::warn!("{}: saved headers stop being valid ({e}); the rest is downloaded again", params.coin.ticker());
                break;
            }
        }
        if n > 0 {
            tracing::info!("{}: {} saved headers loaded, tip {}", params.coin.ticker(), dex_types::thousands(chain.len() as u64 - 1), dex_types::thousands(chain.tip_height().into()));
        }
    }
    chain
}

/// Starts following `params`' chain in the background. Must be called inside a tokio runtime.
pub fn spawn(params: &'static ChainParams, cfg: SyncConfig) -> SyncHandle {
    let (base_height, base_hash) = start_checkpoint(params, cfg.start_height);
    let chain = chain_from(params, base_height, base_hash, cfg.cache_path.as_deref());
    let start_tip = chain.tip_height();
    let shared = Arc::new(Shared {
        params,
        cfg,
        chain: Mutex::new(chain),
        saved_to: Mutex::default(),
        peers: Mutex::new(HashMap::new()),
        busy_groups: Mutex::new(HashSet::new()),
        scan: Mutex::new(ScanState::default()),
        mempool: Mutex::new(crate::mempool::MempoolView::default()),
        mempool_peers: Default::default(),
        contract_opened: Default::default(),
        events: tokio::sync::broadcast::channel(256).0,
        refused_software: Default::default(),
        scan_stalled: Default::default(),
        using_filters: Default::default(),
        clock_skew: std::sync::atomic::AtomicU32::new(0),
        status: Mutex::new(SyncStatus { state: "starting", peers: 0, tip_height: start_tip, verified_height: base_height, peer_height: 0, progress: 0.0, swaps_paused: false, scanned_height: None, scan_from: 0, scan_active: false, warnings: vec![] }),
    });
    tokio::spawn(manage(shared.clone()));
    tokio::spawn(scan_task(shared.clone()));
    tokio::spawn(save_task(shared.clone()));
    if shared.cfg.mempool {
        tokio::spawn(mempool_task(shared.clone()));
    }
    SyncHandle { params, shared }
}

/// One connection of a listener, to a peer of its own network group, moving on when it fails.
async fn listen_worker(s: Arc<Shared>, heard: Arc<Heard>, scripts: Arc<HashSet<bitcoin::ScriptBuf>>, slot: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut next = slot;
    loop {
        let mut free: Vec<(u64, SocketAddr)> = lock(&s.peers).iter().map(|(a, v)| (v.group, *a)).collect();
        free.sort();
        free.dedup_by_key(|(g, _)| *g);
        // the workers start at different places and step past each other, so they use different groups
        let Some(&(_, addr)) = free.get(next % free.len().max(1)) else {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        next += LISTEN_PEERS;
        if let Ok(mut peer) = Peer::connect_with(addr, s.params, Duration::from_secs(600), true).await {
            heard.connected.fetch_add(1, Relaxed);
            let take = |tx: dex_chain::Tx| {
                let value = tx.outputs.iter().filter(|o| scripts.contains(&o.script_pubkey)).fold(0u64, |t, o| t.saturating_add(o.value.0));
                if value == 0 {
                    return;
                }
                let found = Incoming { txid: tx.txid(s.params), value };
                let mut list = lock(&heard.found);
                if list.len() < MAX_INCOMING && !list.contains(&found) {
                    list.push(found);
                }
            };
            let _ = mempool_session(&s, &mut peer, &heard.asked, take).await;
            heard.connected.fetch_sub(1, Relaxed);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Watches the transactions peers announce for spends of swap contracts, on a connection of its own that asks the peer to
/// relay. Only while a contract is open: a busy network announces hundreds of megabytes a day, and nothing but a swap
/// looks at them. A swap watches its contracts before anything is paid into them, long before a claim can show the
/// secret. Best effort: if no peer relays, spends are still found when they are mined.
async fn mempool_task(s: Arc<Shared>) {
    let in_use: Arc<Mutex<HashSet<u64>>> = Arc::default();
    let mut set = tokio::task::JoinSet::new();
    for slot in 0..MEMPOOL_PEERS {
        set.spawn(mempool_worker(s.clone(), in_use.clone(), slot));
    }
    while set.join_next().await.is_some() {}
}

/// One mempool connection at a time, to a peer in a network group no other worker is using.
async fn mempool_worker(s: Arc<Shared>, in_use: Arc<Mutex<HashSet<u64>>>, slot: usize) {
    let coin = s.params.coin.ticker();
    let mut next = slot;
    loop {
        if !contract_open(&s) {
            lock(&s.mempool).expire(u64::from(s.now()));
            // the time limit is for a contract opened just before we started to wait
            let _ = tokio::time::timeout(CONTRACT_POLL, s.contract_opened.notified()).await;
            continue;
        }
        let pick = {
            let peers = lock(&s.peers);
            let mut used = lock(&in_use);
            let mut free: Vec<(SocketAddr, u64)> = peers.iter().map(|(a, v)| (*a, v.group)).filter(|(_, g)| !used.contains(g)).collect();
            free.sort();
            let pick = (!free.is_empty()).then(|| free[next % free.len()]);
            if let Some((_, g)) = pick {
                used.insert(g);
            }
            pick
        };
        let Some((addr, group)) = pick else {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        };
        next += 1;
        // a swap is waiting for this: a peer that does not answer is given up soon, but one that has nothing to announce is kept
        match Peer::connect_with(addr, s.params, REQUEST_WAIT, true).await {
            Ok(mut peer) => {
                peer.set_wait(Duration::from_secs(600));
                tracing::debug!("{coin}: watching the mempool through {addr}");
                // each connection has its own: the spends kept are told apart by who announced them
                let asked = Mutex::new(Asked::default());
                let take = |tx: dex_chain::Tx| {
                    let txid = tx.txid(s.params);
                    let scan = lock(&s.scan);
                    let kept = lock(&s.mempool).consider(&tx, txid, group, |script| scan.is_watched(script), |op| scan.utxos.get(op).is_some_and(|u| u.spent.is_none()), u64::from(s.now()));
                    if kept {
                        tracing::debug!("{}: unconfirmed spend of a watched output: {txid}", s.params.coin.ticker());
                    }
                };
                let on = Counted::new(&s.mempool_peers);
                tokio::select! {
                    r = mempool_session(&s, &mut peer, &asked, take) => {
                        if let Err(e) = r {
                            tracing::debug!("{coin}: mempool watch on {addr} ended: {e}");
                        }
                    }
                    () = contracts_closed(&s) => tracing::debug!("{coin}: no swap is open: the mempool is not watched"),
                }
                drop(on);
            }
            Err(e) => tracing::debug!("{coin}: mempool watch cannot connect to {addr}: {e}"),
        }
        lock(&in_use).remove(&group);
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Is a swap (or a watcher's job) open with a contract on this chain?
fn contract_open(s: &Shared) -> bool {
    lock(&s.scan).contract_floor().is_some()
}

/// Returns once no contract is open.
async fn contracts_closed(s: &Shared) {
    while contract_open(s) {
        tokio::time::sleep(CONTRACT_POLL).await;
    }
}

/// Counts one for as long as it lives, however the work it stands for ends.
struct Counted<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> Counted<'a> {
    fn new(n: &'a std::sync::atomic::AtomicUsize) -> Counted<'a> {
        n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Counted(n)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How many announced transactions a connection remembers. Peers announce each one once; this only saves asking twice within
/// some minutes, and one that is forgotten is just read again. (100,000 of them took 8 MB for every connection.)
const MAX_ASKED: usize = 5_000;

/// Announced transactions already asked for, the oldest forgotten first.
#[derive(Default)]
struct Asked {
    ids: HashSet<Hash32>,
    order: std::collections::VecDeque<Hash32>,
}

impl Asked {
    fn note(&mut self, id: Hash32) -> bool {
        if !self.ids.insert(id) {
            return false;
        }
        self.order.push_back(id);
        if self.order.len() > MAX_ASKED
            && let Some(old) = self.order.pop_front()
        {
            self.ids.remove(&old);
        }
        true
    }
}

/// An unconfirmed payment to a script being listened for. Only that a peer announced it: nothing is checked, so it is
/// something to show, never money to count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub txid: dex_chain::Txid,
    pub value: u64,
}

/// The most payments one listener remembers.
const MAX_INCOMING: usize = 50;
/// Connections a listener keeps; they share what has been asked for, so each transaction is fetched once.
const LISTEN_PEERS: usize = 2;

#[derive(Default)]
struct Heard {
    asked: Mutex<Asked>,
    found: Mutex<Vec<Incoming>>,
    connected: std::sync::atomic::AtomicUsize,
}

/// Listening for unconfirmed payments (see `SyncHandle::listen`). Dropping it closes the connections.
pub struct Listening {
    heard: Arc<Heard>,
    _tasks: tokio::task::JoinSet<()>,
}

impl Listening {
    pub fn found(&self) -> Vec<Incoming> {
        lock(&self.heard.found).clone()
    }

    /// How many peers are announcing to us now.
    pub fn connected(&self) -> usize {
        self.heard.connected.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Reads announcements from one peer until the connection fails, handing each transaction to `take`.
async fn mempool_session(s: &Arc<Shared>, peer: &mut Peer, asked: &Mutex<Asked>, mut take: impl FnMut(dex_chain::Tx)) -> Result<(), SpvError> {
    use crate::wire::{MSG_TX, parse_inv};
    // at most this many transactions are fetched in a window of 10 seconds, so a busy network cannot swamp us
    let (mut window_start, mut fetched) = (Instant::now(), 0usize);
    let mut last_expire = Instant::now();
    loop {
        let m = peer.receive().await?;
        match m.command.as_str() {
            "inv" => {
                let Ok(items) = parse_inv(&m.payload) else { continue };
                if window_start.elapsed() >= Duration::from_secs(10) {
                    (window_start, fetched) = (Instant::now(), 0);
                }
                let mut want = Vec::new();
                for (kind, id) in items {
                    if kind == MSG_TX && want.len() < 100 && fetched + want.len() < 1500 && lock(asked).note(id) {
                        want.push(id);
                    }
                }
                fetched += want.len();
                if !want.is_empty() {
                    peer.request_txs(&want).await?;
                }
            }
            "tx" => {
                // a transaction we cannot read (extension blocks, formats we do not know) is simply not interesting
                let Ok(tx) = dex_chain::Tx::deserialize(&m.payload, s.params) else { continue };
                take(tx);
            }
            _ => {}
        }
        if last_expire.elapsed() >= Duration::from_secs(60) {
            last_expire = Instant::now();
            lock(&s.mempool).expire(u64::from(s.now()));
        }
    }
}

/// Saves the header chain whenever its tip has moved (checked every 20 seconds).
async fn save_task(shared: Arc<Shared>) {
    if shared.cfg.cache_path.is_none() {
        return;
    }
    let mut tip = lock(&shared.chain).tip_hash();
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let now = lock(&shared.chain).tip_hash();
        if now != tip && shared.save_headers() {
            tip = now;
        }
    }
}

impl Shared {
    /// Brings the saved headers up to date. New headers are added to the end of the file; the whole file is written only
    /// the first time and when the best chain moved to another branch. (Writing all of it for every block cost 5 GB of
    /// disk writes a day.) Returns whether the file is up to date.
    fn save_headers(&self) -> bool {
        let Some(path) = &self.cfg.cache_path else { return false };
        // held throughout, so two savers cannot mix their writes
        let mut saved = lock(&self.saved_to);
        let (tip, bytes, whole) = {
            let c = lock(&self.chain);
            let tip = (c.tip_height(), c.tip_hash());
            match *saved {
                Some(s) if s == tip => return true,
                Some((h, hash)) if c.hash_at(h) == Some(hash) => (tip, crate::cache::part(c.headers_above(h)), false),
                _ if tip.0 == c.base_height() => return true, // nothing to save yet
                _ => (tip, crate::cache::whole(&c.base_hash(), c.headers_above(c.base_height())), true),
            }
        };
        let done = if whole { crate::cache::write(path, &bytes) } else { crate::cache::append(path, &bytes) };
        // after a failure we do not know what the file holds: write all of it next time
        *saved = done.is_ok().then_some(tip);
        if let Err(e) = &done {
            tracing::warn!("{}: cannot save headers: {e}", self.params.coin.ticker());
        }
        done.is_ok()
    }

    /// This computer's clock plus any skew a test added.
    fn now(&self) -> u32 {
        now_secs().saturating_add(self.clock_skew.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Recomputes the status from the chain and the peers. Returns the old and new status for logging.
    fn refresh(&self) -> (SyncStatus, SyncStatus) {
        let mut chain = lock(&self.chain);
        let peers = lock(&self.peers);
        // peers come and go: the branch most of them serve may have changed
        let old_tip = chain.tip_hash();
        self.follow_support(&mut chain, &peers);
        self.announce(&chain, &old_tip);
        let tip = chain.tip_height();
        let base = chain.base_height();
        let mut warnings = Vec::new();

        // how much of our best chain each network group supports (its best peer)
        let mut by_group: HashMap<u64, u32> = HashMap::new();
        let mut conflict = false;
        let depth = self.params.min_confirmations;
        for v in peers.values() {
            let Some(st) = v.served_tip else { continue };
            let Some(sup) = chain.support_height(&st) else { continue };
            let e = by_group.entry(v.group).or_insert(base);
            *e = (*e).max(sup);
            let h = chain.height_of(&st).unwrap_or(0);
            if !chain.on_best_chain(&st) && h >= tip && sup + depth < tip {
                conflict = true;
            }
        }
        let verified = if self.params.pow.is_some() {
            tip // work is checked on every header
        } else {
            let mut sups: Vec<u32> = by_group.values().copied().collect();
            sups.sort_unstable_by(|a, b| b.cmp(a));
            sups.get(self.cfg.quorum.saturating_sub(1)).copied().unwrap_or(base)
        };
        if self.params.pow.is_none() && peers.len() < self.cfg.quorum {
            warnings.push(format!("Waiting for peers: {} of {} needed to confirm blocks are connected.", peers.len(), self.cfg.quorum));
        }
        let mut waiting_for_software = false;
        if let Some(min) = &self.params.min_peer_software
            && peers.len() < self.cfg.quorum
        {
            waiting_for_software = true;
            let refused = self.refused_software.load(std::sync::atomic::Ordering::Relaxed);
            warnings.push(format!(
                "Waiting for up-to-date peers: only {} of {} needed run {} {}.{}.{}.{} or newer ({refused} older ones were turned away, because they may be on a chain the current rules reject). New swaps are paused.",
                peers.len(), self.cfg.quorum, min.name, min.min[0], min.min[1], min.min[2], min.min[3]
            ));
        }
        if self.scan_stalled.load(std::sync::atomic::Ordering::Relaxed) {
            warnings.push(STALL_WARNING.into());
        }
        if conflict {
            warnings.push("Peers disagree about this coin's chain. New swaps are paused until they agree.".into());
        }
        let peer_height = peers.values().map(|v| v.height).max().unwrap_or(0);
        let state = if peers.is_empty() {
            "connecting"
        } else if verified >= tip && (peer_height <= tip + 1 || peer_height == 0) {
            "synced"
        } else {
            "syncing"
        };
        let progress = if state == "synced" {
            1.0
        } else if peer_height > base {
            (tip.saturating_sub(base) as f32 / (peer_height - base) as f32).min(1.0)
        } else {
            0.0
        };
        let (scanned_height, scan_from, scan_active) = {
            let scan = lock(&self.scan);
            (scan.last_scanned().map(|(h, _)| h), scan.first_height(base), !scan.is_idle())
        };
        let new = SyncStatus { state, peers: peers.len(), tip_height: tip, verified_height: verified, peer_height, progress, swaps_paused: conflict || waiting_for_software, scanned_height, scan_from, scan_active, warnings };
        let mut st = lock(&self.status);
        let old = std::mem::replace(&mut *st, new.clone());
        (old, new)
    }

    /// Proof-of-stake chains: points the best chain at the branch most network groups serve (see
    /// `HeaderChain::select_by_support`). Proof-of-work chains keep the most work.
    fn follow_support(&self, chain: &mut HeaderChain, peers: &HashMap<SocketAddr, PeerView>) {
        if self.params.pow.is_none() {
            chain.select_by_support(&served(peers));
        }
    }

    /// Reports how the best tip moved since `old_tip` (new tip, reorg) and returns it.
    fn announce(&self, chain: &HeaderChain, old_tip: &Hash32) -> (bool, Option<crate::chain::Reorg>) {
        let (new_tip, reorg) = chain.changes_since(old_tip);
        if new_tip {
            let _ = self.events.send(ChainEvent::NewTip { height: chain.tip_height(), hash: chain.tip_hash() });
        }
        if let Some(r) = &reorg {
            let _ = self.events.send(ChainEvent::Reorg { fork_height: r.fork_height, old_tip: r.old_tip, new_tip: r.new_tip });
            tracing::warn!("{}: chain reorganised: blocks above {} replaced, tip now {}", self.params.coin.ticker(), r.fork_height, chain.tip_height());
        }
        (new_tip, reorg)
    }

    /// Adds a batch of headers from the peer at `addr` and records it as what that peer serves, then (proof of stake)
    /// lets the peers' agreement pick the best chain, all under one lock: the scan never sees a branch only length chose.
    /// An error means the peer is dropped: its headers were invalid, or it serves a fork deeper than the confirmation
    /// depth that no other group backs while our chain has a quorum.
    fn take_headers(&self, addr: SocketAddr, batch: &[crate::BlockHeader]) -> Result<usize, SpvError> {
        let mut chain = lock(&self.chain);
        let old_tip = chain.tip_hash();
        let added = chain.add_headers(batch, self.now());
        let mut peers = lock(&self.peers);
        if added.is_ok()
            && let (Some(last), Some(v)) = (batch.last(), peers.get_mut(&addr))
        {
            v.served_tip = Some(last.hash());
        }
        self.follow_support(&mut chain, &peers);
        self.announce(&chain, &old_tip);
        let added = added?;
        if let Some(v) = peers.get_mut(&addr)
            && added.added > 0
        {
            v.height = v.height.max(chain.tip_height());
        }
        if self.params.pow.is_none()
            && let Some(st) = peers.get(&addr).and_then(|v| v.served_tip)
        {
            let tip = chain.tip_hash();
            let deep = chain.support_height(&st).is_some_and(|sup| sup + self.params.min_confirmations < chain.tip_height());
            let all = served(&peers);
            if deep && !chain.same_line(&st, &tip) && chain.groups_agreeing(&all, &st) < 2 && chain.groups_agreeing(&all, &tip) >= self.cfg.quorum {
                return Err(SpvError::Invalid("the peer serves a deep fork that no other peer backs".into()));
            }
        }
        Ok(added.added)
    }

    fn log_changes(&self, old: &SyncStatus, new: &SyncStatus) {
        let coin = self.params.coin.ticker();
        if new.verified_height != old.verified_height || new.state != old.state {
            tracing::info!(
                "{coin}: {} | tip {} verified {} | {} peers",
                new.state,
                dex_types::thousands(new.tip_height.into()),
                dex_types::thousands(new.verified_height.into()),
                new.peers
            );
        }
        if new.swaps_paused && !old.swaps_paused {
            tracing::warn!("{coin}: peers disagree about the chain: swaps on {coin} are paused");
        } else if !new.swaps_paused && old.swaps_paused {
            tracing::info!("{coin}: peers agree again: swaps resumed");
        }
    }
}

async fn manage(shared: Arc<Shared>) {
    let coin = shared.params.coin.ticker();
    {
        let c = lock(&shared.chain);
        tracing::info!("{coin}: following the chain from block {} on {}, up to {} peers", dex_types::thousands(c.base_height().into()), shared.params.network, shared.cfg.target_peers);
    }
    let mut pool: Vec<SocketAddr> = Vec::new();
    let mut tried: HashSet<SocketAddr> = HashSet::new();
    let mut last_resolve: Option<Instant> = None;
    let mut scan_log = ScanLog::default();
    let mut stall = StallWatch::default();
    loop {
        let live = lock(&shared.busy_groups).len();
        if live < shared.cfg.target_peers {
            if pool.is_empty() && last_resolve.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                last_resolve = Some(Instant::now());
                if tried.len() > 200 {
                    tried.clear();
                }
                pool = if shared.cfg.connect.is_empty() { candidates(shared.params).await } else { shared.cfg.connect.clone() };
                pool.retain(|a| !tried.contains(a));
                if pool.is_empty() && !tried.is_empty() {
                    // everything we know has been tried: start over (a peer may have been busy or still starting up)
                    tried.clear();
                    pool = if shared.cfg.connect.is_empty() { candidates(shared.params).await } else { shared.cfg.connect.clone() };
                }
                if pool.is_empty() && lock(&shared.peers).is_empty() {
                    lock(&shared.status).warnings = vec!["Cannot find any peers: check your internet connection.".into()];
                }
            }
            // start connections, one per unused network group
            let mut started = 0;
            let mut i = 0;
            while i < pool.len() && live + started < shared.cfg.target_peers {
                let addr = pool[i];
                let group = netgroup(addr.ip());
                if lock(&shared.busy_groups).insert(group) {
                    pool.swap_remove(i);
                    tried.insert(addr);
                    started += 1;
                    let s = shared.clone();
                    tokio::spawn(async move {
                        if let Err(e) = follow_peer(&s, addr, group).await {
                            tracing::debug!("{}: peer {addr}: {e}", s.params.coin.ticker());
                        }
                        lock(&s.peers).remove(&addr);
                        lock(&s.busy_groups).remove(&group);
                    });
                } else {
                    i += 1;
                }
            }
        }
        let (old, new) = shared.refresh();
        shared.log_changes(&old, &new);
        if let Some(line) = scan_log.step(coin, &new, Instant::now()) {
            tracing::info!("{line}");
        }
        let (stalled, line) = stall.step(coin, &new, Instant::now());
        shared.scan_stalled.store(stalled, std::sync::atomic::Ordering::Relaxed);
        if let Some(line) = line {
            if stalled { tracing::warn!("{line}") } else { tracing::info!("{line}") }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Tells the console how far the wallet scan has come. The scan reads whole blocks and can take minutes on coins with
/// a block a minute, and nothing else in the log shows it (the header sync says "synced" long before).
#[derive(Default)]
struct ScanLog {
    started: Option<Instant>,
    last: Option<Instant>,
}

/// A scan more than this many blocks behind the verified tip counts as "reading"; a few blocks behind is normal.
const SCAN_LOG_BEHIND: u32 = 20;

impl ScanLog {
    /// What to tell the console now, if anything.
    fn step(&mut self, coin: &str, st: &SyncStatus, now: Instant) -> Option<String> {
        let first = st.scan_from;
        let total = (st.verified_height + 1).saturating_sub(first);
        let done = st.scanned_height.map_or(0, |h| (h + 1).saturating_sub(first)).min(total);
        let behind = total - done;
        if !st.scan_active {
            self.started = None;
            self.last = None;
            return None;
        }
        // While peers come and go the verified height drops back to the checkpoint and the numbers mean nothing:
        // say nothing, and neither announce nor close a scan on them.
        if st.state != "synced" {
            return None;
        }
        match self.started {
            None if behind >= SCAN_LOG_BEHIND => {
                self.started = Some(now);
                self.last = Some(now);
                Some(format!("{coin}: reading {} blocks for your wallet", dex_types::thousands(total.into())))
            }
            Some(t0) if behind <= 2 => {
                self.started = None;
                self.last = None;
                Some(format!("{coin}: wallet scan finished after {} s: your balance is complete", now.saturating_duration_since(t0).as_secs()))
            }
            Some(_) if self.last.is_none_or(|l| now.saturating_duration_since(l) >= Duration::from_secs(10)) => {
                self.last = Some(now);
                Some(format!(
                    "{coin}: reading blocks for your wallet | {} of {} ({}%)",
                    dex_types::thousands(done.into()),
                    dex_types::thousands(total.into()),
                    u64::from(done) * 100 / u64::from(total.max(1))
                ))
            }
            _ => None,
        }
    }
}

/// What the wallet scan is stuck on is not shown to the user; this is what they are told.
pub const STALL_WARNING: &str = "Reading blocks for your wallet has stopped moving, so your balance and new payments may be out of date. dexd keeps trying other peers; if this stays, restart dexd.";

/// The scan reads a few blocks behind the tip within seconds. If it is behind and has not moved for this long, it is stuck.
const STALL_AFTER: Duration = Duration::from_secs(180);

/// Notices a wallet scan that is behind the chain and not moving. (A scan that is level with the chain is simply
/// waiting for the next block: that is not a stall.)
#[derive(Default)]
struct StallWatch {
    at: Option<u32>,
    since: Option<Instant>,
    stalled: bool,
}

impl StallWatch {
    /// Whether the scan is stuck now, and a line for the log when that changes.
    fn step(&mut self, coin: &str, st: &SyncStatus, now: Instant) -> (bool, Option<String>) {
        let behind = st.scan_active && st.state == "synced" && st.scanned_height.is_some_and(|h| h < st.verified_height);
        if !behind {
            self.at = None;
            self.since = None;
            return (false, self.stalled.then(|| { self.stalled = false; format!("{coin}: the wallet scan is up to date again") }));
        }
        if self.at != st.scanned_height {
            self.at = st.scanned_height;
            self.since = Some(now);
            let log = self.stalled.then(|| format!("{coin}: the wallet scan is moving again"));
            self.stalled = false;
            return (false, log);
        }
        let waited = self.since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        if waited >= STALL_AFTER && !self.stalled {
            self.stalled = true;
            let h = st.scanned_height.unwrap_or(0);
            return (true, Some(format!("{coin}: the wallet scan has not moved for {} s (stuck at block {h} of {}); dexd keeps trying other peers", waited.as_secs(), st.verified_height)));
        }
        (self.stalled, None)
    }
}

/// Reads blocks for the wallet: from the scan start up to the verified tip, a window at a time, from several peers at once.
/// A block is only used if it matches the header at that height on our best chain (the merkle root is
/// checked when the block is parsed).
async fn scan_task(s: Arc<Shared>) {
    let coin = s.params.coin.ticker();
    let mut pool: Vec<Peer> = Vec::new();
    let mut searched: Option<Instant> = None;
    loop {
        // what to read next, after undoing blocks a reorg removed
        let next = {
            let chain = lock(&s.chain);
            let mut scan = lock(&s.scan);
            if scan.is_idle() {
                None
            } else {
                while let Some((h, hash)) = scan.last_scanned() {
                    if chain.hash_at(h) == Some(hash) {
                        break;
                    }
                    tracing::info!("{coin}: scanned block {h} left the chain: undoing it");
                    for txid in scan.rollback(h - 1) {
                        let _ = s.events.send(ChainEvent::TxUnconfirmed { txid });
                    }
                }
                let verified = lock(&s.status).verified_height;
                let height = scan.next_height(chain.base_height());
                chain.hash_at(height).filter(|_| height <= verified).map(|hash| (height, hash))
            }
        };
        let Some((height, hash)) = next else {
            let scanned = lock(&s.scan).last_scanned().map(|(h, _)| h);
            lock(&s.status).scanned_height = scanned;
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };
        if height == 0 {
            let chain = lock(&s.chain);
            let mut scan = lock(&s.scan);
            if chain.hash_at(0) == Some(hash) && scan.next_height(chain.base_height()) == 0 {
                scan.skip_block(0, hash);
            }
            continue;
        }
        // Keep a few connections to different peers, and read a window of blocks at once: one request per connection,
        // several connections side by side. Waiting for the network once per block was the whole cost of a long scan.
        if pool.len() < SCAN_PEERS {
            let have: std::collections::HashSet<SocketAddr> = pool.iter().map(|p| p.info.addr).collect();
            let mut addrs: Vec<(bool, SocketAddr)> = lock(&s.peers).iter().filter(|(a, _)| !have.contains(*a)).map(|(a, v)| (v.filters, *a)).collect();
            addrs.sort_by_key(|(filters, _)| !*filters);
            let addrs = addrs.into_iter().map(|(_, a)| a).take(SCAN_PEERS - pool.len());
            let mut set = tokio::task::JoinSet::new();
            for addr in addrs {
                let params = s.params;
                set.spawn(async move { Peer::connect(addr, params, REQUEST_WAIT).await });
            }
            while let Some(r) = set.join_next().await {
                match r {
                    Ok(Ok(p)) => pool.push(p),
                    Ok(Err(e)) => tracing::debug!("{coin}: scan peer: {e}"),
                    Err(_) => {}
                }
            }
        }
        if searched.is_none_or(|t| t.elapsed() >= FILTER_SEARCH) && find_filter_peers(&s, &mut pool).await {
            searched = Some(Instant::now());
        }
        if pool.is_empty() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let got = match read_by_filters(&s, &mut pool, height).await {
            Some(got) => got,
            None => read_whole_blocks(&s, &mut pool, height).await,
        };
        if got.blocks.is_empty() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        // use them in order, as far as they run on without a gap
        let mut got = got;
        let mut h = height;
        while let Some((hash, block)) = got.blocks.remove(&h) {
            let chain = lock(&s.chain);
            let mut scan = lock(&s.scan);
            // the chain may have moved while we waited: only keep the block if it is still where we expect
            if chain.hash_at(h) != Some(hash) || scan.next_height(chain.base_height()) != h {
                break;
            }
            let Some(block) = block else {
                // left out by its filter, which only holds for the scripts it was matched against
                if scan.scripts_version() != got.scripts_version {
                    break;
                }
                scan.skip_block(h, hash);
                h += 1;
                continue;
            };
            let before = scan.unspent().count();
            let touched = scan.apply_block(h, hash, &block, s.params);
            // mined now: the block scan has them
            lock(&s.mempool).remove_txs(&touched);
            for txid in touched {
                let _ = s.events.send(ChainEvent::TxConfirmed { txid, height: h });
            }
            let after = scan.unspent().count();
            if before != after {
                tracing::debug!("{coin}: block {h} changed the wallet's coins ({before} -> {after} unspent outputs)");
            }
            h += 1;
        }
    }
}

/// The network groups of the pool's peers that serve filters.
fn filter_groups(pool: &[Peer]) -> HashSet<u64> {
    pool.iter().filter(|p| p.info.serves_compact_filters()).map(|p| netgroup(p.info.addr.ip())).collect()
}

/// Makes sure the pool holds enough peers that serve filters, from different networks. Most Bitcoin nodes do not serve
/// them, so the ones met by chance are rarely enough: the seeds are asked for nodes that do (the `x49` names list
/// nodes with the full-node, witness and compact-filter service bits). Returns whether it had to look.
async fn find_filter_peers(s: &Shared, pool: &mut Vec<Peer>) -> bool {
    let needed = s.cfg.quorum.clamp(1, 2);
    let params = s.params;
    // no RDD or DIVI node serves them; and only the peers asked for are used when the configuration names some
    if !matches!(params.coin, CoinId::Btc | CoinId::Ltc) || !s.cfg.connect.is_empty() || filter_groups(pool).len() >= needed {
        return false;
    }
    let mut found: Vec<SocketAddr> = lock(&s.peers).iter().filter(|(_, v)| v.filters).map(|(a, _)| *a).collect();
    for seed in params.dns_seeds {
        if found.len() >= FILTER_CANDIDATES {
            break;
        }
        let name = format!("x49.{seed}");
        if let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((name.as_str(), params.default_port))).await {
            found.extend(addrs.filter(|a| a.is_ipv4()));
        }
    }
    let mut groups = filter_groups(pool);
    let mut set = tokio::task::JoinSet::new();
    for addr in found.into_iter().filter(|a| !groups.contains(&netgroup(a.ip()))).take(FILTER_CANDIDATES) {
        set.spawn(async move { Peer::connect(addr, params, FILTER_CONNECT_WAIT).await });
    }
    while let Some(r) = set.join_next().await {
        if let Ok(Ok(mut p)) = r
            && p.info.serves_compact_filters()
            && p.info.serves_blocks()
            && groups.insert(netgroup(p.info.addr.ip()))
        {
            p.set_wait(REQUEST_WAIT);
            // room is made by letting a peer without filters go
            if pool.len() >= SCAN_PEERS
                && let Some(i) = pool.iter().position(|p| !p.info.serves_compact_filters())
            {
                pool.swap_remove(i);
            }
            pool.push(p);
            if groups.len() >= needed {
                break;
            }
        }
    }
    true
}

/// Blocks ready to be used, by height: `None` for one whose filter shows it holds nothing of ours.
struct Window {
    blocks: std::collections::BTreeMap<u32, (Hash32, Option<crate::Block>)>,
    /// The watched scripts the choice was made for (`ScanState::scripts_version`).
    scripts_version: u64,
}

/// The blocks from `height`, up to `count`, that are verified.
fn verified_run(s: &Shared, height: u32, count: usize, below: Option<u32>) -> Vec<(u32, Hash32)> {
    let mut last = lock(&s.status).verified_height.min(height.saturating_add((count.max(1) - 1) as u32));
    if let Some(floor) = below {
        last = last.min(floor.saturating_sub(1));
    }
    let chain = lock(&s.chain);
    (height..=last).map_while(|h| chain.hash_at(h).map(|x| (h, x))).collect()
}

/// Asks the pool's peers for these blocks, a chunk each, side by side. A peer that fails is dropped, and its blocks are
/// asked for again in a later round.
async fn download(coin: CoinId, pool: &mut Vec<Peer>, wanted: &[(u32, Hash32)]) -> std::collections::BTreeMap<u32, (Hash32, crate::Block)> {
    let mut set = tokio::task::JoinSet::new();
    for chunk in wanted.chunks(scan_chunk(coin)) {
        let Some(mut p) = pool.pop() else { break };
        let chunk = chunk.to_vec();
        set.spawn(async move {
            let hashes: Vec<Hash32> = chunk.iter().map(|c| c.1).collect();
            let r = p.get_blocks(&hashes).await;
            (p, chunk, r)
        });
    }
    let mut got = std::collections::BTreeMap::new();
    while let Some(r) = set.join_next().await {
        let Ok((p, chunk, r)) = r else { continue };
        match r {
            Ok(blocks) => {
                pool.push(p);
                for ((h, hash), b) in chunk.into_iter().zip(blocks) {
                    got.insert(h, (hash, b));
                }
            }
            Err(e) => tracing::debug!("{}: reading blocks from {}: {e}", coin.ticker(), p.info.addr),
        }
    }
    got
}

/// Reads a window of blocks at once: one request per connection, several connections side by side. Waiting for the
/// network once per block was the whole cost of a long scan.
async fn read_whole_blocks(s: &Shared, pool: &mut Vec<Peer>, height: u32) -> Window {
    s.using_filters.store(false, std::sync::atomic::Ordering::Relaxed);
    let wanted = verified_run(s, height, scan_chunk(s.params.coin) * pool.len(), None);
    tracing::debug!("{}: reading {} whole blocks from {height}", s.params.coin.ticker(), wanted.len());
    let got = download(s.params.coin, pool, &wanted).await;
    Window { blocks: got.into_iter().map(|(h, (hash, b))| (h, (hash, Some(b)))).collect(), scripts_version: 0 }
}

/// Uses compact filters to download only the blocks that may touch a watched script. `None` when that cannot be done
/// safely, and every block is to be read instead: a swap contract could be in the block, too few peers serve filters,
/// or they do not agree on them.
async fn read_by_filters(s: &Shared, pool: &mut Vec<Peer>, height: u32) -> Option<Window> {
    let coin = s.params.coin.ticker();
    let (scripts, scripts_version, floor) = {
        let scan = lock(&s.scan);
        (scan.watched_scripts(), scan.scripts_version(), scan.contract_floor())
    };
    if floor.is_some_and(|f| height >= f) {
        return None;
    }
    // one peer from each network group that serves filters, as many as must agree at least
    let needed = s.cfg.quorum.clamp(1, 2);
    let mut groups = HashSet::new();
    let chosen: Vec<usize> = (0..pool.len()).filter(|&i| pool[i].info.serves_compact_filters() && groups.insert(netgroup(pool[i].info.addr.ip()))).collect();
    if chosen.len() < needed {
        return None;
    }
    let run = verified_run(s, height, MAX_FILTERS, floor);
    let stop = run.last()?.1;
    let count = run.len();
    let mut peers: Vec<Peer> = chosen.iter().rev().map(|&i| pool.swap_remove(i)).collect();
    let mut set = tokio::task::JoinSet::new();
    for mut p in peers.drain(..) {
        set.spawn(async move {
            let r = p.get_filter_hashes(height, stop, count).await;
            (p, r)
        });
    }
    let mut answers: Vec<(Peer, FilterHashes)> = Vec::new();
    while let Some(r) = set.join_next().await {
        match r {
            Ok((p, Ok(h))) => answers.push((p, h)),
            Ok((p, Err(e))) => tracing::debug!("{coin}: filter headers from {}: {e}", p.info.addr),
            Err(_) => {}
        }
    }
    let Some(agreed) = agreed(answers.iter().map(|a| &a.1), needed) else {
        if answers.windows(2).any(|w| w[0].1 != w[1].1) {
            tracing::warn!("{coin}: peers disagree about the filters of blocks {height} to {}: reading the blocks", height + count as u32 - 1);
        }
        pool.extend(answers.into_iter().map(|(p, _)| p));
        return None;
    };
    let hashes: Vec<Hash32> = run.iter().map(|r| r.1).collect();
    let (mut server, _) = answers.pop()?;
    pool.extend(answers.into_iter().map(|(p, _)| p));
    let filters = match server.get_filters(height, &hashes).await {
        Ok(f) if f.iter().zip(&agreed.hashes).all(|(f, h)| is_the_filter(f, h)) => f,
        Ok(_) => {
            tracing::warn!("{coin}: {} sent filters that do not match their headers", server.info.addr);
            return None;
        }
        Err(e) => {
            tracing::debug!("{coin}: filters from {}: {e}", server.info.addr);
            return None;
        }
    };
    pool.push(server);
    let matched: Vec<(u32, Hash32)> = run.iter().zip(&filters).filter(|((_, hash), f)| may_touch(f, hash, &scripts)).map(|(r, _)| *r).collect();
    // no more than one round of downloads: the window ends before the first matched block that does not fit in it
    let room = scan_chunk(s.params.coin) * pool.len();
    let end = matched.get(room).map(|m| m.0);
    let mut got = download(s.params.coin, pool, &matched[..matched.len().min(room)]).await;
    let mut blocks = std::collections::BTreeMap::new();
    let mut next_match = matched.iter().peekable();
    for (h, hash) in run {
        if Some(h) == end {
            break;
        }
        if next_match.next_if(|m| m.0 == h).is_some() {
            let Some((_, b)) = got.remove(&h) else { break };
            blocks.insert(h, (hash, Some(b)));
        } else {
            blocks.insert(h, (hash, None));
        }
    }
    tracing::debug!("{coin}: filters for blocks {height} to {}: {} to read", height + count as u32 - 1, matched.len());
    s.using_filters.store(true, std::sync::atomic::Ordering::Relaxed);
    Some(Window { blocks, scripts_version })
}

/// Follows one peer until it fails: feeds its headers into the shared chain and records what it has.
async fn follow_peer(s: &Shared, addr: SocketAddr, group: u64) -> Result<(), SpvError> {
    let mut peer = Peer::connect(addr, s.params, REQUEST_WAIT).await?;
    if !peer.info.serves_blocks() {
        return Err(SpvError::Handshake("the peer does not serve blocks".into()));
    }
    if let Some(min) = &s.params.min_peer_software
        && !min.accepts(&peer.info.user_agent)
    {
        // an older node may follow a chain the current rules reject: do not use it, and say so
        s.refused_software.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Err(SpvError::Handshake(format!("the peer runs {} (needs {} {}.{}.{}.{} or newer)", peer.info.user_agent, min.name, min.min[0], min.min[1], min.min[2], min.min[3])));
    }
    lock(&s.peers).insert(addr, PeerView { group, height: peer.info.start_height.max(0) as u32, served_tip: None, time_offset: peer.info.time_offset, filters: peer.info.serves_compact_filters() });
    tracing::debug!("{}: connected to {addr} ({})", s.params.coin.ticker(), peer.info.user_agent);
    let mut whole = true;
    loop {
        // A peer that has our tip needs only the newest blocks to find its place. The whole locator is a kilobyte, and this
        // is asked of every peer every few seconds.
        let served = lock(&s.peers).get(&addr).and_then(|v| v.served_tip);
        let (locator, root) = {
            let chain = lock(&s.chain);
            whole |= served != Some(chain.tip_hash());
            (if whole { chain.locator() } else { chain.short_locator() }, chain.base_hash())
        };
        let batch = peer.get_headers(&locator).await?;
        if !whole && batch.first().is_some_and(|h| h.prev == root) {
            // it went back further than the short locator reaches: its answer starts at the root, not where it left us
            whole = true;
            continue;
        }
        whole = !batch.is_empty();
        if batch.is_empty() {
            // Nothing after our best block. Does this peer have our tip? Ask with the tip alone: an empty answer means yes.
            let tip = lock(&s.chain).tip_hash();
            let known = lock(&s.peers).get(&addr).and_then(|v| v.served_tip) == Some(tip);
            if !known
                && peer.get_headers(&[tip]).await?.is_empty()
                && let Some(v) = lock(&s.peers).get_mut(&addr)
            {
                v.served_tip = Some(tip);
            }
            tokio::time::sleep(POLL).await;
            continue;
        }
        let added = s.take_headers(addr, &batch)?;
        let (old, new) = s.refresh();
        s.log_changes(&old, &new);
        if added == 0 {
            // All known already: the peer is on another branch that is no better than ours, and says the same until one wins
            tokio::time::sleep(POLL).await;
        }
    }
}

/// Each peer's network group and the newest block it has delivered.
fn served(peers: &HashMap<SocketAddr, PeerView>) -> Vec<(u64, Hash32)> {
    peers.values().filter_map(|v| v.served_tip.map(|t| (v.group, t))).collect()
}

/// Peer addresses to try, from the coin's DNS seeds (IP addresses are accepted as they are), in random order.
async fn candidates(params: &'static ChainParams) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    for seed in params.dns_seeds {
        match tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((*seed, params.default_port))).await {
            Ok(Ok(addrs)) => out.extend(addrs.filter(|a| a.is_ipv4())),
            Ok(Err(e)) => tracing::debug!("{}: seed {seed}: {e}", params.coin.ticker()),
            Err(_) => tracing::debug!("{}: seed {seed}: no answer", params.coin.ticker()),
        }
    }
    out.sort();
    out.dedup();
    let mut r = [0u8; 8];
    for i in (1..out.len()).rev() {
        let _ = getrandom::fill(&mut r);
        out.swap(i, (u64::from_le_bytes(r) % (i as u64 + 1)) as usize);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_status(scanned: Option<u32>, verified: u32, active: bool) -> SyncStatus {
        SyncStatus { state: "synced", peers: 8, tip_height: verified, verified_height: verified, peer_height: verified, progress: 1.0, swaps_paused: false, scanned_height: scanned, scan_from: 1_000, scan_active: active, warnings: vec![] }
    }

    #[test]
    fn announced_transactions_are_asked_for_once_and_the_memory_of_it_stays_small() {
        let id = |n: u32| { let mut h = [0; 32]; h[..4].copy_from_slice(&n.to_le_bytes()); h };
        let mut a = Asked::default();
        for n in 0..50_000 {
            assert!(a.note(id(n)) && !a.note(id(n)));
        }
        assert_eq!((a.ids.len(), a.order.len()), (MAX_ASKED, MAX_ASKED));
        assert!(!a.note(id(49_000)), "still remembered");
        assert!(a.note(id(1)), "long forgotten: asked for again");
        assert!(a.ids.capacity().max(a.order.capacity()) <= 4 * MAX_ASKED);
    }

    #[test]
    fn the_scan_is_reported_when_it_starts_every_ten_seconds_and_when_it_finishes() {
        let (mut log, t0) = (ScanLog::default(), Instant::now());
        let at = |s: u64| t0 + Duration::from_secs(s);
        // no wallet scan running (wallet locked or none): silent, whatever the numbers
        assert_eq!(log.step("DIVI", &scan_status(None, 3_000, false), at(0)), None);
        // a scan with 2,001 blocks to read starts
        assert_eq!(log.step("DIVI", &scan_status(None, 3_000, true), at(1)).as_deref(), Some("DIVI: reading 2,001 blocks for your wallet"));
        // quiet for ten seconds, then a progress line
        assert_eq!(log.step("DIVI", &scan_status(Some(1_099), 3_000, true), at(5)), None);
        assert_eq!(log.step("DIVI", &scan_status(Some(1_499), 3_000, true), at(11)).as_deref(), Some("DIVI: reading blocks for your wallet | 500 of 2,001 (24%)"));
        assert_eq!(log.step("DIVI", &scan_status(Some(1_600), 3_000, true), at(15)), None);
        // caught up (within two blocks): one closing line, then silence
        let done = log.step("DIVI", &scan_status(Some(2_999), 3_000, true), at(31)).unwrap();
        assert!(done.starts_with("DIVI: wallet scan finished after 30 s"), "{done}");
        assert_eq!(log.step("DIVI", &scan_status(Some(3_000), 3_001, true), at(32)), None);
        // a few blocks behind the tip is normal and never reported
        assert_eq!(log.step("DIVI", &scan_status(Some(3_000), 3_015, true), at(40)), None);
    }

    #[test]
    fn peers_coming_and_going_do_not_end_or_restart_the_report() {
        let (mut log, t0) = (ScanLog::default(), Instant::now());
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(log.step("RDD", &scan_status(Some(1_100), 3_000, true), at(0)).is_some());
        // peers drop: the verified height falls back to the checkpoint
        let mut dropped = scan_status(Some(1_100), 1_000, true);
        dropped.state = "connecting";
        assert_eq!(log.step("RDD", &dropped, at(5)), None);
        // peers are back: the report goes on (no second "reading N blocks", no "finished")
        let line = log.step("RDD", &scan_status(Some(1_300), 3_000, true), at(11)).unwrap();
        assert!(line.contains("| 301 of 2,001"), "{line}");
    }

    #[test]
    fn a_scan_that_was_never_far_behind_is_never_announced() {
        let (mut log, t0) = (ScanLog::default(), Instant::now());
        for i in 0..5 {
            assert_eq!(log.step("BTC", &scan_status(Some(1_990 + i), 2_000, true), t0 + Duration::from_secs(i.into())), None);
        }
    }

    use crate::header::BlockHeader;
    use dex_types::{CoinId, Network};

    fn hdr(prev: &Hash32, n: u32) -> BlockHeader {
        BlockHeader { version: 4, prev: *prev, merkle_root: [n as u8; 32], time: 1_000 + n, bits: 0x207fffff, nonce: n, accumulator: None }
    }

    /// An RDD (proof-of-stake) chain of `len` blocks above a root at height 100, with a quorum of 3.
    fn shared_with_chain(len: u32) -> (Shared, Vec<BlockHeader>) {
        let params = dex_chain::params(CoinId::Rdd, Network::Regtest).unwrap();
        let mut chain = HeaderChain::new(params, 100, [9; 32]);
        let mut prev = [9; 32];
        let hs: Vec<_> = (0..len).map(|i| { let h = hdr(&prev, i); prev = h.hash(); h }).collect();
        chain.add_headers(&hs, 2_000_000_000).unwrap();
        let shared = Shared {
            params,
            cfg: SyncConfig { target_peers: 8, quorum: 3, connect: vec![], cache_path: None, start_height: None, mempool: true },
            chain: Mutex::new(chain),
            saved_to: Mutex::default(),
            peers: Mutex::new(HashMap::new()),
            busy_groups: Mutex::new(HashSet::new()),
            scan: Mutex::new(ScanState::default()),
            mempool: Mutex::new(crate::mempool::MempoolView::default()),
            mempool_peers: Default::default(),
            contract_opened: Default::default(),
            events: tokio::sync::broadcast::channel(16).0,
            refused_software: Default::default(),
            scan_stalled: Default::default(),
            using_filters: Default::default(),
            clock_skew: std::sync::atomic::AtomicU32::new(0),
            status: Mutex::new(SyncStatus { state: "starting", peers: 0, tip_height: 100, verified_height: 100, peer_height: 0, progress: 0.0, swaps_paused: false, scanned_height: None, scan_from: 0, scan_active: false, warnings: vec![] }),
        };
        (shared, hs)
    }

    fn peer(s: &Shared, n: u8, group: u64, tip: Option<Hash32>) {
        lock(&s.peers).insert(format!("10.0.0.{n}:1").parse().unwrap(), PeerView { group, height: 0, served_tip: tip, time_offset: 0, filters: false });
    }

    #[test]
    fn a_wallet_being_read_again_is_never_reported_as_read() {
        let (s, _) = shared_with_chain(5);
        lock(&s.scan).watch(&[bitcoin::ScriptBuf::from_bytes(vec![0x51])], 0, true);
        lock(&s.scan).skip_block(0, [0; 32]);
        lock(&s.status).scanned_height = Some(100); // what the last look had found
        let h = SyncHandle { params: s.params, shared: Arc::new(s) };
        assert_eq!(h.status().scanned_height, Some(0), "the scan's own height, not the kept one");
        h.watch(&[bitcoin::ScriptBuf::from_bytes(vec![0x52])], 0, true);
        assert_eq!(h.status().scanned_height, None, "the scan has started again: the wallet looks empty, and is not read");
    }

    #[test]
    fn the_start_can_move_back_to_an_older_checkpoint_and_forward_again() {
        let base = dex_chain::params(CoinId::Rdd, Network::Regtest).unwrap();
        let cps: &'static [(u32, Hash32)] = Box::leak(Box::new([(100, [1; 32]), (200, [2; 32]), (300, [3; 32])]));
        let params: &'static ChainParams = Box::leak(Box::new(ChainParams { checkpoints: cps, ..*base }));
        assert_eq!(start_checkpoint(params, None), (300, [3; 32]), "the newest by default");
        assert_eq!(start_checkpoint(params, Some(250)), (200, [2; 32]), "the newest at or below the height asked for");
        assert_eq!(start_checkpoint(params, Some(200)), (200, [2; 32]));
        assert_eq!(start_checkpoint(params, Some(99)), (0, params.genesis_hash), "below every checkpoint: the genesis block");

        let (s, _) = shared_with_chain(5);
        let s = Shared { params, ..s };
        *lock(&s.chain) = HeaderChain::new(params, 300, [3; 32]);
        lock(&s.scan).watch(&[bitcoin::ScriptBuf::from_bytes(vec![0x51])], 0, true);
        let generation = lock(&s.scan).generation();
        let h = SyncHandle { params, shared: Arc::new(s) };
        assert_eq!(h.restart_from(Some(250)), 200);
        assert_eq!(h.scan_floor(), 200);
        assert_eq!(lock(&h.shared.chain).base_hash(), [2; 32]);
        assert!(lock(&h.shared.scan).generation() > generation, "the scan starts again from the new floor");
        assert_eq!(lock(&h.shared.scan).watched_count(), 1, "the wallet's scripts are still watched");
        assert_eq!(h.restart_from(None), 300);
        assert_eq!(h.scan_floor(), 300);
        assert_eq!(h.restart_from(Some(0)), 0);
        assert_eq!(lock(&h.shared.chain).base_hash(), params.genesis_hash);
    }

    #[test]
    fn proof_of_stake_blocks_need_peers_from_three_groups() {
        let (s, hs) = shared_with_chain(50); // heights 101..=150
        let h = |height: u32| hs[(height - 101) as usize].hash();
        assert_eq!(s.refresh().1.verified_height, 100, "no peers: nothing beyond the checkpoint");
        peer(&s, 1, 1, Some(h(150)));
        peer(&s, 2, 2, Some(h(150)));
        let st = s.refresh().1;
        assert_eq!(st.verified_height, 100, "two groups are not enough");
        assert!(st.warnings.iter().any(|w| w.contains("Waiting for peers")));
        peer(&s, 3, 2, Some(h(150))); // a second peer in group 2 does not count again
        assert_eq!(s.refresh().1.verified_height, 100);
        peer(&s, 4, 3, Some(h(120)));
        assert_eq!(s.refresh().1.verified_height, 120, "the third group has only seen block 120");
        peer(&s, 5, 3, Some(h(140)));
        assert_eq!(s.refresh().1.verified_height, 140, "the best peer of each group counts");
        peer(&s, 6, 4, None);
        assert_eq!(s.refresh().1.verified_height, 140, "a peer that has delivered nothing supports nothing");
    }

    #[test]
    fn a_deep_conflicting_chain_pauses_swaps() {
        let (s, hs) = shared_with_chain(50);
        let h = |height: u32| hs[(height - 101) as usize].hash();
        for (i, g) in [1u64, 2, 3].into_iter().enumerate() {
            peer(&s, i as u8 + 1, g, Some(h(150)));
        }
        // a rival chain forking at height 110 (40 blocks deep, well beyond the 30-block confirmation depth) and as long as ours
        let mut prev = h(110);
        let rival: Vec<_> = (0..40u32).map(|i| { let x = hdr(&prev, 1_000 + i); prev = x.hash(); x }).collect();
        {
            let mut c = lock(&s.chain);
            c.add_headers(&rival, 2_000_000_000).unwrap();
            assert_eq!(c.tip_height(), 150, "equal length: our chain stays best");
        }
        peer(&s, 9, 9, Some(rival.last().unwrap().hash()));
        let st = s.refresh().1;
        assert!(st.swaps_paused, "{st:?}");
        assert!(st.warnings.iter().any(|w| w.contains("disagree")));
        // a rival that forks only 5 blocks back is an ordinary reorg, not a pause
        lock(&s.peers).remove(&"10.0.0.9:1".parse().unwrap());
        let mut prev = h(145);
        let shallow: Vec<_> = (0..5u32).map(|i| { let x = hdr(&prev, 2_000 + i); prev = x.hash(); x }).collect();
        lock(&s.chain).add_headers(&shallow, 2_000_000_000).unwrap();
        peer(&s, 9, 9, Some(shallow.last().unwrap().hash()));
        assert!(!s.refresh().1.swaps_paused);
    }

    fn addr(n: u8) -> SocketAddr {
        format!("10.0.0.{n}:1").parse().unwrap()
    }

    /// `len` headers after `prev`, with distinct contents (`salt`) and rising times.
    fn branch(prev: Hash32, len: u32, salt: u32) -> Vec<BlockHeader> {
        let mut prev = prev;
        (0..len).map(|i| { let x = hdr(&prev, salt + i); prev = x.hash(); x }).collect()
    }

    #[test]
    fn saved_headers_are_added_to_and_rewritten_only_when_the_branch_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.bin");
        let (mut s, hs) = shared_with_chain(10);
        s.cfg.cache_path = Some(path.clone());
        let same = |s: &Shared| {
            let c = lock(&s.chain);
            std::fs::read(&path).unwrap() == crate::cache::whole(&c.base_hash(), c.headers_above(c.base_height()))
        };
        assert!(s.save_headers() && same(&s), "the first save writes it all");

        // new blocks are added to the end: a mark put at the start of the file (its magic) stays as it is
        let mark = |b: u8| {
            let mut f = std::fs::read(&path).unwrap();
            f[0] = b;
            std::fs::write(&path, f).unwrap();
        };
        mark(b'?');
        let a = hdr(&hs[9].hash(), 50);
        let b = hdr(&a.hash(), 51);
        lock(&s.chain).add_headers(&[a, b], 2_000_000_000).unwrap();
        assert!(s.save_headers());
        assert_eq!(std::fs::read(&path).unwrap()[0], b'?', "not written again");
        mark(b'D');
        assert!(same(&s), "the same bytes as a whole file");
        assert!(s.save_headers() && same(&s), "nothing new: nothing added");

        // another, longer branch from block 8: the end of the file is wrong now, so all of it is written
        let mut prev = hs[7].hash();
        let fork: Vec<_> = (0..8).map(|i| { let h = hdr(&prev, 100 + i); prev = h.hash(); h }).collect();
        lock(&s.chain).add_headers(&fork, 2_000_000_000).unwrap();
        assert_eq!(lock(&s.chain).tip_hash(), prev, "the fork is the best chain");
        assert!(s.save_headers() && same(&s));

        // the file went away: that save fails, the next one writes it all
        std::fs::remove_file(&path).unwrap();
        lock(&s.chain).add_headers(&[hdr(&prev, 200)], 2_000_000_000).unwrap();
        assert!(!s.save_headers());
        assert!(s.save_headers() && same(&s));

        // and what is there loads as the same chain, even when the last header was cut off half way
        let tip = lock(&s.chain).tip_height();
        assert_eq!(chain_from(s.params, 100, [9; 32], Some(&path)).tip_height(), tip);
        let f = std::fs::read(&path).unwrap();
        std::fs::write(&path, &f[..f.len() - 30]).unwrap();
        assert_eq!(chain_from(s.params, 100, [9; 32], Some(&path)).tip_height(), tip - 1);
    }

    fn reorgs(rx: &mut tokio::sync::broadcast::Receiver<ChainEvent>) -> usize {
        std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(e, ChainEvent::Reorg { .. })).count()
    }

    #[test]
    fn one_peer_with_a_longer_invented_chain_cannot_take_over() {
        let (s, hs) = shared_with_chain(50); // heights 101..=150, served by three groups
        let h = |height: u32| hs[(height - 101) as usize].hash();
        for g in 1..=3u8 {
            peer(&s, g, g as u64, Some(h(150)));
        }
        assert_eq!(s.refresh().1.verified_height, 150);
        let all = |c: &HeaderChain| c.headers_above(c.base_height()).map(<[u8]>::to_vec).collect::<Vec<_>>();
        let saved = all(&lock(&s.chain));
        let mut rx = s.events.subscribe();
        // without proof of work, headers cost nothing: 2,000 of them forking right at the checkpoint
        peer(&s, 9, 9, None);
        let fake = branch([9; 32], 2_000, 100_000);
        let r = s.take_headers(addr(9), &fake);
        assert!(r.is_err(), "the peer is dropped: its deep fork has no backing while ours has a quorum");
        let chain = lock(&s.chain);
        assert_eq!((chain.tip_height(), chain.tip_hash()), (150, h(150)), "the real chain stays best");
        assert_eq!(all(&chain), saved, "nothing the scan read is undone, and the header cache saves the real chain");
        drop(chain);
        assert_eq!(reorgs(&mut rx), 0);
        lock(&s.peers).remove(&addr(9));
        let st = s.refresh().1;
        assert_eq!((st.verified_height, st.swaps_paused), (150, false), "{st:?}");
    }

    #[test]
    fn invented_blocks_on_top_of_the_real_tip_give_way_to_the_real_next_block() {
        let (s, hs) = shared_with_chain(50);
        let h = |height: u32| hs[(height - 101) as usize].hash();
        for g in 1..=3u8 {
            peer(&s, g, g as u64, Some(h(150)));
        }
        peer(&s, 9, 9, None);
        s.take_headers(addr(9), &branch(h(150), 100, 100_000)).unwrap();
        assert_eq!(lock(&s.chain).tip_height(), 250, "extending the agreed tip is not a disagreement (and is not verified)");
        assert_eq!(s.refresh().1.verified_height, 150);
        // the real block 151 arrives from the three honest groups
        let real = branch(h(150), 1, 5_000);
        for g in 1..=3u8 {
            s.take_headers(addr(g), &real).unwrap();
        }
        let chain = lock(&s.chain);
        assert_eq!((chain.tip_height(), chain.tip_hash()), (151, real[0].hash()), "the branch three groups serve wins over the longer one");
        drop(chain);
        assert_eq!(s.refresh().1.verified_height, 151);
    }

    #[test]
    fn confirmations_count_from_the_verified_tip_not_from_invented_blocks() {
        let (s, hs) = shared_with_chain(50);
        let h = |height: u32| hs[(height - 101) as usize].hash();
        for g in 1..=3u8 {
            peer(&s, g, g as u64, Some(h(150)));
        }
        let script = bitcoin::ScriptBuf::from_bytes(vec![0x51]);
        let op = dex_chain::OutPoint { txid: dex_chain::Txid([7; 32]), vout: 0 };
        lock(&s.scan).utxos.insert(op, crate::scan::Utxo { value: dex_types::Amount(5_000), script, height: 140, coinbase: false, spent: None });
        // one peer stacks 100 invented blocks on the agreed tip: the best tip moves to 250, the verified one stays at 150
        peer(&s, 9, 9, None);
        s.take_headers(addr(9), &branch(h(150), 100, 100_000)).unwrap();
        assert_eq!(s.refresh().1.verified_height, 150);
        let handle = SyncHandle { params: s.params, shared: Arc::new(s) };
        assert_eq!(handle.tip_height(), 250);
        let u = handle.utxos();
        assert_eq!((u.len(), u[0].confirmations), (1, 11), "blocks 140..=150, not 111");
        assert_eq!((handle.confirmations_at(150), handle.confirmations_at(151)), (1, 0));
    }

    #[test]
    fn a_deep_reorg_is_followed_once_most_groups_serve_it() {
        let (s, hs) = shared_with_chain(50);
        let h = |height: u32| hs[(height - 101) as usize].hash();
        peer(&s, 1, 1, Some(h(150)));
        peer(&s, 2, 2, Some(h(150)));
        let mut rx = s.events.subscribe();
        // a longer chain forking 40 blocks back, first from one group only
        let rival = branch(h(110), 60, 100_000);
        let rival_tip = rival.last().unwrap().hash();
        peer(&s, 3, 3, None);
        s.take_headers(addr(3), &rival).expect("our chain has no quorum yet: the peer is kept");
        assert_eq!(lock(&s.chain).tip_hash(), h(150), "one group against two: we stay");
        peer(&s, 4, 4, Some(rival_tip));
        s.refresh();
        assert_eq!(lock(&s.chain).tip_hash(), h(150), "two against two: we stay on our branch");
        assert_eq!(reorgs(&mut rx), 0);
        peer(&s, 5, 5, Some(rival_tip));
        let st = s.refresh().1;
        assert_eq!(lock(&s.chain).tip_hash(), rival_tip, "three groups against two: the rival is now the chain");
        assert_eq!(reorgs(&mut rx), 1);
        assert_eq!(st.verified_height, 170, "{st:?}");
    }

    /// A fake peer that greets and takes a transaction properly.
    async fn honest_peer(p: &'static ChainParams) -> SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            while let Ok(m) = crate::wire::read_message(&mut s, p.magic).await {
                let reply = match m.command.as_str() {
                    "version" => {
                        s.write_all(&crate::wire::frame(p.magic, "version", &crate::wire::version_payload(p, 43, 1_800_000_000, "/honest:1/", false))).await.unwrap();
                        Some(("verack", vec![]))
                    }
                    "inv" => Some(("getdata", m.payload.clone())),
                    "ping" => Some(("pong", m.payload.clone())),
                    _ => None,
                };
                if let Some((cmd, payload)) = reply {
                    s.write_all(&crate::wire::frame(p.magic, cmd, &payload)).await.unwrap();
                }
            }
        });
        addr
    }

    /// A fake peer that serves the headers it is given (which can be changed) and takes any number of connections. Each
    /// `getheaders` is noted as (hashes in its locator, headers in the answer).
    async fn header_peer(p: &'static ChainParams, blocks: Arc<Mutex<HeaderChain>>, asked: Arc<Mutex<Vec<(usize, usize)>>>) -> SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let (blocks, asked) = (blocks.clone(), asked.clone());
                tokio::spawn(async move {
                    while let Ok(m) = crate::wire::read_message(&mut s, p.magic).await {
                        let mut out = Vec::new();
                        match m.command.as_str() {
                            "version" => {
                                let mut v = crate::wire::version_payload(p, 43, 1_800_000_000, "/headers:1/", false);
                                v[4] = 1; // it serves blocks
                                out.extend(crate::wire::frame(p.magic, "version", &v));
                                out.extend(crate::wire::frame(p.magic, "verack", &[]));
                            }
                            "getheaders" => {
                                let n = m.payload[4] as usize;
                                let chain = lock(&blocks);
                                let from = m.payload[5..5 + 32 * n].chunks(32).find_map(|h| (chain.base_height()..=chain.tip_height()).find(|i| chain.hash_at(*i).unwrap() == *h));
                                let found: Vec<&[u8]> = from.map(|f| chain.headers_above(f).collect()).unwrap_or_default();
                                let mut body = vec![found.len() as u8];
                                for h in &found {
                                    body.extend_from_slice(h);
                                    body.extend_from_slice(&[0, 0]);
                                }
                                lock(&asked).push((n, found.len()));
                                out.extend(crate::wire::frame(p.magic, "headers", &body));
                            }
                            _ => {}
                        }
                        if s.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        addr
    }

    async fn until(what: &str, within: Duration, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < within, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The fake peer's chain: `keep` of the blocks in `hs`, then `new` others.
    fn their_chain(params: &'static ChainParams, hs: &[BlockHeader], keep: usize, new: u32) -> HeaderChain {
        let mut hs = hs[..keep].to_vec();
        for i in 0..new {
            let prev = hs.last().map_or([9; 32], |h| h.hash());
            hs.push(hdr(&prev, 150 + i));
        }
        let mut c = HeaderChain::new(params, 100, [9; 32]);
        c.add_headers(&hs, 2_000_000_000).unwrap();
        c
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_at_our_tip_is_asked_briefly_and_followed_wherever_it_goes() {
        let (s, hs) = shared_with_chain(40);
        let p = s.params;
        let theirs = Arc::new(Mutex::new(their_chain(p, &hs, 40, 0)));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let addr = header_peer(p, theirs.clone(), asked.clone()).await;
        let s = Arc::new(s);
        let follower = s.clone();
        tokio::spawn(async move { follow_peer(&follower, addr, 1).await });
        let ten = Duration::from_secs(10);
        let served = || lock(&s.peers).get(&addr).and_then(|v| v.served_tip);
        until("a few looks", ten, || lock(&asked).len() > 6).await;
        let first = lock(&asked).clone();
        assert!(first[0].0 > 10, "the first question has the whole locator: {first:?}");
        assert!(first[3..].iter().all(|a| *a == (4, 0)), "the rest are short: {first:?}");

        // (blocks both have, blocks only the peer has): a new block, a small reorg, and one deeper than the short locator
        for (keep, new) in [(40, 1), (39, 3), (20, 30)] {
            lock(&asked).clear();
            *lock(&theirs) = their_chain(p, &hs, keep, new);
            let tip = lock(&theirs).tip_hash();
            until("our tip to be the peer's", ten, || lock(&s.chain).tip_hash() == tip && served() == Some(tip)).await;
            let n = lock(&asked).len();
            until("short questions again", ten, || lock(&asked).len() > n + 4 && lock(&asked).last() == Some(&(4, 0))).await;
        }
        assert!(lock(&s.peers).contains_key(&addr), "the peer was never dropped");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_that_left_far_behind_our_tip_never_counts_as_serving_an_old_block() {
        let (s, hs) = shared_with_chain(40);
        let p = s.params;
        let theirs = Arc::new(Mutex::new(their_chain(p, &hs, 40, 0)));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let addr = header_peer(p, theirs.clone(), asked.clone()).await;
        let s = Arc::new(s);
        let follower = s.clone();
        tokio::spawn(async move { follow_peer(&follower, addr, 1).await });
        until("short questions", Duration::from_secs(10), || lock(&asked).last() == Some(&(4, 0))).await;
        *lock(&theirs) = their_chain(p, &hs, 20, 30);
        until("the answer from the root", Duration::from_secs(10), || lock(&asked).contains(&(4, 50))).await;
        until("the whole question", Duration::from_secs(10), || lock(&asked).last().is_some_and(|a| a.0 == 4 && a.1 == 0)).await;
        let log = lock(&asked).clone();
        let at = log.iter().position(|a| *a == (4, 50)).unwrap();
        assert!(log[at + 1].0 > 10 && log[at + 1].1 < 50, "asked again from where it left us: {log:?}");
        assert_eq!(log.iter().filter(|a| **a == (4, 50)).count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_on_another_block_of_the_same_height_is_not_asked_without_a_pause() {
        let (s, hs) = shared_with_chain(40);
        let p = s.params;
        let theirs = Arc::new(Mutex::new(their_chain(p, &hs, 39, 1)));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let addr = header_peer(p, theirs.clone(), asked.clone()).await;
        for n in [1, 2] {
            peer(&s, n, 10 + u64::from(n), Some(hs[39].hash())); // most peers are on our branch
        }
        let s = Arc::new(s);
        let follower = s.clone();
        tokio::spawn(async move { follow_peer(&follower, addr, 1).await });
        let (ours, other) = (lock(&s.chain).tip_hash(), lock(&theirs).tip_hash());
        tokio::time::sleep(Duration::from_secs(2)).await;
        let n = lock(&asked).len();
        assert!((5..=25).contains(&n), "asked {n} times in 20 waits");
        assert_eq!(lock(&s.chain).tip_hash(), ours, "an equal branch does not win");
        assert_eq!(lock(&s.peers).get(&addr).and_then(|v| v.served_tip), Some(other), "what the peer has is known");
        *lock(&theirs) = their_chain(p, &hs, 39, 2);
        let tip = lock(&theirs).tip_hash();
        lock(&s.peers).retain(|a, _| *a == addr); // and then none is
        until("its longer branch", Duration::from_secs(5), || lock(&s.chain).tip_hash() == tip).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unconfirmed_transactions_are_watched_only_while_a_contract_is_open() {
        let (s, hs) = shared_with_chain(3);
        let p = s.params;
        let addr = header_peer(p, Arc::new(Mutex::new(their_chain(p, &hs, 3, 0))), Arc::default()).await;
        lock(&s.peers).insert(addr, PeerView { group: 1, height: 0, served_tip: None, time_offset: 0, filters: false });
        let h = SyncHandle { params: p, shared: Arc::new(s) };
        let script = |n: u8| bitcoin::ScriptBuf::from_bytes(vec![n]);
        h.watch(&[script(0x51)], 0, true);
        tokio::spawn(mempool_task(h.shared.clone()));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(h.mempool_peers(), 0, "a wallet alone needs none of it");

        for _ in 0..2 {
            h.watch_contract(&[script(0x52), script(0x53)], 1);
            until("the watcher to start at once", Duration::from_secs(2), || h.mempool_peers() == 1).await;
            h.release_contract(&[script(0x52)]);
            tokio::time::sleep(CONTRACT_POLL + Duration::from_secs(1)).await;
            assert_eq!(h.mempool_peers(), 1, "another swap is still open");
            h.release_contract(&[script(0x53)]);
            until("the watcher to stop", CONTRACT_POLL * 2, || h.mempool_peers() == 0).await;
            tokio::time::sleep(Duration::from_secs(6)).await; // it rests between connections
        }
    }

    /// A fake peer that never greets: it pings every 50 ms, so no single message ever times out.
    async fn stalling_peer(p: &'static ChainParams) -> SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            while s.write_all(&crate::wire::frame(p.magic, "ping", &[1; 8])).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        addr
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stalling_peer_cannot_hold_up_a_broadcast() {
        let (s, _) = shared_with_chain(1);
        let p = s.params;
        let (good, bad) = (honest_peer(p).await, stalling_peer(p).await);
        for (a, g) in [(good, 1), (bad, 2)] {
            lock(&s.peers).insert(a, PeerView { group: g, height: 0, served_tip: None, time_offset: 0, filters: false });
        }
        let handle = SyncHandle { params: p, shared: Arc::new(s) };
        let tx = dex_chain::Tx { version: 1, time: None, inputs: vec![], outputs: vec![dex_chain::TxOut { value: dex_types::Amount(1), script_pubkey: bitcoin::ScriptBuf::new() }], lock_time: 0 };
        let t = Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(20), handle.broadcast(&tx)).await.expect("the broadcast hung on the stalling peer");
        assert_eq!(r.ok(), Some(1), "sent through the honest peer");
        assert!(t.elapsed() < BROADCAST_WAIT + Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    #[test]
    fn work_chains_are_verified_by_their_own_checks() {
        let params = dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap();
        let s = Shared {
            params,
            cfg: SyncConfig { target_peers: 8, quorum: 3, connect: vec![], cache_path: None, start_height: None, mempool: true },
            chain: Mutex::new(HeaderChain::from_genesis(params)),
            saved_to: Mutex::default(),
            peers: Mutex::new(HashMap::new()),
            busy_groups: Mutex::new(HashSet::new()),
            scan: Mutex::new(ScanState::default()),
            mempool: Mutex::new(crate::mempool::MempoolView::default()),
            mempool_peers: Default::default(),
            contract_opened: Default::default(),
            events: tokio::sync::broadcast::channel(16).0,
            refused_software: Default::default(),
            scan_stalled: Default::default(),
            using_filters: Default::default(),
            clock_skew: std::sync::atomic::AtomicU32::new(0),
            status: Mutex::new(SyncStatus { state: "starting", peers: 0, tip_height: 0, verified_height: 0, peer_height: 0, progress: 0.0, swaps_paused: false, scanned_height: None, scan_from: 0, scan_active: false, warnings: vec![] }),
        };
        assert!(s.refresh().1.warnings.is_empty(), "no peer-count warning for a proof-of-work coin");
    }

    #[test]
    fn a_coin_that_needs_current_software_pauses_swaps_until_enough_peers_qualify() {
        let base = dex_chain::params(CoinId::Rdd, Network::Regtest).unwrap();
        let params: &'static ChainParams = Box::leak(Box::new(ChainParams { min_peer_software: Some(dex_chain::params::PeerSoftware { name: "Reddoshi", min: [4, 22, 9, 6] }), ..*base }));
        let s = Shared {
            params,
            cfg: SyncConfig { target_peers: 8, quorum: 3, connect: vec![], cache_path: None, start_height: None, mempool: true },
            chain: Mutex::new(HeaderChain::new(params, 100, [9; 32])),
            saved_to: Mutex::default(),
            peers: Mutex::new(HashMap::new()),
            busy_groups: Mutex::new(HashSet::new()),
            scan: Mutex::new(ScanState::default()),
            mempool: Mutex::new(crate::mempool::MempoolView::default()),
            mempool_peers: Default::default(),
            contract_opened: Default::default(),
            events: tokio::sync::broadcast::channel(16).0,
            refused_software: std::sync::atomic::AtomicUsize::new(5),
            scan_stalled: Default::default(),
            using_filters: Default::default(),
            clock_skew: std::sync::atomic::AtomicU32::new(0),
            status: Mutex::new(SyncStatus { state: "starting", peers: 0, tip_height: 100, verified_height: 100, peer_height: 0, progress: 0.0, swaps_paused: false, scanned_height: None, scan_from: 0, scan_active: false, warnings: vec![] }),
        };
        let st = s.refresh().1;
        assert!(st.swaps_paused, "no qualifying peers: no new swaps");
        let w = st.warnings.iter().find(|w| w.contains("up-to-date")).expect("says why");
        assert!(w.contains("0 of 3") && w.contains("4.22.9.6") && w.contains("5 older"), "{w}");
    }

    #[test]
    fn netgroups() {
        let g = |s: &str| netgroup(s.parse().unwrap());
        assert_eq!(g("1.2.3.4"), g("1.2.200.9"), "same /16");
        assert_ne!(g("1.2.3.4"), g("1.3.3.4"));
        assert_eq!(g("2001:db8::1"), g("2001:db8:ffff::2"), "same /32");
        assert_ne!(g("2001:db8::1"), g("2001:db9::1"));
        assert_ne!(g("0.1.0.0"), g("::1"), "v4 and v6 groups never collide");
    }

    fn scan_state(scanned: Option<u32>, verified: u32, state: &'static str, active: bool) -> SyncStatus {
        let mut st = scan_status(scanned, verified, active);
        st.state = state;
        st
    }

    #[test]
    fn a_scan_that_stops_behind_the_chain_is_reported_as_stuck_and_then_as_moving_again() {
        let (mut w, t0) = (StallWatch::default(), Instant::now());
        let st = scan_state(Some(900), 1_000, "synced", true);
        assert_eq!(w.step("LTC", &st, t0), (false, None));
        // a little while, no news
        assert_eq!(w.step("LTC", &st, t0 + Duration::from_secs(120)), (false, None));
        // long enough: stuck, said once
        let (stuck, line) = w.step("LTC", &st, t0 + STALL_AFTER);
        assert!(stuck && line.as_deref().is_some_and(|l| l.contains("has not moved") && l.contains("900")), "{line:?}");
        assert_eq!(w.step("LTC", &st, t0 + STALL_AFTER + Duration::from_secs(60)), (true, None), "not repeated");
        // it moves: back to normal, said once
        let (stuck, line) = w.step("LTC", &scan_state(Some(901), 1_000, "synced", true), t0 + STALL_AFTER + Duration::from_secs(61));
        assert!(!stuck && line.as_deref().is_some_and(|l| l.contains("moving again")));
    }

    #[test]
    fn a_scan_level_with_the_chain_or_not_running_is_never_stuck() {
        let (mut w, t0) = (StallWatch::default(), Instant::now());
        for (st, label) in [
            (scan_state(Some(1_000), 1_000, "synced", true), "waiting for the next block"),
            (scan_state(None, 1_000, "synced", false), "no scan"),
            (scan_state(Some(10), 1_000, "syncing", true), "peers still coming and going"),
        ] {
            for secs in [0, 100, 1_000, 100_000] {
                assert_eq!(w.step("LTC", &st, t0 + Duration::from_secs(secs)), (false, None), "{label}");
            }
        }
    }

    #[test]
    fn the_warning_is_shown_only_while_the_scan_is_stuck() {
        let s = Shared {
            params: dex_chain::params(dex_types::CoinId::Ltc, dex_types::Network::Regtest).unwrap(),
            clock_skew: Default::default(),
            cfg: SyncConfig { target_peers: 8, quorum: 3, connect: vec![], cache_path: None, start_height: None, mempool: true },
            chain: Mutex::new(HeaderChain::new(dex_chain::params(dex_types::CoinId::Ltc, dex_types::Network::Regtest).unwrap(), 100, [9; 32])),
            saved_to: Mutex::default(),
            peers: Mutex::new(HashMap::new()),
            busy_groups: Mutex::new(HashSet::new()),
            status: Mutex::new(SyncStatus { state: "starting", peers: 0, tip_height: 0, verified_height: 0, peer_height: 0, progress: 0.0, swaps_paused: false, scanned_height: None, scan_from: 0, scan_active: false, warnings: vec![] }),
            scan: Mutex::new(ScanState::default()),
            mempool: Mutex::new(crate::mempool::MempoolView::default()),
            mempool_peers: Default::default(),
            contract_opened: Default::default(),
            events: tokio::sync::broadcast::channel(4).0,
            refused_software: Default::default(),
            scan_stalled: Default::default(),
            using_filters: Default::default(),
        };
        assert!(!s.refresh().1.warnings.iter().any(|w| w.contains("stopped moving")));
        s.scan_stalled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.refresh().1.warnings.iter().any(|w| w.contains("stopped moving")));
        s.scan_stalled.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(!s.refresh().1.warnings.iter().any(|w| w.contains("stopped moving")));
    }
}
