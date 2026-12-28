//! The node's network identity: an ed25519 key kept in `p2p.key`, owner-only, created on first run and never
//! overwritten. It is not derived from the wallet.

use crate::NetError;
use bitcoin::hashes::{Hash, sha256};
use libp2p::PeerId;
use libp2p::identity::Keypair;
use std::io::Write;
use std::path::Path;
use zeroize::Zeroizing;

/// Crockford's base 32: no I, L, O or U, so nothing in it is mistaken for something else.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn check_letter(first: &str) -> char {
    LETTERS[usize::from(sha256::Hash::hash(first.as_bytes()).to_byte_array()[0] & 31)] as char
}

/// The short code people know a dexd by: `K7QF-2M9X-4TRB-8WHC`. 75 bits of a hash of its peer id, too many to make another
/// dexd with the same code, and a last letter that gives most typing mistakes away.
pub fn code_of(peer: &PeerId) -> String {
    let mut data = b"dexd code 1".to_vec();
    data.extend_from_slice(&peer.to_bytes());
    let hash = sha256::Hash::hash(&data).to_byte_array();
    let bits = hash[..10].iter().fold(0u128, |n, b| n << 8 | u128::from(*b));
    let mut code: String = (0..15).map(|i| LETTERS[(bits >> (75 - 5 * i)) as usize & 31] as char).collect();
    code.push(check_letter(&code));
    grouped(&code)
}

fn grouped(code: &str) -> String {
    code.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// A code as someone typed or pasted it (small letters, no dashes, O for 0), or a whole peer id, as the code. `None` if it
/// is neither, or has a typing mistake.
pub fn parse_code(text: &str) -> Option<String> {
    let text = text.trim();
    if let Ok(peer) = text.parse::<PeerId>() {
        return Some(code_of(&peer));
    }
    let mut code = String::new();
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !c.is_ascii() || !LETTERS.contains(&(c as u8)) || code.len() == 16 {
            return None;
        }
        code.push(c);
    }
    (code.len() == 16 && check_letter(&code[..15]) == code.chars().last()?).then(|| grouped(&code))
}

/// The identity as bytes, for a backup. They are a secret.
pub fn key_bytes(key: &Keypair) -> Result<Zeroizing<Vec<u8>>, NetError> {
    key.to_protobuf_encoding().map(Zeroizing::new).map_err(|e| NetError::Start(format!("the identity cannot be read: {e}")))
}

/// Puts the identity `bytes` (from `key_bytes`) in place of the one in `path`, for the next start. The one that was there is
/// kept beside it, under its own code. Returns the new identity.
pub fn replace_key(path: &Path, bytes: &[u8]) -> Result<PeerId, NetError> {
    let err = |e: &dyn std::fmt::Display| NetError::Start(format!("identity file {}: {e}", path.display()));
    let new = Keypair::from_protobuf_encoding(bytes).map_err(|e| err(&e))?.public().to_peer_id();
    let old = load_or_create_key(path)?;
    let old_id = old.public().to_peer_id();
    if old_id == new {
        return Ok(new);
    }
    let kept = path.with_file_name(format!("p2p.key.{}", code_of(&old_id)));
    if !kept.exists() {
        // a copy, so that there is a whole identity in `path` at every moment
        let part = path.with_extension("key.kept");
        write_owner_only(&part, &key_bytes(&old)?).and_then(|_| std::fs::rename(&part, &kept)).map_err(|e| err(&e))?;
    }
    let part = path.with_extension("key.new");
    write_owner_only(&part, bytes).and_then(|_| std::fs::rename(&part, path)).map_err(|e| err(&e))?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| err(&e))?;
    }
    Ok(new)
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

