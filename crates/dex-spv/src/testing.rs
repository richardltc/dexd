//! `MockBackend`: an in-memory chain for tests of code that sits above `ChainBackend` (the swap engine).
//! It can mine blocks, reorganise the chain, hold back or drop broadcasts, and move chain time.

use crate::backend::*;
use crate::error::SpvError;
use async_trait::async_trait;
use bitcoin::ScriptBuf;
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_types::{Amount, CoinId, Network};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Clone)]
struct MockBlock {
    hash: Hash32,
    time: u32,
    txs: Vec<Tx>,
}

struct State {
    /// `blocks[i]` is at height `i`; block 0 is the genesis block.
    blocks: Vec<MockBlock>,
    mempool: Vec<Tx>,
    /// Broadcasts held back until `release_delayed`.
    delayed: Vec<Tx>,
    delay_broadcasts: bool,
    drop_broadcasts: bool,
    watched: Vec<ScriptBuf>,
    held: Vec<ScriptBuf>,
    behind: bool,
    ignore_known: bool,
    sends: u32,
    nonce: u64,
    peers: usize,
    paused: bool,
}

/// Cheap to clone: all clones share one chain.
#[derive(Clone)]
pub struct MockBackend {
    params: &'static ChainParams,
    state: Arc<Mutex<State>>,
    events: broadcast::Sender<ChainEvent>,
}

fn make_hash(nonce: u64, height: u32) -> Hash32 {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&nonce.to_le_bytes());
    h[8..12].copy_from_slice(&height.to_le_bytes());
    h[31] = 0xaa;
    h
}

impl MockBackend {
    /// A chain of just a genesis block at `start_time`, with the given coin's rules (regtest).
    pub fn new(coin: CoinId, start_time: u32) -> MockBackend {
        // regtest params exist for every coin that has chain support; the mock never relies on network-specific values
        let params = dex_chain::params(coin, Network::Regtest).expect("regtest params exist");
        let genesis = MockBlock { hash: make_hash(0, 0), time: start_time, txs: vec![] };
        let state = State { blocks: vec![genesis], mempool: vec![], delayed: vec![], delay_broadcasts: false, drop_broadcasts: false, watched: vec![], held: vec![], behind: false, ignore_known: false, sends: 0, nonce: 1, peers: 8, paused: false };
        MockBackend { params, state: Arc::new(Mutex::new(state)), events: broadcast::channel(256).0 }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn params(&self) -> &'static ChainParams {
        self.params
    }

    pub fn height(&self) -> u32 {
        self.st().blocks.len() as u32 - 1
    }

    /// Mines one block `seconds` after the previous one, holding the whole mempool plus `extra` transactions.
    pub fn mine_with(&self, seconds: u32, extra: Vec<Tx>) -> Txid {
        let mut s = self.st();
        let time = s.blocks.last().map_or(0, |b| b.time) + seconds;
        let mut txs = std::mem::take(&mut s.mempool);
        txs.extend(extra);
        let height = s.blocks.len() as u32;
        let nonce = s.nonce;
        s.nonce += 1;
        let hash = make_hash(nonce, height);
        let ids: Vec<Txid> = txs.iter().map(|t| t.txid(self.params)).collect();
        s.blocks.push(MockBlock { hash, time, txs });
        let _ = self.events.send(ChainEvent::NewTip { height, hash });
        for id in &ids {
            let _ = self.events.send(ChainEvent::TxConfirmed { txid: *id, height });
        }
        Txid(hash)
    }

    /// Mines `n` blocks, `target_block_secs` apart.
    pub fn mine(&self, n: u32) {
        for _ in 0..n {
            self.mine_with(self.params.target_block_secs, vec![]);
        }
    }

    /// Removes the top `depth` blocks, then mines `new_blocks` empty ones: a reorg. Transactions in the removed
    /// blocks go back to the mempool, except those listed in `drop` (the other branch never included them).
    pub fn reorg(&self, depth: u32, new_blocks: u32, drop: &[Txid]) {
        let (old_tip, fork_height) = {
            let mut s = self.st();
            let old_tip = s.blocks.last().expect("genesis").hash;
            let keep = s.blocks.len().saturating_sub(depth as usize).max(1);
            let removed: Vec<MockBlock> = s.blocks.drain(keep..).collect();
            for b in &removed {
                for t in &b.txs {
                    let id = t.txid(self.params);
                    if !drop.contains(&id) {
                        s.mempool.push(t.clone());
                    }
                    let _ = self.events.send(ChainEvent::TxUnconfirmed { txid: id });
                }
            }
            (old_tip, keep as u32 - 1)
        };
        // the replacement branch must differ from the removed one
        for _ in 0..new_blocks {
            self.st().nonce += 1000;
            self.mine_with(self.params.target_block_secs, vec![]);
        }
        let new_tip = self.st().blocks.last().expect("genesis").hash;
        let _ = self.events.send(ChainEvent::Reorg { fork_height, old_tip, new_tip });
    }

