//! A report of a finished swap that anyone can check for themselves (docs/decisions.md, "Verified trade feed").
//!
//! The report carries no claim that has to be believed: only transactions and merkle branches. A receiver checks, with its own
//! headers, that the four transactions are in blocks of the real chains, that on each chain the claim spends a dexd-shaped contract
//! whose secret hash is the same on both chains, and then reads the amounts and the time out of the transactions and headers
//! themselves. Nothing here is signed or trusted; a report either checks out or it does not.

use dex_chain::htlc::{HtlcParams, extract_secret, parse_redeem_script, script_pubkey};
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint, Tx};
use dex_spv::header::{merkle_branch, merkle_root_from_branch};
use dex_spv::Block;
use dex_types::{CoinId, Network};
use serde::de::Visitor;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Version of the wire encoding (the envelope is `[VERSION, report]`).
pub const VERSION: u8 = 1;
/// A report is a few KB; anything near this size is not one.
pub const MAX_LEN: usize = 32 * 1024;
/// How many confirmations both claims need before a trade is shown (a reorg that deep would be news in itself).
pub const MIN_DEPTH: u32 = 6;
/// The refund times of a dexd swap are at least this far apart (`T1 >= T2 + 12 h`, docs/spec/04-swap-engine.md).
pub const MIN_LOCK_GAP: u32 = 12 * 3600;

pub(crate) mod bytes {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a byte string")
            }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
        }
        d.deserialize_bytes(V)
    }
}

/// One transaction and the proof that a block holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxProof {
    #[serde(with = "bytes")]
    pub raw: Vec<u8>,
    pub height: u32,
    /// Position of the transaction in its block.
    pub index: u32,
    /// The merkle branch, 32 bytes per level, bottom first.
    #[serde(with = "bytes")]
    pub branch: Vec<u8>,
}

/// One coin of the trade: the contract's funding transaction and the transaction that claimed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideProof {
    pub coin: CoinId,
    /// Which output of the funding transaction is the contract.
    pub vout: u32,
    pub fund: TxProof,
    pub claim: TxProof,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeReport {
    pub a: SideProof,
    pub b: SideProof,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    #[error("the report is larger than {MAX_LEN} bytes")]
    TooLarge,
    #[error("unsupported trade report version {0}")]
    Version(u8),
    #[error("malformed trade report")]
    Malformed,
}

pub fn encode(r: &TradeReport) -> Result<Vec<u8>, ReportError> {
    let mut out = Vec::new();
    ciborium::into_writer(&(VERSION, r), &mut out).map_err(|_| ReportError::Malformed)?;
    if out.len() > MAX_LEN {
        return Err(ReportError::TooLarge);
    }
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<TradeReport, ReportError> {
    if bytes.len() > MAX_LEN {
        return Err(ReportError::TooLarge);
    }
    let mut rd = bytes;
    let (v, r): (u8, ciborium::Value) = ciborium::de::from_reader_with_recursion_limit(&mut rd, 16).map_err(|_| ReportError::Malformed)?;
    if !rd.is_empty() {
        return Err(ReportError::Malformed);
    }
    if v != VERSION {
        return Err(ReportError::Version(v));
    }
    r.deserialized().map_err(|_| ReportError::Malformed)
}

/// What the receiver's light client knows about a block: the facts a merkle proof is checked against.
pub trait HeaderView {
    /// Height of the verified best-chain tip.
    fn tip_height(&self) -> u32;
    /// `(merkle root, block time)` of the best-chain block at `height`, or `None` if this client does not hold it.
    fn header(&self, height: u32) -> Option<(Hash32, u32)>;
}

/// A trade that checked out. Every field was read from the chains, none was taken from the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedTrade {
    pub coin_a: CoinId,
    pub coin_b: CoinId,
    pub amount_a: u64,
    pub amount_b: u64,
    /// The block time of the later claim (Unix seconds).
    pub time: u32,
    /// Identifies the trade: the same on both chains, so the same trade is never listed twice.
    pub secret_hash: [u8; 32],
}

/// Why a report was refused. `Unknown` means "cannot tell yet" (a header this client has not synced); the rest is a verdict.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("cannot check yet: {0}")]
    Unknown(&'static str),
    #[error("not a valid trade: {0}")]
    Invalid(&'static str),
}

fn invalid<T>(why: &'static str) -> Result<T, Refusal> {
    Err(Refusal::Invalid(why))
}

fn chain_params(coin: CoinId, network: Network) -> Result<&'static ChainParams, Refusal> {
    dex_chain::params(coin, network).ok_or(Refusal::Invalid("a coin this network does not use"))
}

