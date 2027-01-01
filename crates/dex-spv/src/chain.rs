//! The verified header chain of one coin: a tree of headers rooted at a checkpoint (or genesis), the best
//! chain through it, and the checks a light client can make (docs/spec/03-light-client.md, "Header sync").
//!
//! * Every coin: each header links to a known parent, its time is above the median of the last 11 and not
//!   more than 2 hours ahead of our clock.
//! * Proof-of-work coins (LTC): the scrypt hash meets the claimed target, the target obeys the retarget rule,
//!   and the best chain is the one with the most work.
//! * Proof-of-stake coins (RDD, DIVI): stake cannot be checked without the UTXO set, so length means nothing (one
//!   peer can invent a longer branch in moments). `add_headers` still picks the longest, but the sync then points the
//!   best chain at the branch most peer groups serve (`select_by_support`), under the same lock, so the longest-branch
//!   choice is never seen. The peer-agreement rules for "verified" sit above this type.
//!
//! The first window after a checkpoint lacks the older headers a retarget needs: there the claimed bits are
//! accepted (still bounded by the proof-of-work limit and the work check) and the checkpoint vouches for them.

use crate::error::SpvError;
use crate::header::BlockHeader;
use crate::pow::{self, Prev, U256};
use dex_chain::ChainParams;
use dex_chain::params::Hash32;
use std::collections::HashMap;

const MEDIAN_SPAN: usize = 11;
/// How far ahead of our clock a header may be (litecoin chain.h:22, reddcoin chain.h:25).
pub const MAX_FUTURE_SECS: u32 = 2 * 60 * 60;

#[derive(Clone, Debug)]
struct Node {
    prev: Hash32,
    height: u32,
    time: Option<u32>,
    bits: Option<u32>,
    /// Total work from the root to here.
    work: u128,
    /// The header as received (kept so the chain can be saved).
    raw: Vec<u8>,
}

/// What `add_headers` changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChainUpdate {
    /// Headers that were new to us.
    pub added: usize,
    /// The best tip moved to a different branch.
    pub reorg: Option<Reorg>,
    /// The best tip changed at all.
    pub new_tip: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reorg {
    /// Height of the last block both branches share.
    pub fork_height: u32,
    pub old_tip: Hash32,
    pub new_tip: Hash32,
}

pub struct HeaderChain {
    params: &'static ChainParams,
    nodes: HashMap<Hash32, Node>,
    base_height: u32,
    /// The best chain: `best[i]` is the hash at height `base_height + i`.
    best: Vec<Hash32>,
}

impl HeaderChain {
    /// Starts at a checkpoint (`height`, `hash`), whose own time and bits we do not know.
    pub fn new(params: &'static ChainParams, base_height: u32, base_hash: Hash32) -> HeaderChain {
        let mut nodes = HashMap::new();
        nodes.insert(base_hash, Node { prev: [0; 32], height: base_height, time: None, bits: None, work: 0, raw: vec![] });
        HeaderChain { params, nodes, base_height, best: vec![base_hash] }
    }

    /// Starts from the chain's genesis block.
    pub fn from_genesis(params: &'static ChainParams) -> HeaderChain {
        HeaderChain::new(params, 0, params.genesis_hash)
    }

    pub fn base_height(&self) -> u32 {
        self.base_height
    }

    pub fn tip_height(&self) -> u32 {
        self.base_height + self.best.len() as u32 - 1
    }

    pub fn tip_hash(&self) -> Hash32 {
        *self.best.last().expect("the base is always present")
    }

    pub fn contains(&self, hash: &Hash32) -> bool {
        self.nodes.contains_key(hash)
    }

    /// Hash on the best chain at `height`.
    pub fn hash_at(&self, height: u32) -> Option<Hash32> {
        height.checked_sub(self.base_height).and_then(|i| self.best.get(i as usize)).copied()
    }

    pub fn height_of(&self, hash: &Hash32) -> Option<u32> {
        self.nodes.get(hash).map(|n| n.height)
    }

    /// Is `hash` on the best chain?
    pub fn on_best_chain(&self, hash: &Hash32) -> bool {
        self.height_of(hash).is_some_and(|h| self.hash_at(h).as_ref() == Some(hash))
    }

