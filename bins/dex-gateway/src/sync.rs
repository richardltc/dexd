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
const BLOCK_BATCH: usize = 16;

/// Computes the `(base_height, locator_hashes)` to start `get_headers` from.
/// Prefers the live index tip, then an operator-configured `--start-height` checkpoint, then genesis.
pub fn sync_locator(
    tip: Option<(u32, [u8; 32])>,
    checkpoint: Option<(u32, [u8; 32])>,
    genesis_hash: [u8; 32],
) -> (u32, Vec<[u8; 32]>) {
    if let Some((h, hash)) = tip {
        (h, vec![hash])
    } else if let Some((h, hash)) = checkpoint {
        (h, vec![hash])
    } else {
        (0, vec![genesis_hash])
    }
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
        sync_locator(tip, checkpoint, coin_params.genesis_hash)
    };

    let mut peer = Peer::connect(peer_addr, coin_params, CONNECT_WAIT).await?;
    let headers = peer.get_headers(&locator).await?;

    let mut indexed = 0usize;
    let mut all_actions = Vec::new();
    let mut next_height = tip_height.saturating_add(1);

    for chunk in headers.chunks(BLOCK_BATCH) {
        let hashes: Vec<[u8; 32]> = chunk.iter().map(|h| h.hash()).collect();
        let blocks = peer.get_blocks(&hashes).await?;
        for block in blocks {
            let actions = state
                .apply_block(coin, next_height, &block)
                .map_err(|e| SpvError::Invalid(e.to_string()))?;
            all_actions.extend(actions);
            indexed += 1;
            next_height = next_height.saturating_add(1);
        }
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
    fn sync_locator_prefers_tip_then_checkpoint_then_genesis() {
        let genesis = [0xAA; 32];
        let cp = (2_850_000, [0xBB; 32]);
        let tip = (2_850_010, [0xCC; 32]);

        assert_eq!(sync_locator(None, None, genesis), (0, vec![genesis]));
        assert_eq!(sync_locator(None, Some(cp), genesis), (2_850_000, vec![cp.1]));
        assert_eq!(sync_locator(Some(tip), Some(cp), genesis), (2_850_010, vec![tip.1]));
    }
}
