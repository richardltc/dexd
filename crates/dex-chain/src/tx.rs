//! Transactions. Our own model, because `bitcoin::Transaction` cannot hold RDD's `nTime`.

use crate::error::ChainError;
use crate::params::{ChainParams, TxFormat};
use bitcoin::consensus::encode::VarInt;
use bitcoin::hashes::{Hash, sha256d};
use bitcoin::{Script, ScriptBuf};
use dex_types::Amount;
use std::fmt;

/// A transaction id in internal byte order; displayed reversed, as everywhere else.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Txid(pub [u8; 32]);

impl fmt::Display for Txid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0.iter().rev() {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Txid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Txid({self})")
    }
}

impl std::str::FromStr for Txid {
    type Err = ChainError;
    fn from_str(s: &str) -> Result<Self, ChainError> {
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ChainError::Malformed("a transaction id is 64 hex digits"));
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[31 - i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| ChainError::Malformed("bad hex"))?;
        }
        Ok(Txid(out))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutPoint {
    pub txid: Txid,
    pub vout: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxIn {
    pub prev: OutPoint,
    pub script_sig: ScriptBuf,
    pub sequence: u32,
    /// Witness stack; only on chains with segwit.
    pub witness: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxOut {
    pub value: Amount,
    pub script_pubkey: ScriptBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tx {
    pub version: i32,
    /// RDD's `nTime` (present when the chain has it and `version > 1`). Not covered by signatures.
    pub time: Option<u32>,
    pub inputs: Vec<TxIn>,
    pub outputs: Vec<TxOut>,
    pub lock_time: u32,
}

pub const SIGHASH_ALL: u32 = 1;

fn put_varint(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&bitcoin::consensus::serialize(&VarInt(n as u64)));
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len());
    out.extend_from_slice(b);
}

/// Whether a transaction of this version has an `nTime` on this chain.
fn has_time(p: &ChainParams, version: i32) -> bool {
    p.tx_format == TxFormat::BitcoinWithTime && version > 1
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ChainError> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or(ChainError::Malformed("data ends early"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, ChainError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, ChainError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn u8(&mut self) -> Result<u8, ChainError> {
        Ok(self.take(1)?[0])
    }
    /// A canonical varint, bounded by the bytes that remain (so a lying length cannot allocate).
    fn varint(&mut self) -> Result<usize, ChainError> {
        let first = self.u8()?;
        let v = match first {
            0xfd => {
                let v = u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as u64;
                if v < 0xfd {
                    return Err(ChainError::Malformed("non-canonical length"));
                }
                v
            }
            0xfe => {
                let v = self.u32()? as u64;
                if v <= 0xffff {
                    return Err(ChainError::Malformed("non-canonical length"));
                }
                v
            }
            0xff => {
                let v = self.u64()?;
                if v <= 0xffff_ffff {
                    return Err(ChainError::Malformed("non-canonical length"));
                }
                v
            }
            n => n as u64,
        };
        usize::try_from(v).ok().filter(|&n| n <= self.b.len() - self.pos).ok_or(ChainError::Malformed("a length is larger than the data"))
    }
}

impl Tx {
    /// Serialize for this chain. `time` must be `Some` when the chain has `nTime` and `version > 1`
    /// (the builders in this crate guarantee it, and `deserialize` always sets it).
    pub fn serialize(&self, p: &ChainParams) -> Vec<u8> {
        self.encode(p, true)
    }

    fn encode(&self, p: &ChainParams, with_witness: bool) -> Vec<u8> {
        let segwit = with_witness && self.inputs.iter().any(|i| !i.witness.is_empty());
        let mut o = Vec::with_capacity(256);
        o.extend_from_slice(&self.version.to_le_bytes());
        if segwit {
            o.extend_from_slice(&[0x00, 0x01]);
        }
        put_varint(&mut o, self.inputs.len());
        for i in &self.inputs {
            o.extend_from_slice(&i.prev.txid.0);
            o.extend_from_slice(&i.prev.vout.to_le_bytes());
            put_bytes(&mut o, i.script_sig.as_bytes());
            o.extend_from_slice(&i.sequence.to_le_bytes());
        }
        put_varint(&mut o, self.outputs.len());
        for out in &self.outputs {
            o.extend_from_slice(&out.value.0.to_le_bytes());
            put_bytes(&mut o, out.script_pubkey.as_bytes());
        }
        if segwit {
            for i in &self.inputs {
                put_varint(&mut o, i.witness.len());
                for w in &i.witness {
                    put_bytes(&mut o, w);
                }
            }
        }
        o.extend_from_slice(&self.lock_time.to_le_bytes());
        if has_time(p, self.version) {
            debug_assert!(self.time.is_some(), "this chain needs nTime");
            o.extend_from_slice(&self.time.unwrap_or(0).to_le_bytes());
        }
        o
    }

    /// Strict parse: rejects trailing bytes, non-canonical lengths and unknown segwit flags.
    pub fn deserialize(bytes: &[u8], p: &ChainParams) -> Result<Tx, ChainError> {
        let (tx, used) = Tx::parse(bytes, p)?;
        if used != bytes.len() {
            return Err(ChainError::TrailingBytes(bytes.len() - used));
        }
        Ok(tx)
    }

    /// Parse one transaction from the start of `bytes` and say how many bytes it used (for transactions inside a block).
    pub fn parse(bytes: &[u8], p: &ChainParams) -> Result<(Tx, usize), ChainError> {
        let mut r = Reader { b: bytes, pos: 0 };
        let version = r.u32()? as i32;
        let mut witness = false;
        if r.b.get(r.pos) == Some(&0x00) {
            // marker: segwit (flag 1) or Litecoin MWEB (flag with bit 8)
            let flag = *r.b.get(r.pos + 1).ok_or(ChainError::Malformed("data ends early"))?;
            if p.tx_format != TxFormat::BitcoinSegwit {
                return Err(if flag == 0 { ChainError::Malformed("a transaction with no inputs") } else { ChainError::UnexpectedWitness });
            }
            if flag & 0x08 != 0 {
                return Err(ChainError::Mweb);
            }
            if flag != 0x01 {
                return Err(ChainError::Malformed("unknown segwit flag"));
            }
            r.pos += 2;
            witness = true;
        }
        let n_in = r.varint()?;
        let mut inputs = Vec::with_capacity(n_in.min(1024));
        for _ in 0..n_in {
            let mut txid = [0u8; 32];
            txid.copy_from_slice(r.take(32)?);
            let vout = r.u32()?;
            let len = r.varint()?;
            let script_sig = ScriptBuf::from_bytes(r.take(len)?.to_vec());
            let sequence = r.u32()?;
            inputs.push(TxIn { prev: OutPoint { txid: Txid(txid), vout }, script_sig, sequence, witness: Vec::new() });
        }
        let n_out = r.varint()?;
        let mut outputs = Vec::with_capacity(n_out.min(1024));
        for _ in 0..n_out {
            let value = Amount(r.u64()?);
            let len = r.varint()?;
            outputs.push(TxOut { value, script_pubkey: ScriptBuf::from_bytes(r.take(len)?.to_vec()) });
        }
        if witness {
            for i in inputs.iter_mut() {
                let n = r.varint()?;
                for _ in 0..n {
                    let len = r.varint()?;
                    i.witness.push(r.take(len)?.to_vec());
                }
            }
            if inputs.iter().all(|i| i.witness.is_empty()) {
                return Err(ChainError::Malformed("a segwit transaction with no witness data"));
            }
        }
        let lock_time = r.u32()?;
        let time = if has_time(p, version) { Some(r.u32()?) } else { None };
        Ok((Tx { version, time, inputs, outputs, lock_time }, r.pos))
    }

    /// The id: double SHA-256 of the serialization without witness data (it does include RDD's `nTime`).
    pub fn txid(&self, p: &ChainParams) -> Txid {
        Txid(sha256d::Hash::hash(&self.encode(p, false)).to_byte_array())
    }

    /// Size in bytes of the serialization the transaction id is made from (no witness data).
    pub fn base_size(&self, p: &ChainParams) -> usize {
        self.encode(p, false).len()
    }

    /// Size in bytes without witness data and with it, and the virtual size fees are charged on
    /// (a quarter of the weight, where witness bytes count once and the rest four times, rounded up).
    pub fn vsize(&self, p: &ChainParams) -> u64 {
        let base = self.encode(p, false).len() as u64;
        let total = self.encode(p, true).len() as u64;
        (base * 3 + total).div_ceil(4)
    }

    /// Segwit version 0 signature hash (BIP143) for `SIGHASH_ALL`. `script_code` is the witness script for a P2WSH
    /// input, or the P2PKH-style script of the key hash for a P2WPKH input; `value` is the amount the input spends.
    pub fn segwit_v0_sighash(&self, input: usize, script_code: &Script, value: Amount) -> [u8; 32] {
        assert!(input < self.inputs.len(), "sighash for an input that does not exist");
        let dsha = |b: &[u8]| sha256d::Hash::hash(b).to_byte_array();
        let mut prevouts = Vec::with_capacity(36 * self.inputs.len());
        let mut sequences = Vec::with_capacity(4 * self.inputs.len());
        for i in &self.inputs {
            prevouts.extend_from_slice(&i.prev.txid.0);
            prevouts.extend_from_slice(&i.prev.vout.to_le_bytes());
            sequences.extend_from_slice(&i.sequence.to_le_bytes());
        }
        let mut outputs = Vec::new();
        for out in &self.outputs {
            outputs.extend_from_slice(&out.value.0.to_le_bytes());
            put_bytes(&mut outputs, out.script_pubkey.as_bytes());
        }
        let this = &self.inputs[input];
        let mut o = Vec::with_capacity(256);
        o.extend_from_slice(&self.version.to_le_bytes());
        o.extend_from_slice(&dsha(&prevouts));
        o.extend_from_slice(&dsha(&sequences));
        o.extend_from_slice(&this.prev.txid.0);
        o.extend_from_slice(&this.prev.vout.to_le_bytes());
        put_bytes(&mut o, script_code.as_bytes());
        o.extend_from_slice(&value.0.to_le_bytes());
        o.extend_from_slice(&this.sequence.to_le_bytes());
        o.extend_from_slice(&dsha(&outputs));
        o.extend_from_slice(&self.lock_time.to_le_bytes());
        o.extend_from_slice(&SIGHASH_ALL.to_le_bytes());
        dsha(&o)
    }

    /// Legacy (pre-segwit) signature hash for `SIGHASH_ALL`. `script_code` is the redeem script for P2SH inputs.
    /// RDD's `nTime` is deliberately not part of it.
    pub fn legacy_sighash(&self, input: usize, script_code: &Script) -> [u8; 32] {
        assert!(input < self.inputs.len(), "sighash for an input that does not exist");
        let mut o = Vec::with_capacity(256);
        o.extend_from_slice(&self.version.to_le_bytes());
        put_varint(&mut o, self.inputs.len());
        for (idx, i) in self.inputs.iter().enumerate() {
            o.extend_from_slice(&i.prev.txid.0);
            o.extend_from_slice(&i.prev.vout.to_le_bytes());
            if idx == input {
                put_bytes(&mut o, script_code.as_bytes());
            } else {
                put_varint(&mut o, 0);
            }
            o.extend_from_slice(&i.sequence.to_le_bytes());
        }
        put_varint(&mut o, self.outputs.len());
        for out in &self.outputs {
            o.extend_from_slice(&out.value.0.to_le_bytes());
            put_bytes(&mut o, out.script_pubkey.as_bytes());
        }
        o.extend_from_slice(&self.lock_time.to_le_bytes());
        o.extend_from_slice(&SIGHASH_ALL.to_le_bytes());
        sha256d::Hash::hash(&o).to_byte_array()
    }
}
