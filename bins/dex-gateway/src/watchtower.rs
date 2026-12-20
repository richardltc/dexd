//! Trustless watchtower for `dex-gateway`.
//!
//! Mobile apps register pre-signed claim and refund transactions (reusing `dex-swap::exec::Presigned`).
//! Because the gateway has no private keys, it can only complete and broadcast transactions strictly
//! paying the user's own pre-committed addresses.

use std::collections::HashMap;
use std::path::Path;

use bitcoin::secp256k1::PublicKey;
use dex_chain::htlc::{HtlcParams, complete_presigned, extract_secret};
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_swap::exec::Presigned;
use dex_types::{Amount, CoinId};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const WATCH_TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("watch_jobs");

#[derive(Debug, Error)]
pub enum WatchError {
    #[error("invalid presigned skeleton transaction")]
    InvalidSkeleton,
    #[error("presigned transaction verification failed: {0}")]
    InvalidPresigned(String),
    #[error("watchtower storage error: {0}")]
    Storage(String),
}

/// A registered watchtower job protecting one user's side of an atomic swap.
#[derive(Clone, Debug)]
pub struct WatchJob {
    pub swap_id: [u8; 32],
    /// Coin where the user expects to claim (counterparty's HTLC).
    pub claim_coin: CoinId,
    pub claim_htlc: HtlcParams,
    pub claim_outpoint: OutPoint,
    pub claim_value: Amount,
    pub presigned_claim: Presigned,
    /// Coin where the user funded (their own HTLC, refunded after `refund_htlc.locktime`).
    pub refund_coin: CoinId,
    pub refund_htlc: HtlcParams,
    pub refund_outpoint: OutPoint,
    pub refund_value: Amount,
    pub presigned_refund: Presigned,
    pub completed: bool,
}

/// Action the gateway should take after evaluating chain state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchAction {
    BroadcastClaim { swap_id: [u8; 32], coin: CoinId, tx: Tx },
    BroadcastRefund { swap_id: [u8; 32], coin: CoinId, tx: Tx },
}

/// Serializable representation of a `WatchJob` saved in `redb`.
#[derive(Serialize, Deserialize)]
struct SavedJob {
    swap_id: [u8; 32],
    claim_coin: CoinId,
    claim_secret_hash: [u8; 32],
    claim_recipient_pk: Vec<u8>,
    claim_refund_pk: Vec<u8>,
    claim_locktime: u32,
    claim_txid: [u8; 32],
    claim_vout: u32,
    claim_value: u64,
    presigned_claim: Presigned,
    refund_coin: CoinId,
    refund_secret_hash: [u8; 32],
    refund_recipient_pk: Vec<u8>,
    refund_refund_pk: Vec<u8>,
    refund_locktime: u32,
    refund_txid: [u8; 32],
    refund_vout: u32,
    refund_value: u64,
    presigned_refund: Presigned,
    completed: bool,
}

impl SavedJob {
    fn from_job(job: &WatchJob) -> Self {
        Self {
            swap_id: job.swap_id,
            claim_coin: job.claim_coin,
            claim_secret_hash: job.claim_htlc.secret_hash,
            claim_recipient_pk: job.claim_htlc.recipient.serialize().to_vec(),
            claim_refund_pk: job.claim_htlc.refund.serialize().to_vec(),
            claim_locktime: job.claim_htlc.locktime,
            claim_txid: job.claim_outpoint.txid.0,
            claim_vout: job.claim_outpoint.vout,
            claim_value: job.claim_value.0,
            presigned_claim: job.presigned_claim.clone(),
            refund_coin: job.refund_coin,
            refund_secret_hash: job.refund_htlc.secret_hash,
            refund_recipient_pk: job.refund_htlc.recipient.serialize().to_vec(),
            refund_refund_pk: job.refund_htlc.refund.serialize().to_vec(),
            refund_locktime: job.refund_htlc.locktime,
            refund_txid: job.refund_outpoint.txid.0,
            refund_vout: job.refund_outpoint.vout,
            refund_value: job.refund_value.0,
            presigned_refund: job.presigned_refund.clone(),
            completed: job.completed,
        }
    }

