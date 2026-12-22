//! Feeds `dex-gateway`'s index from the chain `dex-spv` follows.
//!
//! Which blocks are the real ones is decided by `dex-spv`, by the same rules as in `dexd`: it
//! compares peers, follows the chain with the most work (or that enough peers agree on), refuses
//! outdated software and starts from known checkpoints. This module only fetches the verified blocks,
//! records what is in them, takes the records back for a block that was replaced, and announces the
//! watchtower's queued transactions.

use std::net::SocketAddr;
use std::sync::Arc;

use dex_chain::params::{Hash32, params};
use dex_spv::peer::Peer;
use dex_spv::{SpvError, SyncConfig, SyncHandle};
use dex_types::CoinId;

use crate::server::GatewayState;
use crate::watchtower::WatchAction;

/// Blocks asked for in one request.
const BLOCK_BATCH: u32 = 8;
/// After a restart headers are read from this far behind the index, so that a replaced block near
/// its tip can still be compared.
const RESTART_MARGIN: u32 = 1000;

/// Keeps one coin's index in step with the chain.
pub struct Follower {
    state: Arc<GatewayState>,
    coin: CoinId,
    chain: SyncHandle,
    /// Where an empty index starts: the newest checkpoint, or `--start-height`.
    start: (u32, Option<Hash32>),
    /// The connection blocks are downloaded over, kept while it works.
    source: Option<Peer>,
    /// Moves on after a failure, to ask another peer.
    failures: usize,
}

/// What one `step` did.
#[derive(Debug, Default)]
pub struct Progress {
    /// Blocks indexed or taken back.
    pub blocks: usize,
    pub actions: Vec<WatchAction>,
}

impl Follower {
    /// Starts following `coin`'s chain. `connect` names the peers to use (an operator's own node,
    /// trusted alone); when empty they are discovered and must agree. Call inside a tokio runtime.
    pub fn new(state: Arc<GatewayState>, coin: CoinId, connect: Vec<SocketAddr>) -> Result<Follower, SpvError> {
        let p = params(coin, state.network).ok_or_else(|| SpvError::Invalid(format!("unsupported coin {}", coin.ticker())))?;
        let asked = state.start_checkpoints.read().ok().and_then(|m| m.get(&coin).copied());
        let start = asked.map_or_else(|| (p.newest_checkpoint().0, None), |(h, hash)| (h, Some(hash)));
        let mut cfg = SyncConfig::for_network(state.network);
        if !connect.is_empty() {
            cfg.quorum = 1;
            cfg.target_peers = connect.len();
            cfg.connect = connect;
        }
        cfg.cache_path = state.datadir.as_ref().map(|d| d.join(format!("headers-{}-{}.bin", coin.ticker(), state.network.name())));
        let indexed = tip_of(&state, coin).map(|(h, _)| h.saturating_sub(RESTART_MARGIN));
        cfg.start_height = Some(indexed.unwrap_or(start.0));
        let chain = dex_spv::sync::spawn(p, cfg);
        Ok(Follower { state, coin, chain, start, source: None, failures: 0 })
    }

    /// The best chain as followed, verified or not: for messages.
    pub fn status(&self) -> dex_spv::sync::SyncStatus {
        self.chain.status()
    }

    /// Takes back one replaced block, or indexes up to the next few verified ones. Never waits for
    /// the chain: with nothing to do it returns no progress.
    pub async fn step(&mut self) -> Result<Progress, SpvError> {
        let verified = self.chain.verified_tip().0;
        let tip = tip_of(&self.state, self.coin);
        if let Some((height, hash)) = tip
            && height <= verified
            && let Some(header) = self.chain.header_at(height)
            && header.hash() != hash
        {
            if !self.state.rewind_one(self.coin).map_err(SpvError::Invalid)? {
                return Err(SpvError::Invalid(format!(
                    "block {height} was replaced and there is no record to take it back out: move index.redb aside to build it again"
                )));
            }
            tracing::warn!(coin = self.coin.ticker(), height, "the network replaced our newest block: took it back out");
            return Ok(Progress { blocks: 1, ..Default::default() });
        }

        let base = match tip {
            Some((height, _)) => height,
            None => self.check_start(verified)?,
        };
        let end = verified.min(base.saturating_add(BLOCK_BATCH));
        // the headers may not reach back to the index yet, just after a start
        let hashes: Vec<Hash32> = (base + 1..=end).map_while(|h| self.chain.header_at(h)).map(|h| h.hash()).collect();
        let progress = if hashes.is_empty() { Progress::default() } else { self.index(base + 1, &hashes).await? };
        self.announce().await;
        Ok(progress)
    }

    /// The height an empty index starts after, once the chain confirms a `--start-height` hash.
    fn check_start(&self, verified: u32) -> Result<u32, SpvError> {
        let (height, wanted) = self.start;
        if let Some(wanted) = wanted
            && height <= verified
            && let Some(header) = self.chain.header_at(height)
            && header.hash() != wanted
        {
            return Err(SpvError::Invalid(format!("the --start-height hash is not block {height} of this chain")));
        }
        Ok(height)
    }

    async fn index(&mut self, first: u32, hashes: &[Hash32]) -> Result<Progress, SpvError> {
        if self.source.is_none() {
            self.source = Some(self.chain.block_peer(self.failures).await?);
        }
        let Some(peer) = self.source.as_mut() else { return Ok(Progress::default()) };
        // each block is checked against the hash asked for, and its transactions against its header
        let blocks = match peer.get_blocks(hashes).await {
            Ok(blocks) => blocks,
            Err(e) => {
                self.source = None;
                self.failures += 1;
                return Err(e);
            }
        };
        let (state, coin) = (self.state.clone(), self.coin);
        tokio::task::spawn_blocking(move || {
            let mut actions = Vec::new();
            let mut deltas = Vec::with_capacity(blocks.len());
            let mut failed = None;
            for (height, block) in (first..).zip(blocks) {
                match state.apply_block_with_delta(coin, height, &block) {
                    Ok((acts, delta)) => {
                        actions.extend(acts);
                        deltas.push(delta);
                    }
                    Err(e) => {
                        failed = Some(e.to_string());
                        break;
                    }
                }
            }
            // what did apply is stored either way, so memory and store stay in step
            state.persist_deltas(coin, &deltas).map_err(SpvError::Invalid)?;
            match failed {
                Some(e) => Err(SpvError::Invalid(e)),
                None => Ok(Progress { blocks: deltas.len(), actions }),
            }
        })
        .await
        .map_err(|e| SpvError::Invalid(e.to_string()))?
    }

    /// Announces queued transactions (claims triggered by another coin's block included). What no
    /// peer takes is queued again.
    async fn announce(&self) {
        for tx in self.state.drain_outbound(self.coin) {
            if self.chain.broadcast(&tx).await.is_err() {
                self.state.enqueue_outbound(self.coin, tx);
            }
        }
    }
}

fn tip_of(state: &GatewayState, coin: CoinId) -> Option<(u32, Hash32)> {
    let indexes = state.indexes.read().ok()?;
    indexes.get(&coin).and_then(|idx| idx.tip()).map(|(h, hdr)| (h, hdr.hash()))
}
