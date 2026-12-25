//! dexd: the peer-to-peer decentralized exchange daemon.
//!
//! Run it with no arguments: it creates its data folder, config and RPC token on first run.

mod crash;
mod config;
mod browser;
mod desktop;

use std::ffi::OsString;
use std::fs::File;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use clap::Parser;
use dex_rpc::{Node, NodeSettings, WatchSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore, fsutil};
use zeroize::Zeroizing;

/// Peer-to-peer decentralized exchange daemon.
#[derive(Parser, Debug)]
#[command(name = "dexd", version, about)]
struct Args {
    /// Data folder (default: ~/.dexd).
    #[arg(long, value_name = "DIR")]
    datadir: Option<PathBuf>,
    /// Network: mainnet, testnet or regtest (overrides dexd.toml). Non-mainnet data goes in a subfolder.
    #[arg(long, value_name = "NET")]
    network: Option<dex_types::Network>,
    /// JSON-RPC listen address (overrides dexd.toml).
    #[arg(long, value_name = "ADDR")]
    rpc_listen: Option<SocketAddr>,
    /// Peer-network listen address, e.g. /ip4/0.0.0.0/tcp/7651 (overrides dexd.toml; use a different port for a second dexd on one machine).
    #[arg(long, value_name = "MULTIADDR")]
    p2p_listen: Option<String>,
    /// Do not open the web page in a browser at start (overrides dexd.toml).
    #[arg(long)]
    no_browser: bool,
    /// Log level: error, warn, info, debug or trace (overrides dexd.toml).
    #[arg(long, value_name = "LEVEL")]
    log_level: Option<String>,
    /// Used by dexd when it restarts itself: the unlocked wallet comes in on standard input.
    #[arg(long = HANDED, hide = true)]
    handed: bool,
}

const HANDED: &str = "wallet-handed-over";

pub const WALLET_FILE: &str = "wallet.dexw";
pub const COOKIE_FILE: &str = "rpc.cookie";

/// How far a shutdown has got, so the watchdog can say what dexd was waiting for.
static STAGE: AtomicU8 = AtomicU8::new(0);
const STOP_RPC: u8 = 1;
const STOP_RUNTIME: u8 = 2;

/// How long dexd may take to stop before it gives up waiting and ends anyway.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Where dexd was started from and with what, so `update.restart` can start the same program again. Taken at the
/// start, because once an update has replaced the file Linux reports the running program's path as "... (deleted)".
struct Launch {
    exe: Option<PathBuf>,
    args: Vec<OsString>,
}

static LAUNCH: OnceLock<Launch> = OnceLock::new();

/// The unlocked wallet, for the dexd that takes over from this one (`Node::wallet_handoff`). Only set while restarting.
static HANDOFF: Mutex<Option<Zeroizing<String>>> = Mutex::new(None);

/// A pipe that holds `secret` and nothing else: it is in memory only, and gone once read.
fn pipe_with(secret: &str) -> std::io::Result<std::io::PipeReader> {
    use std::io::Write;
    let (r, mut w) = std::io::pipe()?;
    w.write_all(secret.as_bytes())?; // far smaller than what a pipe holds, so this cannot block
    Ok(r)
}

impl Launch {
    /// The program's path. Linux adds " (deleted)" to it once an update has replaced the file.
    fn program(&self) -> Option<PathBuf> {
        self.exe.as_ref().map(|p| match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
            Some(clean) => PathBuf::from(clean),
            None => p.clone(),
        })
    }
}

