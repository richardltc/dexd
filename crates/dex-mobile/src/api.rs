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

/// The scripts of the first `receive` receive and `change` change addresses, derived in one pass:
/// turning the words into keys is slow, so it is done once and not per address.
pub fn wallet_scripts(words: &str, coin: &str, network: &str, receive: u32, change: u32) -> Result<(Vec<String>, Vec<String>), String> {
    let c: CoinId = coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let n: Network = network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let wallet = Wallet::from_words(words).map_err(|e| e.to_string())?;
    let script = |address: String| address_script_hex(coin, network, &address);
    let receive = (0..receive.min(200)).map(|i| script(wallet.receive_address(c, n, i).map_err(|e| e.to_string())?)).collect::<Result<_, _>>()?;
    let change = (0..change.min(200)).map(|i| script(wallet.change_address(c, n, i).map_err(|e| e.to_string())?)).collect::<Result<_, _>>()?;
    Ok((receive, change))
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

/// Input UTXO passed to [`build_signed_payment`]. It carries no amount and no script on purpose:
/// both are read from `prev_tx_raw`, after checking that it hashes to `txid`. A legacy signature
/// does not cover the value being spent, so a value taken on a gateway's word could be understated
/// and the difference silently paid to miners as fee.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentUtxoInput {
    pub txid: String,
    pub vout: u32,
    /// The whole transaction that created this output, as hex.
    pub prev_tx_raw: String,
}

/// Request payload for [`build_signed_payment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildPaymentRequest {
    pub words: String,
    pub coin: String,
    pub network: String,
    pub to_address: String,
    pub amount_units: String,
    pub utxos: Vec<PaymentUtxoInput>,
    #[serde(default)]
    pub max_receive_index: u32,
    #[serde(default)]
    pub max_change_index: u32,
    #[serde(default)]
    pub fee_per_kb_units: Option<String>,
}

/// Signed transaction summary returned by [`build_signed_payment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPaymentResult {
    pub txid: String,
    pub tx_raw: String,
    pub fee_units: String,
    pub amount_units: String,
    pub change_units: String,
    pub vsize: u64,
}

