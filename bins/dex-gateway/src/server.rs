//! Live HTTP/WebSocket JSON-RPC server for `dex-gateway`.
//!
//! Uses a shared `tokio::sync::broadcast` hub so thousands of mobile clients can subscribe to
//! market updates with minimal per-client overhead, and serves verified script-index queries and
//! watchtower status.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use dex_chain::htlc::HtlcParams;
use dex_chain::params::params;
use dex_chain::{OutPoint, Tx, Txid};
use dex_net::book::OrderBook;
use dex_spv::header::{Block, BlockHeader};
use dex_swap::exec::Presigned;
use dex_types::{Amount, CoinId, Network};
use bitcoin::secp256k1::PublicKey;
use jsonrpsee::RpcModule;
use jsonrpsee::server::{Server, ServerHandle};
use jsonrpsee::types::ErrorObjectOwned;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast};

use crate::index::{IndexError, ScriptIndex, TxProof};
use crate::market::book_json;
use crate::push::PushRegistry;
use crate::relay::{MAX_CBOR_BYTES, RateLimiter, validate_cbor_size};
use crate::watchtower::{WatchAction, WatchJob, Watchtower};

/// Default coins served by v1 mobile gateways (`docs/spec/08-mobile-gateway.md`).
pub const SUPPORTED_COINS: [CoinId; 4] = [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi];

/// Maximum number of headers returned in one `chain.headers` request.
const MAX_HEADERS_PER_CALL: usize = 2000;

/// Maximum scripts accepted in one `chain.utxos` request.
const MAX_SCRIPTS_PER_CALL: usize = 256;

/// How long a polling mobile client stays counted as "connected" after its last `gateway.info` check.
const ACTIVE_CLIENT_WINDOW: Duration = Duration::from_secs(300);

/// Shared state across all connected mobile sessions.
pub struct GatewayState {
    /// Where state is kept between runs, if anywhere.
    pub datadir: Option<std::path::PathBuf>,
    pub network: Network,
    pub indexes: RwLock<BTreeMap<CoinId, ScriptIndex>>,
    pub watchtower: RwLock<Watchtower>,
    pub propose_limiter: Mutex<RateLimiter>,
    pub market_tx: broadcast::Sender<Value>,
    /// Per-coin outbound transactions queued by the watchtower (e.g. an LTC claim triggered by an RDD block).
    pub outbound_txs: std::sync::Mutex<BTreeMap<CoinId, VecDeque<Tx>>>,
    /// Opaque zero-knowledge push webhook URLs keyed by mobile identity.
    pub push_registry: RwLock<PushRegistry>,
    /// Live signed order book shared across all connected clients.
    pub order_book: RwLock<OrderBook>,
    /// Live offers mirrored from an optional co-located `dexd` daemon (`--dexd-rpc`).
    pub mirrored_offers: RwLock<BTreeMap<String, Vec<Value>>>,
    /// Recently seen mobile clients (sliding window of `ACTIVE_CLIENT_WINDOW`).
    pub active_clients: std::sync::Mutex<HashMap<String, Instant>>,
    /// Optional per-coin starting checkpoint `(height, block_hash)` so P2P sync skips historical blocks.
    pub start_checkpoints: RwLock<BTreeMap<CoinId, (u32, [u8; 32])>>,
    /// Lock-free-style snapshot of the latest indexed tip per coin so `chain.tip` never stalls behind `apply_block`.
    pub tip_cache: RwLock<BTreeMap<CoinId, Value>>,
    /// Optional `redb`-backed persistence for `ScriptIndex` (`<datadir>/index.redb`).
    pub index_store: Option<crate::index_store::IndexStore>,
    /// When `true` (`--watch-only`), persist only UTXOs/history matching `watched_scripts` (~100x smaller).
    pub watch_only: AtomicBool,
    /// Per-coin watched `script_pubkey`s registered via `chain.watch`, `chain.utxos`, or `chain.history`.
    pub watched_scripts: RwLock<BTreeMap<CoinId, HashSet<Vec<u8>>>>,
}

impl GatewayState {
    pub fn new(network: Network) -> Arc<Self> {
        Self::with_stores(network, Watchtower::new(), None, None)
    }

    /// Creates gateway state using persistent `redb`-backed watchtower and script index stores.
    pub fn open(network: Network, datadir: &std::path::Path) -> Result<Arc<Self>, crate::watchtower::WatchError> {
        std::fs::create_dir_all(datadir).map_err(|e| crate::watchtower::WatchError::Storage(e.to_string()))?;
        let wt = Watchtower::open(&datadir.join("watch.redb"))?;
        let idx_store = crate::index_store::IndexStore::open(&datadir.join("index.redb"))
            .map_err(|e| crate::watchtower::WatchError::Storage(e.to_string()))?;
        let state = Self::with_stores(network, wt, Some(idx_store), Some(datadir.to_path_buf()));
        if let Some(ref store) = state.index_store {
            let coins = state.coins();
            if let Ok(tips) = store.load_tips(&coins) {
                for (coin, (height, hdr)) in tips {
                    if let Ok(mut cache) = state.tip_cache.write() {
                        cache.insert(
                            coin,
                            json!({
                                "height": height,
                                "hash": hex::encode(hdr.hash()),
                                "merkle_root": hex::encode(hdr.merkle_root),
                                "time": hdr.time,
                            }),
                        );
                    }
                    tracing::info!(coin = coin.ticker(), height, "loaded persisted tip from index.redb");
                    if let Ok(mut indexes) = state.indexes.write()
                        && let Some(idx) = indexes.get_mut(&coin)
                    {
                        idx.load_tip(height, hdr);
                    }
                }
            }
            if let Ok(watched) = store.load_watched_scripts(&coins)
                && let Ok(mut map) = state.watched_scripts.write()
            {
                for (coin, set) in watched {
                    if !set.is_empty() {
                        tracing::info!(coin = coin.ticker(), count = set.len(), "loaded watched scripts from index.redb");
                    }
                    map.insert(coin, set);
                }
            }
        }
        Ok(state)
    }

    fn with_stores(
        network: Network,
        watchtower: Watchtower,
        index_store: Option<crate::index_store::IndexStore>,
        datadir: Option<std::path::PathBuf>,
    ) -> Arc<Self> {
        let mut indexes = BTreeMap::new();
        for coin in SUPPORTED_COINS {
            if let Some(p) = params(coin, network) {
                indexes.insert(coin, ScriptIndex::new(p));
            }
        }
        let (market_tx, _) = broadcast::channel(256);
        Arc::new(Self {
            network,
            indexes: RwLock::new(indexes),
            watchtower: RwLock::new(watchtower),
            propose_limiter: Mutex::new(RateLimiter::new(30, Duration::from_secs(60))),
            market_tx,
            outbound_txs: std::sync::Mutex::new(BTreeMap::new()),
            push_registry: RwLock::new(PushRegistry::new()),
            order_book: RwLock::new(OrderBook::new()),
            mirrored_offers: RwLock::new(BTreeMap::new()),
            active_clients: std::sync::Mutex::new(HashMap::new()),
            start_checkpoints: RwLock::new(BTreeMap::new()),
            tip_cache: RwLock::new(BTreeMap::new()),
            index_store,
            datadir,
            watch_only: AtomicBool::new(false),
            watched_scripts: RwLock::new(BTreeMap::new()),
        })
    }

