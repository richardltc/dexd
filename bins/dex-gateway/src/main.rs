//! `dex-gateway`: open-source public edge server for Flutter mobile clients.
//!
//! See `docs/spec/08-mobile-gateway.md` and `docs/gateway-deploy.md`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use dex_gateway::sync::Follower;
use dex_types::{CoinId, Network};

const SYNC_POLL: Duration = Duration::from_secs(5);
const CATCHUP_POLL: Duration = Duration::from_millis(50);
const ERROR_POLL: Duration = Duration::from_secs(5);
const PROGRESS_LOG: Duration = Duration::from_secs(30);
/// A chain with no new block for this long is reported.
const STALLED: Duration = Duration::from_secs(45 * 60);
const DEXD_BOOK_POLL: Duration = Duration::from_secs(5);

#[derive(Debug, Parser)]
#[command(name = "dex-gateway", about = "Public non-custodial gateway for dex mobile clients")]
struct Args {
    /// Network to serve (mainnet, testnet, or regtest).
    #[arg(long, default_value = "mainnet")]
    network: String,
    /// Listen address for HTTPS/WSS clients (use 127.0.0.1:7660 behind Caddy, or 0.0.0.0:7660 standalone).
    #[arg(long, default_value = "0.0.0.0:7660")]
    listen: SocketAddr,
    /// Serve HTTPS with the gateway's own certificate, made on first start and kept in `--datadir`.
    /// For a gateway reached by IP address: apps pin the fingerprint it logs at each start.
    #[arg(long, requires = "datadir")]
    tls: bool,
    /// Directory for persistent gateway state (watchtower jobs, script index).
    #[arg(long)]
    datadir: Option<PathBuf>,
    /// Repeatable coin P2P peer to sync from, e.g. `--peer LTC=127.0.0.1:9333`.
    #[arg(long = "peer")]
    peers: Vec<String>,
    /// Automatically discover P2P peers from each coin's built-in DNS seeds (like `dexd`) for
    /// any supported coin without an explicit `--peer` flag.
    #[arg(long = "auto-peers")]
    auto_peers: bool,
    /// Optional repeatable coin filter for `--auto-peers` (e.g. `--sync-coin DIVI --sync-coin LTC`).
    /// When omitted, `--auto-peers` syncs every supported coin.
    #[arg(long = "sync-coin")]
    sync_coins: Vec<String>,
    /// Lean mode: persist only UTXOs and history matching watched scripts (registered via
    /// `chain.watch`, `chain.utxos`, or `chain.history`). Keeps disk usage under ~20 MB even with BTC.
    #[arg(long = "watch-only")]
    watch_only: bool,
    /// Optional repeatable starting checkpoint so sync skips historical blocks, e.g.
    /// `--start-height LTC=2850000:<64-hex-block-hash>`.
    #[arg(long = "start-height")]
    start_heights: Vec<String>,
    /// Optional local `dexd` RPC address to mirror live offers from, e.g. `127.0.0.1:7650`.
    #[arg(long = "dexd-rpc")]
    dexd_rpc: Option<SocketAddr>,
    /// Path to `dexd`'s `rpc.cookie` bearer token file (used with `--dexd-rpc`).
    #[arg(long = "dexd-cookie")]
    dexd_cookie: Option<PathBuf>,
}

/// Ctrl+C, or the SIGTERM a service manager sends. Ending without closing the index makes the next
/// start repair it, which takes minutes on a large one.
async fn stop_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            r = tokio::signal::ctrl_c() => r,
            _ = term.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

fn parse_peer_arg(raw: &str) -> Result<(CoinId, SocketAddr), String> {
    let (coin_str, addr_str) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --peer '{raw}': expected COIN=HOST:PORT"))?;
    let coin: CoinId = coin_str.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let addr: SocketAddr = addr_str
        .parse()
        .map_err(|e| format!("invalid peer address '{addr_str}': {e}"))?;
    Ok((coin, addr))
}

fn parse_start_height_arg(raw: &str) -> Result<(CoinId, u32, [u8; 32]), String> {
    let (coin_str, rest) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --start-height '{raw}': expected COIN=HEIGHT:HASH"))?;
    let (height_str, hash_str) = rest
        .split_once(':')
        .ok_or_else(|| format!("invalid --start-height '{raw}': expected COIN=HEIGHT:HASH"))?;
    let coin: CoinId = coin_str.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let height: u32 = height_str
        .parse()
        .map_err(|e| format!("invalid height '{height_str}': {e}"))?;
    let bytes = hex::decode(hash_str)
        .map_err(|_| format!("invalid block hash hex '{hash_str}'"))?;
    let hash: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "block hash must be exactly 32 bytes (64 hex chars)".to_string())?;
    Ok((coin, height, hash))
}

