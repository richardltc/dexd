//! dexd.toml: every setting is optional and has a safe default.

use std::net::SocketAddr;
use std::path::Path;

use serde::Deserialize;

/// Written to the data folder on first run, so users can see every setting.
pub const DEFAULT_FILE: &str = r#"# dexd configuration.
# Every setting is optional: the values shown are the defaults.

# mainnet, testnet or regtest. Testnet and regtest keep a separate wallet and data in a
# subfolder of the data folder (for example ~/.dexd/regtest), so they never touch your real coins.
network = "mainnet"

[rpc]
# Address of the JSON-RPC interface that front ends connect to.
listen = "127.0.0.1:7650"
# Only local programs may connect unless this is true. Leave it false unless you know
# you need remote access: anyone who can reach the port and read rpc.cookie controls the wallet.
allow_remote = false

[coins]
# The coins dexd follows (each needs its own network connection). Names: BTC, LTC, RDD, DIVI.
# Swaps pay a fixed fee, raised by 50% every few blocks if a claim or refund does not confirm. On Bitcoin, where fees can
# rise far above the built-in 20 satoshis per byte for hours, consider setting a higher rate (below) on busy days.
enabled = ["BTC", "LTC", "RDD", "DIVI"]

# Optional: the fee dexd pays per kilobyte on swaps and sends, by coin, in whole coins. Left out, each coin uses its
# built-in rate. Example for Bitcoin, 0.0003 BTC per kB = 30 satoshis per byte:
# [coins.fee_per_kb]
# BTC = "0.0003"

# Optional: connect to these peers instead of finding them through the coin's DNS seeds
# (for example a regtest node of your own). Example:  [coins.connect]  LTC = ["127.0.0.1:19444"]

[p2p]
# The peer network: other dexd instances connect here to swap with you. This port is public on purpose
# (the RPC port above stays local). Set enabled = false to run without it.
enabled = true
listen = ["/ip4/0.0.0.0/tcp/7651"]
# Other dexd instances to connect to first: a plain IP and port such as "203.0.113.5:7651", or a full address
# ending in /p2p/<peer id> (what `net.info` shows; safer, because it also checks who answers).
# Peers you have met are remembered in peers.txt and found again by themselves; this is only a way in.
bootstrap = []
# Also use the seed addresses that come with this dexd (the project's master node). Switch off to rely only on your own
# list, the peers you have met and your local network.
default_seeds = true
# Find other dexd instances on your local network.
mdns = true
# How many peer connections to keep up.
target_peers = 8
# The most connections other peers may open to you, and the most of any kind. Keep the second a little higher than the
# first, so dexd can always reach the peer it is swapping with.
max_inbound = 128
max_connections = 160
# Ask your home router to open the listening port (UPnP, NAT-PMP or PCP). If dexd still cannot be reached from outside, other peers
# connect to it through a relay, and try to open a direct connection from there.
upnp = true
# Relay connections for other peers that cannot be reached directly. Only does anything if this dexd is reachable.
relay = true
# Addresses you know this dexd can be reached at from outside, for example a port you forwarded by hand:
# external = ["/ip4/203.0.113.5/tcp/7651"]
external = []

[swaps]
# Let people who take your offers lock their coins first and hold the swap's secret, with you locking second. Made for
# phones, which may be switched off at any moment. The one with the secret can wait and see how the price moves before
# finishing, so only switch it on if you accept that. While this is new, real swaps of this kind are
# limited to about 50 dollars each.
taker_locks_first = false

[watch]
# If dexd is off for too long during a swap, or this computer is lost, your coins in it could be lost too. So before your
# coins are locked, dexd leaves your refund and what finishes the swap, already signed, with two other dexds that stay
# on. They hold no key, and those transactions can only pay you.
# Set require = true to never lock coins without two of them. While false, dexd warns and goes on when it cannot find
# them, and it is up to you to keep it running until the swap ends.
require = false
# Dexds to ask first, such as another one of your own that is always on: full addresses ending in /p2p/<peer id>.
peers = []
# Watch other people's swaps for them. For a dexd that is always on and reachable from outside. It needs no wallet, cannot
# take anyone's coins, and reads every block of BTC and LTC while it watches a swap of theirs (up to about 95 MB and 45 MB a day).
serve = false
# The most swaps to watch at once.
max_swaps = 200

[remote]
# Let devices you have paired (such as your phone) reach dexd over HTTPS on your network. Off by default: nothing
# beyond this computer can reach dexd until you turn it on. Pair a device with `dex-cli pair`. The master token
# (rpc.cookie) is never accepted here; each device has its own, which you can remove with `dex-cli unpair`.
enabled = false
# Where it listens.
listen = "0.0.0.0:7652"
# Other names or addresses the certificate must cover, such as this computer's name on your network. Its address on
# your local network is found by itself.
names = []

[prices]
# dexd can ask two outside price services (api.coingecko.com and api.coinpaprika.com) what each coin is worth in US
# dollars. It uses that to show roughly what amounts are worth (in dollars and BTC) and, when nobody else has made an
# offer on a pair, to suggest a starting price. Off by default. If you turn it on, those two sites see this computer's
# internet address, and which coins dexd follows (nothing about your wallet, offers or amounts). Prices are only ever
# shown to you. They are never used to accept an offer or run a swap. Small coins trade very little, so treat these as
# rough. You can also switch this on and off on the Settings page; that choice is saved and wins over this line.
enabled = false

