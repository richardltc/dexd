//! Addresses: P2PKH and P2SH (base58check), and bech32 P2WPKH for receiving where the chain has segwit.

use crate::error::ChainError;
use crate::params::{ChainParams, all_params};
use bitcoin::bech32::{Fe32, Hrp, segwit};
use bitcoin::hashes::{Hash, hash160};
use bitcoin::opcodes::all::{OP_CHECKSIG, OP_DUP, OP_EQUAL, OP_EQUALVERIFY, OP_HASH160};
use bitcoin::script::Builder;
use bitcoin::ScriptBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address {
    P2pkh([u8; 20]),
    P2sh([u8; 20]),
    /// Native segwit v0 key hash.
    P2wpkh([u8; 20]),
    /// Native segwit v0 script hash (the HTLC on PEC). Written by dexd, never accepted as a payment destination.
    P2wsh([u8; 32]),
}

pub fn hash160(data: &[u8]) -> [u8; 20] {
    hash160::Hash::hash(data).to_byte_array()
}

fn push20(b: Builder, h: &[u8; 20]) -> Builder {
    b.push_slice(*h)
}

pub fn p2pkh_script(h: &[u8; 20]) -> ScriptBuf {
    push20(Builder::new().push_opcode(OP_DUP).push_opcode(OP_HASH160), h).push_opcode(OP_EQUALVERIFY).push_opcode(OP_CHECKSIG).into_script()
}

pub fn p2sh_script(h: &[u8; 20]) -> ScriptBuf {
    push20(Builder::new().push_opcode(OP_HASH160), h).push_opcode(OP_EQUAL).into_script()
}

pub fn p2wpkh_script(h: &[u8; 20]) -> ScriptBuf {
    push20(Builder::new().push_int(0), h).into_script()
}

/// `OP_0 <sha256(witness script)>`.
pub fn p2wsh_script(h: &[u8; 32]) -> ScriptBuf {
    Builder::new().push_int(0).push_slice(*h).into_script()
}

impl Address {
    pub fn script_pubkey(&self) -> ScriptBuf {
        match self {
            Address::P2pkh(h) => p2pkh_script(h),
            Address::P2sh(h) => p2sh_script(h),
            Address::P2wpkh(h) => p2wpkh_script(h),
            Address::P2wsh(h) => p2wsh_script(h),
        }
    }

    pub fn encode(&self, p: &ChainParams) -> Result<String, ChainError> {
        let base58 = |prefix: u8, h: &[u8; 20]| {
            let mut v = Vec::with_capacity(21);
            v.push(prefix);
            v.extend_from_slice(h);
            bitcoin::base58::encode_check(&v)
        };
        let segwit_address = |program: &[u8]| {
            let hrp = p.bech32_hrp.ok_or_else(|| ChainError::Address(format!("{} has no segwit addresses", p.coin.name())))?;
            let hrp = Hrp::parse(hrp).map_err(|_| ChainError::Address("bad bech32 prefix".into()))?;
            segwit::encode(hrp, Fe32::Q, program).map_err(|_| ChainError::Address("cannot encode".into()))
        };
        match self {
            Address::P2pkh(_) | Address::P2sh(_) if p.segwit_only => Err(ChainError::Address(format!("{} has no Base58 addresses", p.coin.name()))),
            Address::P2pkh(h) => Ok(base58(p.p2pkh_prefix, h)),
            Address::P2sh(h) => Ok(base58(p.p2sh_prefix, h)),
            Address::P2wpkh(h) => segwit_address(h),
            Address::P2wsh(h) => segwit_address(h),
        }
    }

    /// Parse an address for exactly this coin and network. Wrong-coin and wrong-network addresses get a
    /// plain-English explanation when the prefix is recognisable.
    pub fn parse(s: &str, p: &ChainParams) -> Result<Address, ChainError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(ChainError::Address("the address is empty".into()));
        }
        if let Some(hrp) = p.bech32_hrp
            && s.to_ascii_lowercase().starts_with(&format!("{hrp}1"))
        {
            return Self::parse_segwit(s, p, hrp);
        }
        if let Ok(data) = bitcoin::base58::decode_check(s)
            && !p.segwit_only
        {
            if data.len() == 21 {
                let mut h = [0u8; 20];
                h.copy_from_slice(&data[1..]);
                if data[0] == p.p2pkh_prefix {
                    return Ok(Address::P2pkh(h));
                }
                if data[0] == p.p2sh_prefix || Some(data[0]) == p.p2sh_prefix_alt {
                    return Ok(Address::P2sh(h));
                }
                return Err(Self::wrong_network(data[0], p, false));
            }
        } else if let Ok((hrp, _, _)) = segwit::decode(s) {
            let owners: Vec<String> = all_params().filter(|q| q.bech32_hrp == Some(hrp.as_str())).map(|q| format!("{} {}", q.coin.name(), q.network)).collect();
            if !owners.is_empty() {
                return Err(ChainError::Address(format!("this is a {} address, but dexd needs a {} {} address", owners.join(" or "), p.coin.name(), p.network)));
            }
        }
        Err(ChainError::Address(format!("'{s}' is not a valid {} {} address", p.coin.name(), p.network)))
    }

    fn parse_segwit(s: &str, p: &ChainParams, hrp: &str) -> Result<Address, ChainError> {
        let (got_hrp, version, program) = segwit::decode(s).map_err(|_| ChainError::Address("the address has a typing mistake (bad checksum)".into()))?;
        if got_hrp.as_str() != hrp {
            return Err(ChainError::Address(format!("the address prefix does not match {} {}", p.coin.name(), p.network)));
        }
        if version != Fe32::Q || program.len() != 20 {
            return Err(ChainError::Address("only native segwit key-hash addresses (version 0, 20 bytes) can be used".into()));
        }
        let mut h = [0u8; 20];
        h.copy_from_slice(&program);
        Ok(Address::P2wpkh(h))
    }

    fn wrong_network(prefix: u8, p: &ChainParams, _segwit: bool) -> ChainError {
        let mut owners: Vec<String> = all_params()
            .filter(|q| !q.segwit_only)
            .filter(|q| q.p2pkh_prefix == prefix || q.p2sh_prefix == prefix || Some(prefix) == q.p2sh_prefix_alt)
            .map(|q| format!("{} {}", q.coin.name(), q.network))
            .collect();
        owners.dedup();
        if owners.is_empty() {
            ChainError::Address(format!("this is not a {} {} address (its prefix is not one dexd knows)", p.coin.name(), p.network))
        } else {
            ChainError::Address(format!("this looks like a {} address, but dexd needs a {} {} address", owners.join(" or "), p.coin.name(), p.network))
        }
    }
}
