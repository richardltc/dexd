//! Proof-of-work arithmetic: 256-bit targets, the retarget rule and the proof-of-work hash.
//! Litecoin (scrypt) follows litecoin `pow.cpp` and `arith_uint256` exactly, including the one-bit overflow shift;
//! Bitcoin (double SHA-256) follows Bitcoin Core's `pow.cpp`: no shift, and a window of 2015 block gaps.

use bitcoin::hashes::{Hash, sha256d};
use dex_chain::params::Hash32;
use dex_chain::ChainParams;
use dex_chain::params::PowAlgo;

/// A 256-bit unsigned number, little-endian 64-bit limbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct U256(pub [u64; 4]);

impl Ord for U256 {
    /// Numeric order: the most significant limb decides (the limbs are stored least significant first).
    fn cmp(&self, other: &U256) -> std::cmp::Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, other: &U256) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl U256 {
    pub const ZERO: U256 = U256([0; 4]);

    pub fn from_le_bytes(b: &[u8; 32]) -> U256 {
        let mut l = [0u64; 4];
        for (i, limb) in l.iter_mut().enumerate() {
            *limb = u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        }
        U256(l)
    }

    pub fn bits(&self) -> u32 {
        for i in (0..4).rev() {
            if self.0[i] != 0 {
                return i as u32 * 64 + 64 - self.0[i].leading_zeros();
            }
        }
        0
    }

    pub fn shr(&self, n: u32) -> U256 {
        let mut out = [0u64; 4];
        let (w, b) = ((n / 64) as usize, n % 64);
        for i in 0..4 {
            if i + w < 4 {
                out[i] = self.0[i + w] >> b;
                if b > 0 && i + w + 1 < 4 {
                    out[i] |= self.0[i + w + 1] << (64 - b);
                }
            }
        }
        U256(out)
    }

    pub fn shl(&self, n: u32) -> U256 {
        let mut out = [0u64; 4];
        let (w, b) = ((n / 64) as usize, n % 64);
        for i in (0..4).rev() {
            if i >= w {
                out[i] = self.0[i - w] << b;
                if b > 0 && i > w {
                    out[i] |= self.0[i - w - 1] >> (64 - b);
                }
            }
        }
        U256(out)
    }

    /// Multiplication that wraps on overflow, like `arith_uint256 *=`.
    pub fn mul_u64(&self, m: u64) -> U256 {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let v = self.0[i] as u128 * m as u128 + carry;
            out[i] = v as u64;
            carry = v >> 64;
        }
        U256(out)
    }

    pub fn div_u64(&self, d: u64) -> U256 {
        let mut out = [0u64; 4];
        let mut rem = 0u128;
        for i in (0..4).rev() {
            let v = (rem << 64) | self.0[i] as u128;
            out[i] = (v / d as u128) as u64;
            rem = v % d as u128;
        }
        U256(out)
    }

    /// `arith_uint256::SetCompact`. Returns `None` for a negative, zero or overflowing target.
    pub fn from_compact(bits: u32) -> Option<U256> {
        let size = bits >> 24;
        let mut word = bits & 0x007f_ffff;
        let v = if size <= 3 {
            word >>= 8 * (3 - size);
            U256([word as u64, 0, 0, 0])
        } else {
            U256([word as u64, 0, 0, 0]).shl(8 * (size - 3))
        };
        let negative = word != 0 && (bits & 0x0080_0000) != 0;
        let overflow = word != 0 && (size > 34 || (word > 0xff && size > 33) || (word > 0xffff && size > 32));
        if negative || overflow || v == U256::ZERO { None } else { Some(v) }
    }

    /// `arith_uint256::GetCompact`.
    pub fn to_compact(&self) -> u32 {
        let mut size = self.bits().div_ceil(8);
        let mut compact = if size <= 3 { (self.0[0] << (8 * (3 - size))) as u32 } else { self.shr(8 * (size - 3)).0[0] as u32 };
        if compact & 0x0080_0000 != 0 {
            compact >>= 8;
            size += 1;
        }
        compact | (size << 24)
    }

    /// Approximate work, `2^256 / (target + 1)`, scaled to fit: good enough to compare chains of one coin.
    pub fn work(target: &U256) -> u128 {
        let hi = ((target.0[3] as u128) << 64) | target.0[2] as u128; // target >> 128
        if hi == u128::MAX { 1 } else { (u128::MAX / (hi + 1)).max(1) }
    }
}

