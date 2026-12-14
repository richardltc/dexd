//! The header chain kept on disk, so a restart continues where it stopped instead of downloading everything again.
//!
//! Nothing in the file is trusted: on start every header goes through the same checks as one from a peer, and a
//! file that does not fit (another checkpoint, damage) is ignored.

use crate::header::BlockHeader;
use crate::wire::Cursor;
use dex_chain::ChainParams;
use dex_chain::params::Hash32;
use std::path::Path;

const MAGIC: &[u8; 4] = b"DXH1";

/// Writes the headers that follow the checkpoint `base`, atomically (a crash never leaves half a file).
pub fn save(path: &Path, base: &Hash32, headers: &[Vec<u8>]) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(36 + headers.len() * 81);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(base);
    for h in headers {
        // headers are 80 or 112 bytes
        out.push(h.len() as u8);
        out.extend_from_slice(h);
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &out)?;
    std::fs::rename(&tmp, path)
}

/// Reads the saved headers. Empty if the file is missing, damaged, or was written for another checkpoint.
pub fn load(path: &Path, params: &ChainParams, base: &Hash32) -> Vec<BlockHeader> {
    let Ok(data) = std::fs::read(path) else { return vec![] };
    if data.len() < 36 || &data[..4] != MAGIC || data[4..36] != base[..] {
        return vec![];
    }
    let mut rest = &data[36..];
    let mut out = Vec::new();
    while let Some((&len, tail)) = rest.split_first() {
        let Some(raw) = tail.get(..len as usize) else { break };
        let mut c = Cursor::new(raw);
        match BlockHeader::parse(&mut c, params) {
            Ok(h) => out.push(h),
            Err(_) => break,
        }
        rest = &tail[len as usize..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_types::{CoinId, Network};

    fn header(prev: Hash32, nonce: u32) -> BlockHeader {
        BlockHeader { version: 1, prev, merkle_root: [2; 32], time: 1_700_000_000, bits: 0x207fffff, nonce, accumulator: None }
    }

    #[test]
    fn headers_survive_a_round_trip_and_bad_files_are_ignored() {
        let p = dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.bin");
        let base = [9u8; 32];
        let a = header(base, 1);
        let b = header(a.hash(), 2);
        save(&path, &base, &[a.serialize(), b.serialize()]).unwrap();
        assert_eq!(load(&path, p, &base), vec![a.clone(), b]);
        assert!(load(&path, p, &[8u8; 32]).is_empty(), "another checkpoint");
        assert!(load(&dir.path().join("missing"), p, &base).is_empty());
        // damage after the first header keeps the first
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(36 + 81 + 10);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(load(&path, p, &base), vec![a]);
        std::fs::write(&path, b"junk").unwrap();
        assert!(load(&path, p, &base).is_empty());
    }
}
