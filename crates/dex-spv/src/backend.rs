//! The only way the rest of dexd sees a chain (docs/spec/03-light-client.md).

use crate::error::SpvError;
use async_trait::async_trait;
use bitcoin::ScriptBuf;
use dex_chain::params::Hash32;
use dex_chain::{OutPoint, Tx, Txid};
use dex_types::{Amount, CoinId};
use tokio::sync::broadcast;

/// Best verified tip. `chain_time` is what timelocks compare with (median time past, per the chain's params).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainTip {
    pub height: u32,
    pub hash: Hash32,
    pub chain_time: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainUtxo {
    pub outpoint: OutPoint,
    pub value: Amount,
    pub script_pubkey: ScriptBuf,
    /// `None` while only in a mempool (never trusted for swap decisions).
    pub height: Option<u32>,
    pub confirmations: u32,
    /// From a coinbase or coinstake transaction: spendable only once it has matured.
    pub coinbase: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenTx {
    pub tx: Tx,
    pub height: Option<u32>,
    pub confirmations: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainEvent {
    NewTip { height: u32, hash: Hash32 },
    /// The chain switched: everything above `fork_height` on the old branch is gone.
    Reorg { fork_height: u32, old_tip: Hash32, new_tip: Hash32 },
    TxSeen { txid: Txid },
    TxConfirmed { txid: Txid, height: u32 },
    /// A confirmed transaction left the chain in a reorg.
    TxUnconfirmed { txid: Txid },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanStrategy {
    BlockScan,
    CompactFilters,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackendStatus {
    pub peers: usize,
    pub synced_height: u32,
    pub verified_height: u32,
    /// 0.0 to 1.0
    pub progress: f32,
    pub strategy: ScanStrategy,
    pub warnings: Vec<String>,
    /// Peers disagree about the chain: swaps must not take irreversible steps until they agree.
    pub swaps_paused: bool,
}

#[async_trait]
pub trait ChainBackend: Send + Sync {
    fn coin(&self) -> CoinId;
    async fn tip(&self) -> Result<ChainTip, SpvError>;
    /// Start watching scripts (wallet addresses, HTLC scripts). Idempotent; survives restarts.
    async fn watch(&self, scripts: &[ScriptBuf], from_height: u32) -> Result<(), SpvError>;
    /// Unspent outputs paying any watched script, with confirmation counts.
    /// The swap these contract scripts (given to `watch`) belong to has ended.
    async fn release(&self, _scripts: &[ScriptBuf]) {}
    async fn utxos(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError>;
    /// Every output in a block that pays one of these watched scripts, **spent or not**. A swap needs the spent ones:
    /// its contract may have been funded and claimed while nobody was looking.
    async fn outputs(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        self.utxos(scripts).await
    }
    /// Has every block up to the verified tip been read for the watched scripts? Until then, seeing nothing proves nothing.
    fn caught_up(&self) -> bool {
        true
    }
    /// The confirmed or mempool transaction spending `outpoint`, if seen (used to read a swap secret).
    async fn spend_of(&self, outpoint: &OutPoint) -> Result<Option<SeenTx>, SpvError>;
    /// Every unconfirmed transaction seen spending `outpoint`. Nobody checks them, so there may be several (a peer can
    /// announce junk that spends the same output); a swap uses the one that reveals the right secret.
    async fn mempool_spends_of(&self, _outpoint: &OutPoint) -> Result<Vec<Tx>, SpvError> {
        Ok(Vec::new())
    }
    /// Relay to several peers; returns once at least two have asked for it.
    async fn broadcast(&self, tx: &Tx) -> Result<Txid, SpvError>;
    fn subscribe(&self) -> broadcast::Receiver<ChainEvent>;
    fn status(&self) -> BackendStatus;
}

/// `ChainBackend` over the live light client.
pub struct SpvBackend {
    handle: crate::sync::SyncHandle,
}

impl SpvBackend {
    pub fn new(handle: crate::sync::SyncHandle) -> SpvBackend {
        SpvBackend { handle }
    }
}

#[async_trait]
impl ChainBackend for SpvBackend {
    fn coin(&self) -> CoinId {
        self.handle.params.coin
    }

    /// The verified tip: swap decisions never rest on a block peers have not agreed on.
    async fn tip(&self) -> Result<ChainTip, SpvError> {
        let (height, hash, chain_time) = self.handle.verified_tip();
        Ok(ChainTip { height, hash, chain_time })
    }

    async fn watch(&self, scripts: &[ScriptBuf], from_height: u32) -> Result<(), SpvError> {
        // Contract scripts only exist from the moment a swap starts: only blocks from `from_height` are read again for them,
        // so the wallet's view is not blanked (a full rescan would take minutes), yet a swap resumed after a restart still
        // finds its own funding and the counterparty's claim.
        self.handle.watch_contract(scripts, from_height);
        Ok(())
    }

    async fn release(&self, scripts: &[ScriptBuf]) {
        self.handle.release_contract(scripts);
    }

    async fn utxos(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        Ok(self.handle.utxos().into_iter().filter(|u| scripts.contains(&u.script_pubkey)).collect())
    }

    async fn outputs(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        Ok(self.handle.outputs().into_iter().filter(|u| scripts.contains(&u.script_pubkey)).collect())
    }

    fn caught_up(&self) -> bool {
        self.handle.scan_caught_up()
    }

    async fn spend_of(&self, outpoint: &OutPoint) -> Result<Option<SeenTx>, SpvError> {
        if let Some((tx, height)) = self.handle.spend_of(outpoint) {
            return Ok(Some(SeenTx { tx, height: Some(height), confirmations: self.handle.confirmations_at(height) }));
        }
        // not mined yet: a spend announced to us (never final)
        Ok(self.handle.mempool_spend_of(outpoint).map(|tx| SeenTx { tx, height: None, confirmations: 0 }))
    }

    async fn mempool_spends_of(&self, outpoint: &OutPoint) -> Result<Vec<Tx>, SpvError> {
        Ok(self.handle.mempool_spends_of(outpoint))
    }

    async fn broadcast(&self, tx: &Tx) -> Result<Txid, SpvError> {
        self.handle.broadcast(tx).await?;
        Ok(tx.txid(self.handle.params))
    }

    fn subscribe(&self) -> broadcast::Receiver<ChainEvent> {
        self.handle.subscribe()
    }

    fn status(&self) -> BackendStatus {
        let s = self.handle.status();
        BackendStatus { peers: s.peers, synced_height: s.tip_height, verified_height: s.verified_height, progress: s.progress, strategy: if self.handle.using_filters() { ScanStrategy::CompactFilters } else { ScanStrategy::BlockScan }, warnings: s.warnings, swaps_paused: s.swaps_paused }
    }
}
