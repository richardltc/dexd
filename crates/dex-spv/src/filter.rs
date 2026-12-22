//! Compact block filters (BIP157/158): a short summary of each block's scripts, so that only the blocks that may
//! touch the wallet are downloaded.
//!
//! A filter is not committed in its block, so a peer can lie by leaving something out. Two guards: several peers
//! must give the same filter hashes before any filter is believed, and blocks that could hold a swap contract are
//! never skipped (see `ScanState::contract_floor`), because missing the other side's claim there could lose coins.

use bitcoin::ScriptBuf;
use bitcoin::bip158::BlockFilter;
use bitcoin::hashes::{Hash, sha256d};
use dex_chain::params::Hash32;

/// The most blocks one `getcfilters` may ask for (BIP157).
pub const MAX_FILTERS: usize = 1000;

/// What a peer says the filters of a run of blocks are: the filter header before the first, and each filter's hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterHashes {
    pub previous_header: Hash32,
    pub hashes: Vec<Hash32>,
}

/// What enough peers say, if every one that answered says the same; `None` when too few answered or any differs.
pub fn agreed<'a>(answers: impl ExactSizeIterator<Item = &'a FilterHashes>, needed: usize) -> Option<FilterHashes> {
    let count = answers.len();
    let mut answers = answers;
    let first = answers.next()?;
    (count >= needed && answers.all(|a| a == first)).then(|| first.clone())
}

/// Is this the filter the peers agreed on?
pub fn is_the_filter(content: &[u8], agreed: &Hash32) -> bool {
    sha256d::Hash::hash(content).to_byte_array() == *agreed
}

/// May the block hold a payment to, or a spend from, one of these scripts? False positives are rare; a filter that
/// cannot be read counts as a match, so that the block itself is looked at.
pub fn may_touch(content: &[u8], block: &Hash32, scripts: &[ScriptBuf]) -> bool {
    // the library answers "no match" when even the element count is unreadable
    if crate::wire::Cursor::new(content).varint().is_err() {
        return true;
    }
    BlockFilter::new(content).match_any(&bitcoin::BlockHash::from_byte_array(*block), scripts.iter().map(|s| s.as_bytes())).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    // BIP158 test vector: testnet3 genesis block, its basic filter, and the one script it holds.
    const BLOCK: &str = "000000000933ea01ad0ee984209779baaec3ced90fa3f408719526f8d77f4943";
    const FILTER: &str = "019dfca8";
    const SCRIPT: &str = "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn the_official_vector_matches_its_script_and_not_another() {
        let mut block: Hash32 = unhex(BLOCK).try_into().unwrap();
        block.reverse();
        let filter = unhex(FILTER);
        let mine = ScriptBuf::from_bytes(unhex(SCRIPT));
        let other = ScriptBuf::from_bytes(vec![0x51; 22]);
        assert!(may_touch(&filter, &block, std::slice::from_ref(&mine)));
        assert!(may_touch(&filter, &block, &[other.clone(), mine]));
        assert!(!may_touch(&filter, &block, &[other]));
    }

    #[test]
    fn a_filter_that_cannot_be_read_counts_as_a_match() {
        assert!(may_touch(&[0xfd], &[0; 32], &[ScriptBuf::from_bytes(vec![0x51])]));
    }

    #[test]
    fn filters_are_believed_only_when_enough_peers_say_the_same() {
        let a = FilterHashes { previous_header: [1; 32], hashes: vec![[2; 32], [3; 32]] };
        let other_hash = FilterHashes { hashes: vec![[2; 32], [4; 32]], ..a.clone() };
        let other_history = FilterHashes { previous_header: [9; 32], ..a.clone() };
        assert_eq!(agreed([&a, &a].into_iter(), 2), Some(a.clone()));
        assert_eq!(agreed([&a].into_iter(), 2), None, "one peer alone is not believed");
        assert_eq!(agreed([&a, &a, &other_hash].into_iter(), 2), None, "a single different answer is enough to refuse");
        assert_eq!(agreed([&a, &other_history].into_iter(), 2), None);
        assert_eq!(agreed([].into_iter(), 1), None);
    }

    #[test]
    fn a_filter_is_checked_against_its_agreed_hash() {
        let agreed = sha256d::Hash::hash(b"filter").to_byte_array();
        assert!(is_the_filter(b"filter", &agreed));
        assert!(!is_the_filter(b"another", &agreed));
    }
}
