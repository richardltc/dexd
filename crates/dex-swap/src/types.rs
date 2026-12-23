//! Data shared by the state machine, the messages and the executor.

use dex_types::CoinId;
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Serde helper: a 32-byte array as a CBOR byte string (one header byte instead of 32 integers).
pub mod bytes32 {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = [u8; 32];
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("32 bytes")
            }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<[u8; 32], E> {
                <[u8; 32]>::try_from(v).map_err(|_| E::invalid_length(v.len(), &"32 bytes"))
            }
        }
        d.deserialize_bytes(V)
    }
}

/// A compressed secp256k1 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key33(pub [u8; 33]);

impl std::fmt::Debug for Key33 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key33({})", self.0.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
}

impl Serialize for Key33 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Key33 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Key33;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("33 bytes")
            }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Key33, E> {
                <[u8; 33]>::try_from(v).map(Key33).map_err(|_| E::invalid_length(v.len(), &"33 bytes"))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Key33, A::Error> {
                let mut out = [0u8; 33];
                for (i, b) in out.iter_mut().enumerate() {
                    *b = seq.next_element()?.ok_or_else(|| A::Error::invalid_length(i, &"33 bytes"))?;
                }
                if seq.next_element::<u8>()?.is_some() {
                    return Err(A::Error::invalid_length(34, &"33 bytes"));
                }
                Ok(Key33(out))
            }
        }
        d.deserialize_bytes(V)
    }
}

/// Which of the two coins in a swap. Whoever locks first (`Role::Maker`) gives coin A, the other coin B.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    A,
    B,
}

/// Which part a party plays. `Maker` locks first and holds the secret; `Taker` locks second. Usually the maker is also the
/// one who made the offer, but not when the taker of an offer locks first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Maker,
    Taker,
}

/// What the taker asks for (`SwapPropose`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    #[serde(with = "bytes32")]
    pub swap_id: [u8; 32],
    #[serde(with = "bytes32")]
    pub order_id: [u8; 32],
    pub coin_a: CoinId,
    pub coin_b: CoinId,
    pub amount_a: u64,
    pub amount_b: u64,
    pub taker_recipient_pk_a: Key33,
    pub taker_refund_pk_b: Key33,
}

/// What the maker answers (`SwapAccept`): everything needed to rebuild both HTLCs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms {
    #[serde(with = "bytes32")]
    pub secret_hash: [u8; 32],
    pub maker_refund_pk_a: Key33,
    pub maker_recipient_pk_b: Key33,
    pub t1: u32,
    pub t2: u32,
    /// Confirmations required on coin A and on coin B.
    pub n_a: u32,
    pub n_b: u32,
}

/// Messages between the two parties (docs/spec/04-swap-engine.md). They are hints: the chain is the authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwapMessage {
    Propose(Proposal),
    Accept { #[serde(with = "bytes32")] swap_id: [u8; 32], terms: Terms },
    Reject { #[serde(with = "bytes32")] swap_id: [u8; 32], reason_code: u16, message: String },
    /// The taker verified the terms: the maker may lock now.
    Ack { #[serde(with = "bytes32")] swap_id: [u8; 32] },
    /// A hint only; each side watches the chain itself.
    FundingNotice { #[serde(with = "bytes32")] swap_id: [u8; 32], coin: CoinId, #[serde(with = "bytes32")] txid: [u8; 32], vout: u32 },
    /// Only valid before the sender has locked funds.
    Abort { #[serde(with = "bytes32")] swap_id: [u8; 32], reason_code: u16, message: String },
}

impl SwapMessage {
    pub fn swap_id(&self) -> [u8; 32] {
        match self {
            SwapMessage::Propose(p) => p.swap_id,
            SwapMessage::Accept { swap_id, .. }
            | SwapMessage::Reject { swap_id, .. }
            | SwapMessage::Ack { swap_id }
            | SwapMessage::FundingNotice { swap_id, .. }
            | SwapMessage::Abort { swap_id, .. } => *swap_id,
        }
    }
}

/// What the executor saw of a spend of an HTLC output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendObs {
    pub confirmations: u32,
    /// The secret, if the spend used the claim path (read from its input). `None` for a refund.
    pub secret: Option<[u8; 32]>,
}

/// What the executor saw of an HTLC output on its coin's chain. The executor looks for the output paying the
/// exact script rebuilt from the agreed parameters, so a wrong script never shows up here at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcObs {
    #[serde(with = "bytes32")]
    pub txid: [u8; 32],
    pub vout: u32,
    pub value: u64,
    pub confirmations: u32,
    pub spend: Option<SpendObs>,
}

/// Plain-English progress for users (M6 shows it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub step_text: String,
    pub progress_percent: u8,
    /// Unix time by which dexd must be online, if any.
    pub deadline: Option<u32>,
    pub user_action: Option<String>,
    pub finished: bool,
}
