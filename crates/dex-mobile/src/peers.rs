//! The phone as a dexd peer. dexd's own node, peer network and order book (`dex-node`, `dex-net`), showing the
//! offers other dexd users make, with no gateway in between.
//!
//! On mainnet it follows no chain and opens no wallet, so no coins can move. On the test networks it is a whole dexd: it
//! also follows the chains and runs swaps, in which the phone always locks first (docs/spec/09-phone-swaps.md, and
//! `swaps` for what the app can ask of it).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde::Serialize;
use tokio::runtime::Runtime;

/// Far fewer connections than a desktop keeps: every one costs a phone data and battery.
const TARGET_PEERS: usize = 4;
const MAX_INBOUND: usize = 8;
const MAX_CONNECTIONS: usize = 24;
const PAIRS: [&str; 6] = ["BTC-DIVI", "BTC-LTC", "BTC-RDD", "DIVI-LTC", "DIVI-RDD", "LTC-RDD"];

/// An offer as the app shows it. Amounts are text, so none is too large for the app's numbers.
#[derive(Debug, Serialize)]
pub struct PeerOffer {
    pub order_id: String,
    pub pair: String,
    pub give_coin: &'static str,
    pub give_units: String,
    pub get_coin: &'static str,
    pub get_units: String,
    pub expires_at: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct PeersResult {
    /// dexd instances connected to now.
    pub peers: usize,
    /// How many of them relay connections to this phone.
    pub relays: usize,
    pub offers: Vec<PeerOffer>,
    /// Why there is no connection, in plain English, when there is none.
    pub problem: Option<String>,
}

impl PeersResult {
    pub(crate) fn failed(why: String) -> PeersResult {
        PeersResult { problem: Some(why), ..PeersResult::default() }
    }
}

/// How long to wait before saying anything is wrong.
const SETTLE: Duration = Duration::from_secs(15);

/// Tells a blocked network from a fault of our own: can a seed node be reached at all?
fn diagnose(network: Network) -> String {
    for seed in dex_net::default_seeds(network) {
        let Ok(addr) = seed.parse::<std::net::SocketAddr>() else { continue };
        return match std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(_) => format!("The seed node at {addr} can be reached, but no dexd connection was made."),
            Err(e) => format!("This network cannot reach the seed node at {addr}: {e}."),
        };
    }
    "There is no seed node to try.".into()
}

/// For tests on a machine of their own: which nodes to use instead of the ones found on the network.
#[derive(Default)]
pub struct TestNet {
    pub coins: HashMap<CoinId, Vec<SocketAddr>>,
    pub dexds: Vec<String>,
}

static TEST_NET: Mutex<Option<TestNet>> = Mutex::new(None);

/// Ignored on mainnet.
pub fn use_test_net(net: TestNet) {
    *TEST_NET.lock().unwrap_or_else(|e| e.into_inner()) = Some(net);
}

/// The same from text: `{"coins": {"LTC": ["10.0.2.2:19444"]}, "dexds": ["/ip4/..."]}`.
pub fn use_test_net_json(json: &str) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Net {
        coins: HashMap<String, Vec<SocketAddr>>,
        dexds: Vec<String>,
    }
    let n: Net = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let coins = n.coins.into_iter().map(|(c, a)| c.parse().map(|c| (c, a)).map_err(|_| format!("{c} is not a coin"))).collect::<Result<_, String>>()?;
    use_test_net(TestNet { coins, dexds: n.dexds });
    Ok(())
}

/// Swaps from the phone are for test coins only until the later stages of the plan are done.
pub(crate) fn swaps_allowed(network: Network) -> bool {
    network != Network::Mainnet
}