    /// Moves chain time forward by mining empty blocks `seconds` apart until the median time has advanced that far.
    pub fn advance_time(&self, seconds: u32, blocks: u32) {
        for _ in 0..blocks {
            self.mine_with(seconds / blocks.max(1), vec![]);
        }
    }

    /// While set, `broadcast` accepts transactions but only puts them in the mempool after `release_delayed`.
    pub fn delay_broadcasts(&self, on: bool) {
        self.st().delay_broadcasts = on;
    }

    pub fn release_delayed(&self) {
        let mut s = self.st();
        let held = std::mem::take(&mut s.delayed);
        s.mempool.extend(held);
    }

    /// While set, `broadcast` reports success but the transaction vanishes (a network that lost it).
    pub fn drop_broadcasts(&self, on: bool) {
        self.st().drop_broadcasts = on;
    }

    /// Pretend this many peers are connected (0 makes `broadcast` fail).
    /// Simulates peers disagreeing about the chain.
    /// As a light client still reading blocks after a restart: it sees no payments yet and says it is not caught up.
    pub fn set_behind(&self, on: bool) {
        self.st().behind = on;
    }

    /// As real nodes do: nobody asks for a transaction they already have, so sending it again reports failure.
    pub fn ignore_known(&self, on: bool) {
        self.st().ignore_known = on;
    }

    /// The contracts watched for swaps that have not ended.
    pub fn held(&self) -> usize {
        self.st().held.len()
    }

    /// How many times `broadcast` has been called.
    pub fn sends(&self) -> u32 {
        self.st().sends
    }

    pub fn set_paused(&self, on: bool) {
        self.st().paused = on;
    }

    pub fn set_peers(&self, n: usize) {
        self.st().peers = n;
    }

    /// Puts a transaction at the front of the mempool without any checks, as a peer announcing a conflicting copy
    /// could (`spend_of` then finds it first).
    pub fn put_first_in_mempool(&self, tx: Tx) {
        self.st().mempool.insert(0, tx);
    }

    pub fn mempool(&self) -> Vec<Txid> {
        self.st().mempool.iter().map(|t| t.txid(self.params)).collect()
    }

    fn matches(&self, s: &State, script: &ScriptBuf) -> bool {
        s.watched.contains(script)
    }
}

#[async_trait]
impl ChainBackend for MockBackend {
    fn coin(&self) -> CoinId {
        self.params.coin
    }

    async fn tip(&self) -> Result<ChainTip, SpvError> {
        let s = self.st();
        let b = s.blocks.last().expect("genesis");
        Ok(ChainTip { height: s.blocks.len() as u32 - 1, hash: b.hash, chain_time: b.time })
    }

    async fn watch(&self, scripts: &[ScriptBuf], _from_height: u32) -> Result<(), SpvError> {
        let mut s = self.st();
        for sc in scripts {
            if !s.held.contains(sc) {
                s.held.push(sc.clone());
            }
            if !s.watched.contains(sc) {
                s.watched.push(sc.clone());
            }
        }
        Ok(())
    }

    async fn release(&self, scripts: &[ScriptBuf]) {
        self.st().held.retain(|s| !scripts.contains(s));
    }

    async fn utxos(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        let s = self.st();
        if s.behind {
            return Ok(Vec::new());
        }
        let tip = s.blocks.len() as u32 - 1;
        let mut created: Vec<(OutPoint, Amount, ScriptBuf, Option<u32>)> = Vec::new();
        let mut spent: Vec<OutPoint> = Vec::new();
        let mut note = |tx: &Tx, height: Option<u32>| {
            let txid = tx.txid(self.params);
            for i in &tx.inputs {
                spent.push(i.prev);
            }
            for (vout, o) in tx.outputs.iter().enumerate() {
                if scripts.contains(&o.script_pubkey) && self.matches(&s, &o.script_pubkey) {
                    created.push((OutPoint { txid, vout: vout as u32 }, o.value, o.script_pubkey.clone(), height));
                }
            }
        };
        for (h, b) in s.blocks.iter().enumerate() {
            for t in &b.txs {
                note(t, Some(h as u32));
            }
        }
        for t in &s.mempool {
            note(t, None);
        }
        Ok(created
            .into_iter()
            .filter(|(op, ..)| !spent.contains(op))
            .map(|(outpoint, value, script_pubkey, height)| ChainUtxo { outpoint, value, script_pubkey, height, confirmations: height.map_or(0, |h| tip - h + 1), coinbase: false })
            .collect())
    }

