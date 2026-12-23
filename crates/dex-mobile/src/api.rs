//! Flat, FFI-friendly API surface exposed to the Flutter app (`mobile/`).
//!
//! All amounts and prices stay integers or decimal strings — never floats.

use dex_chain::address::Address;
use dex_chain::params::params;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore, Wallet};
use serde::{Deserialize, Serialize};

use crate::verify::{GatewayTip, check_tip_agreement};

/// Coin metadata safe to pass directly across the FFI boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinSummary {
    pub ticker: String,
    pub name: String,
    pub decimals: u8,
}

/// Result of multi-gateway tip agreement check across the FFI boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TipCheckResult {
    pub swaps_paused: bool,
    pub agreed_height: Option<u32>,
    pub warning: Option<String>,
}

/// Returns the version of the embedded `dex-mobile` Rust core.
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Returns the v1 supported coins (`BTC`, `LTC`, `RDD`, `DIVI`).
pub fn supported_coins() -> Vec<CoinSummary> {
    [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi]
        .into_iter()
        .map(|c| CoinSummary {
            ticker: c.ticker().to_string(),
            name: c.name().to_string(),
            decimals: c.decimals(),
        })
        .collect()
}

/// Validates whether `address` is a valid address for `coin` on `network`.
pub fn validate_address(coin: String, network: String, address: String) -> bool {
    let Ok(c) = coin.parse::<CoinId>() else { return false };
    let Ok(n) = network.parse::<Network>() else { return false };
    let Some(p) = params(c, n) else { return false };
    Address::parse(&address, p).is_ok()
}

/// Returns the lowercase hex `script_pubkey` for `address` on `coin`/`network`, ready for
/// `chain.utxos`.
pub fn address_script_hex(coin: &str, network: &str, address: &str) -> Result<String, String> {
    let c: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let n: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let p = params(c, n).ok_or_else(|| format!("unsupported network {network} for {coin}"))?;
    let parsed = Address::parse(address, p).map_err(|e| e.to_string())?;
    Ok(hex::encode(parsed.script_pubkey().as_bytes()))
}

/// Evaluates tip agreement across JSON-encoded `GatewayTip` entries.
pub fn check_tips_json(tips_json: String, single_home_gateway: bool, max_skew: u32) -> TipCheckResult {
    let tips: Vec<GatewayTip> = match serde_json::from_str(&tips_json) {
        Ok(t) => t,
        Err(_) => {
            return TipCheckResult {
                swaps_paused: true,
                agreed_height: None,
                warning: Some("Invalid gateway tip data.".into()),
            };
        }
    };
    let res = check_tip_agreement(&tips, single_home_gateway, max_skew);
    TipCheckResult {
        swaps_paused: res.swaps_paused,
        agreed_height: res.agreed_height,
        warning: res.warning,
    }
}

/// Generates a fresh BIP39 mnemonic (`12` or `24` words).
pub fn generate_wallet_words(word_count: usize) -> Result<String, String> {
    let wallet = Wallet::generate(word_count).map_err(|e| e.to_string())?;
    Ok(wallet.recovery_words().to_string())
}

/// Derives the BIP44 receive address at `index` for `coin` on `network` from BIP39 `words`.
pub fn derive_receive_address(words: &str, coin: &str, network: &str, index: u32) -> Result<String, String> {
    let c: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let n: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let wallet = Wallet::from_words(words).map_err(|e| e.to_string())?;
    wallet.receive_address(c, n, index).map_err(|e| e.to_string())
}

/// Derives the change address at `index`. The app must watch these too, or the change from a
/// payment does not show up.
pub fn derive_change_address(words: &str, coin: &str, network: &str, index: u32) -> Result<String, String> {
    let c: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let n: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let wallet = Wallet::from_words(words).map_err(|e| e.to_string())?;
    wallet.change_address(c, n, index).map_err(|e| e.to_string())
}

/// Returns `true` if an encrypted wallet file already exists at `path`.
pub fn wallet_exists(path: &str) -> bool {
    Keystore::new(path, KdfParams::default()).exists()
}

/// Encrypts `words` with `password` (`argon2id` + `XChaCha20-Poly1305`) and writes a new keystore
/// atomically to `path`. Refuses to overwrite an existing wallet.
pub fn wallet_save_new(path: &str, words: &str, password: &str) -> Result<(), String> {
    let wallet = Wallet::from_words(words).map_err(|e| e.to_string())?;
    let ks = Keystore::new(path, KdfParams::default());
    ks.save_new(&wallet, password).map_err(|e| e.to_string())
}

/// Unlocks the encrypted keystore at `path` with `password` and returns the BIP39 recovery words.
pub fn wallet_unlock_words(path: &str, password: &str) -> Result<String, String> {
    let ks = Keystore::new(path, KdfParams::default());
    let wallet = ks.unlock(password).map_err(|e| e.to_string())?;
    Ok(wallet.recovery_words().to_string())
}