struct Running {
    runtime: Runtime,
    node: Arc<Node>,
    started: std::time::Instant,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// The app is in the background, and the node is kept only for a swap that has not finished.
static BACKGROUND: AtomicBool = AtomicBool::new(false);

fn start(dir: &Path, network: Network) -> Result<Running, String> {
    let test = TEST_NET.lock().unwrap_or_else(|e| e.into_inner());
    let test = test.as_ref().filter(|_| network != Network::Mainnet);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    let swaps = swaps_allowed(network);
    // what a swap needs to go on after the app was killed is kept in a folder and database of its own
    let (data_dir, db) = if swaps { (dir.join(format!("dexd-{}", network.name())), "dexd.redb".to_string()) } else { (PathBuf::from(dir), format!("peers-{}.redb", network.name())) };
    if swaps {
        dex_wallet::fsutil::create_private_dir(&data_dir).map_err(|e| e.to_string())?;
    }
    let store = Arc::new(Store::open(&data_dir.join(db)).map_err(|e| e.message)?);
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::default());
    let node = Node::new(NodeSettings { data_dir, rpc_listen: String::new(), network }, keystore, store);
    let bootstrap: Vec<String> = match test {
        Some(t) => t.dexds.clone(),
        None => dex_net::default_seeds(network).iter().map(|s| s.to_string()).collect(),
    };
    let mut net = dex_net::NetConfig::new(network, Vec::new(), dir.join("p2p.key"));
    net.bootstrap = bootstrap.iter().map(|a| dex_net::parse_address(a)).collect::<Result<_, _>>()?;
    net.peers_path = Some(dir.join("peers.txt"));
    net.bans_path = Some(dir.join("bans.txt"));
    net.target_peers = TARGET_PEERS;
    net.max_inbound = MAX_INBOUND;
    net.max_connections = MAX_CONNECTIONS;
    // a phone carries no one else's traffic
    net.relay_server = false;
    {
        let _inside = runtime.enter();
        if swaps {
            let none = HashMap::new();
            let connect = test.map_or(&none, |t| &t.coins);
            let coins: Vec<CoinId> = if connect.is_empty() { vec![CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] } else { connect.keys().copied().collect() };
            node.start_chains_with(&coins, connect, |c| {
                c.target_peers = c.target_peers.min(crate::chains::PEERS);
                c.mempool = false;
            });
        }
        node.start_p2p(net).map_err(|e| e.message)?;
    }
    let follow = node.clone();
    if swaps {
        // a phone can be lost for good: its coins never leave before two other dexds hold its signed refund
        node.configure_watch(dex_node::WatchSettings { require: true, ..Default::default() });
        // unfinished swaps go on from what was saved, before the app is told anything
        runtime.block_on(node.start_swaps());
        let _inside = runtime.enter();
        node.start_rebroadcast();
    }
    runtime.spawn(async move {
        follow.start_orders().await;
        // asking for a pair's offers needs someone to ask
        while follow.net_info().await.is_ok_and(|i| i.peers.is_empty()) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        for pair in PAIRS {
            if let Err(e) = follow.book_watch(pair.to_string()).await {
                tracing::debug!("cannot watch {pair}: {}", e.message);
            }
        }
    });
    Ok(Running { runtime, node, started: std::time::Instant::now() })
}

/// The node, started if it is not running, and what to run its work on.
pub(crate) fn node(dir: &Path, network: Network) -> Result<(Arc<Node>, tokio::runtime::Handle), String> {
    BACKGROUND.store(false, Ordering::SeqCst);
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running.is_none() {
        *running = Some(start(dir, network)?);
    }
    let r = running.as_ref().ok_or("not running")?;
    Ok((r.node.clone(), r.runtime.handle().clone()))
}

/// Starts the peer network if it is not running, and returns what is known now.
pub fn offers(dir: &Path, network: Network) -> Result<PeersResult, String> {
    drop(node(dir, network)?);
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let r = running.as_ref().ok_or("not running")?;
    let info = r.runtime.block_on(r.node.net_info()).map_err(|e| e.message)?;
    let mut result = PeersResult { peers: info.peers.len(), relays: info.relays.len(), offers: Vec::new(), problem: None };
    if info.peers.is_empty() && r.started.elapsed() >= SETTLE {
        result.problem = Some(diagnose(network));
    }
    for pair in PAIRS {
        result.offers.extend(r.node.live_offers(pair).into_iter().map(|o| PeerOffer {
            order_id: o.order_id,
            pair: o.pair,
            give_coin: o.give.ticker(),
            give_units: o.give_units.to_string(),
            get_coin: o.get.ticker(),
            get_units: o.get_units.to_string(),
            expires_at: o.expires_at,
        }));
    }
    Ok(result)
}

/// How many swaps have something to do now. 0 when nothing is running.
pub fn swaps_in_progress() -> usize {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.node.swaps_in_progress())
}

/// Takes unfinished swaps up again without the app's screens, after Android ended the app and started only its service.
/// The wallet stays locked: what was signed ahead is enough to finish what had begun.
pub fn resume(dir: &Path, network: Network) -> Result<(), String> {
    if !swaps_allowed(network) || RUNNING.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return Ok(());
    }
    drop(node(dir, network)?);
    stop(); // that is, go on in the background if there is anything to do
    Ok(())
}

/// Drops every connection and thread, for an app that has gone to the background. While a swap has something to do it goes
/// on instead, for as long as the phone lets it, and stops when that is over. A swap that only waits for its refund time,
/// for two days or more, does not keep the phone busy: the dexds that watch it send the refund, or the app does when it is
/// next opened. (Being stopped is safe at any moment: the
/// phone locks first, and every step is saved before it is taken.)
pub fn stop() {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if !running.as_ref().is_some_and(|r| r.node.swaps_in_progress() > 0) {
        finish(running.take());
        return;
    }
    if !BACKGROUND.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(15));
                let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !BACKGROUND.load(Ordering::SeqCst) {
                    return;
                }
                if !running.as_ref().is_some_and(|r| r.node.swaps_in_progress() > 0) {
                    BACKGROUND.store(false, Ordering::SeqCst);
                    finish(running.take());
                    return;
                }
            }
        });
    }
}

fn finish(r: Option<Running>) {
    let Some(Running { runtime, node, .. }) = r else { return };
    node.stop();
    drop(node);
    // waits a moment, so that the database is closed before it can be opened again
    runtime.shutdown_timeout(Duration::from_secs(3));
}
