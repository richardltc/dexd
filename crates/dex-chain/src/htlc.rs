//! The hash time-locked contract of docs/spec/shared.md: wrapped in P2SH (BTC, LTC, RDD, DIVI) or in a P2WSH output (PEC).

use crate::address::{hash160, p2sh_script, p2wsh_script};
use crate::error::ChainError;
use crate::params::{ChainParams, HtlcWrapper};
use crate::tx::{OutPoint, Tx, TxIn, TxOut};
use bitcoin::hashes::{Hash, sha256};
use bitcoin::opcodes::all::*;
use bitcoin::script::{Builder, Instruction};
use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use bitcoin::{Script, ScriptBuf};
use dex_types::Amount;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HtlcParams {
    pub secret_hash: [u8; 32],
    pub recipient: PublicKey,
    pub refund: PublicKey,
    /// Unix time; a timestamp-based CLTV value (at least 500 000 000).
    pub locktime: u32,
}

/// Minimal CScriptNum encoding of a non-negative number.
fn scriptnum(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 0 {
        out.push((n & 0xff) as u8);
        n >>= 8;
    }
    if out.last().is_some_and(|b| b & 0x80 != 0) {
        out.push(0);
    }
    out
}

fn push(b: Builder, data: &[u8]) -> Builder {
    b.push_slice(bitcoin::script::PushBytesBuf::try_from(data.to_vec()).expect("pushes here are small"))
}

/// The redeem script, byte for byte as in shared.md.
pub fn redeem_script(h: &HtlcParams) -> ScriptBuf {
    let b = Builder::new().push_opcode(OP_IF).push_opcode(OP_SIZE);
    let b = push(b, &[0x20]).push_opcode(OP_EQUALVERIFY).push_opcode(OP_SHA256);
    let b = push(b, &h.secret_hash).push_opcode(OP_EQUALVERIFY);
    let b = push(b, &h.recipient.serialize()).push_opcode(OP_ELSE);
    let b = push(b, &scriptnum(h.locktime as u64)).push_opcode(OP_CLTV).push_opcode(OP_DROP);
    let b = push(b, &h.refund.serialize()).push_opcode(OP_ENDIF).push_opcode(OP_CHECKSIG);
    b.into_script()
}

/// Strict template match: fixed offsets, then the script is rebuilt and must equal the input exactly
/// (so a non-minimal locktime or any other deviation is refused).
pub fn parse_redeem_script(s: &Script) -> Option<HtlcParams> {
    let b = s.as_bytes();
    // 63 82 01 20 88 a8 20 <32> 88 21 <33> 67 <len> <locktime> b1 75 21 <33> 68 ac
    const HEAD: [u8; 7] = [0x63, 0x82, 0x01, 0x20, 0x88, 0xa8, 0x20];
    if b.len() < 7 + 32 + 2 + 33 + 2 + 3 + 33 + 2 || b[..7] != HEAD {
        return None;
    }
    let secret_hash: [u8; 32] = b[7..39].try_into().ok()?;
    if b[39..41] != [0x88, 0x21] {
        return None;
    }
    let recipient = PublicKey::from_slice(&b[41..74]).ok()?;
    if b[74] != 0x67 {
        return None;
    }
    let n = b[75] as usize;
    if !(1..=5).contains(&n) || b.len() != 76 + n + 3 + 33 + 2 {
        return None;
    }
    let lt = &b[76..76 + n];
    if lt.last().is_some_and(|x| x & 0x80 != 0) {
        return None; // negative
    }
    let mut locktime: u64 = 0;
    for (i, byte) in lt.iter().enumerate() {
        locktime |= (*byte as u64) << (8 * i);
    }
    let locktime = u32::try_from(locktime).ok()?;
    let rest = &b[76 + n..];
    if rest[..3] != [0xb1, 0x75, 0x21] {
        return None;
    }
    let refund = PublicKey::from_slice(&rest[3..36]).ok()?;
    let params = HtlcParams { secret_hash, recipient, refund, locktime };
    (redeem_script(&params).as_bytes() == b).then_some(params)
}

