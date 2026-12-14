//! The wallet scan survives a restart: a second dexd that cannot reach any peer still shows the balance the first one
//! had read, and carries on from the saved blocks instead of reading them all again.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-node --test scan_restart -- --ignored

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const PASSWORD: &str = "a-test-password";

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

fn node_in(dir: &std::path::Path, peer: std::net::SocketAddr) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![peer])]));
    node
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn a_restart_carries_on_from_the_saved_scan() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(&binary, "RESTART", 28720, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let peer = ([127, 0, 0, 1], daemon.p2p_port).into();

    // first run: read 106 blocks that pay the wallet
    let first = node_in(dir.path(), peer);
    first.wallet_restore(PASSWORD.into(), WORDS.into()).await.unwrap();
    let a = first.wallet_new_address(CoinId::Ltc).await.unwrap();
    daemon.rpc("generatetoaddress", json!([106, a.address]));
    wait_for("the wallet to see 106 blocks", || first.wallet_balance(Some(CoinId::Ltc)).map(|v| !v[0].scanning && v[0].scanned_height == Some(106)).unwrap_or(false)).await;
    let before = first.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
    assert!(before.confirmed_units > 0);
    let txs_before = first.wallet_transactions(CoinId::Ltc, None, None).unwrap().len();
    assert!(txs_before > 0);
    // it saves a few seconds after a change, and the header file every 20 s
    let headers = dir.path().join("headers-LTC-regtest.bin");
    wait_for("the headers and the scan to be saved", || headers.exists() && std::fs::metadata(&headers).map(|m| m.len() > 80 * 100).unwrap_or(false)).await;
    tokio::time::sleep(Duration::from_secs(25)).await;
    drop(first);

    // second run: the peer is gone, so nothing can be read from the network
    drop(daemon);
    let second = node_in(dir.path(), ([127, 0, 0, 1], 28729).into());
    second.wallet_unlock(PASSWORD.into(), None).await.unwrap();
    let after = second.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
    assert_eq!(after.confirmed_units, before.confirmed_units, "the saved scan gives the balance back without any block being read");
    assert_eq!(after.immature_units, before.immature_units);
    assert_eq!(second.wallet_transactions(CoinId::Ltc, None, None).unwrap().len(), txs_before);
    // (the status line follows within a second)
    wait_for("the status to show the restored scan", || second.wallet_balance(Some(CoinId::Ltc)).map(|v| v[0].scanned_height == Some(106)).unwrap_or(false)).await;
}
