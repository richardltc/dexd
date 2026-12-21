//! P2P block synchronization bridge for `dex-gateway`.
//!
//! Connects directly to coin peers via `dex_spv::peer::Peer` (no Electrum, no external coin daemon
//! RPC), fetches new blocks, feeds them into `GatewayState::apply_block`, and drains/announces
//! cross-chain watchtower claim/refund transactions queued for `coin`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dex_chain::params::params;
use dex_spv::SpvError;
use dex_spv::peer::Peer;
use dex_types::CoinId;

use crate::server::GatewayState;
use crate::watchtower::WatchAction;

const CONNECT_WAIT: Duration = Duration::from_secs(10);
const SEED_LOOKUP_WAIT: Duration = Duration::from_secs(5);
const BLOCK_BATCH: usize = 8;

/// Resolves P2P peer addresses from `coin`'s built-in `dns_seeds` (handling both hostnames and
/// literal IP addresses). Returns unique socket addresses.
pub async fn resolve_seed_peers(coin: CoinId, network: dex_types::Network) -> Vec<SocketAddr> {
    let Some(coin_params) = params(coin, network) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for seed in coin_params.dns_seeds {
        if let Ok(ip) = seed.parse::<std::net::IpAddr>() {
            let addr = SocketAddr::new(ip, coin_params.default_port);
            if !out.contains(&addr) {
                out.push(addr);
            }
            continue;
        }
        if let Ok(Ok(addrs)) = tokio::time::timeout(
            SEED_LOOKUP_WAIT,
            tokio::net::lookup_host((*seed, coin_params.default_port)),
        )
        .await
        {
            for addr in addrs {
                if !out.contains(&addr) {
                    out.push(addr);
                }
            }
        }
    }
    out
}

/// Computes the `(base_height, locator_hashes)` to start `get_headers` from.
/// Prefers the live index tip, then an operator-configured `--start-height` checkpoint, then
/// `fallback_checkpoint` (the coin's built-in newest checkpoint, or `(0, genesis_hash)`).
pub fn sync_locator(
    tip: Option<(u32, [u8; 32])>,
    checkpoint: Option<(u32, [u8; 32])>,
    fallback_checkpoint: (u32, [u8; 32]),
) -> (u32, Vec<[u8; 32]>) {
    if let Some((h, hash)) = tip {
        (h, vec![hash])
    } else if let Some((h, hash)) = checkpoint {
        (h, vec![hash])
    } else {
        (fallback_checkpoint.0, vec![fallback_checkpoint.1])
    }
}

/// Resolves `coin`'s built-in DNS seeds and syncs from the first peer that responds.
pub async fn sync_coin_auto_once(
    state: Arc<GatewayState>,
    coin: CoinId,
) -> Result<(SocketAddr, usize, Vec<WatchAction>), SpvError> {
    let peers = resolve_seed_peers(coin, state.network).await;
    if peers.is_empty() {
        return Err(SpvError::Invalid(format!("no DNS seed peers found for {}", coin.ticker())));
    }
    let mut last_err = None;
    for peer_addr in peers {
        match sync_coin_once(state.clone(), coin, peer_addr).await {
            Ok((count, actions)) => return Ok((peer_addr, count, actions)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| SpvError::Invalid(format!("all peers failed for {}", coin.ticker()))))
}

/// Pulls new blocks from `peer_addr` for `coin`, indexes them into `state` (which automatically
/// enqueues any triggered cross-chain watchtower transactions), and announces all queued outbound
/// transactions for `coin` back onto the peer network. Failed broadcasts are re-queued to retry.
pub async fn sync_coin_once(
    state: Arc<GatewayState>,
    coin: CoinId,
    peer_addr: SocketAddr,
) -> Result<(usize, Vec<WatchAction>), SpvError> {
    let coin_params = params(coin, state.network)
        .ok_or_else(|| SpvError::Invalid(format!("unsupported coin {}", coin.ticker())))?;

    let (tip_height, locator) = {
        let indexes = state.indexes.read().map_err(|_| SpvError::Invalid("index lock poisoned".into()))?;
        let tip = indexes.get(&coin).and_then(|idx| idx.tip()).map(|(h, hdr)| (h, hdr.hash()));
        let checkpoint = state.start_checkpoints.read().ok().and_then(|m| m.get(&coin).copied());
        sync_locator(tip, checkpoint, coin_params.newest_checkpoint())
    };

    let mut peer = Peer::connect(peer_addr, coin_params, CONNECT_WAIT).await?;
    let headers = peer.get_headers(&locator).await?;

    let mut indexed = 0usize;
    let mut all_actions = Vec::new();
    let mut next_height = tip_height.saturating_add(1);

    for chunk in headers.chunks(BLOCK_BATCH) {
        let hashes: Vec<[u8; 32]> = chunk.iter().map(|h| h.hash()).collect();
        let blocks = peer.get_blocks(&hashes).await?;
        let st = state.clone();
        let start_height = next_height;
        let (count, batch_actions) = tokio::task::spawn_blocking(move || {
            let mut n = 0usize;
            let mut acts = Vec::new();
            let mut deltas = Vec::with_capacity(blocks.len());
            let mut h = start_height;
            for block in blocks {
                let (actions, delta) = st
                    .apply_block_with_delta(coin, h, &block)
                    .map_err(|e| SpvError::Invalid(e.to_string()))?;
                acts.extend(actions);
                deltas.push(delta);
                n += 1;
                h = h.saturating_add(1);
            }
            st.persist_deltas(coin, &deltas);
            Ok::<(usize, Vec<WatchAction>), SpvError>((n, acts))
        })
        .await
        .map_err(|e| SpvError::Invalid(e.to_string()))??;
        all_actions.extend(batch_actions);
        indexed += count;
        next_height = next_height.saturating_add(count as u32);
        // Yield briefly between batches so HTTP/WS RPC requests stay snappy during catch-up.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Drain and announce all outbound transactions queued for `coin` (including claims triggered
    // by another coin's block). Re-queue any that fail to send so they retry on the next tick.
    for tx in state.drain_outbound(coin) {
        if peer.announce_tx(&tx).await.is_err() {
            state.enqueue_outbound(coin, tx);
        }
    }

    Ok((indexed, all_actions))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_locator_prefers_tip_then_checkpoint_then_fallback() {
        let fallback = (4_340_412, [0xAA; 32]);
        let cp = (2_850_000, [0xBB; 32]);
        let tip = (2_850_010, [0xCC; 32]);

        assert_eq!(sync_locator(None, None, fallback), (4_340_412, vec![fallback.1]));
        assert_eq!(sync_locator(None, Some(cp), fallback), (2_850_000, vec![cp.1]));
        assert_eq!(sync_locator(Some(tip), Some(cp), fallback), (2_850_010, vec![tip.1]));
    }
}
