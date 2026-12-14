use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey, ecdsa::Signature};
use bitcoin::{Script, ScriptBuf};
use dex_chain::address::{hash160, p2pkh_script};
use dex_chain::htlc::SpendOptions;
use dex_chain::payment::{KeySource, WalletUtxo, build_payment};
use dex_chain::{ChainError, OutPoint, Tx, Txid, params};
use dex_types::{Amount, CoinId, Network};
use proptest::prelude::*;
use std::collections::HashMap;

struct Keys(HashMap<ScriptBuf, SecretKey>);

impl KeySource for Keys {
    fn secret_key_for(&self, script: &Script) -> Option<SecretKey> {
        self.0.get(script).copied()
    }
}

fn wallet(n: usize) -> (Keys, Vec<ScriptBuf>) {
    let secp = Secp256k1::new();
    let mut map = HashMap::new();
    let mut scripts = Vec::new();
    for i in 0..n {
        let mut b = [0u8; 32];
        b[24..].copy_from_slice(&(0x1000 + i as u64).to_be_bytes());
        let sk = SecretKey::from_slice(&b).unwrap();
        let s = p2pkh_script(&hash160(&PublicKey::from_secret_key(&secp, &sk).serialize()));
        map.insert(s.clone(), sk);
        scripts.push(s);
    }
    (Keys(map), scripts)
}

fn utxos(values: &[u64], scripts: &[ScriptBuf]) -> Vec<WalletUtxo> {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| WalletUtxo { outpoint: OutPoint { txid: Txid([i as u8 + 1; 32]), vout: i as u32 }, value: Amount(*v), script_pubkey: scripts[i % scripts.len()].clone() })
        .collect()
}

/// Everything that must hold for any built payment.
fn check_invariants(coin: CoinId, coins: &[WalletUtxo], outputs: &[(ScriptBuf, Amount)], tx: &Tx, fee_rate: u64) {
    let p = params(coin, Network::Regtest).unwrap();
    let in_sum: u64 = tx.inputs.iter().map(|i| coins.iter().find(|c| c.outpoint == i.prev).expect("spends only wallet coins").value.0).sum();
    let out_sum: u64 = tx.outputs.iter().map(|o| o.value.0).sum();
    assert!(in_sum >= out_sum, "never overspends");
    let fee = in_sum - out_sum;
    let size = tx.serialize(p).len() as u64;
    let rate = fee_rate.max(p.min_relay_fee_per_kb.0);
    assert!(fee >= (size * rate).div_ceil(1000), "fee {fee} below the rate for {size} bytes");
    assert!(fee >= (size * p.min_relay_fee_per_kb.0).div_ceil(1000), "at least the minimum relay fee");
    for (i, o) in tx.outputs.iter().enumerate() {
        assert!(o.value >= p.dust_limit(), "output {i} is dust");
    }
    // the requested outputs come first and unchanged; at most one change output follows
    assert_eq!(&tx.outputs[..outputs.len()].iter().map(|o| (o.script_pubkey.clone(), o.value)).collect::<Vec<_>>()[..], outputs);
    assert!(tx.outputs.len() <= outputs.len() + 1);
    // no input is used twice, and the bytes parse back
    let mut seen = std::collections::HashSet::new();
    assert!(tx.inputs.iter().all(|i| seen.insert(i.prev)));
    assert_eq!(Tx::deserialize(&tx.serialize(p), p).unwrap(), *tx);
    // every signature verifies against the key in its own scriptSig
    let secp = Secp256k1::verification_only();
    for (idx, input) in tx.inputs.iter().enumerate() {
        let coin = coins.iter().find(|c| c.outpoint == input.prev).unwrap();
        let mut it = input.script_sig.instructions();
        let bitcoin::script::Instruction::PushBytes(sig) = it.next().unwrap().unwrap() else { panic!() };
        let bitcoin::script::Instruction::PushBytes(pk) = it.next().unwrap().unwrap() else { panic!() };
        let pk = PublicKey::from_slice(pk.as_bytes()).unwrap();
        assert_eq!(p2pkh_script(&hash160(&pk.serialize())), coin.script_pubkey);
        let (der, hashtype) = sig.as_bytes().split_at(sig.len() - 1);
        assert_eq!(hashtype, [1]);
        let mut sig = Signature::from_der(der).unwrap();
        let before = sig;
        sig.normalize_s();
        assert_eq!(before, sig, "low-S");
        secp.verify_ecdsa(&Message::from_digest(tx.legacy_sighash(idx, &coin.script_pubkey)), &sig, &pk).expect("valid signature");
    }
}

#[test]
fn simple_payment_with_change() {
    let (keys, scripts) = wallet(2);
    let coins = utxos(&[50_000_000, 20_000_000], &scripts);
    let outputs = vec![(scripts[0].clone(), Amount(10_000_000))];
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let tx = build_payment(p, &coins, &outputs, &scripts[1], p.default_fee_per_kb, &keys, 0, SpendOptions::default()).unwrap();
    check_invariants(CoinId::Ltc, &coins, &outputs, &tx, p.default_fee_per_kb.0);
    assert_eq!(tx.inputs.len(), 1, "the largest coin covers it");
    assert_eq!(tx.outputs.len(), 2, "with change");
    assert_eq!(tx.version, 2);
}

