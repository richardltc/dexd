//! A restored wallet finds coins far beyond its first addresses, and `wallet.rescan` reads the chain again.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-node --test rescan -- --ignored

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore, Wallet};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(90) {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn coins_beyond_the_first_addresses_are_found() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let daemon = Daemon::start(&binary, "RESC", 28720, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    // coins paid to receive addresses 5, 22, 41 and 60 and change addresses 15 and 30: each is within the gap limit (20)
    // of the one before, so a wallet that extends its watched addresses as coins turn up finds all of them
    let w = Wallet::from_words(WORDS).unwrap();
    for i in [5u32, 22, 41, 60] {
        daemon.rpc("generatetoaddress", json!([1, w.receive_address(CoinId::Ltc, Network::Regtest, i).unwrap()]));
    }
    for i in [15u32, 30] {
        daemon.rpc("generatetoaddress", json!([1, w.change_address(CoinId::Ltc, Network::Regtest, i).unwrap()]));
    }
    daemon.rpc("generatetoaddress", json!([110, "mkHS9ne12qx9pS9VojpwU5xtRd4T7X7ZUt"]));

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], daemon.p2p_port).into()])]));
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();

    let confirmed = |n: &Node| n.wallet_balance(Some(CoinId::Ltc)).ok().and_then(|v| v.first().map(|b| (b.confirmed_units, b.immature_units, b.scanning)));
    // all six blocks' rewards (50 each) are found, though only the first 20 addresses were watched at the start
    wait_for("coins on all six addresses", || confirmed(&node).is_some_and(|(c, i, scanning)| !scanning && c + i == 6 * 50 * 100_000_000)).await;
    // the counters catch up a moment after the coins show
    tokio::time::sleep(Duration::from_secs(4)).await;
    // the next address handed out is past the last one that received coins
    let next = node.wallet_new_address(CoinId::Ltc).await.unwrap();
    assert_eq!(next.index, 61);

    // a rescan finds the same coins again
    let msg = node.wallet_rescan(Some(CoinId::Ltc)).await.unwrap();
    assert!(msg.contains("again"));
    wait_for("the same coins after a rescan", || confirmed(&node).is_some_and(|(c, i, scanning)| !scanning && c + i == 6 * 50 * 100_000_000)).await;
    assert!(node.wallet_rescan(Some(CoinId::Rdd)).await.is_err(), "a coin that is not enabled");
}
