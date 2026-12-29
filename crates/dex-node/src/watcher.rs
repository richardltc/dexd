//! Watching each other's swaps (docs/spec/10-swap-watchers.md). Two halves:
//!
//! - **For others** (off unless `[watch] serve = true`): this dexd takes signed claims and refunds from other dexds, and
//!   sends them when their owner does not. It needs no wallet and learns no key.
//! - **For our own swaps**: before our coins leave, the claim and refund are left with two other dexds. The one we are
//!   swapping with is never asked.

use crate::{Node, unix_now};
use async_trait::async_trait;
use dex_net::{BookRequest, Multiaddr, PeerId};
use dex_spv::SpvBackend;
use dex_swap::exec::SwapGuard;
use dex_swap::watch::{Ended, Seen, WatchJob, Watched};
use dex_types::{CoinId, DexError, ErrorCode, Network};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Key = [u8; 32];

/// First byte of a request on the order-book protocol: "watch this swap", followed by the encoded job. A dexd that does
/// not know it, or does not serve, answers with nothing.
pub(crate) const REQ_WATCH: u8 = 2;
/// "Would you watch a swap of these two coins?", followed by their tickers as `LTC-RDD`.
pub(crate) const REQ_WATCH_ASK: u8 = 3;

const ANSWER_YES: u8 = 1;
/// The chain has not shown the locked coins yet: ask again in a moment.
const ANSWER_CHECKING: u8 = 2;
const ANSWER_NO: u8 = 3;

/// How many watchers a swap should have.
pub const WANTED: usize = 2;
/// Without `require`, a swap waits at most this long for watchers before it goes on with fewer.
const PATIENCE: Duration = Duration::from_secs(180);
/// How often a watcher is asked again whether it still has the job, and a missing one is looked for.
const RENEW: Duration = Duration::from_secs(1800);
/// Between two searches that did not find enough.
const RETRY: Duration = Duration::from_secs(120);
/// How often each job is looked at.
const ROUND: Duration = Duration::from_secs(10);
/// Jobs from one peer, and jobs still being checked.
const PER_PEER: usize = 20;
/// Jobs of owners who lock first are taken before their coins can be seen. So nobody can fill a watcher with swaps that do
/// not exist, those take only so many places: for one peer, and half of all places in total.
const UNSEEN_PER_PEER: usize = 5;
const MAX_CHECKING: usize = 32;
const CHECKING_FOR: Duration = Duration::from_secs(600);
/// How far back a job may ask us to read, in seconds of blocks. The swap has only just begun when it is left with us.
const READ_BACK: u32 = 24 * 3600;

/// `[watch]` in dexd.toml.
#[derive(Clone, Debug)]
pub struct WatchSettings {
    /// Watch other people's swaps.
    pub serve: bool,
    /// The most swaps to watch at once.
    pub max_swaps: usize,
    /// Watchers to ask first (your own other dexd, for example).
    pub peers: Vec<Multiaddr>,
    /// Refuse to lock coins unless `WANTED` watchers have the swap.
    pub require: bool,
    /// Keep swaps that began with our own offer as small as those a phone takes, and refuse at once what cannot be watched.
    /// The phone app sets it, together with `require`.
    pub always: bool,
}

impl Default for WatchSettings {
    fn default() -> Self {
        WatchSettings { serve: false, max_swaps: 200, peers: Vec::new(), require: false, always: false }
    }
}

struct Job {
    watched: Arc<tokio::sync::Mutex<Watched>>,
    coins: (CoinId, CoinId),
    from: PeerId,
    /// The coins it is about have not been seen yet.
    unseen: bool,
}

/// The search for watchers for one of our own swaps.
struct Cover {
    /// Fingerprint of the job they were given; a changed job goes to all of them again.
    job: u64,
    have: HashMap<PeerId, Instant>,
    began: Instant,
    /// When the last search ended.
    searched: Option<Instant>,
    busy: bool,
    /// Has it been said (in the log) that coins go out with too few watchers?
    warned: bool,
}

