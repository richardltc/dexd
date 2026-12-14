//! Funding transactions: coin selection and signing of plain wallet coins (P2PKH, or P2WPKH on segwit-only chains).

use crate::address::{hash160, p2pkh_script, p2wpkh_script};
use crate::error::ChainError;
use crate::htlc::SpendOptions;
use crate::params::ChainParams;
use crate::tx::{OutPoint, Tx, TxIn, TxOut};
use bitcoin::script::{Builder, PushBytesBuf};
use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use bitcoin::{Script, ScriptBuf};
use dex_types::Amount;

/// A coin the wallet can spend. Only P2PKH outputs (or P2WPKH on a segwit-only chain) are supported: the wallet receives nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletUtxo {
    pub outpoint: OutPoint,
    pub value: Amount,
    pub script_pubkey: ScriptBuf,
}

/// Finds the private key that owns a script. The wallet implements this; the keys never leave it.
pub trait KeySource {
    fn secret_key_for(&self, script_pubkey: &Script) -> Option<SecretKey>;
}

/// Bytes of a signed P2PKH input (outpoint 36 + script length 1 + scriptSig up to 107 + sequence 4).
const P2PKH_INPUT_ESTIMATE: u64 = 148;
/// Virtual bytes of a signed P2WPKH input: 41 plain bytes plus a 107-byte witness counted a quarter each.
const P2WPKH_INPUT_ESTIMATE: u64 = 68;

fn input_estimate(script: &Script) -> u64 {
    if script.is_p2wpkh() { P2WPKH_INPUT_ESTIMATE } else { P2PKH_INPUT_ESTIMATE }
}

fn out_size(script: &Script) -> u64 {
    8 + 1 + script.len() as u64
}

fn fee_for(size: u64, rate_per_kb: u64) -> u64 {
    (size * rate_per_kb).div_ceil(1000)
}

/// Build and sign a payment. Selection is largest-first and deterministic. Change below the dust limit is
/// added to the fee, so the overpayment is below the dust limit plus the cost of a change output. The fee comes from the exact signed size and
/// is never below the chain's minimum relay fee.
#[allow(clippy::too_many_arguments)]
pub fn build_payment(
    p: &ChainParams,
    utxos: &[WalletUtxo],
    outputs: &[(ScriptBuf, Amount)],
    change: &ScriptBuf,
    fee_per_kb: Amount,
    keys: &dyn KeySource,
    now: u32,
    opts: SpendOptions,
) -> Result<Tx, ChainError> {
    if outputs.is_empty() {
        return Err(ChainError::Malformed("a payment needs at least one output"));
    }
    let dust = p.dust_limit();
    let mut target = 0u64;
    for (_, value) in outputs {
        if *value < dust {
            return Err(ChainError::Dust { value: value.0, limit: dust.0 });
        }
        target = target.checked_add(value.0).ok_or(ChainError::Malformed("the amounts are too large"))?;
    }
    let rate = fee_per_kb.0.max(p.min_relay_fee_per_kb.0);
    let mut sorted: Vec<&WalletUtxo> = utxos.iter().collect();
    sorted.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.outpoint.txid.cmp(&b.outpoint.txid)).then_with(|| a.outpoint.vout.cmp(&b.outpoint.vout)));
    let total_available: u64 = sorted.iter().try_fold(0u64, |a, u| a.checked_add(u.value.0)).ok_or(ChainError::Malformed("the wallet balance is too large"))?;

    let outputs_size: u64 = outputs.iter().map(|(s, _)| out_size(s)).sum();
    let mut fee_floor = 0u64; // raised if the signed size turns out larger than estimated
    for _ in 0..8 {
        // select
        let mut chosen: Vec<&WalletUtxo> = Vec::new();
        let mut sum = 0u64;
        let mut fee_with_change = 0;
        let mut fee_no_change = 0;
        for u in &sorted {
            chosen.push(u);
            sum += u.value.0;
            let base = 10 + chosen.iter().map(|c| input_estimate(&c.script_pubkey)).sum::<u64>() + outputs_size;
            fee_no_change = fee_for(base, rate).max(fee_floor);
            fee_with_change = fee_for(base + out_size(change), rate).max(fee_floor);
            if sum >= target + fee_no_change {
                break;
            }
        }
        if sum < target + fee_no_change {
            return Err(ChainError::InsufficientFunds { have: total_available, need: target + fee_no_change });
        }
        // change or not
        let change_value = sum.saturating_sub(target + fee_with_change);
        let mut outs: Vec<TxOut> = outputs.iter().map(|(s, v)| TxOut { value: *v, script_pubkey: s.clone() }).collect();
        let paid_fee = if sum >= target + fee_with_change && change_value >= dust.0 {
            outs.push(TxOut { value: Amount(change_value), script_pubkey: change.clone() });
            fee_with_change
        } else {
            sum - target // the leftover (below the dust limit) goes to the miners
        };
        if !opts.allow_high_fee && paid_fee.saturating_mul(10) > target {
            return Err(ChainError::FeeTooHigh { fee: paid_fee, amount: target });
        }
        let mut tx = Tx {
            version: p.tx_version,
            time: p.has_ntime().then_some(now),
            inputs: chosen.iter().map(|u| TxIn { prev: u.outpoint, script_sig: ScriptBuf::new(), sequence: 0xFFFF_FFFF, witness: Vec::new() }).collect(),
            outputs: outs,
            lock_time: 0,
        };
        sign_inputs(&mut tx, &chosen, keys)?;
        let size = tx.vsize(p);
        let needed = fee_for(size, rate);
        if paid_fee >= needed {
            return Ok(tx);
        }
        fee_floor = needed; // the estimate was too low: redo with the real size
    }
    Err(ChainError::Malformed("could not settle on a fee"))
}

