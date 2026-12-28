//! The phone as a dexd: dexd's own node, wallet, light clients, peer network and order book (`dex-node`, `dex-net`), with
//! no gateway in between. It is the app's only wallet: balances, payments and swaps all choose from the same coins.
//!
//! In a swap the phone always locks first, and with real coins only small amounts (docs/spec/09-phone-swaps.md). See `swaps`
//! for what the app can ask.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dex_node::PAIRS;
use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{CoinId, DexError, Network};
use dex_wallet::{KdfParams, Keystore};
use serde::Serialize;
use tokio::runtime::Runtime;

/// Far fewer connections than a desktop keeps: every one costs a phone data and battery.
const TARGET_PEERS: usize = 4;
const MAX_INBOUND: usize = 8;
const MAX_CONNECTIONS: usize = 24;
/// The dexds asked first to watch a swap with real coins, before any others the peer network names. They run on two
/// servers with different owners, so one failing does not leave a swap unwatched (docs/spec/09-phone-swaps.md).
const WATCHERS: [&str; 2] = [
    "/ip4/172.237.100.109/tcp/7651/p2p/12D3KooWCQhL3Mb41r2ezwEgaLh9oPykn2gWzSJ6XUyqgvjSpta7",
    "/ip4/152.53.111.201/tcp/7651/p2p/12D3KooWMmtCqcTTqc1ZLs9ssHk41kSubL9TUuoFXf8zGp7NvV6N",
];

/// An offer as the app shows it. Amounts are text, so none is too large for the app's numbers.
#[derive(Debug, Serialize)]
pub struct PeerOffer {
    pub order_id: String,
    pub pair: String,
    pub give_coin: &'static str,
    pub give_units: String,
    pub get_coin: &'static str,
    pub get_units: String,
    /// The least of it that can be taken: the same as the whole when it cannot be split.
    pub least_give_units: String,
    pub least_get_units: String,
    pub expires_at: u64,
    /// Who made it.
    pub person: dex_node::Person,
}

#[derive(Debug, Default, Serialize)]
pub struct PeersResult {
    /// dexd instances connected to now.
    pub peers: usize,
    /// How many of them relay connections to this phone.
    pub relays: usize,
    pub offers: Vec<PeerOffer>,
    /// How many are left out because their makers are not saved (see `Node::people_only_saved`).
    pub hidden: usize,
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
    let mut problem = "There is no seed node to try.".to_string();
    for addr in dex_net::default_seeds(network).iter().filter_map(|s| socket_of(s)) {
        match std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(_) => return format!("The seed node at {addr} can be reached, but no dexd connection was made."),
            Err(e) => problem = format!("This network cannot reach the seed node at {addr}: {e}."),
        }
    }
    problem
}