    /// Enables or disables `--watch-only` mode (only persists UTXOs/history for watched scripts).
    pub fn set_watch_only(&self, enabled: bool) {
        self.watch_only.store(enabled, Ordering::Relaxed);
    }

    /// Registers `scripts` as watched for `coin` (persisted to `index.redb` when enabled).
    pub fn register_watched_scripts(&self, coin: CoinId, scripts: &[&[u8]]) -> usize {
        let mut newly_added = Vec::new();
        if let Ok(mut map) = self.watched_scripts.write() {
            let set = map.entry(coin).or_default();
            for s in scripts {
                if set.insert((*s).to_vec()) {
                    newly_added.push((*s).to_vec());
                }
            }
        }
        if !newly_added.is_empty()
            && let Some(ref store) = self.index_store
        {
            let refs: Vec<&[u8]> = newly_added.iter().map(Vec::as_slice).collect();
            if let Err(e) = store.add_watched_scripts(coin, &refs) {
                tracing::warn!(coin = coin.ticker(), error = %e, "failed to persist watched scripts");
            }
        }
        newly_added.len()
    }

    /// Configures a starting checkpoint `(height, block_hash)` used when `coin` has no indexed blocks yet.
    pub fn set_start_checkpoint(&self, coin: CoinId, height: u32, hash: [u8; 32]) {
        if let Ok(mut map) = self.start_checkpoints.write() {
            map.insert(coin, (height, hash));
        }
    }

    /// Records a mobile client check-in and returns the count of active clients in the last 5 minutes.
    pub fn touch_mobile_client(&self, key: &str, now: Instant) -> usize {
        let Ok(mut map) = self.active_clients.lock() else { return 0 };
        map.insert(key.to_string(), now);
        map.retain(|_, seen| now.duration_since(*seen) < ACTIVE_CLIENT_WINDOW);
        map.len()
    }

    /// Queues a signed transaction (e.g. a watchtower claim/refund) to be announced by `coin`'s P2P sync loop.
    pub fn enqueue_outbound(&self, coin: CoinId, tx: Tx) {
        if let Ok(mut map) = self.outbound_txs.lock() {
            map.entry(coin).or_default().push_back(tx);
        }
    }

    /// Drains all queued outbound transactions for `coin`.
    pub fn drain_outbound(&self, coin: CoinId) -> Vec<Tx> {
        self.outbound_txs
            .lock()
            .ok()
            .and_then(|mut map| map.get_mut(&coin).map(|q| q.drain(..).collect()))
            .unwrap_or_default()
    }

    pub fn coins(&self) -> Vec<CoinId> {
        self.indexes.read().map(|m| m.keys().copied().collect()).unwrap_or_default()
    }

    /// Publishes a market update to all subscribed WebSocket clients.
    pub fn publish_market_update(&self, payload: Value) {
        let _ = self.market_tx.send(payload);
    }

    /// Indexes a validated block for `coin`, then evaluates all active watchtower jobs against
    /// its transactions and timestamp. Returns any claim/refund transactions ready to broadcast.
    pub fn apply_block(&self, coin: CoinId, height: u32, block: &Block) -> Result<Vec<WatchAction>, IndexError> {
        self.apply_block_with_delta(coin, height, block).map(|(actions, _)| actions)
    }

    /// Indexes a validated block and returns `(watch_actions, delta)` so sync loops can commit a
    /// whole batch of deltas to `index.redb` in a single atomic transaction.
    pub fn apply_block_with_delta(
        &self,
        coin: CoinId,
        height: u32,
        block: &Block,
    ) -> Result<(Vec<WatchAction>, crate::index_store::BlockDelta), IndexError> {
        let mut delta = {
            let mut indexes = self.indexes.write().expect("index lock");
            let idx = indexes.get_mut(&coin).ok_or(IndexError::DisconnectedBlock)?;
            let delta = idx.apply_block_with_delta(height, block)?;
            let watch_only = self.watch_only.load(Ordering::Relaxed);
            let keep_blocks = if watch_only {
                16
            } else if self.index_store.is_some() {
                64
            } else {
                crate::index::DEFAULT_MAX_REORG_BLOCKS
            };
            if idx.undo_len() > keep_blocks + 16 {
                idx.prune_with_mode(keep_blocks, self.index_store.is_some());
            }
            if let Ok(mut cache) = self.tip_cache.write() {
                cache.insert(
                    coin,
                    json!({
                        "height": height,
                        "hash": hex::encode(block.header.hash()),
                        "merkle_root": hex::encode(block.header.merkle_root),
                        "time": block.header.time,
                    }),
                );
            }
            delta
        };
        if self.watch_only.load(Ordering::Relaxed)
            && let Ok(map) = self.watched_scripts.read()
        {
            let watched = map.get(&coin);
            delta.created_utxos.retain(|u| {
                watched.is_some_and(|set| set.contains(&u.script_pubkey))
            });
            let kept: HashSet<Txid> = delta.created_utxos.iter().map(|u| u.outpoint.txid).collect();
            delta.proofs.retain(|(txid, _)| kept.contains(txid));
            delta.history_entries.retain(|h| {
                watched.is_some_and(|set| set.contains(&h.script_pubkey))
            });
        }

        let mut actions = Vec::new();
        let Some(refund_params) = params(coin, self.network) else {
            return Ok((actions, delta));
        };
        let mut wt = self.watchtower.write().expect("watchtower lock");
        let job_ids = wt.active_claim_jobs_for_refund_coin(coin);
        for (swap_id, claim_coin) in job_ids {
            let Some(claim_params) = params(claim_coin, self.network) else { continue };
            for tx in &block.txs {
                if let Some(action) = wt.on_counterparty_spend(&swap_id, refund_params, claim_params, tx) {
                    actions.push(action);
                    break;
                }
            }
        }
        // Check active refund jobs whose locktime has been reached while still unspent.
        let refund_jobs = wt.active_refund_jobs_for_coin(coin);
        if !refund_jobs.is_empty() {
            let indexes = self.indexes.read().expect("index lock");
            if let Some(idx) = indexes.get(&coin) {
                for (swap_id, outpoint) in refund_jobs {
                    if idx.is_unspent(&outpoint)
                        && let Some(action) = wt.check_refund(&swap_id, refund_params, block.header.time, true)
                    {
                        actions.push(action);
                    }
                }
            }
        }
        for action in &actions {
            match action {
                WatchAction::BroadcastClaim { coin: c, tx, .. }
                | WatchAction::BroadcastRefund { coin: c, tx, .. } => {
                    self.enqueue_outbound(*c, tx.clone());
                }
            }
        }
        Ok((actions, delta))
    }

