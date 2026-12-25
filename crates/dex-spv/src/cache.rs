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

/// A whole file: the headers that follow the checkpoint `base`.
pub fn whole<'a>(base: &Hash32, headers: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(36 + headers.size_hint().0 * 113);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(base);
    put(&mut out, headers);
    out
}

/// The part of a file that holds `headers`, to add to the end of one.
pub fn part<'a>(headers: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    put(&mut out, headers);
    out
}

fn put<'a>(out: &mut Vec<u8>, headers: impl Iterator<Item = &'a [u8]>) {
    for h in headers {
        // headers are 80 or 112 bytes
        out.push(h.len() as u8);
        out.extend_from_slice(h);
    }
}

/// Writes a whole file, atomically (a crash never leaves half a file).
pub fn write(path: &Path, whole: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, whole)?;
    std::fs::rename(&tmp, path)
}

/// Adds to the end of a file that is there already. A crash can leave the last header half written: `load` stops
/// before it, and the first save after a start writes the whole file again.
pub fn append(path: &Path, part: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(path)?.write_all(part)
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
        let (ra, rb) = (a.serialize(), b.serialize());
        assert!(append(&path, &ra).is_err(), "only a file that is there can be added to");
        write(&path, &whole(&base, [ra.as_slice()].into_iter())).unwrap();
        append(&path, &part([rb.as_slice()].into_iter())).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), whole(&base, [ra.as_slice(), rb.as_slice()].into_iter()), "the same as written in one go");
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
