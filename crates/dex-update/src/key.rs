//! The public keys whose signatures make a release installable. A release is accepted only if its `SHA256SUMS` file
//! carries a valid signature (`SHA256SUMS.sig`) from one of these.
//!
//! Empty until the project's release key has been made (`./build.sh --make-key`, which prints the line to put here).
//! While this list is empty dexd still tells you a newer version exists, but refuses to install anything: it could
//! not tell a real release from a fake one. Keys are only ever added (a second key lets the first be retired later).
//! Each is 64 hex characters (an ed25519 public key).

pub const KEYS_HEX: &[&str] = &["9bf56d26509ef64ddc21a035a4b8d6cdb44ecab242534751cfc24ff9af90ab14"];

/// The keys, decoded. A malformed entry is skipped here and caught by the test below.
pub fn release_keys() -> Vec<[u8; 32]> {
    KEYS_HEX.iter().filter_map(|h| hex::decode(h).ok()?.try_into().ok()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_listed_key_is_a_valid_public_key() {
        for h in super::KEYS_HEX {
            let k: [u8; 32] = hex::decode(h).expect("hex").try_into().expect("32 bytes");
            ed25519_dalek::VerifyingKey::from_bytes(&k).expect("a point on the curve");
        }
        assert_eq!(super::release_keys().len(), super::KEYS_HEX.len());
    }
}
