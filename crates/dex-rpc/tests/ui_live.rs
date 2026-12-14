//! Sets up the world a person would see in the web UI: a taker with a locked wallet (RDD) and a maker offering LTC,
//! on real litecoind and reddcoind (regtest), then waits while a browser (or a person) uses
//! http://127.0.0.1:17701/ui/#token=abc123def456 . Coordinates through files in $UI_LIVE_DIR:
//! it writes `ready`, and finishes when `done` appears.
//!
//!   UI_LIVE_DIR=/some/dir LITECOIND=... REDDCOIND=... cargo test -p dex-rpc --test ui_live -- --ignored --nocapture

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;

const MAKER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TAKER_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

async fn start_node(dir: &std::path::Path, ltc: &Daemon, rdd: &Daemon) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], ltc.p2p_port).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], rdd.p2p_port).into()])]);
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &connect);
    node
}

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND, REDDCOIND and UI_LIVE_DIR"]
async fn a_world_for_the_web_ui() {
    let (Ok(lb), Ok(rb), Ok(dir)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND"), std::env::var("UI_LIVE_DIR")) else {
        eprintln!("LITECOIND, REDDCOIND and UI_LIVE_DIR are not set: skipping");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let ltc = Daemon::start(&lb, "UILIVEL", 18300, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, "UILIVER", 18310, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let (dm, dt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (maker, taker) = (start_node(dm.path(), &ltc, &rdd).await, start_node(dt.path(), &ltc, &rdd).await);
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    for (node, dir) in [(&maker, dm.path()), (&taker, dt.path())] {
        let net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
        node.start_p2p(net).unwrap();
    }
    maker.start_swaps().await;
    taker.start_swaps().await;
    maker.start_orders().await;
    taker.start_orders().await;

    let maker_ltc = maker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let taker_rdd = taker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
    rdd.rpc("generatetoaddress", json!([1, taker_rdd]));
    ltc.rpc("generatetoaddress", json!([105, maker_ltc]));
    rdd.rpc("generatetoaddress", json!([61, taker_rdd]));
    let t = Instant::now();
    while !(confirmed(&maker, CoinId::Ltc) > 0 && confirmed(&taker, CoinId::Rdd) > 0) {
        assert!(t.elapsed() < Duration::from_secs(120), "funds never became spendable");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // the taker's person has written the words down: confirm the backup, then lock, as a returning user would find it
    let challenge = taker.backup_challenge().await.unwrap();
    let words: Vec<&str> = TAKER_WORDS.split(' ').collect();
    taker.confirm_backup(challenge.positions.iter().map(|p| words[p - 1].to_owned()).collect()).await.unwrap();
    let maker_challenge = maker.backup_challenge().await.unwrap();
    let mwords: Vec<&str> = MAKER_WORDS.split(' ').collect();
    maker.confirm_backup(maker_challenge.positions.iter().map(|p| mwords[p - 1].to_owned()).collect()).await.unwrap();

    // connect the two through each other's address, then the maker offers 2 LTC at 5 RDD each
    let addr = loop {
        if let Some(a) = maker.net_info().await.unwrap().listen_addrs.first() {
            break format!("{a}/p2p/{}", maker.net_info().await.unwrap().peer_id);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    taker.net_connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let order = maker.orders_create("LTC-RDD".into(), "sell".into(), "2".into(), "5".into(), Some("0.5".into()), None).await.unwrap();
    println!("order: {}", order.summary);
    taker.book_watch("LTC-RDD".into()).await.unwrap();
    let t = Instant::now();
    while !taker.book_get("LTC-RDD".into(), None).map(|b| b.asks.iter().any(|o| o.order_id == order.order_id)).unwrap_or(false) {
        assert!(t.elapsed() < Duration::from_secs(40), "the order never reached the taker");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    taker.wallet_lock().await.unwrap();

    let (_h1, a1) = dex_rpc::serve(taker.clone(), "127.0.0.1:17701".parse().unwrap(), "abc123def456".into()).await.unwrap();
    let (_h2, _a2) = dex_rpc::serve(maker.clone(), "127.0.0.1:17702".parse().unwrap(), "abc123def456".into()).await.unwrap();
    println!("taker UI at http://{a1}/ui/#token=abc123def456");
    std::fs::write(dir.join("ready"), "1").unwrap();

    // mine blocks now and then so confirmations keep coming while the swap runs
    let t = Instant::now();
    while !dir.join("done").exists() {
        assert!(t.elapsed() < Duration::from_secs(900), "nobody finished");
        tokio::time::sleep(Duration::from_secs(4)).await;
        ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
        rdd.rpc("generatetoaddress", json!([1, taker_rdd]));
    }
}
