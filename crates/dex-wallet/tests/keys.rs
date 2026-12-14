//! Keys checked against an independent pure-Python BIP32/BIP39 implementation (tools/spikes/bip44_vectors.py),
//! whose first LTC address also matches the well-known value for this phrase, and whose WIF the real
//! litecoind and reddcoind accepted as their own.

use dex_wallet::Wallet;
use dex_types::{CoinId, Network};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/keys.json")).unwrap()
}

fn wallet(v: &Value) -> Wallet {
    Wallet::from_words(v["phrase"].as_str().unwrap()).unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

#[test]
fn keys_and_addresses_match_the_independent_implementation() {
    let v = vectors();
    let w = wallet(&v);
    for (coin, name) in [(CoinId::Ltc, "ltc"), (CoinId::Rdd, "rdd"), (CoinId::Divi, "divi")] {
        let c = &v["coins"][name];
        for r in c["receive"].as_array().unwrap() {
            let i = r["index"].as_u64().unwrap() as u32;
            assert_eq!(hex::encode(&w.receive_key(coin, Network::Mainnet, i).unwrap()[..]), s(&r["key"]), "{name} receive {i}");
            assert_eq!(w.receive_address(coin, Network::Mainnet, i).unwrap(), s(&r["address"]), "{name} address {i}");
        }
        assert_eq!(hex::encode(&w.change_key(coin, Network::Mainnet, 0).unwrap()[..]), s(&c["change"][0]["key"]));
        for sw in c["swap"].as_array().unwrap() {
            let i = sw["index"].as_u64().unwrap() as u32;
            assert_eq!(hex::encode(&w.swap_key(coin, Network::Mainnet, i).unwrap()[..]), s(&sw["key"]), "{name} swap key {i}");
            for (n, id) in c["swap_ids"].as_array().unwrap().iter().enumerate() {
                let id = hex::decode(s(id)).unwrap();
                assert_eq!(hex::encode(&w.swap_secret(coin, Network::Mainnet, i, &id).unwrap()[..]), s(&sw["secrets"][n]), "{name} swap secret {i}/{n}");
            }
        }
    }
    assert_eq!(w.receive_address(CoinId::Ltc, Network::Mainnet, 0).unwrap(), "LUWPbpM43E2p7ZSh8cyTBEkvpHmr3cB8Ez");
    // Bitcoin: the well-known first address of the "abandon ... about" phrase (BIP44, coin type 0)
    assert_eq!(w.receive_address(CoinId::Btc, Network::Mainnet, 0).unwrap(), "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA");
    // DIVI uses coin type 301 (decided 2026-12-10)
    assert_eq!(w.receive_address(CoinId::Divi, Network::Mainnet, 0).unwrap(), "DHnrKW52thFXkbftiAFNnmCjP176vkWnRK");
}

#[test]
fn swap_keys_secrets_and_receive_keys_never_collide() {
    let w = wallet(&vectors());
    let recv = w.receive_key(CoinId::Ltc, Network::Mainnet, 0).unwrap();
    let swap = w.swap_key(CoinId::Ltc, Network::Mainnet, 0).unwrap();
    let change = w.change_key(CoinId::Ltc, Network::Mainnet, 0).unwrap();
    assert!(recv[..] != swap[..] && recv[..] != change[..] && swap[..] != change[..]);
    let a = w.swap_secret(CoinId::Ltc, Network::Mainnet, 0, b"id-one").unwrap();
    let b = w.swap_secret(CoinId::Ltc, Network::Mainnet, 0, b"id-two").unwrap();
    let c = w.swap_secret(CoinId::Ltc, Network::Mainnet, 1, b"id-one").unwrap();
    assert!(a[..] != b[..] && a[..] != c[..], "a different swap id or index gives a different secret");
    assert_eq!(a[..], w.swap_secret(CoinId::Ltc, Network::Mainnet, 0, b"id-one").unwrap()[..], "and it is reproducible");
    // another coin gives other keys, and testnet uses coin type 1
    assert!(w.receive_key(CoinId::Rdd, Network::Mainnet, 0).unwrap()[..] != recv[..]);
    assert!(w.receive_key(CoinId::Ltc, Network::Testnet, 0).unwrap()[..] != recv[..]);
    assert!(w.receive_key(CoinId::Pec, Network::Mainnet, 0).is_err(), "disabled coin is refused");
}

#[test]
fn key_ring_signs_payments_for_its_own_addresses_only() {
    use dex_chain::address::{Address, hash160, p2pkh_script};
    use dex_chain::htlc::SpendOptions;
    use dex_chain::payment::{WalletUtxo, build_payment};
    use dex_chain::{OutPoint, Txid, params};
    use dex_types::Amount;
    let w = wallet(&vectors());
    let p = params(CoinId::Ltc, Network::Mainnet).unwrap();
    let ring = w.key_ring(CoinId::Ltc, Network::Mainnet, 3, 1).unwrap();
    let addr = w.receive_address(CoinId::Ltc, Network::Mainnet, 2).unwrap();
    let script = Address::parse(&addr, p).unwrap().script_pubkey();
    let coin = WalletUtxo { outpoint: OutPoint { txid: Txid([5; 32]), vout: 0 }, value: Amount(100_000_000), script_pubkey: script.clone() };
    let tx = build_payment(p, std::slice::from_ref(&coin), &[(p2pkh_script(&hash160(&[2; 33])), Amount(10_000_000))], &script, p.default_fee_per_kb, &ring, 0, SpendOptions::default()).unwrap();
    assert_eq!(tx.inputs.len(), 1);
    // a coin beyond the ring's range has no key
    let far = Address::parse(&w.receive_address(CoinId::Ltc, Network::Mainnet, 50).unwrap(), p).unwrap().script_pubkey();
    let coin2 = WalletUtxo { script_pubkey: far, ..coin };
    assert!(build_payment(p, &[coin2], &[(script.clone(), Amount(10_000_000))], &script, p.default_fee_per_kb, &ring, 0, SpendOptions::default()).is_err());
}
