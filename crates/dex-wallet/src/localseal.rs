//! Encrypts data that dexd keeps on disk for itself (the saved wallet scan), with a key only this wallet has.
//!
//! The key is HMAC-SHA256(recovery seed, "dexd/local-seal/v1" | label), so each label has its own key, and it exists
//! only while the wallet is unlocked: it is never stored. XChaCha20-Poly1305 gives two things at once: nobody
//! with only the data folder can read the addresses and balances inside, and nobody without the seed can write a
//! file that dexd would accept (the label is also authenticated, so one file cannot be passed off as another).
//!
//! ```text
//! "DXL1" | nonce: [u8; 24] | ciphertext (plaintext + 16-byte tag)
//! ```

use crate::hd::Wallet;
use bitcoin::hashes::{Hash, HashEngine, Hmac, HmacEngine, sha256};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use dex_types::DexError;
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"DXL1";
const NONCE_LEN: usize = 24;

fn key_for(wallet: &Wallet, label: &str) -> Zeroizing<[u8; 32]> {
    let mut engine = HmacEngine::<sha256::Hash>::new(&wallet.seed[..]);
    engine.input(b"dexd/local-seal/v1\0");
    engine.input(label.as_bytes());
    Zeroizing::new(Hmac::<sha256::Hash>::from_engine(engine).to_byte_array())
}

fn aad(label: &str) -> Vec<u8> {
    let mut a = MAGIC.to_vec();
    a.extend_from_slice(label.as_bytes());
    a
}

impl Wallet {
    /// Encrypts `plaintext` for storage on this computer. `label` says what it is (and for which coin and network).
    pub fn seal_local(&self, label: &str, plaintext: &[u8]) -> Result<Vec<u8>, DexError> {
        let key = key_for(self, label);
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;
        let ct = XChaCha20Poly1305::new(&Key::from(*key))
            .encrypt(&XNonce::from(nonce), Payload { msg: plaintext, aad: &aad(label) })
            .map_err(|_| DexError::internal("encryption failed"))?;
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts what `seal_local` made. `None` for anything else: another wallet's data, another label, a damaged or
    /// forged file. The caller then simply does without it.
    pub fn open_local(&self, label: &str, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < MAGIC.len() + NONCE_LEN + 16 || &sealed[..4] != MAGIC {
            return None;
        }
        let key = key_for(self, label);
        let nonce = XNonce::try_from(&sealed[4..4 + NONCE_LEN]).ok()?;
        XChaCha20Poly1305::new(&Key::from(*key))
            .decrypt(&nonce, Payload { msg: &sealed[4 + NONCE_LEN..], aad: &aad(label) })
            .ok()
            .map(Zeroizing::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_everything_else_is_refused() {
        let a = Wallet::generate(12).unwrap();
        let b = Wallet::generate(12).unwrap();
        let sealed = a.seal_local("scan:LTC:mainnet", b"addresses and balances").unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"addresses"), "plaintext must not appear");
        assert_eq!(&a.open_local("scan:LTC:mainnet", &sealed).unwrap()[..], b"addresses and balances");
        assert!(b.open_local("scan:LTC:mainnet", &sealed).is_none(), "another wallet");
        assert!(a.open_local("scan:RDD:mainnet", &sealed).is_none(), "another label");
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(a.open_local("scan:LTC:mainnet", &bad).is_none(), "flipped byte {i} must be refused");
        }
        assert!(a.open_local("scan:LTC:mainnet", &sealed[..sealed.len() - 1]).is_none(), "truncated");
        assert!(a.open_local("scan:LTC:mainnet", b"").is_none());
        // a fresh nonce every time
        assert_ne!(sealed, a.seal_local("scan:LTC:mainnet", b"addresses and balances").unwrap());
    }
}
