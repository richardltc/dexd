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
        match indexes.get(&coin).and_then(|idx| idx.tip()) {
            Some((h, hdr)) => (h, vec![hdr.hash()]),
            None => (0, vec![coin_params.genesis_hash]),
        }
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
