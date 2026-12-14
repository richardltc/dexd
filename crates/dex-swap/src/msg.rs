//! Wire encoding of swap messages: CBOR, protocol version 1, at most 64 KiB (docs/protocol.md).
//! The envelope is the array `[version, message]`; an unknown version or an oversized or malformed
//! input is refused, never guessed at.

use crate::types::SwapMessage;

pub const VERSION: u8 = 1;
pub const MAX_LEN: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("message is larger than {MAX_LEN} bytes")]
    TooLarge,
    #[error("unsupported swap protocol version {0}")]
    Version(u8),
    #[error("malformed swap message")]
    Malformed,
}

pub fn encode(m: &SwapMessage) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    ciborium::into_writer(&(VERSION, m), &mut out).map_err(|_| CodecError::Malformed)?;
    if out.len() > MAX_LEN {
        return Err(CodecError::TooLarge);
    }
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<SwapMessage, CodecError> {
    if bytes.len() > MAX_LEN {
        return Err(CodecError::TooLarge);
    }
    // read the version first so a future format fails with a clear error
    let mut rd = bytes;
    let (v, m): (u8, ciborium::Value) = ciborium::de::from_reader_with_recursion_limit(&mut rd, 16).map_err(|_| CodecError::Malformed)?;
    if !rd.is_empty() {
        return Err(CodecError::Malformed);
    }
    if v != VERSION {
        return Err(CodecError::Version(v));
    }
    m.deserialized().map_err(|_| CodecError::Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn sample() -> SwapMessage {
        SwapMessage::Ack { swap_id: [0xAB; 32] }
    }

    #[test]
    fn round_trips_every_kind() {
        let k = Key33([2; 33]);
        let msgs = vec![
            SwapMessage::Propose(Proposal { swap_id: [1; 32], order_id: [2; 32], coin_a: dex_types::CoinId::Ltc, coin_b: dex_types::CoinId::Rdd, amount_a: 5, amount_b: 7, taker_recipient_pk_a: k, taker_refund_pk_b: k }),
            SwapMessage::Accept { swap_id: [1; 32], terms: Terms { secret_hash: [3; 32], maker_refund_pk_a: k, maker_recipient_pk_b: k, t1: 9, t2: 8, n_a: 6, n_b: 30 } },
            SwapMessage::Reject { swap_id: [1; 32], reason_code: 3, message: "no".into() },
            sample(),
            SwapMessage::FundingNotice { swap_id: [1; 32], coin: dex_types::CoinId::Ltc, txid: [4; 32], vout: 1 },
            SwapMessage::Abort { swap_id: [1; 32], reason_code: 1, message: "bye".into() },
        ];
        for m in msgs {
            assert_eq!(decode(&encode(&m).unwrap()).unwrap(), m);
        }
    }

    #[test]
    fn refuses_bad_input() {
        let good = encode(&sample()).unwrap();
        let mut bad_version = good.clone();
        bad_version[1] = 2; // [1, ...] -> [2, ...]
        assert_eq!(decode(&bad_version), Err(CodecError::Version(2)));
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(decode(&trailing), Err(CodecError::Malformed));
        assert_eq!(decode(&good[..good.len() - 1]), Err(CodecError::Malformed));
        assert_eq!(decode(&vec![0u8; MAX_LEN + 1]), Err(CodecError::TooLarge));
        assert_eq!(decode(&[]), Err(CodecError::Malformed));
        let long = SwapMessage::Reject { swap_id: [0; 32], reason_code: 0, message: "x".repeat(MAX_LEN) };
        assert_eq!(encode(&long), Err(CodecError::TooLarge));
    }

    #[test]
    fn encoding_is_stable() {
        // a vector for docs/protocol.md: any change here is a protocol change
        let hex: String = encode(&sample()).unwrap().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "8201a16341636ba167737761705f69645820abababababababababababababababababababababababababababababababab");
    }
}
