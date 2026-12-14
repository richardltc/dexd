//! Signed orders (docs/spec/05-network.md, "Orders").
//!
//! An order is the maker's standing offer on one pair. It is signed with the maker's network identity key, so anybody
//! can check that it is theirs and that nobody changed it on the way. The order id is the SHA-256 of the order's
//! canonical encoding (CBOR of the unsigned fields in a fixed order), so identical orders have one id everywhere.

use crate::PeerId;
use bitcoin::hashes::{Hash, sha256};
use dex_types::{CoinId, Network};
use libp2p::identity::{Keypair, PublicKey};
use serde::{Deserialize, Serialize};

/// Longest life an order may claim, in seconds.
pub const MAX_LIFETIME: u64 = 24 * 3600;
/// How far ahead of our own clock an order's creation time may be (clocks differ a little).
pub const MAX_CLOCK_SKEW: u64 = 300;
/// An encoded order is far below this; anything bigger is not an order.
pub const MAX_ORDER_BYTES: usize = 1024;

const SIGN_DOMAIN: &[u8] = b"dex/order/v1";
const CANCEL_DOMAIN: &[u8] = b"dex/cancel/v1";

/// Which side of the BASE coin the maker is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    /// The maker sells BASE and gets QUOTE.
    Sell,
    /// The maker buys BASE and pays QUOTE.
    Buy,
}

/// Serde helper: a byte vector as a CBOR byte string.
mod bytes {
    use serde::de::{Error, Visitor};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a byte string")
            }
            fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
        }
        d.deserialize_bytes(V)
    }
}

/// The signed fields of an order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderBody {
    /// The maker's `PeerId`, as bytes.
    #[serde(with = "bytes")]
    pub maker: Vec<u8>,
    /// `BASE-QUOTE`, tickers in alphabetical order.
    pub pair: String,
    pub side: Side,
    /// Amount of BASE on offer, in its smallest unit.
    pub base_amount: u64,
    /// The smallest part of it a taker may take.
    pub min_base_amount: u64,
    /// QUOTE smallest units per `price_den` BASE smallest units: `quote = base * price_num / price_den`.
    pub price_num: u64,
    pub price_den: u64,
    pub created_at: u64,
    pub expires_at: u64,
    pub nonce: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedOrder {
    pub body: OrderBody,
    #[serde(with = "bytes")]
    pub signature: Vec<u8>,
}

/// Withdraws an order before it expires. Only valid from the order's maker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cancel {
    #[serde(with = "bytes")]
    pub maker: Vec<u8>,
    pub order_id: [u8; 32],
    #[serde(with = "bytes")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OrderError {
    #[error("the order is damaged or too large")]
    Malformed,
    #[error("the order is not signed by its maker")]
    BadSignature,
    #[error("the order has expired")]
    Expired,
    #[error("the order's times are not valid")]
    BadTimes,
    #[error("the order's pair is not valid")]
    BadPair,
    #[error("the order's amounts or price are not valid")]
    BadAmounts,
}

/// SHA-256 of some bytes.
pub fn content_hash(data: &[u8]) -> [u8; 32] {
    sha256::Hash::hash(data).to_byte_array()
}

fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    // writing into a Vec cannot fail, and these types only hold plain data
    let _ = ciborium::into_writer(v, &mut out);
    out
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, OrderError> {
    if bytes.len() > MAX_ORDER_BYTES {
        return Err(OrderError::Malformed);
    }
    let mut rd = bytes;
    let v = ciborium::de::from_reader_with_recursion_limit(&mut rd, 8).map_err(|_| OrderError::Malformed)?;
    if !rd.is_empty() {
        return Err(OrderError::Malformed);
    }
    Ok(v)
}

/// The public key of a peer, if its id carries the key (ed25519 ids do).
pub fn public_key_of(peer: &PeerId) -> Option<PublicKey> {
    let mh = peer.as_ref();
    if mh.code() != 0 {
        return None;
    }
    let key = PublicKey::try_decode_protobuf(mh.digest()).ok()?;
    (key.to_peer_id() == *peer).then_some(key)
}

fn signed_bytes(domain: &[u8], body: &[u8]) -> Vec<u8> {
    [domain, body].concat()
}

impl SignedOrder {
    /// Signs `body` with the maker's identity key. `body.maker` is set to that key's peer id.
    pub fn sign(key: &Keypair, mut body: OrderBody) -> Result<SignedOrder, OrderError> {
        body.maker = key.public().to_peer_id().to_bytes();
        let signature = key.sign(&signed_bytes(SIGN_DOMAIN, &encode(&body))).map_err(|_| OrderError::BadSignature)?;
        Ok(SignedOrder { body, signature })
    }