/// Indexes `coin` for as long as the gateway runs, and says so when it stops moving.
async fn index_chain(mut follower: Follower, coin: CoinId) {
    let (mut moved, mut complained) = (Instant::now(), Instant::now());
    let mut logged = (Instant::now(), 0usize);
    loop {
        let (wait, why) = match follower.step().await {
            Ok(progress) if progress.blocks > 0 => {
                moved = Instant::now();
                logged.1 += progress.blocks;
                if logged.0.elapsed() >= PROGRESS_LOG || !progress.actions.is_empty() {
                    tracing::info!(coin = coin.ticker(), blocks = logged.1, watch_actions = progress.actions.len(), "synced blocks");
                    logged = (Instant::now(), 0);
                }
                (CATCHUP_POLL, None)
            }
            Ok(_) => (SYNC_POLL, None),
            Err(e) => {
                tracing::warn!(coin = coin.ticker(), error = %e, "P2P sync error");
                (ERROR_POLL, Some(e.to_string()))
            }
        };
        if moved.elapsed() >= STALLED && complained.elapsed() >= STALLED {
            complained = Instant::now();
            let chain = follower.status();
            tracing::error!(coin = coin.ticker(), minutes = moved.elapsed().as_secs() / 60, peers = chain.peers, verified = chain.verified_height, why = why.as_deref().unwrap_or(""), "no new block: this chain has stopped moving");
        }
        tokio::time::sleep(wait).await;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let network: Network = args.network.parse()?;

    let mut peers = Vec::with_capacity(args.peers.len());
    for raw in &args.peers {
        peers.push(parse_peer_arg(raw)?);
    }
    let mut start_heights = Vec::with_capacity(args.start_heights.len());
    for raw in &args.start_heights {
        start_heights.push(parse_start_height_arg(raw)?);
    }

    let state = match &args.datadir {
        Some(dir) => {
            tracing::info!(datadir = %dir.display(), "opening persistent watchtower store");
            dex_gateway::server::GatewayState::open(network, dir)?
        }
        None => dex_gateway::server::GatewayState::new(network),
    };

    if args.watch_only {
        tracing::info!("watch-only mode enabled: persisting only watched script UTXOs and history");
        state.set_watch_only(true);
    }

    for (coin, height, hash) in start_heights {
        tracing::info!(coin = coin.ticker(), height, hash = %hex::encode(hash), "setting P2P sync start checkpoint");
        state.set_start_checkpoint(coin, height, hash);
    }

    // coins with named peers follow those; with --auto-peers every other (or listed) coin discovers its own
    let mut follow: std::collections::BTreeMap<CoinId, Vec<SocketAddr>> = Default::default();
    for (coin, addr) in peers {
        follow.entry(coin).or_default().push(addr);
    }
    let mut allowed_auto_coins = std::collections::BTreeSet::new();
    for raw in &args.sync_coins {
        let coin: CoinId = raw.parse()?;
        allowed_auto_coins.insert(coin);
    }
    if args.auto_peers {
        for coin in state.coins() {
            if allowed_auto_coins.is_empty() || allowed_auto_coins.contains(&coin) {
                follow.entry(coin).or_default();
            }
        }
    }
    for (coin, connect) in follow {
        tracing::info!(coin = coin.ticker(), peers = ?connect, "following the chain (no peers listed: discovered ones)");
        let follower = Follower::new(state.clone(), coin, connect)?;
        tokio::spawn(index_chain(follower, coin));
    }

    if let (Some(rpc_addr), Some(cookie_path)) = (args.dexd_rpc, args.dexd_cookie) {
        let st = state.clone();
        tracing::info!(dexd_rpc = %rpc_addr, cookie = %cookie_path.display(), "starting live dexd order-book mirror");
        tokio::spawn(async move {
            let _ = dex_gateway::dexd_bridge::ensure_watching(rpc_addr, &cookie_path).await;
            let mut last_total = usize::MAX;
            loop {
                match dex_gateway::dexd_bridge::fetch_live_books(rpc_addr, &cookie_path).await {
                    Ok(books) => {
                        let total: usize = books.values().map(Vec::len).sum();
                        if let Ok(mut guard) = st.mirrored_offers.write() {
                            *guard = books;
                        }
                        if total != last_total {
                            last_total = total;
                            st.publish_market_update(serde_json::json!({ "kind": "book_updated", "offers": total }));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(dexd_rpc = %rpc_addr, error = %e, "dexd order-book mirror error");
                    }
                }
                tokio::time::sleep(DEXD_BOOK_POLL).await;
            }
        });
    }

    let (handle, local) = match args.datadir.as_ref().filter(|_| args.tls) {
        Some(dir) => {
            let identity = dex_gateway::tls::load_or_create(dir)?;
            let served = dex_gateway::tls::serve(state, args.listen, &identity).await?;
            // not through the log: the owner needs this whatever the log level
            eprintln!("HTTPS certificate fingerprint (enter it in the app): {}", identity.fingerprint);
            served
        }
        None => dex_gateway::server::serve(state, args.listen).await?,
    };
    tracing::info!(%network, listen = %local, tls = args.tls, "dex-gateway listening");
    stop_signal().await?;
    tracing::info!("shutdown signal received");
    let _ = handle.stop();
    handle.stopped().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_peer_args() {
        let (coin, addr) = parse_peer_arg("LTC=127.0.0.1:9333").unwrap();
        assert_eq!(coin, CoinId::Ltc);
        assert_eq!(addr, "127.0.0.1:9333".parse::<SocketAddr>().unwrap());
        assert!(parse_peer_arg("LTC:9333").is_err());
        assert!(parse_peer_arg("NOPE=127.0.0.1:9333").is_err());
    }

    #[test]
    fn parses_valid_and_rejects_invalid_start_height_args() {
        let h = "11".repeat(32);
        let (coin, height, hash) = parse_start_height_arg(&format!("LTC=2850000:{h}")).unwrap();
        assert_eq!(coin, CoinId::Ltc);
        assert_eq!(height, 2_850_000);
        assert_eq!(hash, [0x11; 32]);
        assert!(parse_start_height_arg("LTC=2850000").is_err());
        assert!(parse_start_height_arg("LTC=notanumber:abcd").is_err());
        assert!(parse_start_height_arg("LTC=100:abcd").is_err());
    }
}
