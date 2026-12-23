//! The phone's own view of each coin's chain: block headers downloaded from the coin's peer-to-peer
//! network (not from a gateway) and used to check the gateway's proofs that a coin exists.
//!
//! Kept light: a coin is followed only once something is asked about it, headers are saved between
//! runs, unconfirmed transactions are not watched, and no call waits for the network. Blocks are read
//! only for coins the phone is asked to scan for itself (see `own`).
//!
//! A proof shows that a transaction is in a block. It cannot show that the coin is still unspent, or
//! that the gateway listed every coin.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use dex_chain::params::{Hash32, params};
use dex_chain::ChainParams;
use dex_spv::header::BlockHeader;
use dex_spv::{SyncConfig, SyncHandle};
use dex_types::{CoinId, Network};
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

use crate::verify::verify_tx_proof;

/// Connections per coin: enough for the three-group quorum of proof-of-stake coins, without costing
/// the phone what a desktop's eight would.
pub(crate) const PEERS: usize = 5;
/// How many checkpoints (about three months each) behind the newest one the phone will read headers
/// from. A limit, because the height comes from the gateway: without it a dishonest one could make
/// the phone download a whole chain.
const MAX_CHECKPOINTS_BACK: usize = 8;

/// One coin as the gateway describes it. Hashes are hex in the byte order of the wire.
#[derive(Clone, Debug, Deserialize)]
pub struct ClaimedCoin {
    pub txid: String,
    pub vout: u32,
    pub tx_raw: String,
    pub height: u32,
    pub tx_index: u32,
    pub merkle_branch: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CheckRequest {
    pub coin: String,
    pub coins: Vec<ClaimedCoin>,
}

/// A coin the phone has checked for itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckedCoin {
    pub txid: String,
    pub vout: u32,
    pub value_units: String,
    pub confirmations: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CheckResult {
    pub checked: Vec<CheckedCoin>,
    /// Not checked yet: the headers have not reached them.
    pub waiting: usize,
    /// The proof does not match the chain. The gateway is wrong or lying.
    pub rejected: usize,
    /// Older than the phone reads headers for.
    pub too_old: usize,
    /// The gateway sent no proof, so there is nothing to check.
    pub no_proof: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Checked(CheckedCoin),
    Waiting,
    Rejected,
}

fn hash32(s: &str) -> Option<Hash32> {
    hex::decode(s).ok()?.try_into().ok()
}

/// Checks one claimed coin against the phone's own header at its height (`None`: not held).
fn check_one(p: &ChainParams, coin: &ClaimedCoin, header: Option<BlockHeader>, verified_tip: u32) -> Verdict {
    let Some(header) = header.filter(|_| coin.height <= verified_tip) else { return Verdict::Waiting };
    let (Ok(raw), Some(txid)) = (hex::decode(&coin.tx_raw), hash32(&coin.txid)) else { return Verdict::Rejected };
    let Some(branch) = coin.merkle_branch.iter().map(|h| hash32(h)).collect::<Option<Vec<_>>>() else { return Verdict::Rejected };
    let Ok(proven) = verify_tx_proof(p, &header, coin.height, &raw, coin.tx_index, &branch) else { return Verdict::Rejected };
    if proven.txid.0 != txid {
        return Verdict::Rejected;
    }
    let Some(out) = proven.tx.outputs.get(coin.vout as usize) else { return Verdict::Rejected };
    Verdict::Checked(CheckedCoin { txid: coin.txid.clone(), vout: coin.vout, value_units: out.value.0.to_string(), confirmations: verified_tip - coin.height + 1 })
}

/// The oldest height the phone reads headers from.
fn floor_height(p: &ChainParams) -> u32 {
    let i = p.checkpoints.len().saturating_sub(MAX_CHECKPOINTS_BACK + 1);
    p.checkpoints.get(i).map_or(0, |c| c.0)
}

enum Follower {
    Starting,
    Running(SyncHandle),
}

type Followers = Arc<Mutex<HashMap<CoinId, Follower>>>;

struct Chains {
    dir: PathBuf,
    network: Network,
    /// Present only while following: `stop` drops it, and with it every connection and thread.
    running: Mutex<Option<(Runtime, Followers)>>,
    proven: Proven,
}

static CHAINS: OnceLock<Chains> = OnceLock::new();

/// Coins already proven and buried deep enough, by (coin, txid, vout). They stay checked while the
/// headers load again after a return from the background, so the balance does not flicker.
#[derive(Default)]
struct Proven(Mutex<HashMap<(CoinId, String, u32), (u32, CheckedCoin)>>);

impl Proven {
    /// Remembers a deep enough coin, or returns what was remembered for one that is waiting.
    fn apply(&self, coin: CoinId, claim: &ClaimedCoin, verdict: Verdict, deep: u32) -> Verdict {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = (coin, claim.txid.clone(), claim.vout);
        match verdict {
            Verdict::Checked(ok) => {
                if ok.confirmations >= deep {
                    seen.insert(key, (claim.height, ok.clone()));
                }
                Verdict::Checked(ok)
            }
            Verdict::Rejected => {
                seen.remove(&key);
                Verdict::Rejected
            }
            Verdict::Waiting => match seen.get(&key) {
                Some((height, ok)) if *height == claim.height => Verdict::Checked(ok.clone()),
                _ => Verdict::Waiting,
            },
        }
    }
}

/// Says where headers are kept. Call once at start-up; it does no work of its own.
pub fn init(dir: &str, network: &str) -> Result<(), String> {
    let network: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    if CHAINS.get().is_some() {
        return Ok(());
    }
    let _ = CHAINS.set(Chains { dir: dir.into(), network, running: Mutex::new(None), proven: Proven::default() });
    Ok(())
}

/// Stops following every chain, for an app that has gone to the background: no connections, timers
/// or threads are left. The next `check` starts again from the saved headers.
pub fn stop() {
    let Some(chains) = CHAINS.get() else { return };
    crate::own::stop(&chains.dir, chains.network);
    crate::peers::stop();
    {
        let mut ears = EARS.lock().unwrap_or_else(|e| e.into_inner());
        ears.gather();
        ears.on = None;
    }
    let Some((runtime, followers)) = chains.running.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    for f in followers.lock().unwrap_or_else(|e| e.into_inner()).values() {
        if let Follower::Running(h) = f {
            h.save();
        }
    }
    runtime.shutdown_background();
}

impl Chains {
    fn start_file(&self, coin: CoinId) -> PathBuf {
        self.dir.join(format!("start-{}-{}", coin.ticker(), self.network.name()))
    }