/// Builds and signs a payment transaction strictly inside the device using `dex_chain::payment`.
/// Private keys are derived into a zeroizing `KeyRing` and never leave Rust memory.
pub fn build_signed_payment(req: BuildPaymentRequest) -> Result<SignedPaymentResult, String> {
    use dex_chain::Tx;
    use dex_chain::htlc::SpendOptions;
    use dex_chain::payment::{WalletUtxo, build_payment};
    use dex_chain::tx::{OutPoint, Txid};
    use dex_types::Amount;
    use std::time::{SystemTime, UNIX_EPOCH};

    let c: CoinId = req.coin.parse().map_err(|e: dex_types::UnknownCoin| e.to_string())?;
    let n: Network = req.network.parse().map_err(|e: dex_types::UnknownNetwork| e.to_string())?;
    let p = params(c, n).ok_or_else(|| format!("unsupported network {} for {}", req.network, req.coin))?;
    let to_addr = Address::parse(&req.to_address, p).map_err(|e| e.to_string())?;
    let amount_val: u64 = req.amount_units.parse().map_err(|_| "invalid amount_units".to_string())?;
    let fee_per_kb = match req.fee_per_kb_units {
        Some(ref s) if !s.trim().is_empty() => Amount(s.parse().map_err(|_| "invalid fee_per_kb_units".to_string())?),
        // as dexd pays: the coin's standard rate, never below what the network relays
        _ => p.default_fee_per_kb.max(p.min_relay_fee_per_kb),
    };

    let mut wallet_utxos: Vec<WalletUtxo> = Vec::with_capacity(req.utxos.len());
    for u in &req.utxos {
        let txid_bytes = hex::decode(&u.txid).map_err(|_| "invalid utxo txid hex".to_string())?;
        let txid_arr: [u8; 32] = txid_bytes.try_into().map_err(|_| "utxo txid must be 32 bytes".to_string())?;
        let raw = hex::decode(&u.prev_tx_raw).map_err(|_| "invalid previous transaction hex".to_string())?;
        let (prev, used) = Tx::parse(&raw, p).map_err(|_| "the gateway sent an unreadable previous transaction".to_string())?;
        if used != raw.len() || prev.txid(p).0 != txid_arr {
            return Err("the gateway sent a previous transaction that does not match the coin being spent; nothing was signed".into());
        }
        let out = prev.outputs.get(u.vout as usize).ok_or_else(|| "the coin being spent does not exist in its transaction".to_string())?;
        let outpoint = OutPoint { txid: Txid(txid_arr), vout: u.vout };
        if wallet_utxos.iter().any(|w| w.outpoint == outpoint) {
            continue;
        }
        wallet_utxos.push(WalletUtxo { outpoint, value: out.value, script_pubkey: out.script_pubkey.clone() });
    }

    let wallet = Wallet::from_words(&req.words).map_err(|e| e.to_string())?;
    let change_addr = wallet.change_address(c, n, 0).map_err(|e| e.to_string())?;
    let change_script = Address::parse(&change_addr, p).map_err(|e| e.to_string())?.script_pubkey();
    let receive_count = req.max_receive_index.saturating_add(1).max(1);
    // change always goes to index 0; other change indexes can hold coins sent from another device
    let change_count = req.max_change_index.saturating_add(1);
    let keys = wallet.key_ring(c, n, receive_count, change_count).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);

    let tx = build_payment(
        p,
        &wallet_utxos,
        &[(to_addr.script_pubkey(), Amount(amount_val))],
        &change_script,
        fee_per_kb,
        &keys,
        now,
        SpendOptions::default(),
    )
    .map_err(|e| e.to_string())?;

    let input_sum: u64 = wallet_utxos
        .iter()
        .filter(|u| tx.inputs.iter().any(|inp| inp.prev == u.outpoint))
        .map(|u| u.value.0)
        .sum();
    let output_sum: u64 = tx.outputs.iter().map(|o| o.value.0).sum();
    let fee = input_sum.saturating_sub(output_sum);
    let change_units = output_sum.saturating_sub(amount_val);

    Ok(SignedPaymentResult {
        txid: hex::encode(tx.txid(p).0),
        tx_raw: hex::encode(tx.serialize(p)),
        fee_units: fee.to_string(),
        amount_units: amount_val.to_string(),
        change_units: change_units.to_string(),
        vsize: tx.vsize(p),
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

    /// A transaction paying `value` to `script`, standing in for the one that created a coin.
    fn funding_tx(script_hex: &str, value: u64) -> (String, String) {
        use bitcoin::ScriptBuf;
        use dex_chain::{OutPoint, Tx, TxIn, TxOut, Txid};
        let p = params(CoinId::Ltc, Network::Mainnet).unwrap();
        let tx = Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prev: OutPoint { txid: Txid([7; 32]), vout: 0 }, script_sig: ScriptBuf::from_bytes(vec![1, 1]), sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: dex_types::Amount(value), script_pubkey: ScriptBuf::from_bytes(hex::decode(script_hex).unwrap()) }],
            lock_time: 0,
        };
        (hex::encode(tx.txid(p).0), hex::encode(tx.serialize(p)))
    }

    fn payment(words: &str, to: &str, utxos: Vec<PaymentUtxoInput>) -> Result<SignedPaymentResult, String> {
        build_signed_payment(BuildPaymentRequest {
            words: words.into(),
            coin: "LTC".into(),
            network: "mainnet".into(),
            to_address: to.into(),
            amount_units: "500000".into(),
            utxos,
            max_receive_index: 0,
            max_change_index: 0,
            fee_per_kb_units: None,
        })
    }

    #[test]
    fn builds_and_signs_payment_locally_without_exposing_keys() {
        let words = generate_wallet_words(12).expect("words");
        let from_addr = derive_receive_address(&words, "LTC", "mainnet", 0).expect("from");
        let to_addr = derive_receive_address(&words, "LTC", "mainnet", 1).expect("to");
        let spk = address_script_hex("LTC", "mainnet", &from_addr).expect("spk");
        let (txid, raw) = funding_tx(&spk, 1_000_000);

        let coin = PaymentUtxoInput { txid, vout: 0, prev_tx_raw: raw };
        let res = payment(&words, &to_addr, vec![coin.clone(), coin]).expect("signed payment, the repeated coin used once");

        assert_eq!(res.txid.len(), 64);
        assert!(!res.tx_raw.is_empty());
        assert!(res.vsize > 0);
        let fee: u64 = res.fee_units.parse().unwrap();
        let change: u64 = res.change_units.parse().unwrap();
        assert!(fee > 0);
        assert_eq!(500_000 + fee + change, 1_000_000);
    }

    #[test]
    fn a_previous_transaction_that_understates_the_coin_is_refused() {
        let words = generate_wallet_words(12).unwrap();
        let addr = derive_receive_address(&words, "LTC", "mainnet", 0).unwrap();
        let spk = address_script_hex("LTC", "mainnet", &addr).unwrap();
        let (real_txid, _) = funding_tx(&spk, 1_000_000);
        // what a dishonest gateway would send to hide most of the coin in the fee
        let (_, smaller) = funding_tx(&spk, 600_000);

        let err = payment(&words, &addr, vec![PaymentUtxoInput { txid: real_txid, vout: 0, prev_tx_raw: smaller }]).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn change_coins_can_be_spent() {
        let words = generate_wallet_words(12).unwrap();
        let change = derive_change_address(&words, "LTC", "mainnet", 0).unwrap();
        assert_ne!(change, derive_receive_address(&words, "LTC", "mainnet", 0).unwrap());
        let spk = address_script_hex("LTC", "mainnet", &change).unwrap();
        let (txid, raw) = funding_tx(&spk, 1_000_000);
        payment(&words, &change, vec![PaymentUtxoInput { txid, vout: 0, prev_tx_raw: raw }]).expect("change is spendable");
    }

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