/// Parses a transaction and checks that a block holds it. Returns it with the block's time.
fn open(proof: &TxProof, p: &ChainParams, headers: &dyn HeaderView) -> Result<(Tx, [u8; 32], u32), Refusal> {
    if proof.raw.len() > 16 * 1024 || proof.branch.len() % 32 != 0 {
        return invalid("a transaction or proof has an impossible size");
    }
    let tx = Tx::deserialize(&proof.raw, p).map_err(|_| Refusal::Invalid("a transaction cannot be read"))?;
    // the saved bytes must be the transaction itself, not something that merely parses to it
    if tx.serialize(p) != proof.raw {
        return invalid("a transaction is not in its canonical form");
    }
    // a 64-byte "transaction" can be passed off as two joined hashes of the tree; no real contract transaction is that small
    if tx.base_size(p) <= 64 {
        return invalid("a transaction is too small to be real");
    }
    let txid = tx.txid(p).0;
    let branch: Vec<Hash32> = proof.branch.chunks(32).map(|c| <[u8; 32]>::try_from(c).expect("chunks of 32")).collect();
    let Some(root) = merkle_root_from_branch(&txid, proof.index, &branch) else { return invalid("a merkle proof is malformed") };
    if proof.height > headers.tip_height() {
        return Err(Refusal::Unknown("a block is above what this client has synced"));
    }
    let Some((expected, time)) = headers.header(proof.height) else { return Err(Refusal::Unknown("this client does not hold a block's header")) };
    if root != expected {
        return invalid("a transaction is not in the block it names");
    }
    if headers.tip_height() - proof.height + 1 < MIN_DEPTH {
        return Err(Refusal::Unknown("a claim is not deep enough yet"));
    }
    Ok((tx, txid, time))
}

struct Side {
    htlc: HtlcParams,
    amount: u64,
    time: u32,
}

fn check_side(s: &SideProof, network: Network, headers: &dyn HeaderView) -> Result<Side, Refusal> {
    let p = chain_params(s.coin, network)?;
    let (fund, fund_id, fund_time) = open(&s.fund, p, headers)?;
    let (claim, _, claim_time) = open(&s.claim, p, headers)?;
    let Some(out) = fund.outputs.get(s.vout as usize) else { return invalid("the contract output does not exist") };
    let op = OutPoint { txid: dex_chain::Txid(fund_id), vout: s.vout };
    let Some(input) = claim.inputs.iter().find(|i| i.prev == op) else { return invalid("the claim does not spend the contract") };
    // the contract script is shown by the claim itself: the last item of the unlock script (P2SH) or of the witness (P2WSH)
    let redeem = match input.witness.last() {
        Some(w) if input.script_sig.is_empty() => w.clone(),
        _ => match input.script_sig.instructions().filter_map(|i| i.ok()).last() {
            Some(bitcoin::script::Instruction::PushBytes(b)) => b.as_bytes().to_vec(),
            _ => return invalid("the claim shows no contract script"),
        },
    };
    let Some(htlc) = parse_redeem_script(bitcoin::Script::from_bytes(&redeem)) else { return invalid("the contract is not one dexd makes") };
    if script_pubkey(p, &htlc) != out.script_pubkey {
        return invalid("the output does not hold this contract");
    }
    // the claim path must really be used: the secret that opens the contract is in the claim
    if extract_secret(p, &claim, &op, &htlc).is_none() {
        return invalid("the claim does not reveal the contract's secret");
    }
    if claim_time < fund_time {
        return invalid("the claim is in an earlier block than the funding");
    }
    if out.value.0 == 0 {
        return invalid("the contract holds nothing");
    }
    Ok(Side { htlc, amount: out.value.0, time: claim_time })
}

/// Checks a report against this client's own headers.
pub fn verify(r: &TradeReport, network: Network, headers_a: &dyn HeaderView, headers_b: &dyn HeaderView) -> Result<VerifiedTrade, Refusal> {
    if r.a.coin == r.b.coin {
        return invalid("both sides are the same coin");
    }
    let a = check_side(&r.a, network, headers_a)?;
    let b = check_side(&r.b, network, headers_b)?;
    if a.htlc.secret_hash != b.htlc.secret_hash {
        return invalid("the two contracts do not share a secret");
    }
    // a dexd swap: the maker's coin (A) is locked longer than the taker's (B), by at least 12 hours
    if (a.htlc.locktime as u64) < b.htlc.locktime as u64 + MIN_LOCK_GAP as u64 {
        return invalid("the refund times are not those of a dexd swap");
    }
    // no key serves two roles in one contract
    if a.htlc.recipient == a.htlc.refund || b.htlc.recipient == b.htlc.refund {
        return invalid("a contract pays and refunds the same key");
    }
    Ok(VerifiedTrade { coin_a: r.a.coin, coin_b: r.b.coin, amount_a: a.amount, amount_b: b.amount, time: a.time.max(b.time), secret_hash: a.htlc.secret_hash })
}

/// Builds the proof of one transaction from the block that holds it (the announcer's side). `None` if the block does not hold it.
pub fn proof_from_block(block: &Block, height: u32, txid: &Hash32, p: &ChainParams) -> Option<TxProof> {
    let ids: Vec<Hash32> = block.txs.iter().map(|t| t.txid(p).0).collect();
    let index = ids.iter().position(|i| i == txid)?;
    let branch = merkle_branch(&ids, index)?;
    Some(TxProof { raw: block.txs[index].serialize(p), height, index: index as u32, branch: branch.concat() })
}