    /// The running follower, or `None` while it starts (loading saved headers takes a moment).
    fn follower(&self, coin: CoinId, p: &'static ChainParams) -> Option<SyncHandle> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_none() {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().ok()?;
            *running = Some((runtime, Followers::default()));
        }
        let (runtime, map) = running.as_ref()?;
        let mut followers = map.lock().unwrap_or_else(|e| e.into_inner());
        match followers.get(&coin) {
            Some(Follower::Running(h)) => return Some(h.clone()),
            Some(Follower::Starting) => return None,
            None => {}
        }
        followers.insert(coin, Follower::Starting);
        let mut cfg = SyncConfig::for_network(self.network);
        cfg.target_peers = cfg.target_peers.min(PEERS);
        cfg.mempool = false;
        cfg.cache_path = Some(self.dir.join(format!("headers-{}-{}.bin", coin.ticker(), self.network.name())));
        cfg.start_height = std::fs::read_to_string(self.start_file(coin)).ok().and_then(|s| s.trim().parse().ok());
        let map = map.clone();
        let handle = runtime.handle().clone();
        runtime.spawn_blocking(move || {
            let _inside = handle.enter();
            let handle = dex_spv::sync::spawn(p, cfg);
            map.lock().unwrap_or_else(|e| e.into_inner()).insert(coin, Follower::Running(handle));
        });
        None
    }
}

/// How long a payment waits for connections before it is left to be retried.
const SEND_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Serialize)]
pub struct SendResult {
    pub txid: String,
    /// How many peers took it. 0: it is saved and will be tried again.
    pub peers: usize,
}

impl Chains {
    fn runtime(&self) -> Option<tokio::runtime::Handle> {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(r, _)| r.handle().clone())
    }
}