    /// Commits a batch of block deltas to `<datadir>/index.redb`, if persistence is enabled. If
    /// that fails, memory goes back to what is stored, so the blocks are read again.
    pub fn persist_deltas(&self, coin: CoinId, deltas: &[crate::index_store::BlockDelta]) -> Result<(), String> {
        let Some(ref store) = self.index_store else { return Ok(()) };
        store.commit_deltas(coin, deltas).map_err(|e| {
            let stored = store.load_tips(&[coin]).ok().and_then(|mut t| t.remove(&coin));
            self.reset_tip(coin, stored);
            e.to_string()
        })
    }

    /// Starts `coin`'s in-memory index again from `tip`; older data is read from the store.
    fn reset_tip(&self, coin: CoinId, tip: Option<(u32, BlockHeader)>) {
        let Some(p) = params(coin, self.network) else { return };
        let mut idx = ScriptIndex::new(p);
        if let Some((height, hdr)) = tip {
            idx.load_tip(height, hdr);
        }
        if let Ok(mut indexes) = self.indexes.write() {
            self.cache_tip(coin, &idx);
            indexes.insert(coin, idx);
        }
    }

    fn cache_tip(&self, coin: CoinId, idx: &ScriptIndex) {
        let Ok(mut cache) = self.tip_cache.write() else { return };
        match idx.tip() {
            Some((height, hdr)) => {
                cache.insert(
                    coin,
                    json!({
                        "height": height,
                        "hash": hex::encode(hdr.hash()),
                        "merkle_root": hex::encode(hdr.merkle_root),
                        "time": hdr.time,
                    }),
                );
            }
            None => {
                cache.remove(&coin);
            }
        }
    }

    /// Takes back `coin`'s newest block, which the network has replaced. `false` if there is no
    /// record of what it changed, in which case nothing is touched.
    pub fn rewind_one(&self, coin: CoinId) -> Result<bool, String> {
        let tip = |s: &Self| s.indexes.read().ok().and_then(|m| m.get(&coin).and_then(|i| i.tip().map(|(h, _)| h)));
        let Some(height) = tip(self) else { return Ok(false) };
        if let Some(ref store) = self.index_store {
            let Some(previous) = store.undo_tip(coin).map_err(|e| e.to_string())? else { return Ok(false) };
            self.reset_tip(coin, previous);
        } else {
            let mut indexes = self.indexes.write().expect("index lock");
            let Some(idx) = indexes.get_mut(&coin) else { return Ok(false) };
            if idx.undo_len() == 0 {
                return Ok(false);
            }
            idx.reorg_to(height.saturating_sub(1)).map_err(|e| e.to_string())?;
            self.cache_tip(coin, idx);
        }
        self.publish_market_update(json!({
            "kind": "reorg",
            "coin": coin.ticker(),
            "fork_height": height.saturating_sub(1),
            "removed_blocks": 1,
        }));
        Ok(true)
    }
}

fn bad_params(msg: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(1000, msg.into(), None::<()>)
}

fn parse_coin(s: &str) -> Result<CoinId, ErrorObjectOwned> {
    s.parse::<CoinId>().map_err(|e| bad_params(e.to_string()))
}

fn proof_json(proof: &TxProof) -> Value {
    json!({
        "tx_raw": hex::encode(&proof.tx_raw),
        "height": proof.height,
        "tx_index": proof.tx_index,
        "merkle_branch": proof.merkle_branch.iter().map(hex::encode).collect::<Vec<_>>(),
    })
}

fn parse_hash32(s: &str) -> Result<[u8; 32], ErrorObjectOwned> {
    let bytes = hex::decode(s).map_err(|_| bad_params("expected 64-character hex txid"))?;
    bytes.try_into().map_err(|_| bad_params("expected 64-character hex txid"))
}

#[derive(Deserialize)]
struct CoinParam {
    coin: String,
}

#[derive(Deserialize)]
struct HeadersParam {
    coin: String,
    from_height: u32,
    count: usize,
}

#[derive(Deserialize)]
struct UtxosParam {
    coin: String,
    scripts: Vec<String>,
}

#[derive(Deserialize)]
struct HistoryParam {
    coin: String,
    scripts: Vec<String>,
    #[serde(default = "default_history_limit")]
    limit: usize,
}

fn default_history_limit() -> usize {
    50
}

fn parse_pubkey(s: &str) -> Result<PublicKey, ErrorObjectOwned> {
    let bytes = hex::decode(s).map_err(|_| bad_params("expected 33-byte compressed hex pubkey"))?;
    PublicKey::from_slice(&bytes).map_err(|_| bad_params("invalid compressed secp256k1 pubkey"))
}

#[derive(Deserialize)]
struct HtlcParam {
    secret_hash: String,
    recipient_pk: String,
    refund_pk: String,
    locktime: u32,
}

impl HtlcParam {
    fn into_htlc(self) -> Result<HtlcParams, ErrorObjectOwned> {
        Ok(HtlcParams {
            secret_hash: parse_hash32(&self.secret_hash)?,
            recipient: parse_pubkey(&self.recipient_pk)?,
            refund: parse_pubkey(&self.refund_pk)?,
            locktime: self.locktime,
        })
    }
}

#[derive(Deserialize)]
struct PresignedParam {
    skeleton: String,
    sig: String,
    value: u64,
}

impl PresignedParam {
    fn into_presigned(self) -> Result<Presigned, ErrorObjectOwned> {
        let skeleton = hex::decode(&self.skeleton).map_err(|_| bad_params("skeleton must be valid hex"))?;
        let sig = hex::decode(&self.sig).map_err(|_| bad_params("sig must be valid hex"))?;
        Ok(Presigned { skeleton, sig, secret: None, value: self.value })
    }
}

#[derive(Deserialize)]
struct WatchRegisterParam {
    swap_id: String,
    claim_coin: String,
    claim_htlc: HtlcParam,
    claim_txid: String,
    claim_vout: u32,
    claim_value: u64,
    presigned_claim: PresignedParam,
    refund_coin: String,
    refund_htlc: HtlcParam,
    refund_txid: String,
    refund_vout: u32,
    refund_value: u64,
    presigned_refund: PresignedParam,
}

#[derive(Deserialize)]
struct RelaySendParam {
    sender: String,
    swap_id: String,
    cbor_hex: String,
}

#[derive(Deserialize)]
struct PushRegisterParam {
    identity: String,
    webhook_url: String,
}

