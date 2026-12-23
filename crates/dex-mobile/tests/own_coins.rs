//! The phone's own scan against a real daemon on regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind DIVID=~/.boxwallet/divid \
//!     cargo test -p dex-mobile --test own_coins -- --ignored --test-threads=1

use dex_chain::address::Address;
use dex_chain::params;
use dex_mobile::api::{BuildPaymentRequest, PaymentUtxoInput, build_signed_payment};
use dex_mobile::own::{ScanRequest, ScanResult, scan};
use dex_spv::{SyncConfig, SyncHandle};
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use std::cell::RefCell;
use std::time::Duration;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// Asks until the scan is done, has `coins` coins and holds each one's transaction.
async fn finished(handle: &SyncHandle, dir: &std::path::Path, request: &ScanRequest, coins: usize) -> ScanResult {
    let p = params(request.coin.parse().unwrap(), Network::Regtest).unwrap();
    for _ in 0..600 {
        let wanted = RefCell::new(Vec::new());
        let r = scan(p, handle, dir, 0, now(), request, |_| panic!("no restart needed"), |h| wanted.borrow_mut().push(h)).unwrap();
        if r.state == "done" && r.coins.len() == coins && r.coins.iter().all(|c| !c.tx_raw.is_empty()) {
            return r;
        }
        for height in wanted.into_inner() {
            dex_mobile::own::remember_block(handle, height).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the scan did not finish with {coins} coins");
}

/// A payment to the wallet's address `i` is found, then a later one, then one made while nothing was reading.
async fn run(coin: CoinId, env: &str, port: u16, extra: &[&str]) {
    let Ok(binary) = std::env::var(env) else {
        eprintln!("{env} is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(coin, net).unwrap();
    let divi = coin == CoinId::Divi;
    let w = Wallet::from_words(WORDS).unwrap();
    let address = |i| w.receive_address(coin, net, i).unwrap();
    let script = |i| hex::encode(Address::parse(&address(i), p).unwrap().script_pubkey().as_bytes());
    let mut args = vec!["-listen=1", "-bind=127.0.0.1"];
    args.extend_from_slice(extra);
    let node = Node::start(&binary, coin.ticker(), port, &args);
    let miner = if divi {
        // Divi mines into its own wallet; mature some of it to pay from
        node.rpc("setgenerate", json!([30]));
        String::new()
    } else {
        node.rpc("createwallet", json!(["t"]));
        let miner = node.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
        // ReddCoin turns to proof of stake near block 90, which this cannot mine
        node.rpc("generatetoaddress", json!([if coin == CoinId::Rdd { 70 } else { 150 }, miner]));
        miner
    };
    let pay = |i| {
        node.rpc("sendtoaddress", json!([address(i), 1]));
        if divi {
            node.rpc("setgenerate", json!([1]));
        } else {
            node.rpc("generatetoaddress", json!([1, miner]));
        }
    };
    pay(0);

    let dir = tempfile::tempdir().unwrap();
    let request = ScanRequest { coin: coin.ticker().into(), scripts: vec![script(0), script(1)], since: now(), known: vec![] };
    let follow = || {
        let mut cfg = SyncConfig::for_network(net);
        cfg.connect = vec![([127, 0, 0, 1], node.p2p_port).into()];
        cfg.target_peers = 1;
        cfg.quorum = 1;
        cfg.mempool = false;
        dex_spv::sync::spawn(p, cfg)
    };

    let handle = follow();
    let r = finished(&handle, dir.path(), &request, 1).await;
    assert_eq!((r.coins[0].value_units.as_str(), r.coins[0].confirmations, r.older_not_read), ("100000000", 1, false));
    assert_eq!(r.coins[0].script, script(0));
    // and it is in the phone's own history, with what it brought and when
    let entry = &r.history[0];
    assert_eq!((entry.txid.as_str(), entry.delta_units.as_str()), (r.coins[0].txid.as_str(), r.coins[0].value_units.as_str()));
    assert!(entry.confirmations >= 1 && entry.time > 0);
    // what the scan hands over must be spendable by the app's own payment builder as it stands
    let found = &r.coins[0];
    build_signed_payment(BuildPaymentRequest {
        words: WORDS.into(),
        coin: coin.ticker().into(),
        network: net.name().into(),
        to_address: address(1),
        amount_units: "50000000".into(),
        utxos: vec![PaymentUtxoInput { txid: found.txid.clone(), vout: found.vout, prev_tx_raw: found.tx_raw.clone() }],
        max_receive_index: 1,
        max_change_index: 0,
        fee_per_kb_units: None,
    })
    .expect("a scanned coin can be spent");

    // a coin paid while running is found
    pay(1);
    finished(&handle, dir.path(), &request, 2).await;
    assert!(dir.path().join(format!("scan-{}-regtest.bin", coin.ticker())).exists(), "what was read is saved");

    // after being stopped, it carries on from what was saved and sees what happened meanwhile
    dex_mobile::own::stop(dir.path(), net);
    drop(handle);
    pay(0);
    let again = follow();
    finished(&again, dir.path(), &request, 3).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn ltc_the_phone_finds_its_own_coins() {
    run(CoinId::Ltc, "LITECOIND", 19831, &["-blockfilterindex=1", "-peerblockfilters=1", "-fallbackfee=0.0002"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs REDDCOIND"]
async fn rdd_the_phone_finds_its_own_coins() {
    run(CoinId::Rdd, "REDDCOIND", 19832, &["-vbparams=cltv:-1:-1", "-fallbackfee=0.01"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DIVID"]
async fn divi_the_phone_finds_its_own_coins() {
    run(CoinId::Divi, "DIVID", 19833, &[]).await;
}