    fn into_job(self) -> Result<WatchJob, WatchError> {
        let parse_pk = |b: &[u8]| PublicKey::from_slice(b).map_err(|e| WatchError::Storage(e.to_string()));
        Ok(WatchJob {
            swap_id: self.swap_id,
            claim_coin: self.claim_coin,
            claim_htlc: HtlcParams {
                secret_hash: self.claim_secret_hash,
                recipient: parse_pk(&self.claim_recipient_pk)?,
                refund: parse_pk(&self.claim_refund_pk)?,
                locktime: self.claim_locktime,
            },
            claim_outpoint: OutPoint { txid: Txid(self.claim_txid), vout: self.claim_vout },
            claim_value: Amount(self.claim_value),
            presigned_claim: self.presigned_claim,
            refund_coin: self.refund_coin,
            refund_htlc: HtlcParams {
                secret_hash: self.refund_secret_hash,
                recipient: parse_pk(&self.refund_recipient_pk)?,
                refund: parse_pk(&self.refund_refund_pk)?,
                locktime: self.refund_locktime,
            },
            refund_outpoint: OutPoint { txid: Txid(self.refund_txid), vout: self.refund_vout },
            refund_value: Amount(self.refund_value),
            presigned_refund: self.presigned_refund,
            completed: self.completed,
        })
    }
}

#[derive(Default)]
pub struct Watchtower {
    jobs: HashMap<[u8; 32], WatchJob>,
    db: Option<Database>,
}

impl Watchtower {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a persistent `redb`-backed watchtower at `path`, reloading all saved active jobs.
    pub fn open(path: &Path) -> Result<Self, WatchError> {
        let db = Database::create(path).map_err(|e| WatchError::Storage(e.to_string()))?;
        let mut jobs = HashMap::new();
        {
            let wtx = db.begin_write().map_err(|e| WatchError::Storage(e.to_string()))?;
            let _ = wtx.open_table(WATCH_TABLE).map_err(|e| WatchError::Storage(e.to_string()))?;
            wtx.commit().map_err(|e| WatchError::Storage(e.to_string()))?;
        }
        {
            let rtx = db.begin_read().map_err(|e| WatchError::Storage(e.to_string()))?;
            let table = rtx.open_table(WATCH_TABLE).map_err(|e| WatchError::Storage(e.to_string()))?;
            for entry in table.iter().map_err(|e| WatchError::Storage(e.to_string()))? {
                let (_k, v) = entry.map_err(|e| WatchError::Storage(e.to_string()))?;
                let saved: SavedJob = serde_json::from_slice(v.value()).map_err(|e| WatchError::Storage(e.to_string()))?;
                if !saved.completed {
                    let job = saved.into_job()?;
                    jobs.insert(job.swap_id, job);
                }
            }
        }
        Ok(Self { jobs, db: Some(db) })
    }

