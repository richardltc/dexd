//! The fee rate dexd pays on its own: a coin's built-in rate, or the one the user set, never out of range.

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{Amount, CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore};
use std::collections::HashMap;
use std::sync::Arc;

fn node(network: Network) -> Arc<Node> {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let n = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network }, keystore, store);
    std::mem::forget(dir);
    n
}

#[test]
fn the_built_in_rate_is_used_until_the_user_sets_one() {
    let n = node(Network::Mainnet);
    assert_eq!(n.fee_per_kb(CoinId::Btc), Amount(20_000));
    assert_eq!(n.fee_per_kb(CoinId::Ltc), Amount(10_000));
    n.set_fee_overrides(HashMap::from([(CoinId::Btc, Amount(50_000))])).unwrap();
    assert_eq!(n.fee_per_kb(CoinId::Btc), Amount(50_000));
    assert_eq!(n.fee_per_kb(CoinId::Ltc), Amount(10_000), "other coins are untouched");
}

#[test]
fn a_rate_that_looks_like_a_typo_is_refused() {
    let n = node(Network::Mainnet);
    // below the relay minimum (1 sat/vB): the transaction would never be relayed
    let e = n.set_fee_overrides(HashMap::from([(CoinId::Btc, Amount(500))])).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidAmount);
    // more than 1000 times the minimum: 0.01 BTC per kB would burn a fortune in fees
    let e = n.set_fee_overrides(HashMap::from([(CoinId::Btc, Amount(1_000_001))])).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidAmount);
    assert!(n.set_fee_overrides(HashMap::from([(CoinId::Btc, Amount(1_000_000))])).is_ok());
}

#[test]
fn a_coin_without_parameters_cannot_be_given_a_rate() {
    let n = node(Network::Testnet);
    let e = n.set_fee_overrides(HashMap::from([(CoinId::Btc, Amount(20_000))])).unwrap_err();
    assert_eq!(e.code, ErrorCode::CoinNotSupported);
}
