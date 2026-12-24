//! On-device header/Merkle proof verification and multi-gateway tip agreement.
//!
//! Preserves `dexd`'s core rule: *"never trust a message about money."*

use dex_chain::params::Hash32;
use dex_chain::{ChainParams, Tx, Txid};
use dex_spv::header::{BlockHeader, merkle_root_from_branch};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default maximum height skew allowed between independent gateways before swaps pause.
pub const DEFAULT_MAX_TIP_SKEW: u32 = 2;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProofError {
    #[error("transaction could not be parsed or has trailing bytes")]
    MalformedTx,
    #[error("merkle branch is invalid or deeper than allowed")]
    InvalidBranch,
    #[error("merkle proof does not match the local header's merkle root")]
    MerkleMismatch,
}

/// A transaction proven to be included in a locally verified block header.
#[derive(Clone, Debug)]
pub struct VerifiedTx {
    pub tx: Tx,
    pub txid: Txid,
    pub height: u32,
}

/// Verifies that `tx_raw` parses completely (no trailing bytes) and that its `txid`, position
/// `tx_index`, and `merkle_branch` hash to `header.merkle_root`.
pub fn verify_tx_proof(
    params: &ChainParams,
    header: &BlockHeader,
    height: u32,
    tx_raw: &[u8],
    tx_index: u32,
    merkle_branch: &[Hash32],
) -> Result<VerifiedTx, ProofError> {
    let (tx, used) = Tx::parse(tx_raw, params).map_err(|_| ProofError::MalformedTx)?;
    if used != tx_raw.len() {
        return Err(ProofError::MalformedTx);
    }
    let txid = tx.txid(params);
    let root = merkle_root_from_branch(&txid.0, tx_index, merkle_branch).ok_or(ProofError::InvalidBranch)?;
    if root != header.merkle_root {
        return Err(ProofError::MerkleMismatch);
    }
    Ok(VerifiedTx { tx, txid, height })
}

/// Tip reported by a single gateway.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayTip {
    pub gateway: String,
    pub height: u32,
    pub hash: Hash32,
}

/// Result of cross-checking tips across the configured gateway pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TipAgreement {
    pub swaps_paused: bool,
    pub agreed_height: Option<u32>,
    pub warning: Option<String>,
}