pub fn p2sh_script_pubkey(h: &HtlcParams) -> ScriptBuf {
    p2sh_script(&hash160(redeem_script(h).as_bytes()))
}

/// The output script that holds the contract on this chain: P2SH, or P2WSH (`OP_0 <sha256(redeem script)>`).
pub fn script_pubkey(p: &ChainParams, h: &HtlcParams) -> ScriptBuf {
    match p.htlc_wrapper {
        HtlcWrapper::P2sh => p2sh_script_pubkey(h),
        HtlcWrapper::P2wsh => p2wsh_script(&sha256::Hash::hash(redeem_script(h).as_bytes()).to_byte_array()),
    }
}

/// What a spend signs: the legacy hash for P2SH, the BIP143 hash (which also commits to the amount) for P2WSH.
fn spend_digest(p: &ChainParams, tx: &Tx, redeem: &Script, value: Amount) -> [u8; 32] {
    match p.htlc_wrapper {
        HtlcWrapper::P2sh => tx.legacy_sighash(0, redeem),
        HtlcWrapper::P2wsh => tx.segwit_v0_sighash(0, redeem, value),
    }
}

/// Safety limits for spends; the defaults refuse a fee above 10% of the amount.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpendOptions {
    pub allow_high_fee: bool,
    /// Mark the input as replaceable (BIP125: sequence 0xFFFFFFFD), so that a higher-fee version can replace this one
    /// in the mempools of nodes that only replace transactions which allow it. Still not final, so a refund's
    /// locktime keeps working. The default (off) keeps the bytes of the recorded real-node vectors.
    pub rbf: bool,
}

struct Spend<'a> {
    p: &'a ChainParams,
    utxo: (OutPoint, Amount),
    h: &'a HtlcParams,
    key: &'a SecretKey,
    to: &'a ScriptBuf,
    fee: Amount,
    now: u32,
    opts: SpendOptions,
}

impl Spend<'_> {
    /// The spend without its unlock script, and the signature for it. The signature covers the redeem script and
    /// the outputs but not the unlock script, so it is the same whatever secret is later put in.
    fn prepare(&self, claim: bool) -> Result<(Tx, Vec<u8>), ChainError> {
        let (outpoint, amount) = self.utxo;
        let secp = Secp256k1::signing_only();
        let expected = if claim { &self.h.recipient } else { &self.h.refund };
        if PublicKey::from_secret_key(&secp, self.key) != *expected {
            return Err(ChainError::Htlc("this key is not the one the contract names for this spend"));
        }
        let out = amount.checked_sub(self.fee).ok_or(ChainError::AmountBelowFee { amount: amount.0, fee: self.fee.0 })?;
        if !self.opts.allow_high_fee && self.fee.0.saturating_mul(10) > amount.0 {
            return Err(ChainError::FeeTooHigh { fee: self.fee.0, amount: amount.0 });
        }
        let dust = self.p.dust_limit();
        if out < dust {
            return Err(ChainError::Dust { value: out.0, limit: dust.0 });
        }
        let redeem = redeem_script(self.h);
        let tx = Tx {
            version: self.p.tx_version,
            time: self.p.has_ntime().then_some(self.now),
            inputs: vec![TxIn {
                prev: outpoint,
                script_sig: ScriptBuf::new(),
                sequence: if self.opts.rbf { 0xFFFF_FFFD } else if claim { 0xFFFF_FFFF } else { 0xFFFF_FFFE },
                witness: Vec::new(),
            }],
            outputs: vec![TxOut { value: out, script_pubkey: self.to.clone() }],
            lock_time: if claim { 0 } else { self.h.locktime },
        };
        let digest = spend_digest(self.p, &tx, &redeem, amount);
        let mut sig = secp.sign_ecdsa(&Message::from_digest(digest), self.key).serialize_der().to_vec(); // low-S, RFC 6979
        sig.push(0x01); // SIGHASH_ALL
        Ok((tx, sig))
    }

    fn build(&self, secret: Option<&[u8; 32]>) -> Result<Tx, ChainError> {
        if let Some(s) = secret
            && sha256::Hash::hash(s).to_byte_array() != self.h.secret_hash
        {
            return Err(ChainError::Htlc("the secret does not match the contract's hash"));
        }
        let (tx, sig) = self.prepare(secret.is_some())?;
        Ok(unlock(self.p, tx, &sig, self.h, secret))
    }
}

