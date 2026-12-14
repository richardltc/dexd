//! Block headers, blocks and merkle roots.

use crate::error::SpvError;
use crate::wire::Cursor;
use bitcoin::hashes::{Hash, sha256d};
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, HeaderFormat, Tx};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    pub version: i32,
    pub prev: Hash32,
    pub merkle_root: Hash32,
    pub time: u32,
    pub bits: u32,
    pub nonce: u32,
    /// Divi's accumulator checkpoint (only when `version > 3`).
    pub accumulator: Option<Hash32>,
}

impl BlockHeader {
    pub fn parse(c: &mut Cursor, p: &ChainParams) -> Result<BlockHeader, SpvError> {
        let version = c.i32()?;
        let prev = c.hash()?;
        let merkle_root = c.hash()?;
        let (time, bits, nonce) = (c.u32()?, c.u32()?, c.u32()?);
        let accumulator = (p.header_format == HeaderFormat::DiviAccumulator && version > 3).then(|| c.hash()).transpose()?;
        Ok(BlockHeader { version, prev, merkle_root, time, bits, nonce, accumulator })
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(112);
        o.extend_from_slice(&self.version.to_le_bytes());
        o.extend_from_slice(&self.prev);
        o.extend_from_slice(&self.merkle_root);
        o.extend_from_slice(&self.time.to_le_bytes());
        o.extend_from_slice(&self.bits.to_le_bytes());
        o.extend_from_slice(&self.nonce.to_le_bytes());
        if let Some(a) = &self.accumulator {
            o.extend_from_slice(a);
        }
        o
    }

    /// The block id: double SHA-256 of the whole serialized header.
    pub fn hash(&self) -> Hash32 {
        sha256d::Hash::hash(&self.serialize()).to_byte_array()
    }
}

