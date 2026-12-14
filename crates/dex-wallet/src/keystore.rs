//! The encrypted keystore file that holds the wallet's recovery words.
//!
//! Format, version 1 (all integers little-endian):
//!
//! ```text
//! "DEXW" | version: u8 = 1 | m_cost: u32 | t_cost: u32 | p_cost: u32 | salt: [u8; 16] | nonce: [u8; 24] | ciphertext
//! ```
//!
//! The key is argon2id(password, salt) with the stored cost parameters. The plaintext is the
//! BIP39 entropy, encrypted with XChaCha20-Poly1305; the header is the associated data, so
//! changing any parameter makes decryption fail.

use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use dex_types::{DexError, ErrorCode};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

use crate::fsutil;
use crate::hd::Wallet;

const MAGIC: &[u8; 4] = b"DEXW";
const VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = 4 + 1 + 12 + SALT_LEN + NONCE_LEN;
/// Passwords shorter than this (in characters, after normalisation) are refused.
pub const MIN_PASSWORD_CHARS: usize = 8;

/// argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Memory in KiB.
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for KdfParams {
    /// 64 MiB, 3 passes: about half a second on a typical desktop.
    fn default() -> Self {
        Self { m_cost: 64 * 1024, t_cost: 3, p_cost: 1 }
    }
}

impl KdfParams {
    /// Cheap parameters, for tests only.
    pub fn insecure_for_tests() -> Self {
        Self { m_cost: 64, t_cost: 1, p_cost: 1 }
    }
}

/// The keystore file on disk.
#[derive(Debug, Clone)]
pub struct Keystore {
    path: PathBuf,
    params: KdfParams,
}

impl Keystore {
    pub fn new(path: impl Into<PathBuf>, params: KdfParams) -> Self {
        Self { path: path.into(), params }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Encrypts `wallet` with `password` and writes a new keystore file.
    /// Fails if a keystore already exists: an existing wallet is never overwritten.
    pub fn save_new(&self, wallet: &Wallet, password: &str) -> Result<(), DexError> {
        if self.exists() {
            return Err(already_exists());
        }
        let password = normalise_password(password)?;
        let mut salt = [0u8; SALT_LEN];
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut salt).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;
        getrandom::fill(&mut nonce).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;

        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.push(VERSION);
        header.extend_from_slice(&self.params.m_cost.to_le_bytes());
        header.extend_from_slice(&self.params.t_cost.to_le_bytes());
        header.extend_from_slice(&self.params.p_cost.to_le_bytes());
        header.extend_from_slice(&salt);
        header.extend_from_slice(&nonce);

        let key = derive_key(&password, &salt, self.params)?;
        let cipher = cipher(&key);
        let entropy = wallet.entropy();
        let ciphertext = cipher
            .encrypt(&XNonce::from(nonce), Payload { msg: &entropy, aad: &header })
            .map_err(|_| DexError::internal("encryption failed"))?;

        let mut file = header;
        file.extend_from_slice(&ciphertext);
        fsutil::write_new_file(&self.path, &file).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => already_exists(),
            _ => DexError::new(ErrorCode::Storage, format!("cannot write wallet file {}: {e}", self.path.display())),
        })
    }

    /// Reads and decrypts the keystore.
    pub fn unlock(&self, password: &str) -> Result<Wallet, DexError> {
        let bytes = std::fs::read(&self.path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => DexError::new(ErrorCode::WalletNotFound, "no wallet has been created yet"),
            _ => DexError::new(ErrorCode::Storage, format!("cannot read wallet file {}: {e}", self.path.display())),
        })?;
        let corrupt = |why: &str| DexError::new(ErrorCode::WalletFileCorrupt, format!("wallet file is not readable: {why}"));
        if bytes.len() < HEADER_LEN + 16 || &bytes[..4] != MAGIC {
            return Err(corrupt("not a dexd wallet file"));
        }
        if bytes[4] != VERSION {
            return Err(corrupt("unsupported wallet file version; upgrade dexd"));
        }
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().expect("4 bytes"));
        let params = KdfParams { m_cost: u32_at(5), t_cost: u32_at(9), p_cost: u32_at(13) };
        let salt = &bytes[17..17 + SALT_LEN];
        let nonce = &bytes[17 + SALT_LEN..HEADER_LEN];
        let (header, ciphertext) = bytes.split_at(HEADER_LEN);

        let password = normalise_password(password).map_err(|_| wrong_password())?;
        let key = derive_key(&password, salt, params).map_err(|_| corrupt("bad key-derivation parameters"))?;
        let entropy = Zeroizing::new(
            cipher(&key)
                .decrypt(&XNonce::try_from(nonce).expect("24 bytes"), Payload { msg: ciphertext, aad: header })
                .map_err(|_| wrong_password())?,
        );
        Wallet::from_entropy(&entropy).map_err(|_| corrupt("decrypted data is not valid"))
    }
}