fn unlock(p: &ChainParams, mut tx: Tx, sig: &[u8], h: &HtlcParams, secret: Option<&[u8; 32]>) -> Tx {
    if p.htlc_wrapper == HtlcWrapper::P2wsh {
        // witness: <sig> <secret> 0x01 <script> to claim, <sig> <empty> <script> to refund. MINIMALIF is consensus on PEC,
        // so the branch selector is exactly 0x01 or empty.
        let mut w = vec![sig.to_vec()];
        match secret {
            Some(s) => {
                w.push(s.to_vec());
                w.push(vec![0x01]);
            }
            None => w.push(Vec::new()),
        }
        w.push(redeem_script(h).into_bytes());
        tx.inputs[0].witness = w;
        return tx;
    }
    let b = push(Builder::new(), sig);
    let b = match secret {
        Some(s) => push(b, s).push_opcode(OP_PUSHNUM_1),
        None => b.push_opcode(OP_PUSHBYTES_0),
    };
    tx.inputs[0].script_sig = push(b, redeem_script(h).as_bytes()).into_script();
    tx
}

/// Signs a spend ahead of time, while the key is at hand. Returns the spend without its unlock script and the
/// signature; `complete_presigned` (given the same input amount, which a segwit signature commits to) finishes it later, for a claim once the secret is known, without the key.
#[allow(clippy::too_many_arguments)]
pub fn presign_spend(p: &ChainParams, utxo: (OutPoint, Amount), h: &HtlcParams, key: &SecretKey, to: &ScriptBuf, fee: Amount, now: u32, opts: SpendOptions, claim: bool) -> Result<(Tx, Vec<u8>), ChainError> {
    Spend { p, utxo, h, key, to, fee, now, opts }.prepare(claim)
}

/// Finishes a spend signed ahead of time. Checks the signature and the secret first, so a damaged or swapped
/// saved record can never produce a transaction that the network would reject or that pays someone else.
pub fn complete_presigned(p: &ChainParams, skeleton: &Tx, value: Amount, sig: &[u8], h: &HtlcParams, secret: Option<&[u8; 32]>) -> Result<Tx, ChainError> {
    if let Some(s) = secret
        && sha256::Hash::hash(s).to_byte_array() != h.secret_hash
    {
        return Err(ChainError::Htlc("the secret does not match the contract's hash"));
    }
    check_presigned(p, skeleton, value, sig, h, secret.is_some())?;
    Ok(unlock(p, skeleton.clone(), sig, h, secret))
}

/// Is this spend, signed ahead of time by someone else, one the contract will accept (once the secret is put in, for a
/// claim)? A watcher checks this without the key and without the secret.
pub fn check_presigned(p: &ChainParams, skeleton: &Tx, value: Amount, sig: &[u8], h: &HtlcParams, claim: bool) -> Result<(), ChainError> {
    if skeleton.inputs.len() != 1 || !skeleton.inputs[0].script_sig.is_empty() || !skeleton.inputs[0].witness.is_empty() {
        return Err(ChainError::Htlc("the saved spend is not in the expected form"));
    }
    let (der, flag) = sig.split_last().map(|(f, d)| (d, *f)).ok_or(ChainError::Htlc("the saved signature is empty"))?;
    if flag != 0x01 {
        return Err(ChainError::Htlc("the saved signature has an unexpected type"));
    }
    let signature = bitcoin::secp256k1::ecdsa::Signature::from_der(der).map_err(|_| ChainError::Htlc("the saved signature is damaged"))?;
    let key = if claim { &h.recipient } else { &h.refund };
    let digest = spend_digest(p, skeleton, &redeem_script(h), value);
    Secp256k1::verification_only().verify_ecdsa(&Message::from_digest(digest), &signature, key).map_err(|_| ChainError::Htlc("the saved signature does not match the spend"))
}

