//! dexd's wallet.
//!
//! One set of BIP39 recovery words holds every key dexd uses, derived with BIP32/BIP44,
//! so the same words also restore the coins in other standard wallets.
//! The words are stored only in an encrypted keystore file (argon2id + XChaCha20-Poly1305).
//!
//! Safety rules (see CLAUDE.md): secrets are wiped from memory after use and never logged;
//! the keystore file is owner-only, written atomically, and never overwritten.

pub mod fsutil;
pub mod hd;
pub mod keys;
pub mod keystore;
mod localseal;

pub use hd::Wallet;
pub use keys::KeyRing;
pub use keystore::{KdfParams, Keystore};
