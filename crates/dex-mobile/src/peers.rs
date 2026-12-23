//! Trial: the phone as a dexd peer. dexd's own node, peer network and order book (`dex-node`, `dex-net`), showing the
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
/// Offers listed for each side of each pair.
const DEPTH: usize = 20;

#[derive(Debug, Serialize)]
pub struct PeerOffer {
    pub pair: String,
    pub side: String,
    pub base_amount_units: u64,
    pub price: String,
    pub expires_at: u64,
    pub summary: String,
}

#[derive(Debug, Default, Serialize)]
pub struct PeersResult {
    /// dexd instances connected to now.
    pub peers: usize,
    /// How many of them relay connections to this phone.
    pub relays: usize,
    pub offers: Vec<PeerOffer>,
}

struct Running {
    runtime: Runtime,
    node: Arc<Node>,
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
    Ok(Running { runtime, node })
}

/// Starts the peer network if it is not running, and returns what is known now.
pub fn offers(dir: &Path, network: Network) -> Result<PeersResult, String> {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running.is_none() {
        *running = Some(start(dir, network, dex_net::default_seeds(network))?);
    }
    let r = running.as_ref().ok_or("not running")?;
    let info = r.runtime.block_on(r.node.net_info()).map_err(|e| e.message)?;
    let mut result = PeersResult { peers: info.peers.len(), relays: info.relays.len(), offers: Vec::new() };
    for pair in PAIRS {
        let book = r.node.book_get(pair.to_string(), Some(DEPTH)).map_err(|e| e.message)?;
        result.offers.extend(book.asks.into_iter().chain(book.bids).map(|o| PeerOffer {
            pair: o.pair,
            side: o.side,
            base_amount_units: o.base_amount_units,
            price: o.price,
            expires_at: o.expires_at,
            summary: o.summary,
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