    async fn outputs(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        let s = self.st();
        if s.behind {
            return Ok(Vec::new());
        }
        let tip = s.blocks.len() as u32 - 1;
        let mut out = Vec::new();
        for (h, b) in s.blocks.iter().enumerate() {
            for tx in &b.txs {
                let txid = tx.txid(self.params);
                for (vout, o) in tx.outputs.iter().enumerate() {
                    if scripts.contains(&o.script_pubkey) && self.matches(&s, &o.script_pubkey) {
                        out.push(ChainUtxo { outpoint: OutPoint { txid, vout: vout as u32 }, value: o.value, script_pubkey: o.script_pubkey.clone(), height: Some(h as u32), confirmations: tip - h as u32 + 1, coinbase: false });
                    }
                }
            }
        }
        Ok(out)
    }

    fn caught_up(&self) -> bool {
        !self.st().behind
    }

    async fn spend_of(&self, outpoint: &OutPoint) -> Result<Option<SeenTx>, SpvError> {
        let s = self.st();
        if s.behind {
            return Ok(None);
        }
        let tip = s.blocks.len() as u32 - 1;
        for (h, b) in s.blocks.iter().enumerate() {
            if let Some(t) = b.txs.iter().find(|t| t.inputs.iter().any(|i| i.prev == *outpoint)) {
                return Ok(Some(SeenTx { tx: t.clone(), height: Some(h as u32), confirmations: tip - h as u32 + 1 }));
            }
        }
        Ok(s.mempool.iter().find(|t| t.inputs.iter().any(|i| i.prev == *outpoint)).map(|t| SeenTx { tx: t.clone(), height: None, confirmations: 0 }))
    }

    async fn mempool_spends_of(&self, outpoint: &OutPoint) -> Result<Vec<Tx>, SpvError> {
        Ok(self.st().mempool.iter().filter(|t| t.inputs.iter().any(|i| i.prev == *outpoint)).cloned().collect())
    }

    async fn broadcast(&self, tx: &Tx) -> Result<Txid, SpvError> {
        let id = tx.txid(self.params);
        let mut s = self.st();
        s.sends += 1;
        if s.peers == 0 {
            return Err(SpvError::NoPeers(self.params.coin.ticker()));
        }
        if s.drop_broadcasts {
            return Ok(id);
        }
        let known = s.mempool.iter().chain(s.delayed.iter()).any(|t| t.txid(self.params) == id);
        if known && s.ignore_known {
            return Err(SpvError::Timeout("any peer asking for the transaction"));
        }
        if !known {
            if s.delay_broadcasts {
                s.delayed.push(tx.clone());
            } else {
                s.mempool.push(tx.clone());
                let _ = self.events.send(ChainEvent::TxSeen { txid: id });
            }
        }
        Ok(id)
    }

    fn subscribe(&self) -> broadcast::Receiver<ChainEvent> {
        self.events.subscribe()
    }

