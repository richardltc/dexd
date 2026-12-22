//! The wallet scan with compact filters against real daemons on regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind BITCOIND=/path/to/bitcoind cargo test -p dex-spv --test filters -- --ignored --test-threads=1

use dex_chain::address::Address;
use dex_chain::params;
use dex_spv::sync::{SyncConfig, SyncHandle, spawn};
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use std::time::Duration;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn until(what: &str, ok: impl Fn() -> bool) {
    for _ in 0..600 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn caught_up(h: &SyncHandle, height: u64) {
    until("the scan", || h.tip_height() as u64 == height && h.status().scanned_height.map(u64::from) == Some(height)).await;
}

async fn run(coin: CoinId, env: &str, port: u16, blocks: u32) {
    let Ok(binary) = std::env::var(env) else {
        eprintln!("{env} is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(coin, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let address = |i| w.receive_address(coin, net, i).unwrap();
    let script = |a: &str| Address::parse(a, p).unwrap().script_pubkey();
    let (mine, contract, elsewhere) = (address(0), address(1), address(2));

    let node = Node::start(&binary, coin.ticker(), port, &["-listen=1", "-blockfilterindex=1", "-peerblockfilters=1", "-fallbackfee=0.0002"]);
    node.rpc("createwallet", json!(["t"]));
    let miner = node.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    node.rpc("generatetoaddress", json!([blocks, miner]));
    let pay = |to: &str| {
        node.rpc("sendtoaddress", json!([to, 1]));
        node.rpc("generatetoaddress", json!([1, miner]));
    };
    pay(&mine);
    node.rpc("generatetoaddress", json!([40, miner]));
    pay(&mine);
    for _ in 0..12 {
        pay(&mine); // more matching blocks than one round of downloads takes
    }

    let mut cfg = SyncConfig::for_network(net);
    cfg.connect = vec![([127, 0, 0, 1], node.p2p_port).into()];
    let h = spawn(p, cfg);
    h.watch(&[script(&mine)], 0, false);
    let height = || node.rpc("getblockcount", json!([])).as_u64().unwrap();
    caught_up(&h, height()).await;
    assert!(h.using_filters(), "{coin}: the filters were used");
    assert_eq!(h.utxos().len(), 14, "{coin}: every payment was found");

    // a payment and its spend seen as new blocks arrive
    pay(&mine);
    pay(&elsewhere);
    caught_up(&h, height()).await;
    assert!(h.using_filters());
    assert_eq!(h.utxos().len(), 15, "{coin}: a new payment was found");

    // a swap contract: from its first possible block, every block is read whole
    let from = height() as u32 + 1;
    h.watch_contract(&[script(&contract)], from);
    pay(&contract);
    caught_up(&h, height()).await;
    assert!(!h.using_filters(), "{coin}: blocks that could hold a contract are read whole");
    assert_eq!(h.outputs().len(), 16, "{coin}: the contract was found");
    assert_eq!(h.wallet_utxos().len(), 15, "{coin}: and is not counted as the wallet's");

    // the swap has ended: filters are used again, and the contract is still followed
    h.release_contract(&[script(&contract)]);
    pay(&mine);
    pay(&contract);
    caught_up(&h, height()).await;
    assert!(h.using_filters(), "{coin}: filters again once no swap is open");
    assert_eq!(h.outputs().len(), 18, "{coin}: a late payment to the contract is still seen");
}

#[tokio::test]
#[ignore = "needs LITECOIND"]
async fn litecoin() {
    run(CoinId::Ltc, "LITECOIND", 19811, 300).await;
}

#[tokio::test]
#[ignore = "needs BITCOIND"]
async fn bitcoin() {
    // more blocks than one request for filters may cover
    run(CoinId::Btc, "BITCOIND", 19821, 1100).await;
}
