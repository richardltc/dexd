//! `ChainBackend` implementation backed by one or more untrusted `dex-gateway` instances.
//!
//! Every UTXO and spending transaction returned by a gateway must carry a valid Merkle inclusion
//! proof checked against locally stored block headers before it is exposed to `dex-wallet` or
//! `dex-swap`. Tips are cross-checked across gateways via `check_tip_agreement`.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bitcoin::ScriptBuf;
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_spv::header::BlockHeader;
use dex_spv::{BackendStatus, ChainBackend, ChainEvent, ChainTip, ChainUtxo, ScanStrategy, SeenTx, SpvError};
use dex_types::{Amount, CoinId};
use tokio::sync::broadcast;

use crate::verify::{DEFAULT_MAX_TIP_SKEW, GatewayTip, check_tip_agreement, verify_tx_proof};

/// Proof payload returned by a gateway for a confirmed transaction.
#[derive(Clone, Debug)]
pub struct GatewayTxProof {
    pub tx_raw: Vec<u8>,
    pub height: u32,
    pub tx_index: u32,
    pub merkle_branch: Vec<Hash32>,
}

/// Unspent output returned by a gateway before local proof verification.
#[derive(Clone, Debug)]
pub struct GatewayUtxo {
    pub vout: u32,
    pub coinbase: bool,
    pub proof: GatewayTxProof,
}

/// Transport abstraction for talking to a single `dex-gateway`.
///
/// The real HTTPS/WSS client and mock test gateways both implement this trait so all security
/// checks (Merkle verification and tip quorum) run identically in tests and on phones.
#[async_trait]
pub trait GatewayClient: Send + Sync {
    fn name(&self) -> &str;
    async fn tip(&self, coin: CoinId) -> Result<Option<(u32, BlockHeader)>, SpvError>;
    async fn utxos(&self, coin: CoinId, scripts: &[ScriptBuf]) -> Result<Vec<GatewayUtxo>, SpvError>;
    async fn spend_of(&self, coin: CoinId, outpoint: &OutPoint) -> Result<Option<GatewayTxProof>, SpvError>;
    async fn broadcast(&self, coin: CoinId, tx: &Tx) -> Result<Txid, SpvError>;
}

/// `ChainBackend` for mobile clients using `dex-gateway` with local Merkle & quorum verification.
pub struct GatewayChainBackend {
    coin: CoinId,
    params: &'static ChainParams,
    gateways: Vec<Arc<dyn GatewayClient>>,
    single_home_gateway: bool,
    headers: RwLock<BTreeMap<u32, BlockHeader>>,
    last_tips: RwLock<Vec<GatewayTip>>,
    events: broadcast::Sender<ChainEvent>,
}

impl GatewayChainBackend {
    pub fn new(
        coin: CoinId,
        params: &'static ChainParams,
        gateways: Vec<Arc<dyn GatewayClient>>,
        single_home_gateway: bool,
    ) -> Self {
        let (events, _) = broadcast::channel(64);
        Self {
            coin,
            params,
            gateways,
            single_home_gateway,
            headers: RwLock::new(BTreeMap::new()),
            last_tips: RwLock::new(Vec::new()),
            events,
        }
    }

    /// Stores a locally verified block header at `height`.
    pub fn insert_header(&self, height: u32, header: BlockHeader) {
        if let Ok(mut map) = self.headers.write() {
            map.insert(height, header);
        }
    }

    /// Polls tips from all configured gateways and records them for quorum evaluation.
    pub async fn refresh_tips(&self) -> Vec<GatewayTip> {
        let mut collected = Vec::new();
        for gw in &self.gateways {
            if let Ok(Some((height, hdr))) = gw.tip(self.coin).await {
                collected.push(GatewayTip { gateway: gw.name().to_string(), height, hash: hdr.hash() });
            }
        }
        if let Ok(mut tips) = self.last_tips.write() {
            *tips = collected.clone();
        }
        collected
    }

    fn verify_proof(&self, proof: &GatewayTxProof) -> Result<(Tx, Txid, u32), SpvError> {
        let header = self
            .headers
            .read()
            .map_err(|_| SpvError::Invalid("header store lock poisoned".into()))?
            .get(&proof.height)
            .cloned()
            .ok_or_else(|| SpvError::Invalid(format!("missing local header at height {}", proof.height)))?;
        let verified = verify_tx_proof(
            self.params,
            &header,
            proof.height,
            &proof.tx_raw,
            proof.tx_index,
            &proof.merkle_branch,
        )
        .map_err(|e| SpvError::Invalid(e.to_string()))?;
        Ok((verified.tx, verified.txid, verified.height))
    }
}

#[async_trait]
impl ChainBackend for GatewayChainBackend {
    fn coin(&self) -> CoinId {
        self.coin
    }