/// Claim an HTLC output with the secret. `now` is the transaction time (used only by chains with `nTime`).
#[allow(clippy::too_many_arguments)]
pub fn build_claim(p: &ChainParams, utxo: (OutPoint, Amount), h: &HtlcParams, secret: &[u8; 32], key: &SecretKey, to: &ScriptBuf, fee: Amount, now: u32, opts: SpendOptions) -> Result<Tx, ChainError> {
    Spend { p, utxo, h, key, to, fee, now, opts }.build(Some(secret))
}

/// Refund an HTLC output after its locktime.
#[allow(clippy::too_many_arguments)]
pub fn build_refund(p: &ChainParams, utxo: (OutPoint, Amount), h: &HtlcParams, key: &SecretKey, to: &ScriptBuf, fee: Amount, now: u32, opts: SpendOptions) -> Result<Tx, ChainError> {
    Spend { p, utxo, h, key, to, fee, now, opts }.build(None)
}

/// Read the secret from a transaction that claims the HTLC at `htlc_outpoint`, and verify it against the hash.
pub fn extract_secret(p: &ChainParams, spend: &Tx, htlc_outpoint: &OutPoint, h: &HtlcParams) -> Option<[u8; 32]> {
    let input = spend.inputs.iter().find(|i| &i.prev == htlc_outpoint)?;
    if p.htlc_wrapper == HtlcWrapper::P2wsh {
        // witness: <sig> <secret> 0x01 <script>, and nothing in the scriptSig
        let [sig, secret, branch, script] = input.witness.as_slice() else { return None };
        if !input.script_sig.is_empty() || sig.is_empty() || branch.as_slice() != [0x01] || script.as_slice() != redeem_script(h).as_bytes() {
            return None;
        }
        let secret: [u8; 32] = secret.as_slice().try_into().ok()?;
        return (sha256::Hash::hash(&secret).to_byte_array() == h.secret_hash).then_some(secret);
    }
    // What counts is what the contract's script sees, not the form in which dexd itself writes a claim: whoever claims can
    // choose another form that the network takes just as well (the signature does not cover it), and a secret that was not
    // read would cost the other side its coins. P2SH allows only pushes here, so the stack is simply their list.
    let mut stack: Vec<Vec<u8>> = Vec::new();
    for item in input.script_sig.instructions() {
        stack.push(match item.ok()? {
            Instruction::PushBytes(b) => b.as_bytes().to_vec(),
            Instruction::Op(OP_PUSHNUM_NEG1) => vec![0x81],
            Instruction::Op(op) if (OP_PUSHNUM_1.to_u8()..=OP_PUSHNUM_16.to_u8()).contains(&op.to_u8()) => vec![op.to_u8() - OP_PUSHNUM_1.to_u8() + 1],
            Instruction::Op(_) => return None,
        });
    }
    // from the top: the script, which way it is spent, the secret, the signature; anything below is never looked at
    let [.., _sig, secret, claims, script] = stack.as_slice() else { return None };
    if script.as_slice() != redeem_script(h).as_bytes() || !is_true(claims) {
        return None;
    }
    let secret: [u8; 32] = secret.as_slice().try_into().ok()?;
    (sha256::Hash::hash(&secret).to_byte_array() == h.secret_hash).then_some(secret)
}

/// Does OP_IF take this as true? Everything but zero, however long, and "minus zero".
fn is_true(v: &[u8]) -> bool {
    match v.split_last() {
        Some((last, rest)) => rest.iter().any(|b| *b != 0) || (*last != 0 && *last != 0x80),
        None => false,
    }
}
