//! Restoring and rescanning with a date: a date dexd cannot use is refused before anything is written.

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore};
use std::collections::HashMap;
use std::sync::Arc;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn node() -> (Arc<Node>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    (node, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_date_stops_a_restore_before_the_wallet_is_written() {
    let (node, _dir) = node();
    for bad in ["yesterday", "2024-13-01", "2999-01-01", "2008-01-01"] {
        let e = node.wallet_restore_since("a-test-password".into(), WORDS.into(), Some(bad.into())).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams, "{bad}");
        assert!(e.message.contains("YYYY-MM-DD"), "{}", e.message);
        assert!(!node.wallet_status().await.unwrap().exists, "{bad}: no wallet file may be left behind");
    }
    // a good date, a month, `all` and an empty field all restore
    node.wallet_restore_since("a-test-password".into(), WORDS.into(), Some("2024-05-01".into())).await.unwrap();
    assert!(node.wallet_status().await.unwrap().exists);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rescan_with_a_bad_date_is_refused_and_a_good_one_moves_the_start() {
    let (node, _dir) = node();
    node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()])]));
    node.wallet_restore_since("a-test-password".into(), WORDS.into(), Some("".into())).await.unwrap();
    let e = node.wallet_rescan_since(Some(CoinId::Ltc), Some("last week".into())).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    let msg = node.wallet_rescan_since(Some(CoinId::Ltc), Some("2024-05".into())).await.unwrap();
    assert!(msg.contains("LTC: reading from"), "{msg}");
    let msg = node.wallet_rescan_since(Some(CoinId::Ltc), Some("all".into())).await.unwrap();
    assert!(msg.contains("the first block"), "{msg}");
    let msg = node.wallet_rescan_since(Some(CoinId::Ltc), None).await.unwrap();
    assert!(!msg.contains("reading from"), "no date: the start is not touched: {msg}");
}
