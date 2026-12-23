//! The phone as a dexd peer. dexd's own node, peer network and order book (`dex-node`, `dex-net`), showing the
//! offers other dexd users make, with no gateway in between. It follows no chain and opens no wallet, so no coins can
//! move. The gateway is used as before.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::Network;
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

struct Running {
    runtime: Runtime,
    node: Arc<Node>,
    started: std::time::Instant,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn start(dir: &Path, network: Network, bootstrap: &[&str]) -> Result<Running, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    let store = Arc::new(Store::open(&dir.join(format!("peers-{}.redb", network.name()))).map_err(|e| e.message)?);
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::default());
    let node = Node::new(NodeSettings { data_dir: PathBuf::from(dir), rpc_listen: String::new(), network }, keystore, store);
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
        node.start_p2p(net).map_err(|e| e.message)?;
    }
    let follow = node.clone();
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

/// Starts the peer network if it is not running, and returns what is known now.
pub fn offers(dir: &Path, network: Network) -> Result<PeersResult, String> {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running.is_none() {
        *running = Some(start(dir, network, dex_net::default_seeds(network))?);
    }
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

/// Drops every connection and thread.
pub fn stop() {
    let Some(r) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    r.node.stop();
    r.runtime.shutdown_background();
}