[update]
# dexd looks on GitHub (github.com/richardltc/dexd) for a newer release 45 seconds after it starts and then every 12 hours,
# and tells you on the web page and with `dex-cli update` when there is one. GitHub sees this computer's internet address.
# Nothing is installed unless you say so. When you do, dexd checks the download against a signature made with the
# project's release key, keeps the old program (as dexd.previous), never updates while a swap is running and never
# restarts by itself. Only done on mainnet. Set this to false to stop looking.
check = true

[ui]
# When dexd starts in a terminal on a desktop, open its web page in your browser (the same page `dex-cli ui` opens).
# Never done when dexd runs without a terminal or a desktop (a service, a server) or listens beyond this computer.
# `dexd --no-browser` skips it once.
open_browser = true

[log]
# error, warn, info, debug or trace. The RUST_LOG environment variable overrides it.
level = "info"
"#;

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub network: dex_types::Network,
    pub rpc: Rpc,
    pub coins: Coins,
    pub p2p: P2p,
    pub swaps: Swaps,
    pub watch: Watch,
    pub remote: Remote,
    pub prices: Prices,
    pub update: Update,
    pub ui: Ui,
    pub log: Log,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Coins {
    pub enabled: Vec<String>,
    pub connect: std::collections::BTreeMap<String, Vec<SocketAddr>>,
    /// Fee per kB by coin, as decimal text in whole coins.
    pub fee_per_kb: std::collections::BTreeMap<String, String>,
}

impl Default for Coins {
    fn default() -> Self {
        Self { enabled: vec!["BTC".into(), "LTC".into(), "RDD".into(), "DIVI".into()], connect: Default::default(), fee_per_kb: Default::default() }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rpc {
    pub listen: SocketAddr,
    pub allow_remote: bool,
}

impl Default for Rpc {
    fn default() -> Self {
        Self { listen: SocketAddr::from(([127, 0, 0, 1], dex_types::DEFAULT_RPC_PORT)), allow_remote: false }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct P2p {
    pub enabled: bool,
    pub listen: Vec<String>,
    pub bootstrap: Vec<String>,
    pub default_seeds: bool,
    pub mdns: bool,
    pub target_peers: usize,
    pub max_inbound: usize,
    pub max_connections: usize,
    pub upnp: bool,
    pub relay: bool,
    pub external: Vec<String>,
}

impl Default for P2p {
    fn default() -> Self {
        Self { enabled: true, listen: vec!["/ip4/0.0.0.0/tcp/7651".into()], bootstrap: vec![], default_seeds: true, mdns: true, target_peers: 8, max_inbound: 128, max_connections: 160, upnp: true, relay: true, external: vec![] }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Swaps {
    pub taker_locks_first: bool,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watch {
    pub require: bool,
    pub peers: Vec<String>,
    pub serve: bool,
    pub max_swaps: usize,
}

impl Default for Watch {
    fn default() -> Self {
        Self { require: false, peers: vec![], serve: false, max_swaps: 200 }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Remote {
    pub enabled: bool,
    pub listen: SocketAddr,
    pub names: Vec<String>,
}

impl Default for Remote {
    fn default() -> Self {
        Self { enabled: false, listen: SocketAddr::from(([0, 0, 0, 0], 7652)), names: vec![] }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Prices {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    pub check: bool,
}

impl Default for Update {
    fn default() -> Self {
        Self { check: true }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ui {
    pub open_browser: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self { open_browser: true }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub level: String,
}

impl Default for Log {
    fn default() -> Self {
        Self { level: "info".into() }
    }
}

/// Reads the config, writing the default file first if there is none.
pub fn load_or_create(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        dex_wallet::fsutil::write_new_file(path, DEFAULT_FILE.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{} has a mistake: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_matches_defaults() {
        let c: Config = toml::from_str(DEFAULT_FILE).unwrap();
        assert_eq!(c.rpc.listen, Rpc::default().listen);
        assert!(!c.rpc.allow_remote);
        assert!(c.p2p.enabled);
        assert_eq!(c.p2p.listen, P2p::default().listen);
        assert!(c.ui.open_browser);
        assert_eq!(c.log.level, "info");
        assert_eq!(c.network, dex_types::Network::Mainnet);
    }

    #[test]
    fn fee_rates_are_read_by_coin() {
        let c: Config = toml::from_str("[coins]\nenabled = [\"BTC\"]\n[coins.fee_per_kb]\nBTC = \"0.0003\"\n").unwrap();
        assert_eq!(c.coins.enabled, vec!["BTC"]);
        assert_eq!(c.coins.fee_per_kb["BTC"], "0.0003");
        // the shipped default sets none, and follows all four coins
        let d: Config = toml::from_str(DEFAULT_FILE).unwrap();
        assert!(d.coins.fee_per_kb.is_empty());
        assert_eq!(d.coins.enabled, vec!["BTC", "LTC", "RDD", "DIVI"]);
        assert_eq!(Config::default().coins.enabled, d.coins.enabled);
    }

    #[test]
    fn network_can_be_chosen_and_typos_are_refused() {
        assert_eq!(toml::from_str::<Config>("network = \"regtest\"").unwrap().network, dex_types::Network::Regtest);
        assert!(toml::from_str::<Config>("network = \"devnet\"").is_err());
    }

    #[test]
    fn typos_are_reported() {
        assert!(toml::from_str::<Config>("[rpc]\nlisten_addr = \"127.0.0.1:1\"").is_err());
    }
}
