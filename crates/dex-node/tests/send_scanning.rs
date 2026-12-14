//! No payment is built while the wallet is still being read: the balance would be incomplete.

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore, Wallet};
use std::collections::HashMap;
use std::sync::Arc;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

#[tokio::test(flavor = "multi_thread")]
async fn sending_is_refused_with_a_clear_code_while_the_wallet_is_being_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    // a coin whose only peer does not exist: it never gets as far as reading a block
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();
    let dest = Wallet::from_words(WORDS).unwrap().receive_address(CoinId::Ltc, Network::Regtest, 3).unwrap();

    for dry_run in [true, false] {
        let e = node.wallet_send(CoinId::Ltc, dest.clone(), "1".into(), None, dry_run).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::WalletScanning, "dry_run={dry_run}: {}", e.message);
        assert!(e.message.contains("still reading blocks for your wallet"), "{}", e.message);
        assert_eq!(e.code.code(), 1207);
        assert!(e.hint().contains("scanning: false"));
    }
    // the balance says the same thing
    assert!(node.wallet_balance(Some(CoinId::Ltc)).unwrap()[0].scanning);
    // and nothing was saved as pending
    assert!(node.wallet_transactions(CoinId::Ltc, None, None).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn offers_and_swaps_are_refused_the_same_way_while_the_wallet_is_being_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();

    // the shared check, and the progress behind it
    assert_eq!(node.wallet_scan_percent(CoinId::Ltc), Some(0));
    assert_eq!(node.require_wallet_read(CoinId::Rdd).unwrap_err().code, ErrorCode::WalletScanning);
    // a coin dexd does not follow is not "scanning"
    assert_eq!(node.wallet_scan_percent(CoinId::Btc), None);

    // an offer promises coins: refused (a sell order gives the base coin, a buy order the quote coin)
    for side in ["sell", "buy"] {
        let e = node.orders_create("LTC-RDD".into(), side.into(), "1".into(), "2".into(), None, None).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::WalletScanning, "{side}: {}", e.message);
    }
}