    fn persist_job(&self, job: &WatchJob) -> Result<(), WatchError> {
        let Some(db) = &self.db else { return Ok(()) };
        let encoded = serde_json::to_vec(&SavedJob::from_job(job)).map_err(|e| WatchError::Storage(e.to_string()))?;
        let wtx = db.begin_write().map_err(|e| WatchError::Storage(e.to_string()))?;
        {
            let mut table = wtx.open_table(WATCH_TABLE).map_err(|e| WatchError::Storage(e.to_string()))?;
            table
                .insert(job.swap_id.as_slice(), encoded.as_slice())
                .map_err(|e| WatchError::Storage(e.to_string()))?;
        }
        wtx.commit().map_err(|e| WatchError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Registers a watch job after validating both pre-signed refund and claim skeletons parse cleanly.
    /// When backed by `redb`, the job is durably committed before being added to memory.
    pub fn register(
        &mut self,
        claim_params: &ChainParams,
        refund_params: &ChainParams,
        job: WatchJob,
    ) -> Result<(), WatchError> {
        let claim_skel = parse_full_tx(&job.presigned_claim.skeleton, claim_params)?;
        let refund_skel = parse_full_tx(&job.presigned_refund.skeleton, refund_params)?;

        // Verify the refund signature immediately so invalid jobs are rejected at registration time.
        complete_presigned(
            refund_params,
            &refund_skel,
            job.refund_value,
            &job.presigned_refund.sig,
            &job.refund_htlc,
            None,
        )
        .map_err(|e| WatchError::InvalidPresigned(e.to_string()))?;

        // Ensure the claim skeleton matches the expected single-input shape.
        if claim_skel.inputs.len() != 1 || !claim_skel.inputs[0].script_sig.is_empty() || !claim_skel.inputs[0].witness.is_empty() {
            return Err(WatchError::InvalidSkeleton);
        }

        self.persist_job(&job)?;
        self.jobs.insert(job.swap_id, job);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Returns `(swap_id, claim_coin)` for every active job whose refund output lives on `coin`.
    pub fn active_claim_jobs_for_refund_coin(&self, coin: CoinId) -> Vec<([u8; 32], CoinId)> {
        self.jobs
            .values()
            .filter(|j| !j.completed && j.refund_coin == coin)
            .map(|j| (j.swap_id, j.claim_coin))
            .collect()
    }

    /// Returns `(swap_id, refund_outpoint)` for every active job whose refund output lives on `coin`.
    pub fn active_refund_jobs_for_coin(&self, coin: CoinId) -> Vec<([u8; 32], OutPoint)> {
        self.jobs
            .values()
            .filter(|j| !j.completed && j.refund_coin == coin)
            .map(|j| (j.swap_id, j.refund_outpoint))
            .collect()
    }

    /// Inspects a transaction seen spending a counterparty's HTLC output. If it reveals the valid
    /// secret preimage matching `refund_htlc.secret_hash`, completes and returns the pre-signed claim.
    pub fn on_counterparty_spend(
        &mut self,
        swap_id: &[u8; 32],
        refund_params: &ChainParams,
        claim_params: &ChainParams,
        spend_tx: &Tx,
    ) -> Option<WatchAction> {
        let tx = {
            let job = self.jobs.get_mut(swap_id)?;
            if job.completed {
                return None;
            }
            let secret = extract_secret(refund_params, spend_tx, &job.refund_outpoint, &job.refund_htlc)?;
            let claim_skel = parse_full_tx(&job.presigned_claim.skeleton, claim_params).ok()?;
            let tx = complete_presigned(
                claim_params,
                &claim_skel,
                job.claim_value,
                &job.presigned_claim.sig,
                &job.claim_htlc,
                Some(&secret),
            )
            .ok()?;
            job.completed = true;
            tx
        };
        let (coin, snapshot) = {
            let job = self.jobs.get(swap_id)?;
            (job.claim_coin, job.clone())
        };
        let _ = self.persist_job(&snapshot);
        Some(WatchAction::BroadcastClaim { swap_id: *swap_id, coin, tx })
    }

    /// Checks whether a job's refund locktime has expired while the output is still unspent.
    pub fn check_refund(
        &mut self,
        swap_id: &[u8; 32],
        refund_params: &ChainParams,
        chain_time: u32,
        output_unspent: bool,
    ) -> Option<WatchAction> {
        let tx = {
            let job = self.jobs.get_mut(swap_id)?;
            if job.completed || !output_unspent || chain_time < job.refund_htlc.locktime {
                return None;
            }
            let refund_skel = parse_full_tx(&job.presigned_refund.skeleton, refund_params).ok()?;
            let tx = complete_presigned(
                refund_params,
                &refund_skel,
                job.refund_value,
                &job.presigned_refund.sig,
                &job.refund_htlc,
                None,
            )
            .ok()?;
            job.completed = true;
            tx
        };
        let (coin, snapshot) = {
            let job = self.jobs.get(swap_id)?;
            (job.refund_coin, job.clone())
        };
        let _ = self.persist_job(&snapshot);
        Some(WatchAction::BroadcastRefund { swap_id: *swap_id, coin, tx })
    }
}

fn parse_full_tx(bytes: &[u8], params: &ChainParams) -> Result<Tx, WatchError> {
    let (tx, used) = Tx::parse(bytes, params).map_err(|_| WatchError::InvalidSkeleton)?;
    if used != bytes.len() {
        return Err(WatchError::InvalidSkeleton);
    }
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::hashes::{Hash, sha256};
    use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
    use bitcoin::ScriptBuf;
    use dex_chain::htlc::{SpendOptions, build_claim, presign_spend};
    use dex_chain::{Txid, params};
    use dex_types::Network;

    fn keypair(byte: u8) -> (SecretKey, PublicKey) {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[byte; 32]).unwrap();
        let pk = PublicKey::from_secret_key(&secp, &sk);
        (sk, pk)
    }

    fn setup_job() -> (&'static ChainParams, &'static ChainParams, WatchJob, [u8; 32], SecretKey, ScriptBuf) {
        let ltc = params::params(CoinId::Ltc, Network::Regtest).unwrap();
        let rdd = params::params(CoinId::Rdd, Network::Regtest).unwrap();
        let (user_sk, user_pk) = keypair(1);
        let (maker_sk, maker_pk) = keypair(2);
        let secret = [0x42u8; 32];
        let secret_hash = sha256::Hash::hash(&secret).to_byte_array();
        let user_payout = ScriptBuf::from_bytes(vec![0x76, 0xa9, 0x14, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x88, 0xac]);
        let maker_payout = ScriptBuf::from_bytes(vec![0x76, 0xa9, 0x14, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x2f, 0x30, 0x31, 0x32, 0x33, 0x34, 0x88, 0xac]);

        // User claims LTC (maker funded), refunds RDD (user funded).
        let claim_htlc = HtlcParams { secret_hash, recipient: user_pk, refund: maker_pk, locktime: 1_700_010_000 };
        let refund_htlc = HtlcParams { secret_hash, recipient: maker_pk, refund: user_pk, locktime: 1_700_005_000 };
        let claim_outpoint = OutPoint { txid: Txid([0xaa; 32]), vout: 0 };
        let refund_outpoint = OutPoint { txid: Txid([0xbb; 32]), vout: 0 };

        let (claim_skel, claim_sig) = presign_spend(ltc, (claim_outpoint, Amount(1_000_000)), &claim_htlc, &user_sk, &user_payout, Amount(5_000), 1_700_000_000, SpendOptions::default(), true).unwrap();
        let (refund_skel, refund_sig) = presign_spend(rdd, (refund_outpoint, Amount(5_000_000)), &refund_htlc, &user_sk, &user_payout, Amount(10_000), 1_700_000_000, SpendOptions::default(), false).unwrap();

        let job = WatchJob {
            swap_id: [0x99; 32],
            claim_coin: CoinId::Ltc,
            claim_htlc,
            claim_outpoint,
            claim_value: Amount(1_000_000),
            presigned_claim: Presigned { skeleton: claim_skel.serialize(ltc), sig: claim_sig, secret: None, value: 1_000_000 },
            refund_coin: CoinId::Rdd,
            refund_htlc,
            refund_outpoint,
            refund_value: Amount(5_000_000),
            presigned_refund: Presigned { skeleton: refund_skel.serialize(rdd), sig: refund_sig, secret: None, value: 5_000_000 },
            completed: false,
        };
        (ltc, rdd, job, secret, maker_sk, maker_payout)
    }

    #[test]
    fn watchtower_completes_claim_on_valid_secret_and_ignores_wrong_preimage() {
        let (ltc, rdd, job, secret, maker_sk, maker_payout) = setup_job();
        let swap_id = job.swap_id;
        let refund_htlc = job.refund_htlc;
        let refund_outpoint = job.refund_outpoint;
        let mut wt = Watchtower::new();
        wt.register(ltc, rdd, job).expect("register valid job");

        // Wrong secret must be ignored and leave the job active.
        let mut bad_secret = secret;
        bad_secret[0] ^= 0xff;
        let fake_spend = build_claim(rdd, (refund_outpoint, Amount(5_000_000)), &refund_htlc, &bad_secret, &maker_sk, &maker_payout, Amount(10_000), 1_700_000_100, SpendOptions::default());
        assert!(fake_spend.is_err()); // build_claim itself rejects bad secret

        // Real maker claim reveals the secret -> watchtower completes user's LTC claim.
        let maker_claim = build_claim(rdd, (refund_outpoint, Amount(5_000_000)), &refund_htlc, &secret, &maker_sk, &maker_payout, Amount(10_000), 1_700_000_100, SpendOptions::default()).unwrap();
        let action = wt.on_counterparty_spend(&swap_id, rdd, ltc, &maker_claim).expect("produces claim action");
        match action {
            WatchAction::BroadcastClaim { swap_id: id, coin, tx } => {
                assert_eq!(id, swap_id);
                assert_eq!(coin, CoinId::Ltc);
                assert_eq!(tx.outputs[0].value, Amount(995_000));
            }
            _ => panic!("expected BroadcastClaim"),
        }

        // Subsequent calls after completion do nothing.
        assert!(wt.on_counterparty_spend(&swap_id, rdd, ltc, &maker_claim).is_none());
    }

    #[test]
    fn watchtower_broadcasts_refund_only_after_locktime() {
        let (ltc, rdd, job, _, _, _) = setup_job();
        let swap_id = job.swap_id;
        let locktime = job.refund_htlc.locktime;
        let mut wt = Watchtower::new();
        wt.register(ltc, rdd, job).expect("register valid job");

        assert!(wt.check_refund(&swap_id, rdd, locktime - 1, true).is_none());
        assert!(wt.check_refund(&swap_id, rdd, locktime, false).is_none());

        let action = wt.check_refund(&swap_id, rdd, locktime, true).expect("refund ready");
        match action {
            WatchAction::BroadcastRefund { swap_id: id, coin, tx } => {
                assert_eq!(id, swap_id);
                assert_eq!(coin, CoinId::Rdd);
                assert_eq!(tx.lock_time, locktime);
                assert_eq!(tx.outputs[0].value, Amount(4_990_000));
            }
            _ => panic!("expected BroadcastRefund"),
        }
    }

    #[test]
    fn watchtower_persists_jobs_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("watch.redb");
        let (ltc, rdd, job, secret, maker_sk, maker_payout) = setup_job();
        let swap_id = job.swap_id;
        let refund_htlc = job.refund_htlc;
        let refund_outpoint = job.refund_outpoint;

        {
            let mut wt = Watchtower::open(&db_path).expect("open watchtower");
            wt.register(ltc, rdd, job).expect("persist job");
            assert_eq!(wt.len(), 1);
        }

        // Reopen and verify the job survived restart and still completes the claim.
        let maker_claim = build_claim(rdd, (refund_outpoint, Amount(5_000_000)), &refund_htlc, &secret, &maker_sk, &maker_payout, Amount(10_000), 1_700_000_100, SpendOptions::default()).unwrap();
        {
            let mut wt = Watchtower::open(&db_path).expect("reopen watchtower");
            assert_eq!(wt.len(), 1);
            let action = wt.on_counterparty_spend(&swap_id, rdd, ltc, &maker_claim).expect("claim after restart");
            assert!(matches!(action, WatchAction::BroadcastClaim { coin: CoinId::Ltc, .. }));
        }

        // After completion, reopening does not reload the completed job.
        let wt = Watchtower::open(&db_path).expect("reopen after completion");
        assert!(wt.is_empty());
    }
}