/// Integer-safe quote summary computed with `u128` arithmetic (zero floats).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapQuoteSummary {
    pub give_coin: String,
    pub get_coin: String,
    pub give_units: String,
    pub get_units: String,
    pub rate_e8: String,
    pub expires_in_secs: u32,
}

/// Computes `get_units = give_units * rate_e8 / 10^8` using integer `u128` math (rounded down so
/// the quote never overpromises what the counterparty delivers).
pub fn compute_quote_units(
    give_coin: &str,
    get_coin: &str,
    give_units: u64,
    rate_e8: u64,
) -> Result<SwapQuoteSummary, String> {
    let give_c: CoinId = give_coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let get_c: CoinId = get_coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    if give_c == get_c {
        return Err("cannot swap a coin for itself".into());
    }
    let product = (give_units as u128) * (rate_e8 as u128);
    let get_units = u64::try_from(product / 100_000_000u128).map_err(|_| "quoted amount overflow")?;
    Ok(SwapQuoteSummary {
        give_coin: give_c.ticker().to_string(),
        get_coin: get_c.ticker().to_string(),
        give_units: give_units.to_string(),
        get_units: get_units.to_string(),
        rate_e8: rate_e8.to_string(),
        expires_in_secs: 60,
    })
}

/// Encodes `text` (typically a coin address) as rows of `'1'` (dark) and `'0'` (light) modules,
/// matching `dexd`'s `wallet.new_address` QR format.
pub fn encode_qr_rows(text: &str) -> Result<Vec<String>, String> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    let w = code.width();
    let colors = code.to_colors();
    let mut rows = Vec::with_capacity(w);
    for y in 0..w {
        let mut row = String::with_capacity(w);
        for x in 0..w {
            row.push(if colors[y * w + x] == qrcode::Color::Dark { '1' } else { '0' });
        }
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_address_as_square_qr_matrix() {
        let rows = encode_qr_rows("ltc1qexampleaddress").expect("qr rows");
        assert!(!rows.is_empty());
        let w = rows.len();
        assert!(rows.iter().all(|r| r.len() == w && r.chars().all(|c| c == '0' || c == '1')));
    }

    #[test]
    fn quote_math_uses_exact_integer_u128_arithmetic() {
        // 1.5 LTC (150_000_000) * 200.5 RDD/LTC (20_050_000_000) / 1e8 = 300.75 RDD (30_075_000_000)
        let q = compute_quote_units("LTC", "RDD", 150_000_000, 20_050_000_000).expect("valid quote");
        assert_eq!(q.give_units, "150000000");
        assert_eq!(q.get_units, "30075000000");
        assert_eq!(q.expires_in_secs, 60);

        // Same coin refused.
        assert!(compute_quote_units("LTC", "LTC", 100, 100_000_000).is_err());
    }

    #[test]
    fn keystore_saves_rejects_wrong_password_and_unlocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.dexw");
        let path_str = path.to_str().unwrap();

        assert!(!wallet_exists(path_str));
        let words = generate_wallet_words(12).unwrap();
        let ks = Keystore::new(&path, KdfParams::insecure_for_tests());
        ks.save_new(&Wallet::from_words(&words).unwrap(), "correct-horse-battery").unwrap();
        assert!(wallet_exists(path_str));

        assert!(wallet_unlock_words(path_str, "wrong-password").is_err());
        let unlocked = wallet_unlock_words(path_str, "correct-horse-battery").expect("unlock succeeds");
        assert_eq!(unlocked, words);
    }

    #[test]
    fn generates_words_and_derives_valid_receive_addresses() {
        let words = generate_wallet_words(12).expect("12-word mnemonic");
        assert_eq!(words.split_whitespace().count(), 12);

        for coin in ["BTC", "LTC", "RDD", "DIVI"] {
            let addr = derive_receive_address(&words, coin, "mainnet", 0).expect("derive receive address");
            assert!(validate_address(coin.into(), "mainnet".into(), addr.clone()));
            let script = address_script_hex(coin, "mainnet", &addr).expect("script pubkey hex");
            assert!(!script.is_empty());
            assert!(hex::decode(&script).is_ok());
        }
    }

    #[test]
    fn ffi_api_reports_coins_and_checks_tips() {
        let coins = supported_coins();
        assert_eq!(coins.len(), 4);
        assert_eq!(coins[0].ticker, "BTC");
        assert!(!core_version().is_empty());

        let ok_json = serde_json::to_string(&vec![
            GatewayTip { gateway: "gw1".into(), height: 100, hash: [1; 32] },
            GatewayTip { gateway: "gw2".into(), height: 101, hash: [2; 32] },
        ])
        .unwrap();
        let res = check_tips_json(ok_json, false, 2);
        assert!(!res.swaps_paused);
        assert_eq!(res.agreed_height, Some(100));

        let bad = check_tips_json("not-json".into(), false, 2);
        assert!(bad.swaps_paused);
    }
}