/// Saves a signed payment, then sends it to the coin's own network. Waits for a while, so call it off the screen's thread.
pub fn send(coin: &str, tx_raw: &str) -> Result<SendResult, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    let coin: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let p = params(coin, chains.network).ok_or("unsupported coin")?;
    let tx = crate::outbox::record(&chains.dir, p, tx_raw, unix_now())?;
    let began = std::time::Instant::now();
    let mut peers = 0;
    while peers == 0 && began.elapsed() < SEND_WAIT {
        if let Some(handle) = chains.follower(coin, p)
            && handle.status().peers > 0
            && let Some(runtime) = chains.runtime()
        {
            peers = runtime.block_on(crate::outbox::deliver(&chains.dir, p, &handle, &tx));
        }
        if peers == 0 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    Ok(SendResult { txid: tx.txid(p).to_string(), peers })
}

/// The payments still waiting (see `outbox::state`), trying again those that are due.
pub fn sent(req: &crate::outbox::StateRequest) -> Result<crate::outbox::State, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    let coin: CoinId = req.coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let p = params(coin, chains.network).ok_or("unsupported coin")?;
    // no connections are made for a coin with nothing to send
    let handle = if crate::outbox::any(&chains.dir, p) { chains.follower(coin, p) } else { None };
    let retry = |tx: dex_chain::Tx| {
        if let (Some(handle), Some(runtime)) = (handle.clone(), chains.runtime()) {
            let dir = chains.dir.clone();
            runtime.spawn(async move { crate::outbox::deliver(&dir, p, &handle, &tx).await });
        }
    };
    crate::outbox::state(&chains.dir, p, handle.as_ref(), req, unix_now(), retry)
}

/// An unconfirmed payment seen coming in.
#[derive(Clone, Serialize)]
pub struct Seen {
    pub txid: String,
    pub value_units: String,
    /// When it was first seen, seconds since 1970.
    pub at: u64,
}

#[derive(Serialize)]
pub struct ListenResult {
    /// A peer is announcing to us: a payment made now should be seen.
    pub listening: bool,
    pub seen: Vec<Seen>,
}

#[derive(Default)]
struct Ears {
    /// The one coin being listened for: its scripts, and the connections.
    on: Option<(CoinId, Vec<String>, dex_spv::sync::Listening)>,
    /// What has been heard, kept after listening ends until the app has it from a block.
    seen: HashMap<CoinId, Vec<Seen>>,
}

impl Ears {
    fn gather(&mut self) {
        let Some((coin, _, listening)) = &self.on else { return };
        let list = self.seen.entry(*coin).or_default();
        let now = unix_now();
        list.retain(|s| now.saturating_sub(s.at) < 24 * 3600);
        for found in listening.found() {
            let txid = hex::encode(found.txid.0);
            if !list.iter().any(|s| s.txid == txid) {
                list.push(Seen { txid, value_units: found.value.to_string(), at: now });
            }
        }
    }
}

static EARS: std::sync::LazyLock<Mutex<Ears>> = std::sync::LazyLock::new(Default::default);

/// While `on`, listens to the coin's network for payments to `scripts` that are not yet in a block. Returns what has been
/// seen so far. It costs data, so the app asks only while its Receive screen is open.
pub fn listen(coin: &str, scripts: &[String], on: bool) -> Result<ListenResult, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    let coin: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let p = params(coin, chains.network).ok_or("unsupported coin")?;
    let handle = if on { chains.follower(coin, p) } else { None };
    let runtime = chains.runtime();
    let mut ears = EARS.lock().unwrap_or_else(|e| e.into_inner());
    ears.gather();
    if !on {
        ears.on = None;
    } else if !ears.on.as_ref().is_some_and(|(c, s, _)| *c == coin && s == scripts)
        && let (Some(handle), Some(runtime)) = (handle, runtime)
    {
        let wanted = scripts.iter().map(|s| hex::decode(s).map(bitcoin::ScriptBuf::from_bytes)).collect::<Result<_, _>>().map_err(|_| "a script is not hex")?;
        let _inside = runtime.enter();
        ears.on = Some((coin, scripts.to_vec(), handle.listen(wanted)));
    }
    let listening = ears.on.as_ref().is_some_and(|(c, _, l)| *c == coin && l.connected() > 0);
    Ok(ListenResult { listening, seen: ears.seen.get(&coin).cloned().unwrap_or_default() })
}

/// The offers other dexd users make, heard directly from them (see `peers`).
pub fn peer_offers() -> Result<crate::peers::PeersResult, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    crate::peers::offers(&chains.dir, chains.network)
}