    async fn tip(&self) -> Result<ChainTip, SpvError> {
        let tips = self.refresh_tips().await;
        let agreement = check_tip_agreement(&tips, self.single_home_gateway, DEFAULT_MAX_TIP_SKEW);
        if agreement.swaps_paused {
            return Err(SpvError::Invalid(
                agreement.warning.unwrap_or_else(|| "gateways disagree on tip".into()),
            ));
        }
        let height = agreement.agreed_height.ok_or_else(|| SpvError::Invalid("no agreed tip height".into()))?;
        let header = self
            .headers
            .read()
            .map_err(|_| SpvError::Invalid("header store lock poisoned".into()))?
            .get(&height)
            .cloned()
            .ok_or_else(|| SpvError::Invalid(format!("missing local header at height {height}")))?;
        Ok(ChainTip { height, hash: header.hash(), chain_time: header.time })
    }

    async fn watch(&self, _scripts: &[ScriptBuf], _from_height: u32) -> Result<(), SpvError> {
        Ok(())
    }

    async fn utxos(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, SpvError> {
        let primary = self.gateways.first().ok_or_else(|| SpvError::Invalid("no gateways configured".into()))?;
        let raw_utxos = primary.utxos(self.coin, scripts).await?;
        let tip_height = self
            .headers
            .read()
            .map_err(|_| SpvError::Invalid("header store lock poisoned".into()))?
            .last_key_value()
            .map(|(h, _)| *h)
            .unwrap_or(0);

        let mut verified_out = Vec::with_capacity(raw_utxos.len());
        for u in raw_utxos {
            let (tx, txid, height) = self.verify_proof(&u.proof)?;
            let out = tx
                .outputs
                .get(u.vout as usize)
                .ok_or_else(|| SpvError::Invalid("utxo vout out of bounds".into()))?;
            if !scripts.iter().any(|s| s == &out.script_pubkey) {
                continue;
            }
            verified_out.push(ChainUtxo {
                outpoint: OutPoint { txid, vout: u.vout },
                value: Amount(out.value.0),
                script_pubkey: out.script_pubkey.clone(),
                height: Some(height),
                confirmations: tip_height.saturating_sub(height).saturating_add(1),
                coinbase: u.coinbase,
            });
        }
        Ok(verified_out)
    }

    async fn spend_of(&self, outpoint: &OutPoint) -> Result<Option<SeenTx>, SpvError> {
        let primary = self.gateways.first().ok_or_else(|| SpvError::Invalid("no gateways configured".into()))?;
        let Some(proof) = primary.spend_of(self.coin, outpoint).await? else {
            return Ok(None);
        };
        let (tx, _txid, height) = self.verify_proof(&proof)?;
        let tip_height = self
            .headers
            .read()
            .map_err(|_| SpvError::Invalid("header store lock poisoned".into()))?
            .last_key_value()
            .map(|(h, _)| *h)
            .unwrap_or(height);
        Ok(Some(SeenTx {
            tx,
            height: Some(height),
            confirmations: tip_height.saturating_sub(height).saturating_add(1),
        }))
    }

    async fn broadcast(&self, tx: &Tx) -> Result<Txid, SpvError> {
        let mut last_err = None;
        for gw in &self.gateways {
            match gw.broadcast(self.coin, tx).await {
                Ok(txid) => return Ok(txid),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| SpvError::Invalid("no gateways configured".into())))
    }

    fn subscribe(&self) -> broadcast::Receiver<ChainEvent> {
        self.events.subscribe()
    }

    fn status(&self) -> BackendStatus {
        let tips = self.last_tips.read().map(|t| t.clone()).unwrap_or_default();
        let agreement = check_tip_agreement(&tips, self.single_home_gateway, DEFAULT_MAX_TIP_SKEW);
        let local_tip = self.headers.read().ok().and_then(|m| m.last_key_value().map(|(h, _)| *h)).unwrap_or(0);
        let warnings = agreement.warning.into_iter().collect();
        BackendStatus {
            peers: tips.len(),
            synced_height: local_tip,
            verified_height: agreement.agreed_height.unwrap_or(0),
            progress: if agreement.swaps_paused { 0.0 } else { 1.0 },
            strategy: ScanStrategy::BlockScan,
            warnings,
            swaps_paused: agreement.swaps_paused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::{TxIn, TxOut, params};
    use dex_spv::header::{merkle_branch, merkle_root};
    use dex_types::Network;

    struct FakeGateway {
        name: &'static str,
        tip: Option<(u32, BlockHeader)>,
        utxos: Vec<GatewayUtxo>,
        spend: Option<GatewayTxProof>,
    }

    #[async_trait]
    impl GatewayClient for FakeGateway {
        fn name(&self) -> &str {
            self.name
        }
        async fn tip(&self, _coin: CoinId) -> Result<Option<(u32, BlockHeader)>, SpvError> {
            Ok(self.tip.clone())
        }
        async fn utxos(&self, _coin: CoinId, _scripts: &[ScriptBuf]) -> Result<Vec<GatewayUtxo>, SpvError> {
            Ok(self.utxos.clone())
        }
        async fn spend_of(&self, _coin: CoinId, _outpoint: &OutPoint) -> Result<Option<GatewayTxProof>, SpvError> {
            Ok(self.spend.clone())
        }
        async fn broadcast(&self, _coin: CoinId, _tx: &Tx) -> Result<Txid, SpvError> {
            Ok(Txid([0x77; 32]))
        }
    }

    fn test_tx(tag: u8, script: ScriptBuf, value: u64) -> Tx {
        Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn {
                prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX },
                script_sig: ScriptBuf::from_bytes(vec![tag, 0x01]),
                sequence: u32::MAX,
                witness: Vec::new(),
            }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: script }],
            lock_time: 0,
        }
    }

    fn make_header(params: &ChainParams, txs: &[Tx], time: u32) -> (BlockHeader, Vec<Hash32>) {
        let ids: Vec<Hash32> = txs.iter().map(|t| t.txid(params).0).collect();
        let hdr = BlockHeader {
            version: 1,
            prev: [0; 32],
            merkle_root: merkle_root(&ids).unwrap(),
            time,
            bits: 0x207fffff,
            nonce: 0,
            accumulator: None,
        };
        (hdr, ids)
    }

    #[tokio::test]
    async fn backend_accepts_proven_utxo_and_rejects_forged_proof() {
        let p = params::params(CoinId::Ltc, Network::Regtest).unwrap();
        let script = ScriptBuf::from_bytes(vec![0x51, 0x01, 0xaa]);
        let tx = test_tx(1, script.clone(), 42_000);
        let (hdr, ids) = make_header(p, &[tx.clone()], 1_700_000_000);
        let branch = merkle_branch(&ids, 0).unwrap();

        let good_gw = Arc::new(FakeGateway {
            name: "gw1",
            tip: Some((10, hdr.clone())),
            utxos: vec![GatewayUtxo {
                vout: 0,
                coinbase: true,
                proof: GatewayTxProof { tx_raw: tx.serialize(p), height: 10, tx_index: 0, merkle_branch: branch.clone() },
            }],
            spend: Some(GatewayTxProof { tx_raw: tx.serialize(p), height: 10, tx_index: 0, merkle_branch: branch }),
        });

        let backend = GatewayChainBackend::new(CoinId::Ltc, p, vec![good_gw], true);
        backend.insert_header(10, hdr.clone());
        let utxos = backend.utxos(&[script.clone()]).await.expect("valid proof accepted");
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].value, Amount(42_000));
        assert_eq!(utxos[0].confirmations, 1);

        // Forged tx with mismatched merkle proof must fail.
        let forged = test_tx(9, script.clone(), 999_999);
        let bad_gw = Arc::new(FakeGateway {
            name: "evil",
            tip: Some((10, hdr.clone())),
            utxos: vec![GatewayUtxo {
                vout: 0,
                coinbase: true,
                proof: GatewayTxProof { tx_raw: forged.serialize(p), height: 10, tx_index: 0, merkle_branch: vec![] },
            }],
            spend: None,
        });
        let bad_backend = GatewayChainBackend::new(CoinId::Ltc, p, vec![bad_gw], true);
        bad_backend.insert_header(10, hdr);
        assert!(bad_backend.utxos(&[script]).await.is_err());
    }

    #[tokio::test]
    async fn backend_pauses_swaps_when_gateways_disagree() {
        let p = params::params(CoinId::Ltc, Network::Regtest).unwrap();
        let script = ScriptBuf::from_bytes(vec![0x51]);
        let (hdr_a, _) = make_header(p, &[test_tx(1, script.clone(), 1000)], 1_700_000_000);
        let (hdr_b, _) = make_header(p, &[test_tx(2, script, 2000)], 1_700_000_001);

        let gw1 = Arc::new(FakeGateway { name: "gw1", tip: Some((50, hdr_a.clone())), utxos: vec![], spend: None });
        let gw2 = Arc::new(FakeGateway { name: "gw2", tip: Some((50, hdr_b)), utxos: vec![], spend: None });

        let backend = GatewayChainBackend::new(CoinId::Ltc, p, vec![gw1, gw2], false);
        backend.insert_header(50, hdr_a);
        assert!(backend.tip().await.is_err());
        assert!(backend.status().swaps_paused);
    }
}