/// Starts dexd again as the installed version, with the arguments it had. On Unix it replaces this process (same
/// process id, so a service manager sees no restart); the data folder lock closes on exec. Elsewhere it starts a new
/// process and ends this one. Only returns if it could not start dexd.
fn restart(launch: &Launch) -> ExitCode {
    let Some(exe) = launch.program() else {
        eprintln!("dexd: stopped, but cannot tell where it was started from. Start it again by hand.");
        return ExitCode::FAILURE;
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(&launch.args);
    if let Some(secret) = HANDOFF.lock().unwrap_or_else(|e| e.into_inner()).take() {
        // without the pipe dexd still restarts, with the wallet locked
        if let Ok(r) = pipe_with(&secret) {
            cmd.arg(format!("--{HANDED}")).stdin(r);
        }
    }
    #[cfg(unix)]
    let err = {
        use std::os::unix::process::CommandExt;
        cmd.exec()
    };
    #[cfg(not(unix))]
    let err = match cmd.spawn() {
        Ok(_) => return ExitCode::SUCCESS,
        Err(e) => e,
    };
    eprintln!("dexd: stopped, but could not start {} again: {err}. Start it again by hand.", exe.display());
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let _ = LAUNCH.set(Launch { exe: std::env::current_exe().ok(), args: std::env::args_os().skip(1).filter(|a| a.to_str() != Some(&format!("--{HANDED}"))).collect() });
    let args = Args::parse();
    match run(args) {
        Ok(false) => ExitCode::SUCCESS,
        Ok(true) => restart(LAUNCH.get().expect("set at start")),
        Err(msg) => {
            eprintln!("dexd: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// Runs dexd until it is stopped. `true` means the stop was `update.restart`: the caller starts dexd again.
fn run(args: Args) -> Result<bool, String> {
    let handed = args.handed.then(|| {
        use std::io::Read;
        let mut text = Zeroizing::new(String::with_capacity(1024));
        let _ = std::io::stdin().take(1024).read_to_string(&mut text);
        text
    });
    let base = args.datadir.or_else(dex_types::default_datadir).ok_or("cannot find a home folder; pass --datadir")?;
    fsutil::create_private_dir(&base).map_err(|e| format!("cannot create data folder {}: {e}", base.display()))?;

    let cfg = config::load_or_create(&base.join("dexd.toml"))?;
    let network = args.network.unwrap_or(cfg.network);
    // Each network has its own folder (mainnet: the base folder), with its own wallet, database and cookie.
    let datadir = dex_types::network_dir(&base, network);
    fsutil::create_private_dir(&datadir).map_err(|e| format!("cannot create data folder {}: {e}", datadir.display()))?;
    let level = args.log_level.unwrap_or(cfg.log.level);
    init_logging(&level);
    crash::install(datadir.clone());

    // Only one dexd may use a data folder at a time.
    let lock = File::create(datadir.join(".lock")).map_err(|e| format!("cannot create lock file: {e}"))?;
    lock.try_lock().map_err(|_| format!("another dexd is already using {}", datadir.display()))?;

    let coins = cfg
        .coins
        .enabled
        .iter()
        .map(|s| s.parse::<dex_types::CoinId>().map_err(|_| format!("dexd.toml: unknown coin '{s}' in [coins] enabled (use BTC, LTC, RDD or DIVI)")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut connect = std::collections::HashMap::new();
    for (name, addrs) in &cfg.coins.connect {
        let coin = name.parse::<dex_types::CoinId>().map_err(|_| format!("dexd.toml: unknown coin '{name}' in [coins.connect]"))?;
        connect.insert(coin, addrs.clone());
    }
    let mut fees = std::collections::HashMap::new();
    for (name, text) in &cfg.coins.fee_per_kb {
        let coin = name.parse::<dex_types::CoinId>().map_err(|_| format!("dexd.toml: unknown coin '{name}' in [coins.fee_per_kb]"))?;
        let fee = dex_types::Amount::parse(text.trim(), coin.decimals()).map_err(|e| format!("dexd.toml: [coins.fee_per_kb] {name} = \"{text}\": {e}"))?;
        fees.insert(coin, fee);
    }
    let listen = args.rpc_listen.unwrap_or(cfg.rpc.listen);
    if !listen.ip().is_loopback() && !cfg.rpc.allow_remote {
        return Err(format!(
            "refusing to listen for RPC on {listen}, which other computers can reach. \
             Use a 127.0.0.1 address, or set allow_remote = true in dexd.toml if you really need this."
        ));
    }

    let store = Arc::new(Store::open(&datadir.join("dexd.redb")).map_err(|e| e.to_string())?);
    let keystore = Keystore::new(datadir.join(WALLET_FILE), KdfParams::default());
    let has_wallet = keystore.exists();
    let node = Node::new(NodeSettings { data_dir: datadir.clone(), rpc_listen: listen.to_string(), network }, keystore, store);

    node.set_fee_overrides(fees).map_err(|e| format!("dexd.toml: [coins.fee_per_kb]: {}", e.message))?;

    let watch_peers = cfg.watch.peers.iter().map(|a| dex_net::parse_address(a).map_err(|e| format!("[watch] peers {e}"))).collect::<Result<_, _>>()?;
    node.configure_watch(WatchSettings { serve: cfg.watch.serve, max_swaps: cfg.watch.max_swaps, peers: watch_peers, require: cfg.watch.require });
    node.allow_lock_first(cfg.swaps.taker_locks_first);
    let cfg_remote = cfg.remote;
    let cfg_prices = cfg.prices;
    let cfg_update = cfg.update;
    let open_browser = cfg.ui.open_browser && !args.no_browser;
    let mut cfg_p2p = cfg.p2p;
    if let Some(a) = args.p2p_listen {
        cfg_p2p.listen = vec![a];
    }

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    let restart_wanted = runtime.block_on(async move {
        // before any command is taken: a wallet unlocked with no chains running yet would never be watched
        node.start_chains(&coins, &connect);
        let token = new_token()?;
        let devices = dex_rpc::devices::Devices::open(node.store().clone());
        let (handle, bound) = dex_rpc::serve_with(node.clone(), listen, Some(token.clone()), devices.clone()).await.map_err(|e| format!("cannot listen on {listen}: {e}"))?;
        // devices (a phone) reach dexd over HTTPS here, only when the owner has turned it on
        let remote = if cfg_remote.enabled {
            let names = dex_rpc::tls::default_names(&cfg_remote.names);
            let identity = dex_rpc::tls::load_or_create(&datadir, names).map_err(|e| format!("[remote]: the certificate: {e}"))?;
            let host = identity.names.first().cloned().unwrap_or_else(|| "127.0.0.1".into());
            let url = format!("https://{host}:{}", cfg_remote.listen.port());
            let (h, addr) = dex_rpc::remote::serve_remote(node.clone(), devices, cfg_remote.listen, &identity, url.clone()).await.map_err(|e| format!("[remote]: cannot listen on {}: {e}", cfg_remote.listen))?;
            tracing::info!(listen = %addr, "paired devices can reach dexd at {url} (certificate {}); pair one with `dex-cli pair`", identity.fingerprint);
            Some(h)
        } else {
            None
        };
        let cookie = datadir.join(COOKIE_FILE);
        write_cookie(&cookie, &token)?;
        tracing::info!(version = dex_types::VERSION, network = %network, datadir = %datadir.display(), rpc = %bound, "dexd started");
        node.start_rebroadcast();
        node.configure_prices(coins.iter().map(|c| c.to_string()).collect(), cfg_prices.enabled);
        node.configure_updates(cfg_update.check);
        if cfg_p2p.enabled {
            let listen = cfg_p2p.listen.iter().map(|a| a.parse::<dex_net::Multiaddr>().map_err(|e| format!("[p2p] listen {a}: {e}"))).collect::<Result<Vec<_>, _>>()?;
            let mut net = dex_net::NetConfig::new(network, listen, datadir.join("p2p.key"));
            net.bootstrap = cfg_p2p.bootstrap.iter().map(|a| dex_net::parse_address(a).map_err(|e| format!("[p2p] bootstrap {e}"))).collect::<Result<_, _>>()?;
            if cfg_p2p.default_seeds {
                for a in dex_net::default_seeds(network) {
                    if let Ok(addr) = dex_net::parse_address(a) {
                        net.bootstrap.push(addr);
                    }
                }
            }
            net.peers_path = Some(datadir.join("peers.txt"));
            net.mdns = cfg_p2p.mdns;
            net.target_peers = cfg_p2p.target_peers;
            if cfg_p2p.max_inbound == 0 || cfg_p2p.max_connections < cfg_p2p.max_inbound || cfg_p2p.max_connections < cfg_p2p.target_peers {
                return Err("[p2p] max_inbound must be at least 1, and max_connections at least max_inbound and target_peers (defaults: 128 and 160)".into());
            }
            net.max_inbound = cfg_p2p.max_inbound;
            net.max_connections = cfg_p2p.max_connections;
            net.bans_path = Some(datadir.join("bans.txt"));
            net.upnp = cfg_p2p.upnp && network != dex_types::Network::Regtest;
            net.relay_server = cfg_p2p.relay;
            net.external_addrs = cfg_p2p.external.iter().map(|a| a.parse::<dex_net::Multiaddr>().map_err(|e| format!("[p2p] external {a}: {e}"))).collect::<Result<_, _>>()?;
            node.start_p2p(net).map_err(|e| e.message)?;
        }
        node.start_watch().await;
        node.start_swaps().await;
        node.start_orders().await;
        node.start_trades().await;
        node.configure_login_start(dex_rpc::LoginStart {
            get: Box::new(desktop::starts_at_login),
            set: Box::new(|on| {
                let l = LAUNCH.get().expect("set at start");
                let args = l.args.iter().map(|a| a.to_str().map(str::to_string)).collect::<Option<Vec<_>>>();
                let exe = args.is_some().then(|| l.program()).flatten();
                desktop::start_at_login(on, exe.as_deref(), &args.unwrap_or_default())
            }),
        });
        let restarted = handed.is_some();
        if let Some(text) = handed
            && let Err(e) = node.wallet_resume(&text).await
        {
            tracing::warn!("the wallet is locked after the restart: {}", e.message);
        }
        node.start_auto_unlock();
        remind_to_unlock(node.clone());
        if open_browser {
            browser::open_ui(bound, &token, restarted);
        }
        if !has_wallet {
            tracing::info!("no wallet yet: create or restore one on the web page (`dex-cli ui` opens it), or with `dex-cli wallet.create` or `dex-cli wallet.restore`");
        }

        let mut stop = node.shutdown_requested();
        tokio::select! {
            _ = shutdown_signal() => tracing::info!("shutdown signal received"),
            _ = stop.changed() => {}
        }
        let restart_wanted = node.restart_requested();
        if restart_wanted {
            *HANDOFF.lock().unwrap_or_else(|e| e.into_inner()) = node.wallet_handoff().await;
        }
        start_watchdog(restart_wanted);
        STAGE.store(STOP_RPC, Ordering::SeqCst);
        if let Some(r) = remote {
            let _ = r.stop();
        }
        let _ = handle.stop();
        handle.stopped().await;
        let _ = std::fs::remove_file(&cookie);
        STAGE.store(STOP_RUNTIME, Ordering::SeqCst);
        tracing::info!("dexd stopped");
        Ok::<bool, String>(restart_wanted)
    })?;
    // dropping the runtime waits for tasks that are still running; the watchdog covers that
    drop(runtime);
    drop(lock);
    Ok(restart_wanted)
}

/// Says once, some time after the start, that offers are waiting for the wallet to be unlocked.
fn remind_to_unlock(node: Arc<Node>) {
    // if it unlocks by itself, give that time first
    let wait = Duration::from_secs(if node.auto_unlock_is_on() { 300 } else { 30 });
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let n = node.offers_waiting_for_unlock().await;
        if n > 0 {
            let text = format!("{} hidden from other people until you unlock your wallet.", if n == 1 { "Your offer is".into() } else { format!("Your {n} offers are") });
            tracing::warn!("{text} Open the page with `dex-cli ui`.");
            desktop::notify("dexd: your wallet is locked", &text);
        }
    });
}

/// After a stop was asked for: if dexd is still running `STOP_GRACE` later, say what it was waiting for and end the
/// process anyway. Safe, because every swap state change and signed transaction is saved before it is broadcast, and
/// swaps resume at the next start. A plain thread, so it works even when the async runtime is stuck.
fn start_watchdog(restart_wanted: bool) {
    let spawned = std::thread::Builder::new().name("shutdown-watchdog".into()).spawn(move || {
        std::thread::sleep(STOP_GRACE);
        let waiting = match STAGE.load(Ordering::SeqCst) {
            STOP_RPC => "connections to its RPC server to close",
            _ => "background tasks to finish",
        };
        tracing::warn!("dexd was still stopping after {} seconds, waiting for {waiting}; ending it now. Swaps are saved before every step and carry on at the next start.", STOP_GRACE.as_secs());
        if restart_wanted && let Some(l) = LAUNCH.get() {
            let _ = restart(l); // returns only if it could not start dexd
        }
        std::process::exit(1);
    });
    if let Err(e) = spawned {
        tracing::warn!("cannot start the shutdown watchdog: {e}");
    }
}

fn init_logging(level: &str) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    // Colours only on a terminal (so a redirected log file stays plain text), unless forced with DEXD_COLOR=always;
    // NO_COLOR turns them off.
    let forced = std::env::var("DEXD_COLOR").is_ok_and(|v| v == "always");
    let ansi = forced || (std::io::IsTerminal::is_terminal(&std::io::stderr()) && std::env::var_os("NO_COLOR").is_none());
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).with_ansi(ansi).with_writer(CoinColors { enabled: ansi }).init();
}

/// Writes each log line to stderr with the coin names (BTC, LTC, RDD, DIVI) in their own colours: only the name, not the
/// whole line.
#[derive(Clone, Copy)]
struct CoinColors {
    enabled: bool,
}

struct LineWriter {
    buf: Vec<u8>,
    enabled: bool,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CoinColors {
    type Writer = LineWriter;
    fn make_writer(&'a self) -> LineWriter {
        LineWriter { buf: Vec::new(), enabled: self.enabled }
    }
}

impl std::io::Write for LineWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        use std::io::Write;
        let out = if self.enabled { colour_coins(&self.buf) } else { std::mem::take(&mut self.buf) };
        let _ = std::io::stderr().lock().write_all(&out);
    }
}

/// Colours chosen to read on dark and light terminals (24-bit colour): Litecoin blue, Reddcoin red, Divi purple.
const COIN_COLOURS: [(&[u8], &str); 4] = [(b"BTC", "\x1b[38;2;247;147;26m"), (b"LTC", "\x1b[38;2;80;130;210m"), (b"RDD", "\x1b[38;2;226;5;18m"), (b"DIVI", "\x1b[38;2;237;43;91m")];

/// Wraps each whole-word coin ticker in its colour and resets to the default colour straight after it.
fn colour_coins(line: &[u8]) -> Vec<u8> {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::with_capacity(line.len() + 32);
    let mut i = 0;
    'outer: while i < line.len() {
        if i == 0 || !word(line[i - 1]) {
            for (name, colour) in COIN_COLOURS {
                if line[i..].starts_with(name) && !line.get(i + name.len()).is_some_and(|b| word(*b)) {
                    out.extend_from_slice(colour.as_bytes());
                    out.extend_from_slice(name);
                    out.extend_from_slice(b"\x1b[39m");
                    i += name.len();
                    continue 'outer;
                }
            }
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no OS randomness: {e}"))?;
    Ok(hex::encode(bytes))
}

/// Replaces rpc.cookie atomically, owner-only. (A fresh token is made at every start.)
fn write_cookie(path: &Path, token: &str) -> Result<(), String> {
    let tmp = path.with_extension("cookie.tmp");
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        use std::io::Write;
        let mut f = fsutil::open_owner_only(&tmp)?;
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    result.map_err(|e| format!("cannot write {}: {e}", path.display()))
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod colour_tests {
    use super::colour_coins;

    #[test]
    fn colours_only_whole_coin_names() {
        let s = String::from_utf8(colour_coins(b"INFO LTC: synced; RDDX and XLTC and DIVI.")).unwrap();
        assert!(s.contains("\x1b[38;2;80;130;210mLTC\x1b[39m: synced"));
        assert!(s.contains("\x1b[38;2;237;43;91mDIVI\x1b[39m."));
        assert!(s.contains("RDDX and XLTC"), "names inside other words are left alone");
        assert_eq!(colour_coins(b"nothing here"), b"nothing here");
    }
}
