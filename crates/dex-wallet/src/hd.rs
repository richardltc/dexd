//! The unlocked wallet: recovery words and BIP32 key derivation.

use bip39::Mnemonic;
use bitcoin::NetworkKind;
use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv};
use bitcoin::secp256k1::Secp256k1;
use dex_types::{DexError, ErrorCode};
use zeroize::Zeroizing;

/// An unlocked wallet. Secrets are wiped from memory when it is dropped.
pub struct Wallet {
    mnemonic: Mnemonic,
    pub(crate) seed: Zeroizing<[u8; 64]>,
}

/// Never prints secrets.
impl std::fmt::Debug for Wallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wallet(<redacted>)")
    }
}

impl Wallet {
    /// Builds a wallet from BIP39 entropy (16 bytes = 12 words, 32 bytes = 24 words).
    pub fn from_entropy(entropy: &[u8]) -> Result<Self, DexError> {
        if entropy.len() != 16 && entropy.len() != 32 {
            return Err(DexError::new(ErrorCode::InvalidRecoveryWords, "only 12 or 24 recovery words are supported"));
        }
        let mnemonic = Mnemonic::from_entropy(entropy)
            .map_err(|e| DexError::new(ErrorCode::InvalidRecoveryWords, e.to_string()))?;
        Ok(Self::from_mnemonic(mnemonic))
    }

    /// Generates a new wallet with fresh randomness from the operating system.
    pub fn generate(word_count: usize) -> Result<Self, DexError> {
        let mut entropy = Zeroizing::new(vec![0u8; entropy_len(word_count)?]);
        getrandom::fill(&mut entropy).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;
        Self::from_entropy(&entropy)
    }

    /// Parses recovery words typed by the user. Extra spaces and letter case are ignored;
    /// anything else that is not exactly a valid English BIP39 phrase is rejected.
    pub fn from_words(words: &str) -> Result<Self, DexError> {
        let cleaned = Zeroizing::new(words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
        let count = cleaned.split(' ').count();
        if count != 12 && count != 24 {
            return Err(DexError::new(
                ErrorCode::InvalidRecoveryWords,
                format!("expected 12 or 24 recovery words, got {count}"),
            ));
        }
        let mnemonic = Mnemonic::parse_normalized(&cleaned)
            .map_err(|e| DexError::new(ErrorCode::InvalidRecoveryWords, format!("invalid recovery words: {e}")))?;
        Ok(Self::from_mnemonic(mnemonic))
    }

    fn from_mnemonic(mnemonic: Mnemonic) -> Self {
        // No BIP39 passphrase: the plain words alone restore the coins, in any wallet.
        let seed = Zeroizing::new(mnemonic.to_seed_normalized(""));
        Self { mnemonic, seed }
    }

    /// The BIP39 entropy, for storing in the encrypted keystore.
    pub fn entropy(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.mnemonic.to_entropy())
    }

    /// The recovery words, separated by single spaces.
    pub fn recovery_words(&self) -> Zeroizing<String> {
        Zeroizing::new(self.mnemonic.words().collect::<Vec<_>>().join(" "))
    }

    pub fn word_count(&self) -> usize {
        self.mnemonic.word_count()
    }

    /// The word at a 1-based position, used to check the user's backup.
    pub fn word(&self, position: usize) -> Option<&'static str> {
        position.checked_sub(1).and_then(|i| self.mnemonic.words().nth(i))
    }

    /// Derives the extended private key at `path` from the master key.
    pub fn derive(&self, path: &DerivationPath) -> Result<Xpriv, DexError> {
        let secp = Secp256k1::signing_only();
        let master = Xpriv::new_master(NetworkKind::Main, self.seed.as_ref())
            .map_err(|e| DexError::internal(format!("master key: {e}")))?;
        master.derive_priv(&secp, path).map_err(|e| DexError::internal(format!("key derivation: {e}")))
    }

    /// The BIP44 path `m/44'/coin_type'/account'/change/index`.
    pub fn bip44_path(coin_type: u32, account: u32, change: bool, index: u32) -> Result<DerivationPath, DexError> {
        let hardened = |i| ChildNumber::from_hardened_idx(i).map_err(|e| DexError::internal(e.to_string()));
        let normal = |i| ChildNumber::from_normal_idx(i).map_err(|e| DexError::internal(e.to_string()));
        Ok(DerivationPath::from(vec![
            hardened(44)?,
            hardened(coin_type)?,
            hardened(account)?,
            normal(change as u32)?,
            normal(index)?,
        ]))
    }
}

fn entropy_len(word_count: usize) -> Result<usize, DexError> {
    match word_count {
        12 => Ok(16),
        24 => Ok(32),
        n => Err(DexError::new(ErrorCode::InvalidParams, format!("word count must be 12 or 24, not {n}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::{Address, CompressedPublicKey, Network};

    const ABANDON: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn bip39_vector() {
        // Official BIP39 vector: all-zero entropy.
        let w = Wallet::from_entropy(&[0u8; 16]).unwrap();
        assert_eq!(&*w.recovery_words(), ABANDON);
        // Seed with an empty passphrase (as used by dexd).
        assert_eq!(
            hex::encode(&w.seed[..]),
            "5eb00bbddcf069084889a8ab9155568165f5c453ccb85e70811aaed6f6da5fc19a5ac40b389cd370d086206dec8aa6c43daea6690f20ad3d8d48b2d2ce9e38e4"
        );
    }

    #[test]
    fn bip44_vector() {
        // Well-known BIP44 vector: first Bitcoin receive address of the "abandon ... about" phrase.
        let w = Wallet::from_words(ABANDON).unwrap();
        let xpriv = w.derive(&Wallet::bip44_path(0, 0, false, 0).unwrap()).unwrap();
        let secp = Secp256k1::new();
        let pk = CompressedPublicKey::from_private_key(&secp, &xpriv.to_priv()).unwrap();
        assert_eq!(Address::p2pkh(pk, Network::Bitcoin).to_string(), "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA");
    }

    #[test]
    fn words_are_normalised_and_checked() {
        let messy = format!("  {}  ", ABANDON.to_uppercase().replace(' ', "   "));
        assert_eq!(&*Wallet::from_words(&messy).unwrap().recovery_words(), ABANDON);
        // Bad checksum.
        assert!(Wallet::from_words(&ABANDON.replace("about", "abandon")).is_err());
        // Wrong length.
        assert!(Wallet::from_words("abandon about").is_err());
    }

    #[test]
    fn generate_and_positions() {
        let w = Wallet::generate(24).unwrap();
        assert_eq!(w.word_count(), 24);
        let words = w.recovery_words();
        let first = words.split(' ').next().unwrap();
        assert_eq!(w.word(1), Some(first));
        assert_eq!(w.word(0), None);
        assert_eq!(w.word(25), None);
    }
}