    /// Block locator for `getheaders`: the tip, then steps back that double in size, ending at the root.
    pub fn locator(&self) -> Vec<Hash32> {
        let mut out = Vec::new();
        let (mut i, mut step) = (self.best.len() as i64 - 1, 1i64);
        while i >= 0 {
            out.push(self.best[i as usize]);
            if out.len() >= 10 {
                step *= 2;
            }
            i -= step;
        }
        if out.last() != self.best.first() {
            out.push(self.best[0]);
        }
        out
    }

    /// A locator for a peer that is known to have our tip: only the newest blocks and the root, since a peer has to go back
    /// further only after a deep reorg (it then answers from the root, and is asked again with the whole `locator`).
    pub fn short_locator(&self) -> Vec<Hash32> {
        let mut out: Vec<Hash32> = self.best.iter().rev().take(3).copied().collect();
        if out.last() != self.best.first() {
            out.push(self.best[0]);
        }
        out
    }

    /// The header of the best-chain block at `height`, parsed from what was received (`None` below the checkpoint, above the
    /// tip, or if it cannot be read).
    pub fn header_at(&self, height: u32) -> Option<BlockHeader> {
        let node = self.nodes.get(&self.hash_at(height)?)?;
        if node.raw.is_empty() {
            return None; // the checkpoint block itself is known by hash only
        }
        BlockHeader::parse(&mut crate::wire::Cursor::new(&node.raw), self.params).ok()
    }

    /// The headers of the best chain above `height` (the checkpoint or later), as received.
    pub fn headers_above(&self, height: u32) -> impl Iterator<Item = &[u8]> {
        let skip = height.saturating_sub(self.base_height) as usize + 1;
        self.best.iter().skip(skip).map(|h| self.nodes[h].raw.as_slice())
    }

    /// The checkpoint the chain starts from.
    pub fn base_hash(&self) -> Hash32 {
        self.best[0]
    }

    /// Number of headers held, including forks and the root.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// The time timelocks are compared with at the tip: the median of the last 11 blocks, or the tip's own time while fewer are known.
    pub fn chain_time(&self) -> u32 {
        self.chain_time_at(&self.tip_hash()).unwrap_or(0)
    }

    /// The same for the block `hash` (`None` if unknown).
    pub fn chain_time_at(&self, hash: &Hash32) -> Option<u32> {
        let node = self.nodes.get(hash)?;
        Some(self.median_time_past(hash).or(node.time).unwrap_or(0))
    }

    /// Median time of the 11 blocks ending at `hash`; `None` until we know all 11.
    fn median_time_past(&self, hash: &Hash32) -> Option<u32> {
        let mut times = Vec::with_capacity(MEDIAN_SPAN);
        let mut cur = self.nodes.get(hash);
        while let Some(n) = cur {
            if times.len() == MEDIAN_SPAN {
                break;
            }
            if let Some(t) = n.time {
                times.push(t);
            }
            cur = self.nodes.get(&n.prev);
        }
        // with fewer than 11 known (the older ones are before our root) the true median is unknowable
        if times.len() < MEDIAN_SPAN {
            return None;
        }
        times.sort_unstable();
        Some(times[times.len() / 2])
    }

    fn ancestor(&self, hash: &Hash32, steps: u32) -> Option<&Node> {
        let mut n = self.nodes.get(hash)?;
        for _ in 0..steps {
            n = self.nodes.get(&n.prev)?;
        }
        Some(n)
    }