/// Cross-checks tips across independent gateways.
///
/// - When `single_home_gateway` is `true`, a single gateway's tip is accepted (the user opted to
///   trust their own home node).
/// - Otherwise, at least 2 gateways must report tips, their heights must be within `max_skew`,
///   and any two gateways at the **same** height must report the exact same block hash.
pub fn check_tip_agreement(
    tips: &[GatewayTip],
    single_home_gateway: bool,
    max_skew: u32,
) -> TipAgreement {
    if tips.is_empty() {
        return TipAgreement {
            swaps_paused: true,
            agreed_height: None,
            warning: Some("No gateways responded yet.".into()),
        };
    }

    if single_home_gateway {
        let best = tips.iter().map(|t| t.height).max();
        return TipAgreement { swaps_paused: false, agreed_height: best, warning: None };
    }

    if tips.len() < 2 {
        return TipAgreement {
            swaps_paused: true,
            agreed_height: Some(tips[0].height),
            warning: Some("Waiting for at least 2 independent gateways to agree on the chain tip.".into()),
        };
    }

    // Any two gateways reporting the same height with different block hashes indicate a fork/lie.
    for i in 0..tips.len() {
        for j in (i + 1)..tips.len() {
            if tips[i].height == tips[j].height && tips[i].hash != tips[j].hash {
                return TipAgreement {
                    swaps_paused: true,
                    agreed_height: None,
                    warning: Some(format!(
                        "Gateways {} and {} disagree on block hash at height {}.",
                        tips[i].gateway, tips[j].gateway, tips[i].height
                    )),
                };
            }
        }
    }

    let min_h = tips.iter().map(|t| t.height).min().unwrap_or(0);
    let max_h = tips.iter().map(|t| t.height).max().unwrap_or(0);
    if max_h.saturating_sub(min_h) > max_skew {
        return TipAgreement {
            swaps_paused: true,
            agreed_height: None,
            warning: Some(format!(
                "Gateways disagree on chain height ({min_h} vs {max_h}). Swaps paused until they agree."
            )),
        };
    }

    TipAgreement {
        swaps_paused: false,
        agreed_height: Some(min_h),
        warning: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::ScriptBuf;
    use dex_chain::{OutPoint, TxIn, TxOut, params};
    use dex_spv::header::{merkle_branch, merkle_root};
    use dex_types::{Amount, CoinId, Network};

    fn test_params() -> &'static ChainParams {
        params::params(CoinId::Ltc, Network::Regtest).unwrap()
    }

    fn dummy_tx(tag: u8, value: u64) -> Tx {
        Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn {
                prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX },
                script_sig: ScriptBuf::from_bytes(vec![tag, 0x01]),
                sequence: u32::MAX,
                witness: Vec::new(),
            }],
            outputs: vec![TxOut { value: Amount(value), script_pubkey: ScriptBuf::from_bytes(vec![0x51]) }],
            lock_time: 0,
        }
    }

    #[test]
    fn verifies_valid_proof_and_rejects_forged_tx() {
        let p = test_params();
        let tx0 = dummy_tx(1, 50_000);
        let tx1 = dummy_tx(2, 90_000);
        let ids = [tx0.txid(p).0, tx1.txid(p).0];
        let header = BlockHeader {
            version: 1,
            prev: [0; 32],
            merkle_root: merkle_root(&ids).unwrap(),
            time: 1_700_000_000,
            bits: 0x207fffff,
            nonce: 0,
            accumulator: None,
        };
        let branch = merkle_branch(&ids, 1).unwrap();
        let raw1 = tx1.serialize(p);

        // Valid proof succeeds.
        let verified = verify_tx_proof(p, &header, 100, &raw1, 1, &branch).expect("valid proof");
        assert_eq!(verified.txid, tx1.txid(p));
        assert_eq!(verified.height, 100);

        // Forged tx with same branch is rejected.
        let forged = dummy_tx(99, 999_999).serialize(p);
        assert_eq!(verify_tx_proof(p, &header, 100, &forged, 1, &branch).unwrap_err(), ProofError::MerkleMismatch);

        // Trailing garbage bytes are rejected.
        let mut trailing = raw1.clone();
        trailing.push(0x00);
        assert_eq!(verify_tx_proof(p, &header, 100, &trailing, 1, &branch).unwrap_err(), ProofError::MalformedTx);
    }

    #[test]
    fn pauses_swaps_on_gateway_disagreement() {
        let a = GatewayTip { gateway: "gw1".into(), height: 1000, hash: [1; 32] };
        let b_same = GatewayTip { gateway: "gw2".into(), height: 1001, hash: [2; 32] };
        let b_fork = GatewayTip { gateway: "gw2".into(), height: 1000, hash: [9; 32] };
        let b_far = GatewayTip { gateway: "gw2".into(), height: 1010, hash: [3; 32] };

        // Agreeing within tolerance -> swaps enabled at conservative min height.
        let ok = check_tip_agreement(&[a.clone(), b_same], false, DEFAULT_MAX_TIP_SKEW);
        assert!(!ok.swaps_paused);
        assert_eq!(ok.agreed_height, Some(1000));

        // Same height, different hash -> swaps paused.
        let fork = check_tip_agreement(&[a.clone(), b_fork], false, DEFAULT_MAX_TIP_SKEW);
        assert!(fork.swaps_paused);

        // Height skew beyond tolerance -> swaps paused.
        let skew = check_tip_agreement(&[a.clone(), b_far], false, DEFAULT_MAX_TIP_SKEW);
        assert!(skew.swaps_paused);

        // Single gateway in public mode -> paused; in home-gateway mode -> allowed.
        assert!(check_tip_agreement(&[a.clone()], false, DEFAULT_MAX_TIP_SKEW).swaps_paused);
        assert!(!check_tip_agreement(&[a], true, DEFAULT_MAX_TIP_SKEW).swaps_paused);
    }
}