/// The next required `nBits` (`GetNextWorkRequired`). `first_time` is the time of the block one window back
/// (`None` when we do not have it: the first window after a checkpoint, where we accept the bits claimed).
pub struct Prev {
    pub height: u32,
    pub time: u32,
    pub bits: u32,
}

pub fn next_work_required(p: &ChainParams, last: &Prev, new_time: u32, first_time: Option<u32>, walk_back_bits: impl Fn() -> u32) -> Option<u32> {
    let limit = p.pow_limit_bits;
    let interval = p.pow_retarget_timespan_secs / p.target_block_secs;
    if !(last.height + 1).is_multiple_of(interval) {
        if p.pow_allow_min_difficulty {
            if new_time as i64 > last.time as i64 + p.target_block_secs as i64 * 2 {
                return Some(limit);
            }
            return Some(walk_back_bits());
        }
        return Some(last.bits);
    }
    if p.pow_no_retargeting {
        return Some(last.bits);
    }
    let first = first_time?;
    let timespan_target = p.pow_retarget_timespan_secs as i64;
    let actual = (last.time as i64 - first as i64).clamp(timespan_target / 4, timespan_target * 4);
    let old = U256::from_compact(last.bits)?;
    let pow_limit = U256::from_compact(limit)?;
    // only Litecoin's version of the rule shifts to avoid overflow; Bitcoin's target is always small enough
    let shift = p.pow == Some(PowAlgo::Scrypt) && old.bits() > pow_limit.bits() - 1;
    let mut new = if shift { old.shr(1) } else { old };
    new = new.mul_u64(actual as u64).div_u64(timespan_target as u64);
    if shift {
        new = new.shl(1);
    }
    if new > pow_limit {
        new = pow_limit;
    }
    Some(new.to_compact())
}

/// The scrypt proof-of-work hash of a serialized 80-byte header (N=1024, r=1, p=1; the header is its own salt).
pub fn scrypt_hash(header: &[u8]) -> Hash32 {
    let params = scrypt::Params::new(10, 1, 1).expect("fixed valid parameters");
    let mut out = [0u8; 32];
    scrypt::scrypt(header, header, &params, &mut out).expect("32-byte output is valid");
    out
}

/// The hash that must not exceed the target, for the chain's proof-of-work algorithm.
pub fn pow_hash(p: &ChainParams, header_bytes: &[u8]) -> Hash32 {
    match p.pow {
        Some(PowAlgo::Sha256d) => sha256d::Hash::hash(header_bytes).to_byte_array(),
        _ => scrypt_hash(header_bytes),
    }
}

/// How many blocks back the first block of a retarget window is, seen from the last block before the retarget.
/// Litecoin's rule looks a full `interval` back (except at the very first retarget); Bitcoin's famously looks
/// `interval - 1` back, so a window spans 2015 block gaps.
pub fn window_back(p: &ChainParams, last_height: u32, interval: u32) -> u32 {
    match p.pow {
        Some(PowAlgo::Sha256d) => interval - 1,
        _ if last_height + 1 == interval => interval - 1,
        _ => interval,
    }
}