/// Goes on with unfinished swaps when only the app's service is running (see `peers::resume`).
pub fn resume(dir: &str, network: &str, test_net: &str) -> Result<(), String> {
    if dir.is_empty() {
        return Err("no folder was given".into());
    }
    if CHAINS.get().is_none() {
        if !test_net.is_empty() {
            crate::peers::use_test_net_json(test_net)?;
        }
        init(dir, network)?;
    }
    let c = CHAINS.get().ok_or("not started")?;
    crate::peers::resume(&c.dir, c.network)
}

/// Asks something of the phone's own swap engine (see `swaps::call`). Returns the answer as JSON.
pub fn swaps(request: &str) -> String {
    match CHAINS.get() {
        Some(c) => crate::swaps::call(&c.dir, c.network, request),
        None => crate::swaps::failed(&dex_types::DexError::internal("the app's core has not been started")),
    }
}

/// Reads the chain for the wallet's own coins (see `own::scan`). Returns at once with what is known so far.
pub fn own_coins(req: &crate::own::ScanRequest) -> Result<crate::own::ScanResult, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    let coin: CoinId = req.coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let p = params(coin, chains.network).ok_or("unsupported coin")?;
    let Some(handle) = chains.follower(coin, p) else { return Ok(crate::own::ScanResult::starting()) };
    let floor = floor_height(p);
    let restart = |from: u32| {
        let _ = std::fs::write(chains.start_file(coin), from.to_string());
        handle.restart_from(Some(from));
    };
    let fetch = |height: u32| {
        let running = chains.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((runtime, _)) = running.as_ref() {
            let handle = handle.clone();
            runtime.spawn(async move { crate::own::remember_block(&handle, height).await });
        }
    };
    crate::own::scan(p, &handle, &chains.dir, floor, unix_now(), req, restart, fetch)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Checks the coins a gateway reports for one coin type. Returns at once: coins the headers have not