#[test]
fn rdd_payments_carry_ntime() {
    let (keys, scripts) = wallet(1);
    let p = params(CoinId::Rdd, Network::Regtest).unwrap();
    let coins = utxos(&[5_000_000_000], &scripts);
    let outputs = vec![(scripts[0].clone(), Amount(1_000_000_000))];
    let tx = build_payment(p, &coins, &outputs, &scripts[0], p.default_fee_per_kb, &keys, 1_796_000_000, SpendOptions::default()).unwrap();
    assert_eq!(tx.time, Some(1_796_000_000));
    check_invariants(CoinId::Rdd, &coins, &outputs, &tx, p.default_fee_per_kb.0);
}

#[test]
fn insufficient_funds_and_dust_and_foreign_coins_are_refused() {
    let (keys, scripts) = wallet(1);
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let go = |coins: &[WalletUtxo], amt: u64| build_payment(p, coins, &[(scripts[0].clone(), Amount(amt))], &scripts[0], p.default_fee_per_kb, &keys, 0, SpendOptions::default());
    let coins = utxos(&[1_000_000], &scripts);
    assert!(matches!(go(&coins, 1_000_000), Err(ChainError::InsufficientFunds { .. })), "amount plus fee exceeds the balance");
    assert!(matches!(go(&[], 10_000), Err(ChainError::InsufficientFunds { .. })));
    assert!(matches!(go(&coins, 100), Err(ChainError::Dust { .. })));
    assert!(matches!(go(&coins, 5_459), Err(ChainError::Dust { limit: 5460, .. })), "one below LTC's dust limit");
    let other = vec![WalletUtxo { outpoint: OutPoint { txid: Txid([9; 32]), vout: 0 }, value: Amount(9_000_000), script_pubkey: p2pkh_script(&[7; 20]) }];
    assert_eq!(go(&other, 100_000).unwrap_err(), ChainError::Signing, "no key for the coin");
    // a fee above 10% of the amount is refused unless overridden
    let coins = utxos(&[400_000], &scripts);
    let r = build_payment(p, &coins, &[(scripts[0].clone(), Amount(20_000))], &scripts[0], Amount(1_000_000), &keys, 0, SpendOptions::default());
    assert!(matches!(r, Err(ChainError::FeeTooHigh { .. })), "{r:?}");
}

#[test]
fn selection_is_deterministic_and_largest_first() {
    let (keys, scripts) = wallet(3);
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let coins = utxos(&[1_000_000, 9_000_000, 3_000_000, 9_000_000], &scripts);
    let mut shuffled = coins.clone();
    shuffled.reverse();
    let outputs = vec![(scripts[0].clone(), Amount(12_000_000))];
    let a = build_payment(p, &coins, &outputs, &scripts[1], p.default_fee_per_kb, &keys, 0, SpendOptions::default()).unwrap();
    let b = build_payment(p, &shuffled, &outputs, &scripts[1], p.default_fee_per_kb, &keys, 0, SpendOptions::default()).unwrap();
    assert_eq!(a, b, "the order of the input list does not matter");
    assert_eq!(a.inputs.len(), 2);
    assert!(a.inputs.iter().all(|i| coins.iter().find(|c| c.outpoint == i.prev).unwrap().value.0 == 9_000_000));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn payments_always_satisfy_the_invariants(
        values in prop::collection::vec(1_000u64..2_000_000_000, 1..12),
        amounts in prop::collection::vec(5_460u64..500_000_000, 1..4),
        fee_rate in 0u64..200_000,
        rdd in any::<bool>(),
    ) {
        let coin = if rdd { CoinId::Rdd } else { CoinId::Ltc };
        let p = params(coin, Network::Regtest).unwrap();
        let (keys, scripts) = wallet(3);
        let coins = utxos(&values, &scripts);
        let outputs: Vec<_> = amounts.iter().enumerate().map(|(i, a)| (scripts[i % 3].clone(), Amount(*a))).collect();
        let opts = SpendOptions { allow_high_fee: true, ..Default::default() };
        match build_payment(p, &coins, &outputs, &scripts[2], Amount(fee_rate), &keys, 1_796_000_000, opts) {
            Ok(tx) => {
                check_invariants(coin, &coins, &outputs, &tx, fee_rate);
                // overpayment is bounded: leftover below dust goes to the fee, never more than dust plus a change output's cost
                let in_sum: u64 = tx.inputs.iter().map(|i| coins.iter().find(|c| c.outpoint == i.prev).unwrap().value.0).sum();
                let out_sum: u64 = tx.outputs.iter().map(|o| o.value.0).sum();
                let size = tx.serialize(p).len() as u64;
                let rate = fee_rate.max(p.min_relay_fee_per_kb.0);
                let needed = (size * rate).div_ceil(1000);
                let slack = p.dust_limit().0 + (50 * rate).div_ceil(1000) + 2 * rate.div_ceil(1000);
                if tx.outputs.len() == outputs.len() {
                    prop_assert!(in_sum - out_sum - needed <= slack, "overpaid {} (slack {})", in_sum - out_sum - needed, slack);
                }
                // the same inputs give the same transaction
                let again = build_payment(p, &coins, &outputs, &scripts[2], Amount(fee_rate), &keys, 1_796_000_000, opts).unwrap();
                prop_assert_eq!(tx, again);
            }
            Err(ChainError::InsufficientFunds { have, need }) => {
                prop_assert_eq!(have, values.iter().sum::<u64>());
                prop_assert!(need > have);
            }
            Err(e) => prop_assert!(false, "unexpected error {e}"),
        }
    }
}
