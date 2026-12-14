//! Per-coin keys, derived from the wallet's seed (paths in docs/spec/shared.md).
//!
//! - receive: `m/44'/coin'/0'/0/i`, change: `m/44'/coin'/0'/1/i`
//! - swap keys: `m/44'/coin'/1'/0/swap_index` (a separate account, so the recovery words alone re-derive every swap key)
//! - swap secret: `HMAC-SHA256(key = swap private key, msg = "dex/swap-secret/v1" || swap_id)`

use crate::hd::Wallet;
use bitcoin::hashes::{Hash, HashEngine, Hmac, HmacEngine, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::{Script, ScriptBuf};
use dex_chain::address::{Address, hash160, p2pkh_script};
use dex_chain::payment::KeySource;
use dex_chain::{ChainParams, params};
use dex_types::{CoinId, DexError, ErrorCode, Network};
use std::collections::HashMap;
use zeroize::Zeroizing;

const SECRET_DOMAIN: &[u8] = b"dex/swap-secret/v1";
/// The swap-key account (BIP44 account 1).
const SWAP_ACCOUNT: u32 = 1;

fn chain(coin: CoinId, network: Network) -> Result<&'static ChainParams, DexError> {
    params(coin, network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, format!("{} is not enabled yet", coin.name())))
}

impl Wallet {
    fn coin_key(&self, coin: CoinId, network: Network, account: u32, change: bool, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        let ct = chain(coin, network)?.bip44_coin_type;
        let xpriv = self.derive(&Wallet::bip44_path(ct, account, change, index)?)?;
        Ok(Zeroizing::new(xpriv.private_key.secret_bytes()))
    }

    /// The private key of receive address `index`.
    pub fn receive_key(&self, coin: CoinId, network: Network, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.coin_key(coin, network, 0, false, index)
    }

    pub fn change_key(&self, coin: CoinId, network: Network, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.coin_key(coin, network, 0, true, index)
    }

    /// The private key for swap number `swap_index`. The index comes from a persistent counter and is never reused.
    pub fn swap_key(&self, coin: CoinId, network: Network, swap_index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.coin_key(coin, network, SWAP_ACCOUNT, false, swap_index)
    }

    /// The swap's secret, derived so that a crash cannot lose it.
    pub fn swap_secret(&self, coin: CoinId, network: Network, swap_index: u32, swap_id: &[u8]) -> Result<Zeroizing<[u8; 32]>, DexError> {
        let key = self.swap_key(coin, network, swap_index)?;
        let mut engine = HmacEngine::<sha256::Hash>::new(&key[..]);
        engine.input(SECRET_DOMAIN);
        engine.input(swap_id);
        Ok(Zeroizing::new(Hmac::<sha256::Hash>::from_engine(engine).to_byte_array()))
    }

    /// The P2PKH receive address at `index`.
    pub fn receive_address(&self, coin: CoinId, network: Network, index: u32) -> Result<String, DexError> {
        self.address_at(coin, network, false, index)
    }

    /// The P2PKH change address at `index`.
    pub fn change_address(&self, coin: CoinId, network: Network, index: u32) -> Result<String, DexError> {
        self.address_at(coin, network, true, index)
    }

    fn address_at(&self, coin: CoinId, network: Network, change: bool, index: u32) -> Result<String, DexError> {
        let p = chain(coin, network)?;
        let key = self.coin_key(coin, network, 0, change, index)?;
        let sk = SecretKey::from_slice(&key[..]).map_err(|e| DexError::internal(e.to_string()))?;
        let pk = PublicKey::from_secret_key(&Secp256k1::signing_only(), &sk);
        Address::P2pkh(hash160(&pk.serialize())).encode(p).map_err(DexError::from)
    }

    /// Keys for the first `receive` receive and `change` change addresses, for signing payments.
    pub fn key_ring(&self, coin: CoinId, network: Network, receive: u32, change: u32) -> Result<KeyRing, DexError> {
        let secp = Secp256k1::signing_only();
        let mut keys = HashMap::new();
        for (is_change, count) in [(false, receive), (true, change)] {
            for i in 0..count {
                let bytes = self.coin_key(coin, network, 0, is_change, i)?;
                let sk = SecretKey::from_slice(&bytes[..]).map_err(|e| DexError::internal(e.to_string()))?;
                let pk = PublicKey::from_secret_key(&secp, &sk);
                keys.insert(p2pkh_script(&hash160(&pk.serialize())), sk);
            }
        }
        Ok(KeyRing { keys })
    }
}

/// Signing keys by script. Erased from memory when dropped.
pub struct KeyRing {
    keys: HashMap<ScriptBuf, SecretKey>,
}

impl KeySource for KeyRing {
    fn secret_key_for(&self, script_pubkey: &Script) -> Option<SecretKey> {
        self.keys.get(script_pubkey).copied()
    }
}

impl Drop for KeyRing {
    fn drop(&mut self) {
        for sk in self.keys.values_mut() {
            sk.non_secure_erase();
        }
    }
}

impl std::fmt::Debug for KeyRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyRing({} keys)", self.keys.len())
    }
}
