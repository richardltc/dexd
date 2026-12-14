//! Bitcoin addresses and scripts against the examples published in the Bitcoin documentation (BIP13, BIP173 and the
//! classic address examples), so the prefixes and checksums in the parameters are tested against sources other than
//! this code.

use dex_chain::address::Address;
use dex_chain::params;
use dex_types::{CoinId, Network};

fn script_hex(addr: &str, net: Network) -> String {
    hex::encode(Address::parse(addr, params(CoinId::Btc, net).unwrap()).unwrap().script_pubkey().as_bytes())
}

#[test]
fn published_mainnet_addresses_give_the_published_scripts() {
    // P2PKH: 76a914 <hash160> 88ac
    assert_eq!(script_hex("1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2", Network::Mainnet), "76a91477bff20c60e522dfaa3350c39b030a5d004e839a88ac");
    // P2SH: a914 <hash160> 87
    assert_eq!(script_hex("3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", Network::Mainnet), "a914b472a266d0bd89c13706a4132ccfb16f7c3b9fcb87");
    // P2WPKH, BIP173's own test vector
    assert_eq!(script_hex("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", Network::Mainnet), "0014751e76e8199196d454941c45d1b3a323f1433bd6");
}

#[test]
fn addresses_of_other_chains_and_networks_are_refused() {
    let main = params(CoinId::Btc, Network::Mainnet).unwrap();
    // a Litecoin address, a bech32 address for the wrong network, and a damaged checksum
    assert!(Address::parse("LUWPbpM43E2p7ZSh8cyTBEkvpHmr3cB8Ez", main).is_err());
    assert!(Address::parse("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", main).is_err());
    assert!(Address::parse("1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN3", main).is_err());
    assert!(Address::parse("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t5", main).is_err());
}

#[test]
fn a_p2sh_script_is_written_back_as_a_3_address() {
    let main = params(CoinId::Btc, Network::Mainnet).unwrap();
    let script = hex::decode("a914b472a266d0bd89c13706a4132ccfb16f7c3b9fcb87").unwrap();
    let a = Address::parse("3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", main).unwrap();
    assert_eq!(a.script_pubkey().as_bytes(), &script[..]);
    assert_eq!(a.encode(main).unwrap(), "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy");
}

#[test]
fn bitcoin_regtest_addresses_use_the_regtest_prefixes() {
    let reg = params(CoinId::Btc, Network::Regtest).unwrap();
    assert_eq!((reg.p2pkh_prefix, reg.p2sh_prefix, reg.bech32_hrp), (111, 196, Some("bcrt")));
    // BIP173's regtest example
    assert_eq!(hex::encode(Address::parse("bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080", reg).unwrap().script_pubkey().as_bytes()), "0014751e76e8199196d454941c45d1b3a323f1433bd6");
}

#[test]
fn bitcoin_has_the_dust_limit_everyone_knows() {
    let p = params(CoinId::Btc, Network::Mainnet).unwrap();
    assert_eq!(p.dust_limit().0, 546);
    assert_eq!(p.min_relay_fee_per_kb.0, 1_000);
}