/// The payload of a `headers` message: up to 2000 headers, each followed by a zero transaction count.
pub fn parse_headers(payload: &[u8], p: &ChainParams) -> Result<Vec<BlockHeader>, SpvError> {
    let mut c = Cursor::new(payload);
    let n = c.count(81)?;
    if n > 2000 {
        return Err(SpvError::Malformed("more than 2000 headers"));
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(BlockHeader::parse(&mut c, p)?);
        if c.varint()? != 0 {
            return Err(SpvError::Malformed("a header carries transactions"));
        }
        if p.header_format == HeaderFormat::BitcoinPosSig && out.last().is_some_and(|h: &BlockHeader| h.version > 2) && c.varint()? != 0 {
            return Err(SpvError::Malformed("a header carries a block signature"));
        }
    }
    if c.remaining() != 0 {
        return Err(SpvError::Malformed("data after the last header"));
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct Block {
    pub header: BlockHeader,
    pub txs: Vec<Tx>,
    /// Bytes after the transactions: the block signature on proof-of-stake blocks (RDD, DIVI).
    pub trailer: Vec<u8>,
}

impl Block {
    /// Parses a block and checks that its transactions hash to the header's merkle root.
    pub fn parse(payload: &[u8], p: &ChainParams) -> Result<Block, SpvError> {
        let mut c = Cursor::new(payload);
        let header = BlockHeader::parse(&mut c, p)?;
        let n = c.count(10)?; // the smallest transaction is well over 10 bytes
        let mut txs = Vec::with_capacity(n);
        for _ in 0..n {
            let (tx, used) = Tx::parse(&payload[c.pos..], p)?;
            c.take(used)?;
            txs.push(tx);
        }
        let trailer = payload[c.pos..].to_vec();
        let ids: Vec<Hash32> = txs.iter().map(|t| t.txid(p).0).collect();
        match merkle_root(&ids) {
            Some(root) if root == header.merkle_root => {}
            Some(_) => return Err(SpvError::Invalid("the transactions do not match the header's merkle root".into())),
            None => return Err(SpvError::Invalid("the block's merkle tree is malformed (duplicate transactions)".into())),
        }
        Ok(Block { header, txs, trailer })
    }
}

/// The merkle root of transaction ids. `None` for no transactions, or when the tree is "mutated": two
/// equal neighbours at the same level (CVE-2012-2459), which lets a block with duplicated transactions
/// share a root with a valid one.
pub fn merkle_root(txids: &[Hash32]) -> Option<Hash32> {
    if txids.is_empty() {
        return None;
    }
    let mut level = txids.to_vec();
    while level.len() > 1 {
        let mut i = 0;
        while i + 1 < level.len() {
            if level[i] == level[i + 1] {
                return None;
            }
            i += 2;
        }
        if level.len() % 2 == 1 {
            level.push(*level.last().unwrap());
        }
        level = level
            .chunks(2)
            .map(|pair| {
                let mut b = [0u8; 64];
                b[..32].copy_from_slice(&pair[0]);
                b[32..].copy_from_slice(&pair[1]);
                sha256d::Hash::hash(&b).to_byte_array()
            })
            .collect();
    }
    Some(level[0])
}

fn node_hash(l: &Hash32, r: &Hash32) -> Hash32 {
    let mut b = [0u8; 64];
    b[..32].copy_from_slice(l);
    b[32..].copy_from_slice(r);
    sha256d::Hash::hash(&b).to_byte_array()
}

/// The hashes that link transaction number `index` to the merkle root, from the bottom of the tree up. `None` when `index` is
/// out of range or the tree is mutated (see `merkle_root`).
pub fn merkle_branch(txids: &[Hash32], index: usize) -> Option<Vec<Hash32>> {
    merkle_root(txids)?;
    if index >= txids.len() {
        return None;
    }
    let mut level = txids.to_vec();
    let mut i = index;
    let mut out = Vec::new();
    while level.len() > 1 {
        if level.len() % 2 == 1 {
            level.push(*level.last()?);
        }
        out.push(level[i ^ 1]);
        level = level.chunks(2).map(|pair| node_hash(&pair[0], &pair[1])).collect();
        i /= 2;
    }
    Some(out)
}

/// The merkle root a transaction id, its position and a branch lead to. A branch longer than any real block's tree (32 levels)
/// is refused.
pub fn merkle_root_from_branch(txid: &Hash32, index: u32, branch: &[Hash32]) -> Option<Hash32> {
    if branch.len() > 32 || (branch.len() < 32 && (index as u64) >> branch.len() != 0) {
        return None; // the position does not fit in a tree this deep
    }
    let (mut h, mut i) = (*txid, index);
    for sibling in branch {
        h = if i & 1 == 0 { node_hash(&h, sibling) } else { node_hash(sibling, &h) };
        i >>= 1;
    }
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::params::hash32;
    use dex_chain::params;
    use dex_types::{CoinId, Network};

    fn h(n: u8) -> Hash32 {
        [n; 32]
    }

    #[test]
    fn merkle_known_shapes() {
        assert_eq!(merkle_root(&[]), None);
        assert_eq!(merkle_root(&[h(1)]), Some(h(1)), "one transaction: its id is the root");
        let pair = |a: Hash32, b: Hash32| {
            let mut x = [0u8; 64];
            x[..32].copy_from_slice(&a);
            x[32..].copy_from_slice(&b);
            sha256d::Hash::hash(&x).to_byte_array()
        };
        assert_eq!(merkle_root(&[h(1), h(2)]), Some(pair(h(1), h(2))));
        assert_eq!(merkle_root(&[h(1), h(2), h(3)]), Some(pair(pair(h(1), h(2)), pair(h(3), h(3)))), "an odd node pairs with itself");
        assert_eq!(merkle_root(&[h(1), h(2), h(3), h(4)]), Some(pair(pair(h(1), h(2)), pair(h(3), h(4)))));
    }

    #[test]
    fn merkle_rejects_the_duplicate_transaction_trick() {
        assert_eq!(merkle_root(&[h(1), h(1)]), None);
        // [1,2,3] and [1,2,3,3] have the same root in a naive implementation: the second must be refused
        assert!(merkle_root(&[h(1), h(2), h(3)]).is_some());
        assert_eq!(merkle_root(&[h(1), h(2), h(3), h(3)]), None);
    }

    #[test]
    fn litecoin_genesis_header_hashes_to_the_documented_genesis_hash() {
        // version 1, merkle root of the genesis coinbase, time 1317972665, bits 0x1e0ffff0, nonce 2084524493
        let p = params(CoinId::Ltc, Network::Mainnet).unwrap();
        let hdr = BlockHeader {
            version: 1,
            prev: [0; 32],
            merkle_root: hash32("97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9"),
            time: 1_317_972_665,
            bits: 0x1e0f_fff0,
            nonce: 2_084_524_493,
            accumulator: None,
        };
        assert_eq!(hdr.hash(), p.genesis_hash);
        let bytes = hdr.serialize();
        assert_eq!(bytes.len(), 80);
        assert_eq!(BlockHeader::parse(&mut Cursor::new(&bytes), p).unwrap(), hdr);
    }

    #[test]
    fn divi_headers_carry_the_accumulator_only_above_version_3() {
        let p = params(CoinId::Divi, Network::Regtest).unwrap();
        let mut hdr = BlockHeader { version: 4, prev: h(1), merkle_root: h(2), time: 5, bits: 6, nonce: 7, accumulator: Some(h(9)) };
        assert_eq!(hdr.serialize().len(), 112);
        assert_eq!(BlockHeader::parse(&mut Cursor::new(&hdr.serialize()), p).unwrap(), hdr);
        hdr.version = 3;
        hdr.accumulator = None;
        assert_eq!(hdr.serialize().len(), 80);
        assert_eq!(BlockHeader::parse(&mut Cursor::new(&hdr.serialize()), p).unwrap(), hdr);
        // an LTC header never reads an accumulator, whatever the version
        let ltc = params(CoinId::Ltc, Network::Regtest).unwrap();
        let v4 = BlockHeader { version: 4, accumulator: None, ..hdr };
        assert_eq!(BlockHeader::parse(&mut Cursor::new(&v4.serialize()), ltc).unwrap(), v4);
    }

    #[test]
    fn headers_message_is_bounds_checked() {
        let p = params(CoinId::Ltc, Network::Regtest).unwrap();
        let hdr = BlockHeader { version: 1, prev: h(1), merkle_root: h(2), time: 5, bits: 6, nonce: 7, accumulator: None };
        let mut msg = vec![2u8];
        for _ in 0..2 {
            msg.extend_from_slice(&hdr.serialize());
            msg.push(0);
        }
        assert_eq!(parse_headers(&msg, p).unwrap().len(), 2);
        let mut with_tx = msg.clone();
        with_tx[81] = 1;
        assert!(parse_headers(&with_tx, p).is_err(), "headers carry no transactions");
        assert!(parse_headers(&msg[..msg.len() - 1], p).is_err());
        let mut extra = msg.clone();
        extra.push(0);
        assert!(parse_headers(&extra, p).is_err());
        assert!(parse_headers(&[0xfd, 0xff, 0xff], p).is_err());
    }

    #[test]
    fn rdd_pos_headers_carry_an_empty_signature() {
        let p = params(CoinId::Rdd, Network::Regtest).unwrap();
        let mk = |version| BlockHeader { version, prev: h(1), merkle_root: h(2), time: 5, bits: 6, nonce: 7, accumulator: None };
        let mut msg = vec![2u8];
        msg.extend_from_slice(&mk(2).serialize());
        msg.push(0); // proof-of-work: no signature byte
        msg.extend_from_slice(&mk(4).serialize());
        msg.extend_from_slice(&[0, 0]); // proof-of-stake: tx count, then signature length
        assert_eq!(parse_headers(&msg, p).unwrap().len(), 2);
        let mut bad = msg.clone();
        *bad.last_mut().unwrap() = 1;
        assert!(parse_headers(&bad, p).is_err(), "a non-empty signature is refused");
    }

    #[test]
    fn a_branch_leads_every_transaction_to_the_root_and_nothing_else() {
        for n in 1..=9usize {
            let ids: Vec<Hash32> = (0..n).map(|i| [i as u8 + 1; 32]).collect();
            let root = merkle_root(&ids).unwrap();
            for i in 0..n {
                let b = merkle_branch(&ids, i).unwrap();
                assert_eq!(merkle_root_from_branch(&ids[i], i as u32, &b), Some(root), "n={n} i={i}");
                // the wrong position or the wrong transaction does not lead to the root
                // (the last transaction of an odd row is paired with itself, so its neighbour slot proves the same transaction)
                if n > 1 && (i ^ 1) < n {
                    assert_ne!(merkle_root_from_branch(&ids[i], (i ^ 1) as u32, &b), Some(root), "n={n} i={i} moved");
                }
                assert_ne!(merkle_root_from_branch(&[0xee; 32], i as u32, &b), Some(root));
            }
            assert!(merkle_branch(&ids, n).is_none());
        }
        assert!(merkle_root_from_branch(&[1; 32], 4, &[[2; 32]]).is_none(), "position 4 does not exist in a tree of height 1");
        assert!(merkle_root_from_branch(&[1; 32], 0, &[[2; 32]; 33]).is_none());
    }
}