    /// Checks one header against its parent. `now` is our clock in Unix seconds. `work_checked`: its proof of work was
    /// already found to be good (`leading_with_work`).
    fn validate(&self, hdr: &BlockHeader, parent_hash: &Hash32, now: u32, work_checked: bool) -> Result<(), SpvError> {
        let p = self.params;
        if let Some(mtp) = self.median_time_past(parent_hash)
            && hdr.time <= mtp
        {
            return Err(SpvError::Invalid("a header's time is not after the median of the blocks before it".into()));
        }
        if hdr.time as u64 > now as u64 + MAX_FUTURE_SECS as u64 {
            return Err(SpvError::Invalid("a header's time is more than 2 hours in the future".into()));
        }
        if p.pow.is_none() {
            return Ok(());
        }
        // proof of work: the target is in range and the scrypt hash meets it
        if !work_checked && !pow::check_pow(p, &hdr.serialize(), hdr.bits) {
            return Err(SpvError::Invalid("a header does not have enough proof of work".into()));
        }
        // the target obeys the retarget rule, where we have the older headers to apply it
        let parent = &self.nodes[parent_hash];
        let (Some(time), Some(bits)) = (parent.time, parent.bits) else { return Ok(()) };
        let last = Prev { height: parent.height, time, bits };
        let interval = p.pow_retarget_timespan_secs / p.target_block_secs;
        let back = pow::window_back(p, parent.height, interval);
        let first_time = if (parent.height + 1).is_multiple_of(interval) { self.ancestor(parent_hash, back).and_then(|n| n.time) } else { None };
        let walk_back = || {
            // litecoin pow.cpp:30-34: the last difficulty that was not a minimum-difficulty exception
            let mut n = parent;
            while !n.height.is_multiple_of(interval) && n.bits == Some(p.pow_limit_bits) {
                match self.nodes.get(&n.prev) {
                    Some(prev) if prev.bits.is_some() => n = prev,
                    _ => break,
                }
            }
            n.bits.unwrap_or(p.pow_limit_bits)
        };
        match pow::next_work_required(p, &last, hdr.time, first_time, walk_back) {
            Some(expected) if expected != hdr.bits => Err(SpvError::Invalid(format!("a header has difficulty {:08x} where the chain requires {expected:08x}", hdr.bits))),
            _ => Ok(()),
        }
    }

    /// Adds headers in order. The headers before a bad one stay added. A header whose parent we do not have
    /// (or that forks below our checkpoint) is an error.
    pub fn add_headers(&mut self, headers: &[BlockHeader], now: u32) -> Result<ChainUpdate, SpvError> {
        self.add(headers, now, false)
    }

    /// `add_headers` for the many headers saved by an earlier run. They pass the same checks, but the slow one, the proof of
    /// work, runs on several processor cores at once, so that dexd starts sooner.
    pub fn add_saved_headers(&mut self, headers: &[BlockHeader], now: u32) -> Result<(), SpvError> {
        let good = leading_with_work(self.params, headers);
        self.add(&headers[..good], now, true)?;
        // the first bad one is refused in the ordinary way, and nothing after it is added
        self.add(&headers[good..], now, false).map(drop)
    }

    fn add(&mut self, headers: &[BlockHeader], now: u32, work_checked: bool) -> Result<ChainUpdate, SpvError> {
        let old_tip = self.tip_hash();
        let mut update = ChainUpdate::default();
        let mut failure = None;
        for hdr in headers {
            let hash = hdr.hash();
            if self.nodes.contains_key(&hash) {
                continue;
            }
            if self.params.invalid_blocks.iter().any(|(_, bad)| *bad == hash) {
                failure = Some(SpvError::Invalid("a header is a block the chain's rules reject (it is on the list of invalid blocks)".into()));
                break;
            }
            let Some(parent) = self.nodes.get(&hdr.prev) else {
                failure = Some(SpvError::Invalid("a header does not connect to any header we know".into()));
                break;
            };
            if let Err(e) = self.validate(hdr, &hdr.prev, now, work_checked) {
                failure = Some(e);
                break;
            }
            let work = parent.work + if self.params.pow.is_some() { U256::from_compact(hdr.bits).map_or(0, |t| U256::work(&t)) } else { 1 };
            self.nodes.insert(hash, Node { prev: hdr.prev, height: parent.height + 1, time: Some(hdr.time), bits: Some(hdr.bits), work, raw: hdr.serialize() });
            update.added += 1;
            if work > self.nodes[&self.tip_hash()].work {
                self.set_best(hash);
            }
        }
        (update.new_tip, update.reorg) = self.changes_since(&old_tip);
        match failure {
            Some(e) => Err(e),
            None => Ok(update),
        }
    }