    /// The order id: SHA-256 of the canonical encoding of the signed fields.
    pub fn id(&self) -> [u8; 32] {
        content_hash(&encode(&self.body))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        encode(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<SignedOrder, OrderError> {
        decode(bytes)
    }

    pub fn maker_id(&self) -> Result<PeerId, OrderError> {
        PeerId::from_bytes(&self.body.maker).map_err(|_| OrderError::Malformed)
    }

    /// Checks everything that can be checked without knowing the coins: signature, times, pair, amounts.
    /// `now` is Unix seconds.
    pub fn check(&self, now: u64) -> Result<(), OrderError> {
        let b = &self.body;
        let maker = self.maker_id()?;
        let key = public_key_of(&maker).ok_or(OrderError::BadSignature)?;
        if !key.verify(&signed_bytes(SIGN_DOMAIN, &encode(b)), &self.signature) {
            return Err(OrderError::BadSignature);
        }
        if b.expires_at <= now {
            return Err(OrderError::Expired);
        }
        if b.expires_at <= b.created_at || b.expires_at - b.created_at > MAX_LIFETIME || b.created_at > now + MAX_CLOCK_SKEW {
            return Err(OrderError::BadTimes);
        }
        if parse_pair(&b.pair).is_none() {
            return Err(OrderError::BadPair);
        }
        if b.base_amount == 0 || b.min_base_amount == 0 || b.min_base_amount > b.base_amount || b.price_num == 0 || b.price_den == 0 {
            return Err(OrderError::BadAmounts);
        }
        Ok(())
    }
}

impl Cancel {
    pub fn sign(key: &Keypair, order_id: [u8; 32]) -> Result<Cancel, OrderError> {
        let signature = key.sign(&signed_bytes(CANCEL_DOMAIN, &order_id)).map_err(|_| OrderError::BadSignature)?;
        Ok(Cancel { maker: key.public().to_peer_id().to_bytes(), order_id, signature })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        encode(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Cancel, OrderError> {
        decode(bytes)
    }

    pub fn check(&self) -> Result<PeerId, OrderError> {
        let maker = PeerId::from_bytes(&self.maker).map_err(|_| OrderError::Malformed)?;
        let key = public_key_of(&maker).ok_or(OrderError::BadSignature)?;
        if key.verify(&signed_bytes(CANCEL_DOMAIN, &self.order_id), &self.signature) { Ok(maker) } else { Err(OrderError::BadSignature) }
    }
}

/// The one written form of a pair: tickers in alphabetical order, e.g. `LTC-RDD`. `None` if the coins are the same.
pub fn pair_of(a: CoinId, b: CoinId) -> Option<String> {
    let (x, y) = (a.ticker(), b.ticker());
    match x.cmp(y) {
        std::cmp::Ordering::Less => Some(format!("{x}-{y}")),
        std::cmp::Ordering::Greater => Some(format!("{y}-{x}")),
        std::cmp::Ordering::Equal => None,
    }
}

/// `(base, quote)` of a pair in its canonical form. `None` for anything else.
pub fn parse_pair(s: &str) -> Option<(CoinId, CoinId)> {
    let (a, b) = s.split_once('-')?;
    let (base, quote): (CoinId, CoinId) = (a.parse().ok()?, b.parse().ok()?);
    (pair_of(base, quote).as_deref() == Some(s)).then_some((base, quote))
}

/// The gossip topic of a pair on a network.
pub fn topic(network: Network, pair: &str) -> String {
    format!("dex/{}/orders/1/{pair}", network.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn body() -> OrderBody {
        OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: 100_000_000, min_base_amount: 1_000_000, price_num: 50, price_den: 1, created_at: NOW, expires_at: NOW + 3600, nonce: 7 }
    }

    fn key() -> Keypair {
        Keypair::generate_ed25519()
    }

    #[test]
    fn a_signed_order_checks_out_and_round_trips() {
        let k = key();
        let o = SignedOrder::sign(&k, body()).unwrap();
        assert_eq!(o.maker_id().unwrap(), k.public().to_peer_id());
        assert_eq!(o.check(NOW), Ok(()));
        let again = SignedOrder::from_bytes(&o.to_bytes()).unwrap();
        assert_eq!(again, o);
        assert_eq!(again.id(), o.id());
        assert!(o.to_bytes().len() < MAX_ORDER_BYTES / 2);
    }

    #[test]
    fn any_change_breaks_the_signature_and_changes_the_id() {
        let o = SignedOrder::sign(&key(), body()).unwrap();
        for tweak in [|b: &mut OrderBody| b.base_amount += 1, |b: &mut OrderBody| b.price_num += 1, |b: &mut OrderBody| b.expires_at += 1, |b: &mut OrderBody| b.side = Side::Buy, |b: &mut OrderBody| b.nonce += 1] {
            let mut t = o.clone();
            tweak(&mut t.body);
            assert_eq!(t.check(NOW), Err(OrderError::BadSignature));
            assert_ne!(t.id(), o.id());
        }
        // another key's signature on the same body does not pass either
        let mut forged = o.clone();
        forged.signature = SignedOrder::sign(&key(), body()).unwrap().signature;
        assert_eq!(forged.check(NOW), Err(OrderError::BadSignature));
    }

    #[test]
    fn the_rules_on_times_pairs_and_amounts() {
        let k = key();
        let check = |f: &dyn Fn(&mut OrderBody)| {
            let mut b = body();
            f(&mut b);
            SignedOrder::sign(&k, b).unwrap().check(NOW)
        };
        assert_eq!(check(&|b| b.expires_at = NOW), Err(OrderError::Expired));
        assert_eq!(check(&|b| b.expires_at = NOW + MAX_LIFETIME + 1), Err(OrderError::BadTimes));
        assert_eq!(check(&|b| b.created_at = NOW + MAX_CLOCK_SKEW + 1), Err(OrderError::BadTimes));
        assert_eq!(check(&|b| b.pair = "RDD-LTC".into()), Err(OrderError::BadPair), "only the alphabetical form is valid");
        assert_eq!(check(&|b| b.pair = "LTC-LTC".into()), Err(OrderError::BadPair));
        assert_eq!(check(&|b| b.pair = "LTC-XYZ".into()), Err(OrderError::BadPair));
        assert_eq!(check(&|b| b.base_amount = 0), Err(OrderError::BadAmounts));
        assert_eq!(check(&|b| b.min_base_amount = b.base_amount + 1), Err(OrderError::BadAmounts));
        assert_eq!(check(&|b| b.price_den = 0), Err(OrderError::BadAmounts));
        assert_eq!(check(&|_| {}), Ok(()));
    }

    #[test]
    fn garbage_and_oversized_input_is_refused() {
        assert_eq!(SignedOrder::from_bytes(b"nonsense"), Err(OrderError::Malformed));
        assert_eq!(SignedOrder::from_bytes(&vec![0u8; MAX_ORDER_BYTES + 1]), Err(OrderError::Malformed));
        let mut b = SignedOrder::sign(&key(), body()).unwrap().to_bytes();
        b.push(0);
        assert_eq!(SignedOrder::from_bytes(&b), Err(OrderError::Malformed));
        // an order claiming a maker that is not a valid peer id
        let mut o = SignedOrder::sign(&key(), body()).unwrap();
        o.body.maker = vec![1, 2, 3];
        assert!(o.check(NOW).is_err());
    }

    #[test]
    fn cancel_only_works_for_the_maker() {
        let k = key();
        let id = SignedOrder::sign(&k, body()).unwrap().id();
        let c = Cancel::sign(&k, id).unwrap();
        assert_eq!(c.check(), Ok(k.public().to_peer_id()));
        assert_eq!(Cancel::from_bytes(&c.to_bytes()).unwrap(), c);
        let mut other = c.clone();
        other.order_id[0] ^= 1;
        assert_eq!(other.check(), Err(OrderError::BadSignature));
        let mut stolen = c.clone();
        stolen.maker = key().public().to_peer_id().to_bytes();
        assert_eq!(stolen.check(), Err(OrderError::BadSignature));
    }

    #[test]
    fn pairs_have_one_form() {
        assert_eq!(pair_of(CoinId::Rdd, CoinId::Ltc).as_deref(), Some("LTC-RDD"));
        assert_eq!(pair_of(CoinId::Ltc, CoinId::Rdd).as_deref(), Some("LTC-RDD"));
        assert_eq!(pair_of(CoinId::Ltc, CoinId::Ltc), None);
        assert_eq!(parse_pair("DIVI-LTC"), Some((CoinId::Divi, CoinId::Ltc)));
        assert_eq!(parse_pair("LTC-DIVI"), None);
        assert_eq!(topic(Network::Regtest, "LTC-RDD"), "dex/regtest/orders/1/LTC-RDD");
    }
}