#[derive(Deserialize)]
struct BookParam {
    pair: String,
    #[serde(default = "default_book_limit")]
    limit: usize,
}

fn default_book_limit() -> usize {
    20
}

#[derive(Deserialize)]
struct OutpointParam {
    coin: String,
    txid: String,
    vout: u32,
}

#[derive(Deserialize)]
struct BroadcastParam {
    coin: String,
    tx_raw: String,
}

/// Builds the `jsonrpsee` RPC module backed by `state`.
pub fn build_module(state: Arc<GatewayState>) -> Result<RpcModule<Arc<GatewayState>>, std::io::Error> {
    let mut module = RpcModule::new(state);

    module
        .register_method("gateway.info", |_params, ctx, ext| {
            let coins: Vec<&'static str> = ctx.coins().into_iter().map(CoinId::ticker).collect();
            let watch_jobs = ctx.watchtower.read().map(|w| w.len()).unwrap_or(0);
            let ws_clients = ctx.market_tx.receiver_count();
            let push_clients = ctx.push_registry.read().map(|r| r.len()).unwrap_or(0);
            let client_key = ext.get::<ClientKey>().map(|k| k.0.as_str()).unwrap_or("default");
            let recent_clients = ctx.touch_mobile_client(client_key, Instant::now());
            json!({
                "version": env!("CARGO_PKG_VERSION"),
                "network": ctx.network.to_string(),
                "coins": coins,
                "watch_jobs": watch_jobs,
                "mobile_clients": recent_clients.max(ws_clients).max(push_clients),
                "relay_max_cbor_bytes": MAX_CBOR_BYTES,
            })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.tip", |params, ctx, _| {
            let p: CoinParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            if let Ok(cache) = ctx.tip_cache.read()
                && let Some(tip) = cache.get(&coin)
            {
                return Ok::<Value, ErrorObjectOwned>(tip.clone());
            }
            let indexes = ctx.indexes.read().map_err(|_| ErrorObjectOwned::owned(1500, "index lock poisoned", None::<()>))?;
            let Some(idx) = indexes.get(&coin) else {
                return Err(bad_params(format!("coin {} is not served on this gateway", coin.ticker())));
            };
            Ok::<Value, ErrorObjectOwned>(match idx.tip() {
                Some((height, hdr)) => json!({
                    "height": height,
                    "hash": hex::encode(hdr.hash()),
                    "merkle_root": hex::encode(hdr.merkle_root),
                    "time": hdr.time,
                }),
                None => Value::Null,
            })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.headers", |params, ctx, _| {
            let p: HeadersParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            let count = p.count.min(MAX_HEADERS_PER_CALL);
            let indexes = ctx.indexes.read().map_err(|_| ErrorObjectOwned::owned(1500, "index lock poisoned", None::<()>))?;
            let Some(idx) = indexes.get(&coin) else {
                return Err(bad_params(format!("coin {} is not served on this gateway", coin.ticker())));
            };
            let mut out = Vec::with_capacity(count);
            for offset in 0..count {
                let Some(h) = p.from_height.checked_add(offset as u32) else { break };
                let Some(hdr) = idx.header(h) else { break };
                out.push(hex::encode(hdr.serialize()));
            }
            Ok::<Value, ErrorObjectOwned>(json!({ "headers": out }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.utxos", |params, ctx, _| {
            let p: UtxosParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            if p.scripts.len() > MAX_SCRIPTS_PER_CALL {
                return Err(bad_params(format!("too many scripts (max {MAX_SCRIPTS_PER_CALL})")));
            }
            let mut decoded = Vec::with_capacity(p.scripts.len());
            for s in &p.scripts {
                decoded.push(hex::decode(s).map_err(|_| bad_params("script must be valid hex"))?);
            }
            let refs: Vec<&[u8]> = decoded.iter().map(Vec::as_slice).collect();
            if ctx.watch_only.load(Ordering::Relaxed) {
                ctx.register_watched_scripts(coin, &refs);
            }
            let indexes = ctx.indexes.read().map_err(|_| ErrorObjectOwned::owned(1500, "index lock poisoned", None::<()>))?;
            let Some(idx) = indexes.get(&coin) else {
                return Err(bad_params(format!("coin {} is not served on this gateway", coin.ticker())));
            };
            let utxos: Vec<Value> = if let Some(ref store) = ctx.index_store {
                let tip_h = idx.tip().map(|(h, _)| h).unwrap_or(0);
                store
                    .utxos_for_scripts(coin, &refs)
                    .map_err(|e| ErrorObjectOwned::owned(1500, e.to_string(), None::<()>))?
                    .into_iter()
                    .map(|u| {
                        json!({
                            "txid": hex::encode(u.outpoint.txid.0),
                            "vout": u.outpoint.vout,
                            "value": u.value.0,
                            "script_pubkey": hex::encode(&u.script_pubkey),
                            "height": u.height,
                            "confirmations": tip_h.saturating_sub(u.height).saturating_add(1),
                            "coinbase": u.coinbase,
                            "proof": idx
                                .tx_proof(&u.outpoint.txid)
                                .cloned()
                                .or_else(|| store.tx_proof(coin, &u.outpoint.txid).ok().flatten())
                                .as_ref()
                                .map(proof_json),
                        })
                    })
                    .collect()
            } else {
                idx.utxos_with_proofs(&refs)
                    .into_iter()
                    .map(|u| {
                        json!({
                            "txid": hex::encode(u.outpoint.txid.0),
                            "vout": u.outpoint.vout,
                            "value": u.value.0,
                            "script_pubkey": hex::encode(&u.script_pubkey),
                            "height": u.height,
                            "confirmations": u.confirmations,
                            "coinbase": u.coinbase,
                            "proof": u.proof.as_ref().map(proof_json),
                        })
                    })
                    .collect()
            };
            Ok::<Value, ErrorObjectOwned>(json!({ "utxos": utxos }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.history", |params, ctx, _| {
            let p: HistoryParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            if p.scripts.len() > MAX_SCRIPTS_PER_CALL {
                return Err(bad_params(format!("too many scripts (max {MAX_SCRIPTS_PER_CALL})")));
            }
            let mut decoded = Vec::with_capacity(p.scripts.len());
            for s in &p.scripts {
                decoded.push(hex::decode(s).map_err(|_| bad_params("script must be valid hex"))?);
            }
            let refs: Vec<&[u8]> = decoded.iter().map(Vec::as_slice).collect();
            if ctx.watch_only.load(Ordering::Relaxed) {
                ctx.register_watched_scripts(coin, &refs);
            }
            let limit = p.limit.clamp(1, 200);
            let indexes = ctx.indexes.read().map_err(|_| ErrorObjectOwned::owned(1500, "index lock poisoned", None::<()>))?;
            let Some(idx) = indexes.get(&coin) else {
                return Err(bad_params(format!("coin {} is not served on this gateway", coin.ticker())));
            };
            let history: Vec<Value> = if let Some(ref store) = ctx.index_store {
                let tip_h = idx.tip().map(|(h, _)| h).unwrap_or(0);
                store
                    .history_for_scripts(coin, &refs, limit)
                    .map_err(|e| ErrorObjectOwned::owned(1500, e.to_string(), None::<()>))?
                    .into_iter()
                    .map(|h| {
                        json!({
                            "txid": hex::encode(h.txid.0),
                            "height": h.height,
                            "confirmations": tip_h.saturating_sub(h.height).saturating_add(1),
                            "delta_units": h.delta_units.to_string(),
                            "timestamp": h.timestamp,
                        })
                    })
                    .collect()
            } else {
                idx.history(&refs, limit)
                    .into_iter()
                    .map(|h| {
                        json!({
                            "txid": hex::encode(h.txid.0),
                            "height": h.height,
                            "confirmations": h.confirmations,
                            "delta_units": h.delta_units.to_string(),
                            "timestamp": h.timestamp,
                        })
                    })
                    .collect()
            };
            Ok::<Value, ErrorObjectOwned>(json!({ "history": history }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.watch", |params, ctx, _| {
            let p: UtxosParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            if p.scripts.len() > MAX_SCRIPTS_PER_CALL {
                return Err(bad_params(format!("too many scripts (max {MAX_SCRIPTS_PER_CALL})")));
            }
            let mut decoded = Vec::with_capacity(p.scripts.len());
            for s in &p.scripts {
                decoded.push(hex::decode(s).map_err(|_| bad_params("script must be valid hex"))?);
            }
            let refs: Vec<&[u8]> = decoded.iter().map(Vec::as_slice).collect();
            let added = ctx.register_watched_scripts(coin, &refs);
            Ok::<Value, ErrorObjectOwned>(json!({ "added": added, "total_scripts": refs.len() }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.spend_of", |params, ctx, _| {
            let p: OutpointParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            let txid = Txid(parse_hash32(&p.txid)?);
            let indexes = ctx.indexes.read().map_err(|_| ErrorObjectOwned::owned(1500, "index lock poisoned", None::<()>))?;
            let Some(idx) = indexes.get(&coin) else {
                return Err(bad_params(format!("coin {} is not served on this gateway", coin.ticker())));
            };
            Ok::<Value, ErrorObjectOwned>(match idx.spend_of_with_proof(&OutPoint { txid, vout: p.vout }) {
                Some(proof) => proof_json(&proof),
                None => Value::Null,
            })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("chain.broadcast", |params, ctx, _| {
            let p: BroadcastParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let coin = parse_coin(&p.coin)?;
            let coin_params = crate::server::params(coin, ctx.network)
                .ok_or_else(|| bad_params(format!("coin {} is not served on this gateway", coin.ticker())))?;
            let raw = hex::decode(&p.tx_raw).map_err(|_| bad_params("tx_raw must be valid hex"))?;
            let (tx, used) = Tx::parse(&raw, coin_params).map_err(|_| bad_params("invalid transaction bytes"))?;
            if used != raw.len() {
                return Err(bad_params("transaction has trailing bytes"));
            }
            let txid = tx.txid(coin_params);
            ctx.enqueue_outbound(coin, tx);
            Ok::<Value, ErrorObjectOwned>(json!({ "txid": hex::encode(txid.0), "accepted": true }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("watch.status", |_params, ctx, _| {
            let jobs = ctx.watchtower.read().map(|w| w.len()).unwrap_or(0);
            json!({ "jobs": jobs })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("watch.register", |params, ctx, _| {
            let p: WatchRegisterParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let swap_id = parse_hash32(&p.swap_id)?;
            let claim_coin = parse_coin(&p.claim_coin)?;
            let refund_coin = parse_coin(&p.refund_coin)?;
            let claim_params = crate::server::params(claim_coin, ctx.network)
                .ok_or_else(|| bad_params(format!("unsupported coin {}", claim_coin.ticker())))?;
            let refund_params = crate::server::params(refund_coin, ctx.network)
                .ok_or_else(|| bad_params(format!("unsupported coin {}", refund_coin.ticker())))?;

            let job = WatchJob {
                swap_id,
                claim_coin,
                claim_htlc: p.claim_htlc.into_htlc()?,
                claim_outpoint: OutPoint { txid: Txid(parse_hash32(&p.claim_txid)?), vout: p.claim_vout },
                claim_value: Amount(p.claim_value),
                presigned_claim: p.presigned_claim.into_presigned()?,
                refund_coin,
                refund_htlc: p.refund_htlc.into_htlc()?,
                refund_outpoint: OutPoint { txid: Txid(parse_hash32(&p.refund_txid)?), vout: p.refund_vout },
                refund_value: Amount(p.refund_value),
                presigned_refund: p.presigned_refund.into_presigned()?,
                completed: false,
            };

            let mut wt = ctx.watchtower.write().map_err(|_| ErrorObjectOwned::owned(1500, "watchtower lock poisoned", None::<()>))?;
            wt.register(claim_params, refund_params, job).map_err(|e| bad_params(e.to_string()))?;
            Ok::<Value, ErrorObjectOwned>(json!({ "accepted": true, "jobs": wt.len() }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_async_method("relay.send", |params, ctx, _| async move {
            let p: RelaySendParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let _swap_id = parse_hash32(&p.swap_id)?;
            let bytes = hex::decode(&p.cbor_hex).map_err(|_| bad_params("cbor_hex must be valid hex"))?;
            validate_cbor_size(&bytes).map_err(|e| ErrorObjectOwned::owned(1000, e.to_string(), None::<()>))?;
            {
                let mut limiter = ctx.propose_limiter.lock().await;
                limiter.check(&p.sender, std::time::Instant::now()).map_err(|e| ErrorObjectOwned::owned(1429, e.to_string(), None::<()>))?;
            }
            Ok::<Value, ErrorObjectOwned>(json!({ "queued": true, "bytes": bytes.len() }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("relay.status", |_params, _ctx, _| {
            json!({ "max_cbor_bytes": MAX_CBOR_BYTES })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("push.register", |params, ctx, _| {
            let p: PushRegisterParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let mut reg = ctx
                .push_registry
                .write()
                .map_err(|_| ErrorObjectOwned::owned(1500, "push registry lock poisoned", None::<()>))?;
            reg.register(p.identity, &p.webhook_url).map_err(|e| bad_params(e.to_string()))?;
            Ok::<Value, ErrorObjectOwned>(json!({ "registered": true, "count": reg.len() }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("push.status", |_params, ctx, _| {
            let count = ctx.push_registry.read().map(|r| r.len()).unwrap_or(0);
            json!({ "registered_devices": count })
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("market.pairs", |_params, ctx, _| {
            let book = ctx.order_book.read().map_err(|_| ErrorObjectOwned::owned(1500, "order book lock poisoned", None::<()>))?;
            let mirrored = ctx.mirrored_offers.read().map_err(|_| ErrorObjectOwned::owned(1500, "mirrored offers lock poisoned", None::<()>))?;
            let mut merged: BTreeMap<String, usize> = book.pairs().into_iter().collect();
            for (pair, rows) in mirrored.iter() {
                *merged.entry(pair.clone()).or_default() += rows.len();
            }
            let pairs: Vec<Value> = merged
                .into_iter()
                .map(|(pair, count)| json!({ "pair": pair, "count": count }))
                .collect();
            Ok::<Value, ErrorObjectOwned>(json!({ "pairs": pairs }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_method("market.book", |params, ctx, _| {
            let p: BookParam = params.parse().map_err(|e| bad_params(e.to_string()))?;
            let book = ctx.order_book.read().map_err(|_| ErrorObjectOwned::owned(1500, "order book lock poisoned", None::<()>))?;
            let mirrored = ctx.mirrored_offers.read().map_err(|_| ErrorObjectOwned::owned(1500, "mirrored offers lock poisoned", None::<()>))?;
            let mut orders = book_json(&book, &p.pair, p.limit)["orders"].as_array().cloned().unwrap_or_default();
            if let Some(extra) = mirrored.get(&p.pair) {
                for row in extra {
                    if orders.len() >= p.limit.min(100) {
                        break;
                    }
                    orders.push(row.clone());
                }
            }
            Ok::<Value, ErrorObjectOwned>(json!({ "pair": p.pair, "orders": orders }))
        })
        .map_err(std::io::Error::other)?;

    module
        .register_subscription("market.subscribe", "market.notification", "market.unsubscribe", |_params, pending, ctx, _| async move {
            let sink = pending.accept().await?;
            let mut rx = ctx.market_tx.subscribe();
            loop {
                match rx.recv().await {
                    Ok(val) => {
                        let msg = jsonrpsee::SubscriptionMessage::new(sink.method_name(), sink.subscription_id(), &val)?;
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let msg = jsonrpsee::SubscriptionMessage::new(sink.method_name(), sink.subscription_id(), &json!({ "kind": "missed" }))?;
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            Ok(())
        })
        .map_err(std::io::Error::other)?;

    Ok(module)
}

/// Lightweight key inserted by `ClientKeyLayer` to track distinct active mobile callers.
#[derive(Clone, Debug)]
struct ClientKey(String);

#[derive(Clone)]
pub(crate) struct ClientKeyLayer;

impl<S> tower::Layer<S> for ClientKeyLayer {
    type Service = ClientKeyService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ClientKeyService { inner }
    }
}

#[derive(Clone)]
pub(crate) struct ClientKeyService<S> {
    inner: S,
}

impl<S, B> tower::Service<jsonrpsee::server::HttpRequest<B>> for ClientKeyService<S>
where
    S: tower::Service<jsonrpsee::server::HttpRequest<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: jsonrpsee::server::HttpRequest<B>) -> Self::Future {
        let forwarded = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let key = match forwarded {
            Some(ip) => ip.to_string(),
            None => req
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("unknown")
                .to_string(),
        };
        req.extensions_mut().insert(ClientKey(key));
        self.inner.call(req)
    }
}

/// Starts the gateway JSON-RPC / WebSocket server on `addr`.
pub async fn serve(state: Arc<GatewayState>, addr: SocketAddr) -> std::io::Result<(ServerHandle, SocketAddr)> {
    let middleware = tower::ServiceBuilder::new().layer(ClientKeyLayer);
    let server = Server::builder().set_http_middleware(middleware).build(addr).await?;
    let local = server.local_addr()?;
    let module = build_module(state)?;
    Ok((server.start(module), local))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::ScriptBuf;
    use dex_chain::{Tx, TxIn, TxOut};
    use dex_spv::header::{Block, BlockHeader, merkle_root};
    use dex_types::Amount;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn rpc_call(addr: SocketAddr, body: &str) -> Value {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.unwrap();
        let (_, json_body) = resp.split_once("\r\n\r\n").expect("HTTP response body");
        serde_json::from_str(json_body).expect("valid JSON response")
    }

    #[tokio::test]
    async fn serves_gateway_info_and_verified_utxos() {
        let state = GatewayState::new(Network::Regtest);
        let ltc_params = params(CoinId::Ltc, Network::Regtest).unwrap();
        let script = ScriptBuf::from_bytes(vec![0x51, 0x01, 0xaa]);
        let cb = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn {
                prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX },
                script_sig: ScriptBuf::from_bytes(vec![0x01, 0x02]),
                sequence: u32::MAX,
                witness: Vec::new(),
            }],
            outputs: vec![TxOut { value: Amount(250_000), script_pubkey: script.clone() }],
            lock_time: 0,
        };
        let root = merkle_root(&[cb.txid(ltc_params).0]).unwrap();
        let blk = Block {
            header: BlockHeader { version: 1, prev: [0; 32], merkle_root: root, time: 1_700_000_000, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![cb],
            trailer: Vec::new(),
        };
        state.indexes.write().unwrap().get_mut(&CoinId::Ltc).unwrap().apply_block(1, &blk).unwrap();

        let (handle, addr) = serve(state, "127.0.0.1:0".parse().unwrap()).await.unwrap();

        let info = rpc_call(addr, r#"{"jsonrpc":"2.0","id":1,"method":"gateway.info","params":{}}"#).await;
        assert_eq!(info["result"]["network"], "regtest");
        assert_eq!(info["result"]["relay_max_cbor_bytes"], MAX_CBOR_BYTES);

        let tip = rpc_call(addr, r#"{"jsonrpc":"2.0","id":2,"method":"chain.tip","params":{"coin":"LTC"}}"#).await;
        assert_eq!(tip["result"]["height"], 1);

        let utxo_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "chain.utxos",
            "params": { "coin": "LTC", "scripts": [hex::encode(script.as_bytes())] }
        });
        let utxos = rpc_call(addr, &utxo_req.to_string()).await;
        assert_eq!(utxos["result"]["utxos"].as_array().unwrap().len(), 1);
        assert_eq!(utxos["result"]["utxos"][0]["value"], 250_000);
        assert_eq!(utxos["result"]["utxos"][0]["confirmations"], 1);
        assert!(utxos["result"]["utxos"][0]["proof"]["tx_raw"].is_string());

        handle.stop().unwrap();
    }

    #[tokio::test]
    async fn a_restarted_gateway_still_proves_older_coins() {
        let dir = tempfile::tempdir().unwrap();
        let ltc = params(CoinId::Ltc, Network::Regtest).unwrap();
        let script = ScriptBuf::from_bytes(vec![0x51, 0x01, 0xbb]);
        let tx = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x01, 0x03]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(900), script_pubkey: script.clone() }],
            lock_time: 0,
        };
        let root = merkle_root(&[tx.txid(ltc).0]).unwrap();
        let block = Block {
            header: BlockHeader { version: 1, prev: [0; 32], merkle_root: root, time: 1_700_000_000, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![tx],
            trailer: Vec::new(),
        };
        {
            let state = GatewayState::open(Network::Regtest, dir.path()).unwrap();
            let (_, delta) = state.apply_block_with_delta(CoinId::Ltc, 1, &block).unwrap();
            state.persist_deltas(CoinId::Ltc, &[delta]).unwrap();
        }
        let state = GatewayState::open(Network::Regtest, dir.path()).unwrap();
        let (handle, addr) = serve(state, "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let req = json!({ "jsonrpc": "2.0", "id": 1, "method": "chain.utxos", "params": { "coin": "LTC", "scripts": [hex::encode(script.as_bytes())] } });
        let res = rpc_call(addr, &req.to_string()).await;
        assert!(res["result"]["utxos"][0]["proof"]["tx_raw"].is_string(), "{res}");
        handle.stop().unwrap();
    }

    #[tokio::test]
    async fn relay_send_enforces_size_limit_and_returns_queued() {
        let state = GatewayState::new(Network::Regtest);
        let (handle, addr) = serve(state, "127.0.0.1:0".parse().unwrap()).await.unwrap();

        let ok_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "relay.send",
            "params": {
                "sender": "mobile-1",
                "swap_id": hex::encode([0x11u8; 32]),
                "cbor_hex": hex::encode([0x82u8, 0x01])
            }
        });
        let ok_resp = rpc_call(addr, &ok_req.to_string()).await;
        assert_eq!(ok_resp["result"]["queued"], true);
        assert_eq!(ok_resp["result"]["bytes"], 2);

        let too_big = vec![0u8; MAX_CBOR_BYTES + 1];
        let big_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "relay.send",
            "params": {
                "sender": "mobile-1",
                "swap_id": hex::encode([0x11u8; 32]),
                "cbor_hex": hex::encode(too_big)
            }
        });
        let big_resp = rpc_call(addr, &big_req.to_string()).await;
        assert!(big_resp["error"]["message"].as_str().unwrap().contains("limit"));

        handle.stop().unwrap();
    }

    #[test]
    fn apply_block_triggers_watchtower_claim_automatically() {
        use bitcoin::hashes::{Hash, sha256};
        use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
        use dex_chain::htlc::{SpendOptions, build_claim, presign_spend};

        let state = GatewayState::new(Network::Regtest);
        let ltc = params(CoinId::Ltc, Network::Regtest).unwrap();
        let rdd = params(CoinId::Rdd, Network::Regtest).unwrap();

        let secp = Secp256k1::new();
        let user_sk = SecretKey::from_slice(&[1; 32]).unwrap();
        let user_pk = PublicKey::from_secret_key(&secp, &user_sk);
        let maker_sk = SecretKey::from_slice(&[2; 32]).unwrap();
        let maker_pk = PublicKey::from_secret_key(&secp, &maker_sk);
        let secret = [0x42u8; 32];
        let secret_hash = sha256::Hash::hash(&secret).to_byte_array();
        let user_payout = ScriptBuf::from_bytes(vec![0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88, 0xac]);
        let maker_payout = ScriptBuf::from_bytes(vec![0x76, 0xa9, 0x14, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 0x88, 0xac]);

        let claim_htlc = HtlcParams { secret_hash, recipient: user_pk, refund: maker_pk, locktime: 1_700_010_000 };
        let refund_htlc = HtlcParams { secret_hash, recipient: maker_pk, refund: user_pk, locktime: 1_700_005_000 };
        let claim_out = OutPoint { txid: Txid([0xaa; 32]), vout: 0 };
        let refund_out = OutPoint { txid: Txid([0xbb; 32]), vout: 0 };
        let (claim_skel, claim_sig) = presign_spend(ltc, (claim_out, Amount(1_000_000)), &claim_htlc, &user_sk, &user_payout, Amount(5_000), 1_700_000_000, SpendOptions::default(), true).unwrap();
        let (refund_skel, refund_sig) = presign_spend(rdd, (refund_out, Amount(5_000_000)), &refund_htlc, &user_sk, &user_payout, Amount(10_000), 1_700_000_000, SpendOptions::default(), false).unwrap();

        let job = WatchJob {
            swap_id: [0x55; 32],
            claim_coin: CoinId::Ltc,
            claim_htlc,
            claim_outpoint: claim_out,
            claim_value: Amount(1_000_000),
            presigned_claim: Presigned { skeleton: claim_skel.serialize(ltc), sig: claim_sig, secret: None, value: 1_000_000 },
            refund_coin: CoinId::Rdd,
            refund_htlc,
            refund_outpoint: refund_out,
            refund_value: Amount(5_000_000),
            presigned_refund: Presigned { skeleton: refund_skel.serialize(rdd), sig: refund_sig, secret: None, value: 5_000_000 },
            completed: false,
        };
        state.watchtower.write().unwrap().register(ltc, rdd, job).unwrap();

        let cb = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x01]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(500_000), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let maker_claim = build_claim(rdd, (refund_out, Amount(5_000_000)), &refund_htlc, &secret, &maker_sk, &maker_payout, Amount(10_000), 1_700_000_100, SpendOptions::default()).unwrap();
        let root = merkle_root(&[cb.txid(rdd).0, maker_claim.txid(rdd).0]).unwrap();
        let blk = Block {
            header: BlockHeader { version: 1, prev: [0; 32], merkle_root: root, time: 1_700_000_100, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![cb, maker_claim],
            trailer: Vec::new(),
        };

        let actions = state.apply_block(CoinId::Rdd, 1, &blk).expect("apply block");
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], WatchAction::BroadcastClaim { coin: CoinId::Ltc, .. }));
        assert_eq!(state.indexes.read().unwrap().get(&CoinId::Rdd).unwrap().tip().unwrap().0, 1);

        // Cross-chain queue: the RDD block queued the completed LTC claim for the LTC sync loop.
        assert!(state.drain_outbound(CoinId::Rdd).is_empty());
        let ltc_queued = state.drain_outbound(CoinId::Ltc);
        assert_eq!(ltc_queued.len(), 1);
        assert!(state.drain_outbound(CoinId::Ltc).is_empty());
    }

    #[test]
    fn apply_block_triggers_watchtower_refund_at_locktime() {
        use bitcoin::hashes::{Hash, sha256};
        use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
        use dex_chain::htlc::{SpendOptions, presign_spend};

        let state = GatewayState::new(Network::Regtest);
        let ltc = params(CoinId::Ltc, Network::Regtest).unwrap();
        let rdd = params(CoinId::Rdd, Network::Regtest).unwrap();

        let secp = Secp256k1::new();
        let user_sk = SecretKey::from_slice(&[1; 32]).unwrap();
        let user_pk = PublicKey::from_secret_key(&secp, &user_sk);
        let maker_sk = SecretKey::from_slice(&[2; 32]).unwrap();
        let maker_pk = PublicKey::from_secret_key(&secp, &maker_sk);
        let secret_hash = sha256::Hash::hash(&[0x42u8; 32]).to_byte_array();
        let user_payout = ScriptBuf::from_bytes(vec![0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88, 0xac]);

        // Funding tx confirmed in block 1 so refund_out is tracked as unspent.
        let fund_tx = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x01]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(5_000_000), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let refund_out = OutPoint { txid: fund_tx.txid(rdd), vout: 0 };
        let claim_out = OutPoint { txid: Txid([0xaa; 32]), vout: 0 };
        let locktime = 1_700_005_000;
        let claim_htlc = HtlcParams { secret_hash, recipient: user_pk, refund: maker_pk, locktime: 1_700_010_000 };
        let refund_htlc = HtlcParams { secret_hash, recipient: maker_pk, refund: user_pk, locktime };
        let (claim_skel, claim_sig) = presign_spend(ltc, (claim_out, Amount(1_000_000)), &claim_htlc, &user_sk, &user_payout, Amount(5_000), 1_700_000_000, SpendOptions::default(), true).unwrap();
        let (refund_skel, refund_sig) = presign_spend(rdd, (refund_out, Amount(5_000_000)), &refund_htlc, &user_sk, &user_payout, Amount(10_000), 1_700_000_000, SpendOptions::default(), false).unwrap();

        let job = WatchJob {
            swap_id: [0x66; 32],
            claim_coin: CoinId::Ltc,
            claim_htlc,
            claim_outpoint: claim_out,
            claim_value: Amount(1_000_000),
            presigned_claim: Presigned { skeleton: claim_skel.serialize(ltc), sig: claim_sig, secret: None, value: 1_000_000 },
            refund_coin: CoinId::Rdd,
            refund_htlc,
            refund_outpoint: refund_out,
            refund_value: Amount(5_000_000),
            presigned_refund: Presigned { skeleton: refund_skel.serialize(rdd), sig: refund_sig, secret: None, value: 5_000_000 },
            completed: false,
        };
        state.watchtower.write().unwrap().register(ltc, rdd, job).unwrap();

        let blk1 = Block {
            header: BlockHeader { version: 1, prev: [0; 32], merkle_root: merkle_root(&[fund_tx.txid(rdd).0]).unwrap(), time: locktime - 10, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![fund_tx],
            trailer: Vec::new(),
        };
        assert!(state.apply_block(CoinId::Rdd, 1, &blk1).unwrap().is_empty());

        let cb2 = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x02]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(500_000), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let blk2 = Block {
            header: BlockHeader { version: 1, prev: blk1.header.hash(), merkle_root: merkle_root(&[cb2.txid(rdd).0]).unwrap(), time: locktime, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![cb2],
            trailer: Vec::new(),
        };
        let actions = state.apply_block(CoinId::Rdd, 2, &blk2).unwrap();
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], WatchAction::BroadcastRefund { coin: CoinId::Rdd, .. }));
    }

    #[test]
    fn rewind_one_takes_back_a_block_and_broadcasts_reorg_event() {
        let state = GatewayState::new(Network::Regtest);
        let ltc = params(CoinId::Ltc, Network::Regtest).unwrap();
        let mut rx = state.market_tx.subscribe();

        let tx1 = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x01]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(100_000), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let blk1 = Block {
            header: BlockHeader { version: 1, prev: [0; 32], merkle_root: merkle_root(&[tx1.txid(ltc).0]).unwrap(), time: 1_700_000_000, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![tx1],
            trailer: Vec::new(),
        };
        state.apply_block(CoinId::Ltc, 1, &blk1).unwrap();

        let tx2 = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX }, script_sig: ScriptBuf::from_bytes(vec![0x02]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: Amount(100_000), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        };
        let blk2 = Block {
            header: BlockHeader { version: 1, prev: blk1.header.hash(), merkle_root: merkle_root(&[tx2.txid(ltc).0]).unwrap(), time: 1_700_000_060, bits: 0x207fffff, nonce: 0, accumulator: None },
            txs: vec![tx2],
            trailer: Vec::new(),
        };
        state.apply_block(CoinId::Ltc, 2, &blk2).unwrap();

        assert!(state.rewind_one(CoinId::Ltc).expect("rewind succeeds"));
        assert_eq!(state.indexes.read().unwrap().get(&CoinId::Ltc).unwrap().tip().unwrap().0, 1);

        let evt = rx.try_recv().expect("reorg event broadcast");
        assert_eq!(evt["kind"], "reorg");
        assert_eq!(evt["coin"], "LTC");
        assert_eq!(evt["fork_height"], 1);
    }

    #[tokio::test]
    async fn market_pairs_and_book_format_signed_orders_as_give_get() {
        use dex_net::order::{OrderBody, Side, SignedOrder};

        let state = GatewayState::new(Network::Regtest);
        let key = dex_net::load_or_create_key(&tempfile::tempdir().unwrap().path().join("p2p.key")).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let order = SignedOrder::sign(
            &key,
            OrderBody {
                maker: Vec::new(),
                pair: "LTC-RDD".into(),
                side: Side::Sell,
                base_amount: 150_000_000,     // 1.5 LTC
                min_base_amount: 50_000_000,  // 0.5 LTC
                price_num: 200,
                price_den: 1,
                created_at: now,
                expires_at: now + 600,
                nonce: 1,
            },
        )
        .unwrap();
        state.order_book.write().unwrap().insert(order, now).unwrap();

        let (handle, addr) = serve(state, "127.0.0.1:0".parse().unwrap()).await.unwrap();

        let pairs = rpc_call(addr, r#"{"jsonrpc":"2.0","id":1,"method":"market.pairs","params":{}}"#).await;
        assert_eq!(pairs["result"]["pairs"][0]["pair"], "LTC-RDD");
        assert_eq!(pairs["result"]["pairs"][0]["count"], 1);

        let book = rpc_call(addr, r#"{"jsonrpc":"2.0","id":2,"method":"market.book","params":{"pair":"LTC-RDD","limit":10}}"#).await;
        let row = &book["result"]["orders"][0];
        assert_eq!(row["give_coin"], "LTC");
        assert_eq!(row["give_units"], "150000000");
        assert_eq!(row["get_coin"], "RDD");
        assert_eq!(row["get_units"], "30000000000");

        handle.stop().unwrap();
    }
}