/// The IP and port in `/ip4/203.0.113.5/tcp/7651/p2p/...`.
fn socket_of(seed: &str) -> Option<SocketAddr> {
    let mut parts = seed.split('/').skip(2);
    let ip = parts.next()?.parse().ok()?;
    let port = parts.nth(1)?.parse().ok()?;
    Some(SocketAddr::new(ip, port))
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

struct Running {
    runtime: Runtime,
    node: Arc<Node>,
    started: std::time::Instant,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// The app is in the background, and the node is kept only for a swap that has not finished.
static BACKGROUND: AtomicBool = AtomicBool::new(false);

const ALL: [CoinId; 4] = [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi];

/// Payments not yet in a block are sent again: soon while one has reached nobody (and after every start, as an app is
/// seldom open for long), then every ten minutes, as dexd does.
static SEND_SOON: AtomicBool = AtomicBool::new(true);

pub(crate) fn send_soon() {
    SEND_SOON.store(true, Ordering::SeqCst);
}

async fn send_again(node: std::sync::Weak<Node>) {
    send_soon();
    let mut last = std::time::Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let Some(n) = node.upgrade() else { return };
        if SEND_SOON.load(Ordering::SeqCst) || last.elapsed() >= Duration::from_secs(600) {
            SEND_SOON.store(false, Ordering::SeqCst);
            last = std::time::Instant::now();
            if !n.rebroadcast_pending().await {
                send_soon();
            }
        }
    }
}

fn start(dir: &Path, network: Network) -> Result<Running, String> {
    let test = TEST_NET.lock().unwrap_or_else(|e| e.into_inner());
    let test = test.as_ref().filter(|_| network != Network::Mainnet);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    // payments and swaps have to go on after the app was killed: kept in a folder and database of their own
    let data_dir = dir.join(format!("dexd-{}", network.name()));
    dex_wallet::fsutil::create_private_dir(&data_dir).map_err(|e| e.to_string())?;
    let store = Arc::new(Store::open(&data_dir.join("dexd.redb")).map_err(|e| e.message)?);
    let headers: Vec<PathBuf> = ALL.iter().map(|c| format!("headers-{}-{}.bin", c.ticker(), network.name()).into()).collect();
    for f in headers.iter().filter(|f| !data_dir.join(f).exists()) {
        let _ = std::fs::rename(dir.join(f), data_dir.join(f)); // from before the app's wallet was dexd's
    }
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
    // before anything can choose coins to spend
    for coin in ALL {
        let Some(p) = dex_chain::params(coin, network) else { continue };
        let old = crate::outbox::load(dir, p)?;
        if !old.is_empty() {
            runtime.block_on(node.adopt_payments(coin, old)).map_err(|e| e.message)?;
        }
        crate::outbox::done(dir, p);
        let _ = std::fs::remove_file(dir.join(format!("scan-{}-{}.bin", coin.ticker(), network.name())));
    }
    {
        let _inside = runtime.enter();
        let none = HashMap::new();
        let connect = test.map_or(&none, |t| &t.coins);
        let coins: Vec<CoinId> = if connect.is_empty() { ALL.to_vec() } else { connect.keys().copied().collect() };
        node.start_chains_with(&coins, connect, |c| {
            c.target_peers = c.target_peers.min(crate::chains::PEERS);
            c.mempool = false;
        });
        // Balances and history can be seen while the wallet is locked. Kept where Android never copies it into a backup:
        // the folder beside the app's own (`noBackupFilesDir`), which the app makes before it asks anything.
        if let Some(place) = dir.parent().map(|p| p.join("no_backup")).filter(|p| p.is_dir()) {
            node.keep_view(&place);
        }
        node.start_p2p(net).map_err(|e| e.message)?;
    }
    runtime.spawn(send_again(Arc::downgrade(&node)));
    let follow = node.clone();
    // a phone can be lost for good: its coins never leave before two other dexds hold its signed refund
    let first = if network == Network::Mainnet { &WATCHERS[..] } else { &[] };
    let watchers = first.iter().map(|a| dex_net::parse_address(a)).collect::<Result<_, _>>()?;
    node.configure_watch(dex_node::WatchSettings { require: true, always: true, peers: watchers, ..Default::default() });
    // unfinished swaps go on from what was saved, before the app is told anything
    runtime.block_on(node.start_swaps());
    runtime.spawn(async move {
        follow.start_orders().await;
        follow.follow_offers(&PAIRS).await;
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
    let mut result = PeersResult { peers: info.peers.len(), relays: info.relays.len(), offers: Vec::new(), hidden: r.node.hidden_offers(), problem: None };
    if info.peers.is_empty() && r.started.elapsed() >= SETTLE {
        result.problem = Some(diagnose(network));
    }
    let own: std::collections::HashSet<String> = r.node.orders_list().into_iter().map(|o| o.order_id).collect();
    for pair in PAIRS {
        result.offers.extend(r.node.live_offers(pair).into_iter().filter(|o| !own.contains(&o.order_id)).map(|o| PeerOffer {
            order_id: o.order_id,
            pair: o.pair,
            give_coin: o.give.ticker(),
            give_units: o.give_units.to_string(),
            get_coin: o.get.ticker(),
            get_units: o.get_units.to_string(),
            least_give_units: o.least_give_units.to_string(),
            least_get_units: o.least_get_units.to_string(),
            expires_at: o.expires_at,
            person: r.node.person(&o.maker),
        }));
    }
    Ok(result)
}

/// Takes over the identity in a backup of a dexd ID (see `Node::id_restore`). The node ends with it; the next question starts
/// it again under the new identity.
pub fn restore_id(dir: &Path, network: Network, backup: String, password: String) -> Result<String, DexError> {
    drop(node(dir, network).map_err(DexError::internal)?);
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let r = running.as_ref().ok_or_else(|| DexError::internal("not running"))?;
    let code = r.runtime.block_on(r.node.id_restore(backup, password))?;
    finish(running.take());
    Ok(code)
}

/// Our own offers: how many other people can take now, and how many are hidden because the wallet is locked.
pub fn offers_up() -> (usize, usize) {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |r| r.node.offers_up())
}

/// Is there a reason to go on without the screens: a swap with something to do, or an offer someone may take?
fn wanted(r: &Running) -> bool {
    r.node.swaps_in_progress() > 0 || r.node.offers_up().0 > 0
}

/// How many swaps have something to do now. 0 when nothing is running.
pub fn swaps_in_progress() -> usize {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.node.swaps_in_progress())
}

/// Takes unfinished swaps up again without the app's screens, after Android ended the app and started only its service.
/// The wallet stays locked: what was signed ahead is enough to finish what had begun.
pub fn resume(dir: &Path, network: Network) -> Result<(), String> {
    if RUNNING.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return Ok(());
    }
    drop(node(dir, network)?);
    stop(); // that is, go on in the background if there is anything to do
    Ok(())
}

/// Drops every connection and thread, for an app that has gone to the background. While a swap has something to do, or an
/// offer of ours is up, it goes on instead, for as long as the phone lets it, and stops when that is over. A swap that only waits for its refund time,
/// for two days or more, does not keep the phone busy: the dexds that watch it send the refund, or the app does when it is
/// next opened. (Being stopped is safe at any moment: the
/// phone locks first, and every step is saved before it is taken.)
pub fn stop() {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if !running.as_ref().is_some_and(wanted) {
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
                if !running.as_ref().is_some_and(wanted) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watchers_are_two_different_dexds_named_by_peer_id() {
        let ids: Vec<String> = WATCHERS
            .iter()
            .map(|a| {
                dex_net::parse_address(a).unwrap();
                a.split_once("/p2p/").expect("a peer id, so nobody else can answer in its place").1.to_string()
            })
            .collect();
        assert_ne!(ids[0], ids[1]);
        let host = |a: &str| a.split('/').nth(2).unwrap().to_string();
        assert_ne!(host(WATCHERS[0]), host(WATCHERS[1]), "two servers, so one failing leaves the other");
    }

    #[test]
    fn every_built_in_seed_can_be_tried() {
        for s in dex_net::default_seeds(Network::Mainnet) {
            assert_eq!(socket_of(s).unwrap().port(), 7651, "{s}");
        }
        assert_eq!(socket_of("/ip4/203.0.113.5/tcp/99/p2p/x"), Some("203.0.113.5:99".parse().unwrap()));
        assert_eq!(socket_of("/ip4/203.0.113.5"), None);
    }
}