/// reached are `waiting`, and a later call picks them up.
pub fn check(req: &CheckRequest) -> Result<CheckResult, String> {
    let chains = CHAINS.get().ok_or("the header check has not been started")?;
    let coin: CoinId = req.coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let p = params(coin, chains.network).ok_or("unsupported coin")?;
    let mut result = CheckResult::default();
    if req.coins.is_empty() {
        return Ok(result);
    }
    let Some(handle) = chains.follower(coin, p) else {
        for c in &req.coins {
            if c.tx_raw.is_empty() {
                result.no_proof += 1;
                continue;
            }
            match chains.proven.apply(coin, c, Verdict::Waiting, p.min_confirmations) {
                Verdict::Checked(ok) => result.checked.push(ok),
                _ => result.waiting += 1,
            }
        }
        return Ok(result);
    };
    let floor = floor_height(p);
    // the block of a checkpoint is known only by its hash, so start below the oldest coin
    let oldest = req.coins.iter().map(|c| c.height).filter(|h| *h > floor).min();
    if let Some(oldest) = oldest
        && oldest <= handle.base_height()
    {
        let start = oldest.saturating_sub(1);
        let _ = std::fs::write(chains.start_file(coin), start.to_string());
        handle.restart_from(Some(start));
    }
    let status = handle.status();
    // on proof-of-stake coins a disagreement between peers means the headers cannot be relied on
    let unsure = p.pow.is_none() && status.swaps_paused;
    let verified_tip = handle.verified_tip().0;
    for c in &req.coins {
        if c.tx_raw.is_empty() {
            result.no_proof += 1;
            continue;
        }
        if c.height <= floor {
            result.too_old += 1;
            continue;
        }
        let header = (!unsure).then(|| handle.header_at(c.height)).flatten();
        let mut verdict = check_one(p, c, header, verified_tip);
        if !unsure {
            verdict = chains.proven.apply(coin, c, verdict, p.min_confirmations);
        }
        match verdict {
            Verdict::Checked(ok) => result.checked.push(ok),
            Verdict::Waiting => result.waiting += 1,
            Verdict::Rejected => result.rejected += 1,
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::ScriptBuf;
    use dex_chain::{OutPoint, Tx, TxIn, TxOut, Txid};
    use dex_spv::header::{merkle_branch, merkle_root};
    use dex_types::Amount;

    fn claimed() -> (&'static ChainParams, ClaimedCoin, BlockHeader) {
        let p = params(CoinId::Ltc, Network::Regtest).unwrap();
        let tx = |tag: u8, value: u64| Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([tag; 32]), vout: 0 }, script_sig: ScriptBuf::from_bytes(vec![1, tag]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let (other, mine) = (tx(1, 5), tx(2, 70_000));
        let ids = [other.txid(p).0, mine.txid(p).0];
        let header = BlockHeader { version: 1, prev: [0; 32], merkle_root: merkle_root(&ids).unwrap(), time: 1, bits: 0x207f_ffff, nonce: 0, accumulator: None };
        let coin = ClaimedCoin {
            txid: hex::encode(ids[1]),
            vout: 0,
            tx_raw: hex::encode(mine.serialize(p)),
            height: 100,
            tx_index: 1,
            merkle_branch: merkle_branch(&ids, 1).unwrap().iter().map(hex::encode).collect(),
        };
        (p, coin, header)
    }

    #[test]
    fn a_proven_coin_takes_its_value_and_confirmations_from_the_phone() {
        let (p, coin, header) = claimed();
        let Verdict::Checked(ok) = check_one(p, &coin, Some(header), 102) else { panic!("should check") };
        assert_eq!((ok.value_units.as_str(), ok.confirmations), ("70000", 3));
    }

    #[test]
    fn a_coin_the_headers_have_not_reached_waits() {
        let (p, coin, header) = claimed();
        assert_eq!(check_one(p, &coin, None, 102), Verdict::Waiting);
        assert_eq!(check_one(p, &coin, Some(header), 99), Verdict::Waiting, "above the verified tip");
    }

    #[test]
    fn a_made_up_coin_is_rejected() {
        let (p, coin, header) = claimed();
        let mut elsewhere = header.clone();
        elsewhere.merkle_root = [9; 32];
        assert_eq!(check_one(p, &coin, Some(elsewhere), 102), Verdict::Rejected);
        let other_id = ClaimedCoin { txid: hex::encode([3; 32]), ..coin.clone() };
        assert_eq!(check_one(p, &other_id, Some(header.clone()), 102), Verdict::Rejected);
        assert_eq!(check_one(p, &ClaimedCoin { vout: 4, ..coin }, Some(header), 102), Verdict::Rejected);
    }

    #[test]
    fn a_deeply_proven_coin_stays_checked_while_headers_load_again() {
        let (p, coin, header) = claimed();
        let proven = Proven::default();
        let shallow = proven.apply(CoinId::Ltc, &coin, check_one(p, &coin, Some(header.clone()), 100), 6);
        assert!(matches!(shallow, Verdict::Checked(_)));
        assert_eq!(proven.apply(CoinId::Ltc, &coin, Verdict::Waiting, 6), Verdict::Waiting, "too shallow to remember");
        proven.apply(CoinId::Ltc, &coin, check_one(p, &coin, Some(header), 110), 6);
        assert!(matches!(proven.apply(CoinId::Ltc, &coin, Verdict::Waiting, 6), Verdict::Checked(_)));
        let moved = ClaimedCoin { height: 101, ..coin };
        assert_eq!(proven.apply(CoinId::Ltc, &moved, Verdict::Waiting, 6), Verdict::Waiting);
    }

    #[test]
    fn a_gateway_cannot_send_the_phone_back_to_the_start_of_a_chain() {
        for coin in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
            let p = params(coin, Network::Mainnet).unwrap();
            assert!(floor_height(p) > 0 && floor_height(p) < p.newest_checkpoint().0, "{}", coin.ticker());
        }
    }

    /// Follows the real networks. `cargo test -p dex-mobile --release live_headers -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the internet"]
    fn live_headers_reach_the_tip() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path().to_str().unwrap(), "mainnet").unwrap();
        let chains = CHAINS.get().unwrap();
        // the second pass is the app coming back from the background: saved headers, not a new download
        for coin in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi, CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
            let p = params(coin, Network::Mainnet).unwrap();
            let began = std::time::Instant::now();
            loop {
                if let Some(h) = chains.follower(coin, p) {
                    let s = h.status();
                    if s.state == "synced" {
                        println!("{}: {} headers after the checkpoint, verified {}, {:.1} s", coin.ticker(), s.tip_height - h.base_height(), s.verified_height, began.elapsed().as_secs_f32());
                        if coin == CoinId::Divi {
                            stop();
                            println!("stopped");
                        }
                        break;
                    }
                }
                assert!(began.elapsed().as_secs() < 240, "{} did not sync", coin.ticker());
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
}