    /// How the best tip moved since it was `old_tip`: whether it changed at all, and the reorg if the old tip left the
    /// best chain.
    pub fn changes_since(&self, old_tip: &Hash32) -> (bool, Option<Reorg>) {
        let new_tip = self.tip_hash();
        if new_tip == *old_tip {
            return (false, None);
        }
        // the old tip is no longer on the best chain: find where the branches split
        let reorg = (self.contains(old_tip) && !self.on_best_chain(old_tip)).then(|| Reorg { fork_height: self.fork_height(old_tip), old_tip: *old_tip, new_tip });
        (true, reorg)
    }

    /// The block `steps` blocks before `hash` (`None` if we do not have it).
    fn ancestor_hash(&self, hash: &Hash32, steps: u32) -> Option<Hash32> {
        let mut cur = *hash;
        for _ in 0..steps {
            cur = self.nodes.get(&cur)?.prev;
        }
        self.nodes.contains_key(&cur).then_some(cur)
    }

    /// Are `a` and `b` on one line, one an ancestor of the other (or the same block)? False if either is unknown.
    pub fn same_line(&self, a: &Hash32, b: &Hash32) -> bool {
        let (Some(ha), Some(hb)) = (self.height_of(a), self.height_of(b)) else { return false };
        if ha >= hb { self.ancestor_hash(a, ha - hb) == Some(*b) } else { self.ancestor_hash(b, hb - ha) == Some(*a) }
    }

    /// How many distinct network groups agree with the branch ending at `hash`: `served` holds each peer's group and the
    /// newest block it delivered, and a group agrees when one of its blocks is on the same line as `hash`.
    pub fn groups_agreeing(&self, served: &[(u64, Hash32)], hash: &Hash32) -> usize {
        let mut groups: Vec<u64> = served.iter().filter(|(_, s)| self.same_line(s, hash)).map(|(g, _)| *g).collect();
        groups.sort_unstable();
        groups.dedup();
        groups.len()
    }

    /// Proof-of-stake chains: makes the best chain the branch the most network groups agree with (see
    /// `groups_agreeing`), not the longest, so one peer that invents a longer branch cannot take over. Ties go to a branch
    /// on the line of our tip, then to the higher block. The tip never moves back along its own line (a group still a block
    /// behind does not undo the newest block). Returns whether the best tip changed.
    pub fn select_by_support(&mut self, served: &[(u64, Hash32)]) -> bool {
        let tip = self.tip_hash();
        let mut tips: Vec<Hash32> = served.iter().map(|(_, h)| *h).filter(|h| self.nodes.contains_key(h)).collect();
        tips.sort_unstable();
        tips.dedup();
        let Some(chosen) = tips.into_iter().map(|t| (self.groups_agreeing(served, &t), self.same_line(&t, &tip), self.nodes[&t].height, t)).max_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then(b.3.cmp(&a.3))).map(|c| c.3) else {
            return false;
        };
        let behind_on_our_line = self.height_of(&chosen) <= Some(self.tip_height()) && self.same_line(&chosen, &tip);
        if chosen == tip || behind_on_our_line {
            return false;
        }
        self.set_best(chosen);
        true
    }

    /// How much of the best chain the branch ending at `hash` supports: its own height if it is on the best chain,
    /// otherwise the height of the block where it splits off. `None` if the block is unknown.
    pub fn support_height(&self, hash: &Hash32) -> Option<u32> {
        self.nodes.contains_key(hash).then(|| self.fork_height(hash))
    }

    /// Height of the last block shared by the best chain and the branch ending at `other`.
    fn fork_height(&self, other: &Hash32) -> u32 {
        let mut n = other;
        loop {
            if self.on_best_chain(n) {
                return self.nodes[n].height;
            }
            match self.nodes.get(&self.nodes[n].prev) {
                Some(_) => n = &self.nodes[n].prev,
                None => return self.base_height,
            }
        }
    }

    /// Makes `tip` the end of the best chain, rebuilding the height index back to the common block.
    fn set_best(&mut self, tip: Hash32) {
        let mut branch = Vec::new();
        let mut cur = tip;
        loop {
            let n = &self.nodes[&cur];
            if n.height <= self.base_height || self.hash_at(n.height) == Some(cur) {
                self.best.truncate((n.height - self.base_height) as usize + 1);
                break;
            }
            branch.push(cur);
            cur = n.prev;
        }
        branch.reverse();
        self.best.extend(branch);
    }
}