/// `CheckProofOfWork`: the target is in range and the proof-of-work hash does not exceed it.
pub fn check_pow(p: &ChainParams, header_bytes: &[u8], bits: u32) -> bool {
    let (Some(target), Some(limit)) = (U256::from_compact(bits), U256::from_compact(p.pow_limit_bits)) else { return false };
    target <= limit && U256::from_le_bytes(&pow_hash(p, header_bytes)) <= target
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::params;
    use dex_types::{CoinId, Network};

    #[test]
    fn compact_vectors_from_bitcoin_core() {
        // pow_tests / arith_uint256_tests: (compact, mantissa-shifted value check via round trip)
        assert_eq!(U256::from_compact(0x1d00ffff).unwrap(), U256([0, 0, 0, 0x0000_0000_ffff_0000]));
        for bits in [0x1d00ffff, 0x1e0fffff, 0x207fffff, 0x1b0404cb, 0x03123456, 0x04123456] {
            assert_eq!(U256::from_compact(bits).unwrap().to_compact(), bits, "{bits:08x}");
        }
        assert_eq!(U256::from_compact(0x01123456).unwrap(), U256([0x12, 0, 0, 0]));
        assert_eq!(U256::from_compact(0x01123456).unwrap().to_compact(), 0x01120000);
        assert!(U256::from_compact(0x04923456).is_none(), "negative");
        assert!(U256::from_compact(0).is_none(), "zero");
        assert!(U256::from_compact(0xff123456).is_none(), "overflow");
    }

    #[test]
    fn arithmetic() {
        let x = U256([u64::MAX, 7, 0, 0]);
        assert_eq!(x.shl(65).shr(65), x);
        assert_eq!(x.mul_u64(10).div_u64(10), x);
        assert_eq!(U256([5, 0, 0, 0]).shl(64), U256([0, 5, 0, 0]));
        assert_eq!(U256([0, 0, 0, 1]).bits(), 193);
        assert!(U256([0, 1, 0, 0]) > U256([u64::MAX, 0, 0, 0]), "order is numeric, not by the first limb");
        assert!(U256::work(&U256::from_compact(0x1e0fffff).unwrap()) > U256::work(&U256::from_compact(0x207fffff).unwrap()));
    }

    #[test]
    fn litecoin_genesis_proof_of_work() {
        // the genesis header from header.rs: its scrypt hash must meet its own bits, and a wrong nonce must not
        let p = params(CoinId::Ltc, Network::Mainnet).unwrap();
        let mut h = Vec::new();
        h.extend_from_slice(&1i32.to_le_bytes());
        h.extend_from_slice(&[0u8; 32]);
        h.extend_from_slice(&dex_chain::params::hash32("97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9"));
        h.extend_from_slice(&1_317_972_665u32.to_le_bytes());
        h.extend_from_slice(&0x1e0f_fff0u32.to_le_bytes());
        h.extend_from_slice(&2_084_524_493u32.to_le_bytes());
        assert!(check_pow(p, &h, 0x1e0f_fff0));
        let n = h.len();
        h[n - 1] ^= 1;
        assert!(!check_pow(p, &h, 0x1e0f_fff0), "a different nonce does not meet the target");
        assert!(!check_pow(p, &h, 0x1f0f_ffff), "bits easier than the chain's limit are refused");
    }

    fn mainnet() -> &'static ChainParams {
        params(CoinId::Ltc, Network::Mainnet).unwrap()
    }

    #[test]
    fn retarget_rule() {
        let p = mainnet();
        let t = p.pow_retarget_timespan_secs;
        let last = Prev { height: 2015 + 2016, time: 1_000_000 + t, bits: 0x1b0404cb };
        let no_walk = || panic!("not a testnet");
        // exactly on schedule: unchanged
        assert_eq!(next_work_required(p, &last, 0, Some(1_000_000), no_walk), Some(0x1b0404cb));
        // twice as slow: target doubles
        let slow = Prev { time: 1_000_000 + 2 * t, ..last };
        let doubled = U256::from_compact(0x1b0404cb).unwrap().mul_u64(2).to_compact();
        assert_eq!(next_work_required(p, &slow, 0, Some(1_000_000), no_walk), Some(doubled));
        // absurdly slow: clamped to 4x
        let very = Prev { time: 1_000_000 + 100 * t, ..last };
        let x4 = U256::from_compact(0x1b0404cb).unwrap().mul_u64(4).to_compact();
        assert_eq!(next_work_required(p, &very, 0, Some(1_000_000), no_walk), Some(x4));
        // far faster: clamped to a quarter
        let fast = Prev { time: 1_000_001, ..last };
        let q = U256::from_compact(0x1b0404cb).unwrap().div_u64(4).to_compact();
        assert_eq!(next_work_required(p, &fast, 0, Some(1_000_000), no_walk), Some(q));
        // never easier than the limit
        let easy = Prev { bits: p.pow_limit_bits, ..slow };
        assert_eq!(next_work_required(p, &easy, 0, Some(1_000_000), no_walk), Some(p.pow_limit_bits));
        // between retargets the bits stay; without the old block we cannot decide
        let mid = Prev { height: 100, time: 5, bits: 0x1b0404cb };
        assert_eq!(next_work_required(p, &mid, 10, None, no_walk), Some(0x1b0404cb));
        assert_eq!(next_work_required(p, &last, 0, None, no_walk), None);
    }

    #[test]
    fn testnet_and_regtest_special_rules() {
        let t = params(CoinId::Ltc, Network::Testnet).unwrap();
        let mid = Prev { height: 100, time: 1000, bits: 0x1c00ffff };
        assert_eq!(next_work_required(t, &mid, 1000 + 301, None, || unreachable!()), Some(t.pow_limit_bits), "a block more than two spacings late may be minimum difficulty");
        assert_eq!(next_work_required(t, &mid, 1000 + 300, None, || 0x1c123456), Some(0x1c123456), "otherwise the last real difficulty applies");
        let r = params(CoinId::Ltc, Network::Regtest).unwrap();
        let at_boundary = Prev { height: 2015, time: 9, bits: 0x207fffff };
        assert_eq!(next_work_required(r, &at_boundary, 10, None, || 0x207fffff), Some(0x207fffff), "regtest never retargets");
    }

    fn btc_header(time: u32, bits: u32, nonce: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&1i32.to_le_bytes());
        h.extend_from_slice(&[0u8; 32]);
        h.extend_from_slice(&dex_chain::params::hash32("4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b"));
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&bits.to_le_bytes());
        h.extend_from_slice(&nonce.to_le_bytes());
        h
    }

    #[test]
    fn bitcoin_genesis_blocks_are_rebuilt_from_their_fields() {
        // the famous block 0, and regtest's: the hash of the header we rebuild must be the hash in the parameters,
        // and must meet the proof of work (so the parameters, the header layout and the hash all agree)
        for (net, time, bits, nonce) in [(Network::Mainnet, 1_231_006_505, 0x1d00_ffff, 2_083_236_893), (Network::Regtest, 1_296_688_602, 0x207f_ffff, 2)] {
            let p = params(CoinId::Btc, net).unwrap();
            let h = btc_header(time, bits, nonce);
            assert_eq!(pow_hash(p, &h), p.genesis_hash, "{net}");
            assert!(check_pow(p, &h, bits), "{net}");
            let mut bad = h.clone();
            bad[76] ^= 1;
            assert!(net == Network::Regtest || !check_pow(p, &bad, bits), "a different nonce does not meet the mainnet target");
        }
    }

    /// Cases from Bitcoin Core's `src/test/pow_tests.cpp` (real blocks of the main chain).
    #[test]
    fn bitcoin_retarget_matches_bitcoin_core() {
        let p = params(CoinId::Btc, Network::Mainnet).unwrap();
        let no_walk = || panic!("not a testnet");
        let cases = [
            // (time of the first block of the window, height, time and bits of the last block, expected bits)
            (1_261_130_161, 32_255, 1_262_152_739, 0x1d00_ffff, 0x1d00_d86a), // an ordinary retarget
            (1_231_006_505, 2_015, 1_233_061_996, 0x1d00_ffff, 0x1d00_ffff),  // never easier than the limit
            (1_279_008_237, 68_543, 1_279_297_671, 0x1c05_a3f4, 0x1c01_68fd), // limited to a quarter
            (1_263_163_443, 46_367, 1_269_211_443, 0x1c38_7f6f, 0x1d00_e1fd), // limited to four times
        ];
        for (first, height, time, bits, want) in cases {
            let last = Prev { height, time, bits };
            assert_eq!(next_work_required(p, &last, 0, Some(first), no_walk), Some(want), "retarget at height {}", height + 1);
        }
        // the window starts 2015 blocks back, one less than Litecoin's
        assert_eq!(window_back(p, 32_255, 2016), 2015);
        assert_eq!(window_back(p, 2015, 2016), 2015);
        let ltc = params(CoinId::Ltc, Network::Mainnet).unwrap();
        assert_eq!(window_back(ltc, 2015 + 2016, 2016), 2016);
    }
}