    fn status(&self) -> BackendStatus {
        let s = self.st();
        let h = s.blocks.len() as u32 - 1;
        BackendStatus { peers: s.peers, synced_height: h, verified_height: h, progress: 1.0, strategy: ScanStrategy::BlockScan, warnings: vec![], swaps_paused: s.paused }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::address::p2pkh_script;
    use dex_chain::{TxIn, TxOut};

    fn pay(to: &ScriptBuf, value: u64, spending: OutPoint) -> Tx {
        Tx { version: 1, time: None, inputs: vec![TxIn { prev: spending, script_sig: ScriptBuf::new(), sequence: 0xffff_fffe, witness: vec![] }], outputs: vec![TxOut { value: Amount(value), script_pubkey: to.clone() }], lock_time: 0 }
    }

    fn mine_to(m: &MockBackend, to: &ScriptBuf, value: u64, tag: u8) -> OutPoint {
        let tx = pay(to, value, OutPoint { txid: Txid([tag; 32]), vout: 0 });
        let op = OutPoint { txid: tx.txid(m.params()), vout: 0 };
        m.mine_with(150, vec![tx]);
        op
    }

    fn script(n: u8) -> ScriptBuf {
        p2pkh_script(&[n; 20])
    }

    #[tokio::test]
    async fn finds_coins_counts_confirmations_and_reads_spends() {
        let m = MockBackend::new(CoinId::Ltc, 1_000_000);
        m.watch(&[script(1)], 0).await.unwrap();
        let op = mine_to(&m, &script(1), 5_000, 7);
        m.mine(2);
        let u = m.utxos(&[script(1)]).await.unwrap();
        assert_eq!((u.len(), u[0].value.0, u[0].confirmations, u[0].height), (1, 5_000, 3, Some(1)));
        assert_eq!(m.spend_of(&op).await.unwrap(), None);
        // spend it: the broadcast shows in the mempool (0 confirmations), then in a block
        let spend = pay(&script(2), 4_000, op);
        m.broadcast(&spend).await.unwrap();
        assert_eq!(m.spend_of(&op).await.unwrap().unwrap().confirmations, 0);
        assert_eq!(m.utxos(&[script(1)]).await.unwrap().len(), 0, "spent coins are gone, even while only in the mempool");
        m.mine(1);
        let seen = m.spend_of(&op).await.unwrap().unwrap();
        assert_eq!((seen.height, seen.confirmations, seen.tx), (Some(4), 1, spend));
        assert!(m.mempool().is_empty());
    }

    #[tokio::test]
    async fn reorg_unconfirms_and_returns_transactions_to_the_mempool() {
        let m = MockBackend::new(CoinId::Rdd, 1_000_000);
        let mut ev = m.subscribe();
        m.watch(&[script(1)], 0).await.unwrap();
        let op = mine_to(&m, &script(1), 5_000, 7);
        m.mine(2);
        m.reorg(3, 0, &[]); // removes the block with the payment and the two after it, mines nothing yet
        assert_eq!(m.height(), 0);
        let u = m.utxos(&[script(1)]).await.unwrap();
        assert_eq!((u.len(), u[0].confirmations, u[0].height, u[0].outpoint), (1, 0, None, op), "back in the mempool, unconfirmed");
        // events: ... TxUnconfirmed ... Reorg with the fork point
        let mut unconfirmed = false;
        let mut reorg = None;
        while let Ok(e) = ev.try_recv() {
            match e {
                ChainEvent::TxUnconfirmed { .. } => unconfirmed = true,
                ChainEvent::Reorg { fork_height, .. } => reorg = Some(fork_height),
                _ => {}
            }
        }
        assert!(unconfirmed);
        assert_eq!(reorg, Some(0));
        // the next block includes the mempool, as a miner would: the payment is confirmed again, on the new branch
        m.mine(4);
        let u = m.utxos(&[script(1)]).await.unwrap();
        assert_eq!((u[0].height, u[0].confirmations), (Some(1), 4));
        // a reorg whose new branch never included the payment loses it for good
        let id = op.txid;
        m.reorg(m.height(), 3, &[id]);
        assert!(m.utxos(&[script(1)]).await.unwrap().is_empty(), "the payment is gone from the chain");
        assert!(!m.mempool().contains(&id), "and from the mempool");
    }

    #[tokio::test]
    async fn delayed_dropped_and_peerless_broadcasts() {
        let m = MockBackend::new(CoinId::Divi, 1_000_000);
        let t1 = pay(&script(2), 1, OutPoint { txid: Txid([1; 32]), vout: 0 });
        m.delay_broadcasts(true);
        let id = m.broadcast(&t1).await.unwrap();
        assert!(m.mempool().is_empty(), "held back");
        m.release_delayed();
        assert_eq!(m.mempool(), vec![id]);
        m.mine(1);
        let t2 = pay(&script(2), 2, OutPoint { txid: Txid([2; 32]), vout: 0 });
        m.drop_broadcasts(true);
        m.broadcast(&t2).await.unwrap();
        m.mine(3);
        assert!(m.spend_of(&OutPoint { txid: Txid([2; 32]), vout: 0 }).await.unwrap().is_none(), "the network lost it");
        m.set_peers(0);
        assert!(matches!(m.broadcast(&t2).await, Err(SpvError::NoPeers(_))));
    }

    #[tokio::test]
    async fn chain_time_follows_mined_blocks() {
        let m = MockBackend::new(CoinId::Ltc, 1_000);
        m.mine(1);
        assert_eq!(m.tip().await.unwrap().chain_time, 1_150);
        m.advance_time(3_600, 4);
        assert_eq!(m.tip().await.unwrap().chain_time, 1_150 + 3_600);
        assert_eq!(m.tip().await.unwrap().height, 5);
    }
}
