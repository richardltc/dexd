//! A restart continues from the saved headers instead of starting again at the checkpoint.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-spv --test header_cache -- --ignored

use dex_chain::params;
use dex_spv::sync::{self, SyncConfig};
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use serde_json::json;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn headers_are_kept_between_runs() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let node = Node::start(&binary, "HDRC", 28640, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let addr = ([127, 0, 0, 1], node.p2p_port).into();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("h.bin");
    let cfg = || SyncConfig { target_peers: 1, quorum: 1, connect: vec![addr], cache_path: Some(cache.clone()), start_height: None, mempool: true };
    // any address will do for mining
    let to = dex_wallet::Wallet::from_words("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap().receive_address(CoinId::Ltc, Network::Regtest, 0).unwrap();
    node.rpc("generatetoaddress", json!([40, to]));

    let first = sync::spawn(p, cfg());
    let t = Instant::now();
    while first.tip_height() < 40 {
        assert!(t.elapsed() < Duration::from_secs(60), "never synced");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    while !cache.exists() {
        assert!(t.elapsed() < Duration::from_secs(90), "headers were never saved");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // a second run with no peer to ask already knows the chain
    let offline = sync::spawn(p, SyncConfig { target_peers: 1, quorum: 1, connect: vec![([127, 0, 0, 1], 1).into()], cache_path: Some(cache.clone()), start_height: None, mempool: true });
    assert_eq!(offline.tip_height(), first.tip_height(), "the saved headers were not loaded");
}