/// How many headers at the front have enough proof of work, checked on several threads. None are claimed for chains without
/// proof of work: there is nothing to check there.
fn leading_with_work(p: &ChainParams, headers: &[BlockHeader]) -> usize {
    if p.pow.is_none() || headers.is_empty() {
        return 0;
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let size = headers.len().div_ceil(threads);
    std::thread::scope(|s| {
        let parts: Vec<_> = headers.chunks(size).map(|part| (part.len(), s.spawn(move || part.iter().take_while(|h| pow::check_pow(p, &h.serialize(), h.bits)).count()))).collect();
        let mut good = 0;
        for (len, part) in parts {
            let n = part.join().unwrap_or(0);
            good += n;
            if n < len {
                break;
            }
        }
        good
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::params;
    use dex_types::{CoinId, Network};

    const NOW: u32 = 2_000_000_000;

    fn child(prev: &Hash32, time: u32, bits: u32, nonce: u32) -> BlockHeader {
        BlockHeader { version: 4, prev: *prev, merkle_root: [nonce as u8; 32], time, bits, nonce, accumulator: None }
    }

    /// Finds a nonce for which the scrypt PoW passes (regtest target: about half of all hashes) or, if `valid`
    /// is false, one for which it fails.
    fn mined(p: &ChainParams, prev: &Hash32, time: u32, bits: u32, valid: bool) -> BlockHeader {
        (0..1000).map(|n| child(prev, time, bits, n)).find(|h| pow::check_pow(p, &h.serialize(), bits) == valid).unwrap()
    }

    fn pos_chain() -> (HeaderChain, Vec<BlockHeader>) {
        let p = params(CoinId::Rdd, Network::Regtest).unwrap();
        let mut c = HeaderChain::new(p, 100, [9; 32]);
        let mut hs = Vec::new();
        let mut prev = [9; 32];
        for i in 0..5 {
            let h = child(&prev, 1_000 + 60 * i, 0x207fffff, i);
            prev = h.hash();
            hs.push(h);
        }
        assert_eq!(c.add_headers(&hs, NOW).unwrap(), ChainUpdate { added: 5, reorg: None, new_tip: true });
        (c, hs)
    }

    #[test]
    fn extends_and_indexes_the_best_chain() {
        let (c, hs) = pos_chain();
        assert_eq!(c.tip_height(), 105);
        assert_eq!(c.tip_hash(), hs[4].hash());
        assert_eq!(c.hash_at(100), Some([9; 32]));
        assert_eq!(c.hash_at(103), Some(hs[2].hash()));
        assert_eq!(c.hash_at(99), None);
        assert_eq!(c.hash_at(106), None);
        let loc = c.locator();
        assert_eq!(loc[0], hs[4].hash());
        assert_eq!(*loc.last().unwrap(), [9; 32], "the locator always ends at the root");
    }

    #[test]
    fn locator_thins_out_on_long_chains() {
        let p = params(CoinId::Rdd, Network::Regtest).unwrap();
        let mut c = HeaderChain::new(p, 0, [9; 32]);
        let mut prev = [9; 32];
        let hs: Vec<_> = (0..300u32).map(|i| { let h = child(&prev, 1_000 + 60 * i, 0x207fffff, i); prev = h.hash(); h }).collect();
        c.add_headers(&hs, NOW).unwrap();
        let loc = c.locator();
        assert!(loc.len() < 25, "{}", loc.len());
        assert_eq!(loc[0], c.tip_hash());
        assert_eq!(&loc[..10], &(0..10).map(|i| c.hash_at(300 - i).unwrap()).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn the_short_locator_is_the_newest_blocks_and_the_root() {
        let (c, _) = pos_chain();
        let (full, short) = (c.locator(), c.short_locator());
        assert_eq!(short[..3], full[..3]);
        assert_eq!((short.len(), short.last()), (4, full.last()));
        let fresh = HeaderChain::new(params(CoinId::Rdd, Network::Regtest).unwrap(), 0, [9; 32]);
        assert_eq!(fresh.short_locator(), vec![[9; 32]], "the root is not named twice");
    }

    #[test]
    fn repeats_are_ignored_and_orphans_refused() {
        let (mut c, hs) = pos_chain();
        assert_eq!(c.add_headers(&hs, NOW).unwrap(), ChainUpdate::default());
        let orphan = child(&[0x55; 32], 5_000, 0x207fffff, 1);
        assert!(c.add_headers(&[orphan], NOW).is_err());
        assert_eq!(c.tip_height(), 105);
    }

    #[test]
    fn longer_fork_reorgs_and_shorter_does_not() {
        let (mut c, hs) = pos_chain();
        // a fork from height 102 (hs[1]) with two blocks: shorter than the best chain
        let f1 = child(&hs[1].hash(), 9_000, 0x207fffff, 100);
        let f2 = child(&f1.hash(), 9_060, 0x207fffff, 101);
        let u = c.add_headers(&[f1.clone(), f2.clone()], NOW).unwrap();
        assert_eq!((u.added, u.reorg.clone(), u.new_tip), (2, None, false));
        assert_eq!(c.tip_hash(), hs[4].hash());
        assert!(!c.on_best_chain(&f2.hash()));
        // two more blocks make it longer: reorg, with the fork point at height 102
        let f3 = child(&f2.hash(), 9_120, 0x207fffff, 102);
        let f4 = child(&f3.hash(), 9_180, 0x207fffff, 103);
        let u = c.add_headers(&[f3, f4.clone()], NOW).unwrap();
        assert_eq!(u.reorg, Some(Reorg { fork_height: 102, old_tip: hs[4].hash(), new_tip: f4.hash() }));
        assert_eq!(c.tip_hash(), f4.hash());
        assert_eq!(c.tip_height(), 106);
        assert_eq!(c.hash_at(102), Some(hs[1].hash()));
        assert_eq!(c.hash_at(103), Some(f1.hash()));
        assert!(!c.on_best_chain(&hs[4].hash()));
        // a fork from below the checkpoint cannot connect
        assert!(c.add_headers(&[child(&[1; 32], 9_000, 0x207fffff, 1)], NOW).is_err());
    }

    #[test]
    fn timestamp_rules() {
        let (mut c, hs) = pos_chain();
        // extend to 11 known blocks first, then the median is checked
        let mut tip = hs[4].hash();
        for i in 5..11u32 {
            let h = child(&tip, 1_000 + 60 * i, 0x207fffff, i);
            tip = h.hash();
            c.add_headers(&[h], NOW).unwrap();
        }
        // times: 1000, 1060, ..., 1600; the median of those 11 is 1300
        assert!(c.add_headers(&[child(&tip, 1_300, 0x207fffff, 50)], NOW).is_err(), "equal to the median is too old");
        assert!(c.add_headers(&[child(&tip, 1_301, 0x207fffff, 51)], NOW).is_ok(), "one second after the median is fine, even if before the parent");
        assert!(c.add_headers(&[child(&tip, NOW + MAX_FUTURE_SECS + 1, 0x207fffff, 52)], NOW).is_err(), "too far ahead of our clock");
        assert!(c.add_headers(&[child(&tip, NOW + MAX_FUTURE_SECS, 0x207fffff, 53)], NOW).is_ok());
    }

    #[test]
    fn a_bad_header_keeps_the_good_ones_before_it() {
        let (mut c, hs) = pos_chain();
        let good = child(&hs[4].hash(), 1_300, 0x207fffff, 60);
        let bad = child(&good.hash(), 1, 0x207fffff, 61); // the median is unknown this early, so use a bad link instead
        let bad = BlockHeader { prev: [0x77; 32], ..bad };
        assert!(c.add_headers(&[good.clone(), bad], NOW).is_err());
        assert_eq!(c.tip_hash(), good.hash());
    }

    #[test]
    fn scrypt_chain_checks_work_and_difficulty() {
        let p = params(CoinId::Ltc, Network::Regtest).unwrap();
        let mut c = HeaderChain::new(p, 0, [7; 32]);
        let bits = p.pow_limit_bits;
        let a = mined(p, &[7; 32], 1_000, bits, true);
        // the first header after the checkpoint: bits are accepted as claimed, but the proof of work is checked
        assert!(c.add_headers(&[mined(p, &[7; 32], 1_000, bits, false)], NOW).is_err(), "not enough work");
        c.add_headers(std::slice::from_ref(&a), NOW).unwrap();
        // a second header: regtest never retargets and every block here is minimum difficulty, so other bits are refused
        let harder = 0x2070_0000; // a valid target, slightly harder than the limit
        assert!(c.add_headers(&[mined(p, &a.hash(), 1_100, harder, true)], NOW).is_err(), "bits must follow the rule");
        let b = mined(p, &a.hash(), 1_100, bits, true);
        c.add_headers(std::slice::from_ref(&b), NOW).unwrap();
        assert_eq!(c.tip_hash(), b.hash());
        // bits easier than the chain limit are refused whatever the hash
        assert!(c.add_headers(&[mined(p, &b.hash(), 1_200, 0x2100_ffff, false)], NOW).is_err());
    }

    #[test]
    fn saved_headers_are_checked_as_strictly_as_new_ones() {
        let p = params(CoinId::Ltc, Network::Regtest).unwrap();
        let bits = p.pow_limit_bits;
        let mut prev = [7; 32];
        let mut hs = Vec::new();
        for i in 0..40 {
            hs.push(mined(p, &prev, 1_000 + i * 100, bits, true));
            prev = hs.last().unwrap().hash();
        }
        let mut c = HeaderChain::new(p, 0, [7; 32]);
        c.add_saved_headers(&hs, NOW).unwrap();
        assert_eq!((c.tip_height(), c.tip_hash()), (40, prev));
        // wherever one without enough work stands, it and all after it are left out
        for bad in [0, 1, 17, 39] {
            let mut damaged = hs.clone();
            damaged[bad] = mined(p, &hs[bad].prev, hs[bad].time, bits, false);
            let mut c = HeaderChain::new(p, 0, [7; 32]);
            assert!(c.add_saved_headers(&damaged, NOW).is_err());
            assert_eq!(c.tip_height(), bad as u32);
        }
        // enough work, but not the difficulty the chain requires
        let mut c = HeaderChain::new(p, 0, [7; 32]);
        let harder = mined(p, &hs[0].hash(), 1_100, 0x2070_0000, true);
        assert!(c.add_saved_headers(&[hs[0].clone(), harder], NOW).is_err());
        assert_eq!(c.tip_height(), 1);
        assert_eq!(leading_with_work(p, &[]), 0);
    }

    #[test]
    fn a_block_on_the_invalid_list_is_refused_and_nothing_connects_to_it() {
        let base = params(CoinId::Rdd, Network::Regtest).unwrap();
        let root = [9u8; 32];
        let mk = |prev: &Hash32, n: u32| BlockHeader { version: 4, prev: *prev, merkle_root: [n as u8; 32], time: 1_000 + n, bits: 0x207fffff, nonce: n, accumulator: None };
        let good = mk(&root, 1);
        let bad = mk(&good.hash(), 2);
        let child = mk(&bad.hash(), 3);
        let listed: &'static [(u32, Hash32)] = Box::leak(vec![(102, bad.hash())].into_boxed_slice());
        let p: &'static ChainParams = Box::leak(Box::new(ChainParams { invalid_blocks: listed, ..*base }));
        let mut c = HeaderChain::new(p, 100, root);
        let err = c.add_headers(&[good.clone(), bad.clone(), child.clone()], NOW).unwrap_err();
        assert!(err.to_string().contains("invalid"), "{err}");
        assert_eq!(c.tip_height(), 101, "the block before the bad one stays");
        // the block built on it has no parent to connect to, even sent by itself later
        assert!(c.add_headers(&[child], NOW).is_err());
        assert_eq!(c.tip_height(), 101);
        // an alternative block at the same height is fine
        let other = mk(&good.hash(), 7);
        c.add_headers(&[other.clone()], NOW).unwrap();
        c.add_headers(&[mk(&other.hash(), 8)], NOW).unwrap();
        assert_eq!(c.tip_height(), 103);
    }
}
