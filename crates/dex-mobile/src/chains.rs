//! What the app asks of the core beyond single calculations: one dexd (see `peers`) that keeps the wallet, follows the
//! coins' chains and knows the other dexds. Nothing here keeps a view of the wallet's coins of its own: two views could
//! spend the same coins.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use dex_types::{CoinId, Network};
use serde::Serialize;

/// Connections per coin: enough for the three-group quorum of proof-of-stake coins, without costing
/// the phone what a desktop's eight would.
pub(crate) const PEERS: usize = 5;

struct App {
    dir: PathBuf,
    network: Network,
}

static APP: OnceLock<App> = OnceLock::new();

fn app() -> Result<&'static App, String> {
    APP.get().ok_or_else(|| "the app's core has not been started".into())
}

/// Says where everything is kept. Call once at start-up; it does no work of its own.
pub fn init(dir: &str, network: &str) -> Result<(), String> {
    let network: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let _ = APP.set(App { dir: dir.into(), network });
    Ok(())
}

/// For an app that has gone to the background: no connections, timers or threads are left, unless a swap has something to
/// do (see `peers::stop`). The next question starts everything again from what was saved.
pub fn stop() {
    {
        let mut ears = EARS.lock().unwrap_or_else(|e| e.into_inner());
        ears.gather();
        ears.on = None;
    }
    crate::peers::stop();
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
    /// The one coin being listened for.
    on: Option<(CoinId, dex_spv::sync::Listening)>,
    /// What has been heard, kept after listening ends until the app has it from a block.
    seen: HashMap<CoinId, Vec<Seen>>,
}

impl Ears {
    fn gather(&mut self) {
        let Some((coin, listening)) = &self.on else { return };
        let list = self.seen.entry(*coin).or_default();
        let now = unix_now();
        list.retain(|s| now.saturating_sub(s.at) < 24 * 3600);
        for found in listening.found() {
            let txid = found.txid.to_string();
            if !list.iter().any(|s| s.txid == txid) {
                list.push(Seen { txid, value_units: found.value.to_string(), at: now });
            }
        }
    }
}

static EARS: std::sync::LazyLock<Mutex<Ears>> = std::sync::LazyLock::new(Default::default);

/// While `on`, listens to the coin's network for payments to the wallet that are not yet in a block. Returns what has been
/// seen so far. It costs data, so the app asks only while its Receive screen is open. The wallet must be unlocked.
pub fn listen(coin: &str, on: bool) -> Result<ListenResult, String> {
    let app = app()?;
    let coin: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let source = if on {
        let (node, runtime) = crate::peers::node(&app.dir, app.network)?;
        let scripts = runtime.block_on(node.receive_scripts(coin)).map_err(|e| e.message)?;
        node.chain(coin).map(|h| (h, scripts, runtime))
    } else {
        None
    };
    let mut ears = EARS.lock().unwrap_or_else(|e| e.into_inner());
    ears.gather();
    if !on {
        ears.on = None;
    } else if !ears.on.as_ref().is_some_and(|(c, _)| *c == coin)
        && let Some((handle, scripts, runtime)) = source
    {
        let _inside = runtime.enter();
        ears.on = Some((coin, handle.listen(scripts)));
    }
    let listening = ears.on.as_ref().is_some_and(|(c, l)| *c == coin && l.connected() > 0);
    Ok(ListenResult { listening, seen: ears.seen.get(&coin).cloned().unwrap_or_default() })
}

/// The offers other dexd users make, heard directly from them (see `peers`).
pub fn peer_offers() -> Result<crate::peers::PeersResult, String> {
    let app = app()?;
    crate::peers::offers(&app.dir, app.network)
}

/// Goes on with unfinished swaps when only the app's service is running (see `peers::resume`).
pub fn resume(dir: &str, network: &str, test_net: &str) -> Result<(), String> {
    if dir.is_empty() {
        return Err("no folder was given".into());
    }
    if APP.get().is_none() {
        if !test_net.is_empty() {
            crate::peers::use_test_net_json(test_net)?;
        }
        init(dir, network)?;
    }
    let app = app()?;
    crate::peers::resume(&app.dir, app.network)
}

/// Asks something of the phone's own dexd (see `swaps::call`). Returns the answer as JSON.
pub fn swaps(request: &str) -> String {
    match app() {
        Ok(a) => crate::swaps::call(&a.dir, a.network, request),
        Err(e) => crate::swaps::failed(&dex_types::DexError::internal(e)),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
