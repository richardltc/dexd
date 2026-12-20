//! `dex-gateway`: open-source public edge server for Flutter mobile clients.
//!
//! See `docs/spec/08-mobile-gateway.md` and `docs/gateway-deploy.md`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use dex_types::{CoinId, Network};

const SYNC_POLL: Duration = Duration::from_secs(15);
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
    /// Directory for persistent gateway state (watchtower jobs, script index).
    #[arg(long)]
    datadir: Option<PathBuf>,
    /// Repeatable coin P2P peer to sync from, e.g. `--peer LTC=127.0.0.1:9333`.
    #[arg(long = "peer")]
    peers: Vec<String>,
    /// Optional local `dexd` RPC address to mirror live offers from, e.g. `127.0.0.1:7650`.
    #[arg(long = "dexd-rpc")]
    dexd_rpc: Option<SocketAddr>,
    /// Path to `dexd`'s `rpc.cookie` bearer token file (used with `--dexd-rpc`).
    #[arg(long = "dexd-cookie")]
    dexd_cookie: Option<PathBuf>,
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let network: Network = args.network.parse()?;

    let mut peers = Vec::with_capacity(args.peers.len());
    for raw in &args.peers {
        peers.push(parse_peer_arg(raw)?);
    }

    let state = match &args.datadir {
        Some(dir) => {
            tracing::info!(datadir = %dir.display(), "opening persistent watchtower store");
            dex_gateway::server::GatewayState::open(network, dir)?
        }
        None => dex_gateway::server::GatewayState::new(network),
    };

    for (coin, addr) in peers {
        let st = state.clone();
        tracing::info!(coin = coin.ticker(), peer = %addr, "starting P2P block sync loop");
        tokio::spawn(async move {
            loop {
                match dex_gateway::sync::sync_coin_once(st.clone(), coin, addr).await {
                    Ok((count, actions)) if count > 0 || !actions.is_empty() => {
                        tracing::info!(coin = coin.ticker(), blocks = count, watch_actions = actions.len(), "synced blocks");
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(coin = coin.ticker(), peer = %addr, error = %e, "P2P sync error");
                    }
                }
                tokio::time::sleep(SYNC_POLL).await;
            }
        });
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

    let (handle, local) = dex_gateway::server::serve(state, args.listen).await?;
    tracing::info!(%network, listen = %local, "dex-gateway listening");
    tokio::signal::ctrl_c().await?;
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
}