pub fn load_or_create_key(path: &Path) -> Result<Keypair, NetError> {
    let err = |e: &dyn std::fmt::Display| NetError::Start(format!("identity file {}: {e}", path.display()));
    match std::fs::read(path) {
        Ok(bytes) => Keypair::from_protobuf_encoding(&bytes).map_err(|e| err(&format!("damaged ({e}); move it away to make a new identity"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = Keypair::generate_ed25519();
            let bytes = key.to_protobuf_encoding().map_err(|e| err(&e))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| err(&e))?;
            }
            // written to a temporary file first and linked into place, so an existing key is never replaced
            let tmp = path.with_extension("key.tmp");
            write_owner_only(&tmp, &bytes).map_err(|e| err(&e))?;
            // Android refuses apps hard links; `rename` is atomic too, and there was no file here a moment ago (one app
            // process is the only writer)
            #[cfg(target_os = "android")]
            std::fs::rename(&tmp, path).map_err(|e| err(&e))?;
            #[cfg(not(target_os = "android"))]
            std::fs::hard_link(&tmp, path).map_err(|e| err(&e))?;
            let _ = std::fs::remove_file(&tmp);
            Ok(key)
        }
        Err(e) => Err(err(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_the_same_every_time_and_forgives_how_it_is_typed() {
        let peer: PeerId = "12D3KooWCQhL3MbNfM5y5sBnrzCGbSzZvXcWNRBLvJdCgzYEfsmZ".parse().unwrap_or_else(|_| Keypair::ed25519_from_bytes([7; 32]).unwrap().public().to_peer_id());
        let code = code_of(&peer);
        assert_eq!(code.len(), 19, "{code}");
        assert_eq!(parse_code(&code).as_deref(), Some(code.as_str()));
        let loose = format!("  {} ", code.to_lowercase().replace('-', " ").replace('0', "o").replace('1', "l"));
        assert_eq!(parse_code(&loose).as_deref(), Some(code.as_str()));
        assert_eq!(parse_code(&peer.to_string()).as_deref(), Some(code.as_str()), "a whole peer id will do too");
        assert_eq!(parse_code(&code[..18]), None);
        assert_eq!(parse_code(&format!("{code}A")), None);
        assert_eq!(parse_code("U777-7777-7777-7777"), None);
        assert_eq!(parse_code(""), None);
        assert_eq!(parse_code("ééééééééé"), None);
    }

    /// Codes are saved and told to other people: they must never change.
    #[test]
    fn codes_never_change() {
        let peer = Keypair::ed25519_from_bytes([7; 32]).unwrap().public().to_peer_id();
        assert_eq!(code_of(&peer), "TV52-9Q6X-VJ4D-AX9E");
    }

    #[test]
    fn most_typing_mistakes_are_noticed() {
        let code = code_of(&Keypair::ed25519_from_bytes([9; 32]).unwrap().public().to_peer_id());
        let (mut tried, mut passed) = (0, 0);
        for i in (0..19).filter(|i| code.as_bytes()[*i] != b'-') {
            for l in LETTERS.iter().filter(|l| **l != code.as_bytes()[i]) {
                let mut b = code.clone().into_bytes();
                b[i] = *l;
                tried += 1;
                passed += u32::from(parse_code(std::str::from_utf8(&b).unwrap()).is_some());
            }
        }
        assert!(passed * 15 < tried, "{passed} of {tried}");
    }

    #[test]
    fn a_restored_identity_takes_over_and_the_old_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p2p.key");
        let before = load_or_create_key(&path).unwrap();
        let other = Keypair::generate_ed25519();
        let new = replace_key(&path, &key_bytes(&other).unwrap()).unwrap();
        assert_eq!(new, other.public().to_peer_id());
        assert_eq!(load_or_create_key(&path).unwrap().public().to_peer_id(), new);
        let kept = dir.path().join(format!("p2p.key.{}", code_of(&before.public().to_peer_id())));
        assert_eq!(load_or_create_key(&kept).unwrap().public(), before.public());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "nothing half-written is left");
        // the same again changes nothing, and nonsense is refused with everything as it was
        replace_key(&path, &key_bytes(&other).unwrap()).unwrap();
        assert!(replace_key(&path, b"nonsense").is_err());
        assert_eq!(load_or_create_key(&path).unwrap().public().to_peer_id(), new);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        #[cfg(unix)]
        for f in [&path, &kept] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