fn sign_inputs(tx: &mut Tx, coins: &[&WalletUtxo], keys: &dyn KeySource) -> Result<(), ChainError> {
    let secp = Secp256k1::signing_only();
    // every digest is taken before any input is changed: the legacy hash covers the other inputs' (empty) scripts,
    // and a segwit input's witness is never part of any hash
    let digests: Vec<[u8; 32]> = coins
        .iter()
        .enumerate()
        .map(|(i, u)| match u.script_pubkey.is_p2wpkh() {
            // BIP143: the script code of a key-hash input is the P2PKH script of the same hash
            true => tx.segwit_v0_sighash(i, &p2pkh_script(&u.script_pubkey.as_bytes()[2..22].try_into().expect("a P2WPKH script is 22 bytes")), u.value),
            false => tx.legacy_sighash(i, &u.script_pubkey),
        })
        .collect();
    for (i, u) in coins.iter().enumerate() {
        let sk = keys.secret_key_for(&u.script_pubkey).ok_or(ChainError::Signing)?;
        let pk = PublicKey::from_secret_key(&secp, &sk);
        let h = hash160(&pk.serialize());
        let segwit = u.script_pubkey.is_p2wpkh();
        let owns = if segwit { p2wpkh_script(&h) == u.script_pubkey } else { p2pkh_script(&h) == u.script_pubkey };
        if !owns {
            return Err(ChainError::Signing); // the key does not own this coin
        }
        let mut sig = secp.sign_ecdsa(&Message::from_digest(digests[i]), &sk).serialize_der().to_vec();
        sig.push(0x01);
        if segwit {
            tx.inputs[i].witness = vec![sig, pk.serialize().to_vec()];
        } else {
            tx.inputs[i].script_sig = Builder::new()
                .push_slice(PushBytesBuf::try_from(sig).map_err(|_| ChainError::Signing)?)
                .push_slice(pk.serialize())
                .into_script();
        }
    }
    Ok(())
}