/// Normalises a password to Unicode NFKD, so the same password typed on different systems
/// always gives the same key, and enforces the minimum length.
fn normalise_password(password: &str) -> Result<Zeroizing<String>, DexError> {
    let normalised = Zeroizing::new(password.nfkd().collect::<String>());
    if normalised.chars().count() < MIN_PASSWORD_CHARS {
        return Err(DexError::new(
            ErrorCode::WeakPassword,
            format!("password must have at least {MIN_PASSWORD_CHARS} characters"),
        ));
    }
    Ok(normalised)
}

fn derive_key(password: &str, salt: &[u8], p: KdfParams) -> Result<Zeroizing<[u8; 32]>, DexError> {
    let params = Params::new(p.m_cost, p.t_cost, p.p_cost, Some(32)).map_err(|e| DexError::internal(e.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|e| DexError::internal(e.to_string()))?;
    Ok(key)
}

fn cipher(key: &[u8; 32]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&Key::from(*key))
}

fn already_exists() -> DexError {
    DexError::new(ErrorCode::WalletExists, "a wallet already exists")
}

fn wrong_password() -> DexError {
    DexError::new(ErrorCode::WrongPassword, "wrong password")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keystore(dir: &tempfile::TempDir) -> Keystore {
        Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests())
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ks = keystore(&dir);
        let w = Wallet::generate(24).unwrap();
        ks.save_new(&w, "correct horse").unwrap();
        let back = ks.unlock("correct horse").unwrap();
        assert_eq!(*back.recovery_words(), *w.recovery_words());
    }

    #[test]
    fn wrong_password_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let ks = keystore(&dir);
        ks.save_new(&Wallet::generate(12).unwrap(), "correct horse").unwrap();
        assert_eq!(ks.unlock("wrong horse!").unwrap_err().code, ErrorCode::WrongPassword);
    }

    #[test]
    fn never_overwrites_a_wallet() {
        let dir = tempfile::tempdir().unwrap();
        let ks = keystore(&dir);
        let first = Wallet::generate(12).unwrap();
        ks.save_new(&first, "correct horse").unwrap();
        let err = ks.save_new(&Wallet::generate(12).unwrap(), "correct horse").unwrap_err();
        assert_eq!(err.code, ErrorCode::WalletExists);
        assert_eq!(*ks.unlock("correct horse").unwrap().recovery_words(), *first.recovery_words());
    }

    #[test]
    fn short_password_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = keystore(&dir).save_new(&Wallet::generate(12).unwrap(), "short").unwrap_err();
        assert_eq!(err.code, ErrorCode::WeakPassword);
    }

    #[test]
    fn unicode_forms_give_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let ks = keystore(&dir);
        ks.save_new(&Wallet::generate(12).unwrap(), "caf\u{e9} au lait").unwrap(); // precomposed é
        ks.unlock("cafe\u{301} au lait").unwrap(); // e + combining accent
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let ks = keystore(&dir);
        ks.save_new(&Wallet::generate(12).unwrap(), "correct horse").unwrap();
        let mut bytes = std::fs::read(ks.path()).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let tampered = Keystore::new(dir.path().join("tampered"), KdfParams::insecure_for_tests());
        std::fs::write(tampered.path(), &bytes).unwrap();
        assert!(tampered.unlock("correct horse").is_err());
        std::fs::write(tampered.path(), b"garbage").unwrap();
        assert_eq!(tampered.unlock("correct horse").unwrap_err().code, ErrorCode::WalletFileCorrupt);
    }
}