#[derive(Default)]
pub(crate) struct WatchHub {
    settings: std::sync::OnceLock<WatchSettings>,
    jobs: Mutex<HashMap<Key, Job>>,
    checking: Mutex<HashMap<Key, (Watched, Instant)>>,
    covers: Mutex<HashMap<Key, Cover>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WatchStatus {
    /// Is this dexd watching other people's swaps?
    pub serving: bool,
    /// How many it is watching now, and the most it takes.
    pub swaps: usize,
    pub max_swaps: usize,
    /// Must your own swaps have watchers before your coins are locked?
    pub required: bool,
    /// How many watchers a swap of yours looks for.
    pub wanted: usize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn provider_key(network: Network) -> String {
    format!("dexd/{}/watchers", network.name())
}

fn answer(code: u8, text: &str) -> Vec<u8> {
    let mut v = vec![code];
    v.extend_from_slice(text.as_bytes());
    v
}

fn fingerprint(job: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    job.hash(&mut h);
    h.finish()
}

fn short(k: &Key) -> String {
    hex::encode(&k[..4])
}

impl Node {
    /// Sets `[watch]`. Call once, before `start_watch`.
    pub fn configure_watch(&self, s: WatchSettings) {
        let _ = self.watch.settings.set(s);
    }

    pub(crate) fn watch_settings(&self) -> WatchSettings {
        self.watch.settings.get().cloned().unwrap_or_default()
    }

    pub fn watch_status(&self) -> WatchStatus {
        let s = self.watch_settings();
        WatchStatus { serving: s.serve, swaps: lock(&self.watch.jobs).len(), max_swaps: s.max_swaps, required: s.require, wanted: WANTED }
    }

    /// How many other dexds are watching one of our own swaps, while it needs it. `None` while they are first looked for,
    /// also after a restart.
    pub(crate) fn watchers_of(&self, swap_id: &Key) -> Option<u32> {
        lock(&self.watch.covers).get(swap_id).filter(|c| c.searched.is_some() || c.have.len() >= WANTED || c.began.elapsed() >= PATIENCE).map(|c| c.have.len() as u32)
    }

    pub(crate) fn forget_cover(&self, swap_id: &Key) {
        lock(&self.watch.covers).remove(swap_id);
    }

    fn backends(&self, coins: (CoinId, CoinId)) -> Result<(SpvBackend, SpvBackend), DexError> {
        Ok((SpvBackend::new(self.handle(coins.0)?.clone()), SpvBackend::new(self.handle(coins.1)?.clone())))
    }

    /// Loads the swaps being watched and starts looking after them. Saved jobs are seen through even if `serve` has been
    /// switched off since: their owners were promised it. Call once, after `start_chains` and `start_p2p`.
    pub async fn start_watch(self: &Arc<Self>) {
        match self.store.list_watch_jobs() {
            Ok(rows) => {
                for (key, bytes) in rows {
                    match Watched::decode(&bytes) {
                        Ok(w) => {
                            let coins = (w.job.coin_a, w.job.coin_b);
                            let unseen = !w.is_seen();
                            lock(&self.watch.jobs).insert(key, Job { watched: Arc::new(tokio::sync::Mutex::new(w)), coins, from: PeerId::random(), unseen });
                        }
                        Err(e) => tracing::error!("a swap watched for someone could not be read: {e}"),
                    }
                }
            }
            Err(e) => tracing::error!("cannot list the swaps watched for others: {e}"),
        }
        let s = self.watch_settings();
        let n = lock(&self.watch.jobs).len();
        if n > 0 || s.serve {
            tracing::info!("watching {n} swap(s) for other people{}", if s.serve { "" } else { " (taking no new ones)" });
        }
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(ROUND).await;
                let Some(n) = node.upgrade() else { break };
                n.watch_round().await;
            }
        });
        if s.serve {
            let node = Arc::downgrade(self);
            tokio::spawn(async move {
                // soon after the start, once there are peers to tell; then as often as orders are announced
                let mut wait = Duration::from_secs(5);
                loop {
                    tokio::time::sleep(wait).await;
                    let Some(n) = node.upgrade() else { break };
                    if let Ok(p2p) = n.p2p() {
                        p2p.provide(&provider_key(n.settings.network)).await;
                    }
                    wait = (wait * 3).min(Duration::from_secs(600));
                }
            });
        }
    }

    async fn watch_round(self: &Arc<Self>) {
        // jobs whose coins never showed up
        let stale: Vec<Watched> = {
            let mut c = lock(&self.watch.checking);
            let old: Vec<Key> = c.iter().filter(|(_, (_, at))| at.elapsed() > CHECKING_FOR).map(|(k, _)| *k).collect();
            old.iter().filter_map(|k| c.remove(k)).map(|(w, _)| w).collect()
        };
        for w in stale {
            if let Ok((a, b)) = self.backends((w.job.coin_a, w.job.coin_b)) {
                w.release(&a, &b).await;
            }
        }
        // side by side, because sending can wait many seconds for a peer
        let list: Vec<(Key, Arc<tokio::sync::Mutex<Watched>>, (CoinId, CoinId))> = lock(&self.watch.jobs).iter().map(|(k, j)| (*k, j.watched.clone(), j.coins)).collect();
        let mut round = tokio::task::JoinSet::new();
        for (key, watched, coins) in list {
            let node = self.clone();
            round.spawn(async move { node.watch_one(key, &watched, coins).await });
        }
        while let Some(done) = round.join_next().await {
            if let Err(e) = done {
                tracing::error!("looking after a watched swap stopped unexpectedly: {e}");
            }
        }
    }

    async fn watch_one(&self, key: Key, watched: &tokio::sync::Mutex<Watched>, coins: (CoinId, CoinId)) {
        let (a, b) = match self.backends(coins) {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("cannot look after watched swap {}: {}", short(&key), e.message);
                return;
            }
        };
        let mut w = watched.lock().await;
        let store = &self.store;
        let end = w.tick(&a, &b, self.swap_clock(), &|w| store.save_watch_job(&key, &w.encode())).await;
        match end {
            Ok(None) => {
                if w.is_seen()
                    && let Some(j) = lock(&self.watch.jobs).get_mut(&key)
                {
                    j.unseen = false;
                }
            }
            Ok(Some(end)) => {
                match end {
                    Ended::Claimed | Ended::Refunded | Ended::NeverLocked => tracing::info!("watched swap {} is over: {end:?}", short(&key)),
                    Ended::Lost | Ended::GaveUp => tracing::error!("watched swap {} ended badly: {end:?}", short(&key)),
                }
                if let Err(e) = self.store.remove_watch_job(&key) {
                    tracing::warn!("cannot remove a finished watch job: {e}");
                    return;
                }
                w.release(&a, &b).await;
                lock(&self.watch.jobs).remove(&key);
            }
            Err(e) => tracing::debug!("watched swap {}: waiting ({})", short(&key), e.message),
        }
    }

    /// The clock swaps are judged by (moved forward by tests).
    pub(crate) fn swap_clock(&self) -> u32 {
        (unix_now() as u32).saturating_add(self.clock_offset.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Answers `REQ_WATCH` and `REQ_WATCH_ASK`. An empty answer means "not something I do".
    pub(crate) async fn handle_watch_request(self: Arc<Self>, r: BookRequest) {
        let out = match (self.watch_settings().serve, r.data.split_first()) {
            (true, Some((&REQ_WATCH, body))) => match self.take_watch_job(r.peer, body).await {
                Ok(true) => answer(ANSWER_YES, ""),
                Ok(false) => answer(ANSWER_CHECKING, "the locked coins are not on the chain yet"),
                Err(why) => {
                    tracing::info!("will not watch a swap for {}: {why}", r.peer);
                    answer(ANSWER_NO, &why)
                }
            },
            (true, Some((&REQ_WATCH_ASK, pair))) => {
                let coins: Vec<CoinId> = std::str::from_utf8(pair).unwrap_or_default().split('-').filter_map(|c| c.parse().ok()).collect();
                let ok = coins.len() == 2 && coins.iter().all(|c| self.handle(*c).is_ok()) && lock(&self.watch.jobs).len() < self.watch_settings().max_swaps;
                answer(if ok { ANSWER_YES } else { ANSWER_NO }, "")
            }
            _ => Vec::new(),
        };
        let _ = r.reply.send(out);
    }

    /// Takes a job on, once the chain shows the coins it is about. It is saved before the answer is given. `Ok(false)`: not
    /// seen yet.
    async fn take_watch_job(&self, from: PeerId, body: &[u8]) -> Result<bool, String> {
        let job = WatchJob::decode(body)?;
        let now = self.swap_clock();
        job.check(self.settings.network, now)?;
        let key = job.key();
        let failed = |e: DexError| {
            tracing::warn!("cannot take on a watch job: {e}");
            "this dexd cannot take it on right now".to_string()
        };
        // one we have: only its refunds can be added to
        let have = lock(&self.watch.jobs).get(&key).map(|j| j.watched.clone());
        if let Some(have) = have {
            let mut w = have.lock().await;
            let mut next = w.clone();
            if next.merge(&job) {
                self.store.save_watch_job(&key, &next.encode()).map_err(failed)?;
                *w = next;
            }
            return Ok(true);
        }
        let coins = (job.coin_a, job.coin_b);
        let (a, b) = self.backends(coins).map_err(|_| "a coin is not enabled here".to_string())?;
        let first = job.first;
        let full = |jobs: &HashMap<Key, Job>| {
            let most = self.watch_settings().max_swaps;
            let unseen = |j: &&Job| j.unseen;
            jobs.len() >= most
                || jobs.values().filter(|j| j.from == from).count() >= PER_PEER
                || first && (jobs.values().filter(unseen).count() >= most.div_ceil(2) || jobs.values().filter(unseen).filter(|j| j.from == from).count() >= UNSEEN_PER_PEER)
        };
        if full(&lock(&self.watch.jobs)) {
            return Err("already watching as many swaps as it can".into());
        }
        for (i, coin) in [coins.0, coins.1].into_iter().enumerate() {
            let p = dex_chain::params(coin, self.settings.network).ok_or("a coin is not supported")?;
            let tip = self.handle(coin).map_err(|_| "a coin is not enabled here")?.verified_tip().0;
            // reading blocks again is work: nobody may ask for more than a swap that has just begun needs
            if job.from[i].saturating_add(READ_BACK / p.target_block_secs.max(1)) < tip {
                return Err("the swap began too long ago".into());
            }
        }
        // saved and listed under one lock, so two requests for one job cannot get in each other's way
        let take_on = |job: WatchJob| -> Result<(), String> {
            let w = Watched::new(job, now);
            let mut jobs = lock(&self.watch.jobs);
            if !jobs.contains_key(&key) {
                if full(&jobs) {
                    return Err("already watching as many swaps as it can".into());
                }
                self.store.save_watch_job(&key, &w.encode()).map_err(failed)?;
                jobs.insert(key, Job { watched: Arc::new(tokio::sync::Mutex::new(w)), coins, from, unseen: first });
            }
            tracing::info!("now watching a {}-{} swap for {from} ({})", coins.0, coins.1, short(&key));
            Ok(())
        };
        if first {
            // its owner sends its coins only after this answer, so there is nothing to look for yet
            return take_on(job).map(|()| true);
        }
        let w = {
            let mut c = lock(&self.watch.checking);
            if !c.contains_key(&key) && c.len() >= MAX_CHECKING {
                return Err("too busy".into());
            }
            c.entry(key).or_insert_with(|| (Watched::new(job.clone(), now), Instant::now())).0.clone()
        };
        match w.look(&a, &b).await.map_err(failed)? {
            Seen::NotYet => Ok(false),
            Seen::Spent => {
                lock(&self.watch.checking).remove(&key);
                w.release(&a, &b).await;
                Err("those coins were spent already".into())
            }
            Seen::Locked => {
                // the newest copy, not the one first seen
                take_on(job)?;
                lock(&self.watch.checking).remove(&key);
                Ok(true)
            }
        }
    }

    /// Connected dexds that say they watch swaps, those named in dexd.toml first, without the one we swap with.
    async fn watcher_candidates(&self, not: Option<PeerId>) -> Vec<PeerId> {
        let Ok(p2p) = self.p2p() else { return Vec::new() };
        let mut out: Vec<PeerId> = Vec::new();
        for addr in self.watch_settings().peers {
            match p2p.dial(addr.clone()).await {
                Ok(id) => out.push(id),
                Err(e) => tracing::warn!("the watcher {addr} from dexd.toml cannot be reached: {e}"),
            }
        }
        let connected: HashSet<PeerId> = p2p.info().await.map(|i| i.peers.iter().map(|p| p.peer_id).collect()).unwrap_or_default();
        let found = p2p.find_providers(&provider_key(self.settings.network)).await.unwrap_or_default();
        for id in found.into_iter().take(12) {
            if !out.contains(&id) && id != p2p.peer_id() && Some(id) != not && (connected.contains(&id) || p2p.dial_peer(id).await.is_ok()) {
                out.push(id);
            }
        }
        out.retain(|id| *id != p2p.peer_id() && Some(*id) != not);
        out
    }

    /// With `[watch] require`, says no to a swap before anything starts if its watchers cannot be found.
    pub(crate) async fn check_watchers(&self, coin_a: CoinId, coin_b: CoinId, not: Option<PeerId>) -> Result<(), DexError> {
        if !self.watch_settings().require {
            return Ok(());
        }
        let mut n = 0;
        let mut ask = vec![REQ_WATCH_ASK];
        ask.extend_from_slice(format!("{coin_a}-{coin_b}").as_bytes());
        for id in self.watcher_candidates(not).await {
            if self.p2p()?.book_request(id, ask.clone()).await.is_ok_and(|a| a.first() == Some(&ANSWER_YES)) {
                n += 1;
            }
            if n >= WANTED {
                return Ok(());
            }
        }
        Err(DexError::new(ErrorCode::SwapNotPossible, format!("only {n} of the {WANTED} dexds needed to watch this swap could be found, so it was not started ([watch] require in dexd.toml)")))
    }

    /// One search: hands the job to dexds that watch, until enough have it.
    async fn seek_watchers(self: Arc<Self>, swap_id: Key, job: Vec<u8>) {
        let not = lock(&self.swaps.peers).get(&swap_id).copied();
        let mut req = vec![REQ_WATCH];
        req.extend_from_slice(&job);
        // those that have it already are asked first, so a watcher that has gone is noticed and replaced
        let mut list: Vec<PeerId> = lock(&self.watch.covers).get(&swap_id).map(|c| c.have.keys().copied().collect()).unwrap_or_default();
        for id in self.watcher_candidates(not).await {
            if !list.contains(&id) {
                list.push(id);
            }
        }
        let mut have: HashSet<PeerId> = HashSet::new();
        if let Ok(p2p) = self.p2p() {
            // a watcher may need a moment to read the chain: go round a few times
            for turn in 0..12 {
                let mut again = Vec::new();
                for id in list {
                    if have.len() >= WANTED {
                        break;
                    }
                    let reply = p2p.book_request(id, req.clone()).await;
                    match reply.as_ref().ok().and_then(|r| r.split_first()) {
                        Some((&ANSWER_YES, _)) => {
                            have.insert(id);
                            if let Some(c) = lock(&self.watch.covers).get_mut(&swap_id).filter(|c| c.job == fingerprint(&job)) {
                                c.have.insert(id, Instant::now());
                            }
                            tracing::info!("swap {}: {id} is watching it", short(&swap_id));
                        }
                        Some((&ANSWER_CHECKING, _)) => again.push(id),
                        Some((&ANSWER_NO, why)) => tracing::info!("swap {}: {id} will not watch it: {}", short(&swap_id), String::from_utf8_lossy(&why[..why.len().min(120)]).escape_debug()),
                        _ => tracing::debug!("swap {}: {id} does not watch swaps", short(&swap_id)),
                    }
                }
                if have.len() >= WANTED || again.is_empty() {
                    break;
                }
                list = again;
                if turn < 11 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
        if let Some(c) = lock(&self.watch.covers).get_mut(&swap_id) {
            c.busy = false;
            c.searched = Some(Instant::now());
            if c.job == fingerprint(&job) {
                c.have.retain(|id, _| have.contains(id));
            }
        }
    }
}

/// The swap engine's side of it (see `SwapGuard`).
pub(crate) struct Guard(pub(crate) Arc<Node>);

#[async_trait]
impl SwapGuard for Guard {
    async fn cover(&self, swap_id: &Key, job: Option<&[u8]>) -> bool {
        let node = &self.0;
        let require = node.watch_settings().require;
        let Some(job) = job else { return !require };
        let mark = fingerprint(job);
        let mut covers = lock(&node.watch.covers);
        let c = covers.entry(*swap_id).or_insert_with(|| Cover { job: mark, have: HashMap::new(), began: Instant::now(), searched: None, busy: false, warned: false });
        if c.job != mark {
            // a new refund: everyone needs it
            c.job = mark;
            c.searched = None;
        }
        let enough = c.have.len() >= WANTED;
        let due = c.searched.is_none_or(|t| t.elapsed() >= if enough { RENEW } else { RETRY });
        if due && !c.busy {
            c.busy = true;
            tokio::spawn(node.clone().seek_watchers(*swap_id, job.to_vec()));
        }
        let go_on = !require && (c.searched.is_some() || c.began.elapsed() >= PATIENCE);
        if go_on && !enough && !c.warned {
            c.warned = true;
            tracing::warn!("swap {}: {} of {WANTED} watchers found. It goes on, and dexd keeps looking: until then, keep this computer safe and dexd running", short(swap_id), c.have.len());
        }
        enough || go_on
    }

    /// Every swap, also one that began with our own offer and in which we lock first: a computer can be lost for good too,
    /// and the recovery words alone do not describe a swap's contract.
    fn always(&self) -> bool {
        true
    }
}
