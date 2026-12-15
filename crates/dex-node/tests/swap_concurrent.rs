//! Several swaps at the same time between the same two dexd nodes, on real litecoind and reddcoind (regtest).
//!
//! One maker offers 3 LTC at 5 RDD each. The taker takes it three times in a row, without waiting for any swap to
//! progress, so all three swaps fund, confirm and claim side by side from one wallet each. The checks:
//!   - every swap completes on both sides (none refunded, none stuck);
//!   - the wallets paid for all three (no coin was chosen for two swaps, no swap starved the others);
//!   - the maker's order shows what is left and what it was made for;
//!   - each side receives the other's coins, minus only network fees (the test's own mining pays rewards into the
//!     same wallets, so what each side gave cannot be read from its balance).
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_concurrent -- --ignored --nocapture

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAKER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TAKER_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";
const UNIT: u64 = 100_000_000;

async fn start_node(dir: &std::path::Path, ltc: &Daemon, rdd: &Daemon) -> (Arc<Node>, Arc<Store>) {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store.clone());
    let connect = HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], ltc.p2p_port).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], rdd.p2p_port).into()])]);
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &connect);
    (node, store)
}

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

async fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn three_swaps_at_once_all_complete() {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return;
    };
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let ltc = Daemon::start(&lb, "CONCL", 28900, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, "CONCR", 28910, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let (dm, dt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ((maker, _ms), (taker, _ts)) = (start_node(dm.path(), &ltc, &rdd).await, start_node(dt.path(), &ltc, &rdd).await);
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    for (node, dir) in [(&maker, dm.path()), (&taker, dt.path())] {
        let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
        net.target_peers = 0;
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
    // RDD regtest accepts proof-of-work blocks only up to about height 89
    rdd.rpc("generatetoaddress", json!([61, taker_rdd]));
    wait_for("funds to become spendable", 120, || confirmed(&maker, CoinId::Ltc) > 0 && confirmed(&taker, CoinId::Rdd) > 0).await;
    let (maker_rdd_before, taker_ltc_before) = (confirmed(&maker, CoinId::Rdd), confirmed(&taker, CoinId::Ltc));

    // a seed both know, so the two nodes find each other only through the network
    let seed_dir = tempfile::tempdir().unwrap();
    let mut seed_cfg = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], seed_dir.path().join("p2p.key"));
    seed_cfg.target_peers = 0;
    let seed = dex_net::P2p::start(seed_cfg).unwrap();
    let seed_addr = loop {
        if let Some(a) = seed.info().await.unwrap().listen_addrs.first() {
            break format!("{a}/p2p/{}", seed.peer_id());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    maker.net_connect(seed_addr.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let order = maker.orders_create("LTC-RDD".into(), "sell".into(), "3".into(), "5".into(), Some("0.5".into()), None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    taker.net_connect(seed_addr).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    taker.book_watch("LTC-RDD".into()).await.unwrap();
    wait_for("the order to reach the taker", 40, || taker.book_get("LTC-RDD".into(), None).map(|b| b.asks.iter().any(|o| o.order_id == order.order_id)).unwrap_or(false)).await;

    // three takes in a row, without waiting for any of them to move
    let amounts = ["0.5", "0.6", "0.7"];
    let mut ids = Vec::new();
    for a in amounts {
        let s = taker.swaps_take(order.order_id.clone(), a.into()).await.unwrap_or_else(|e| panic!("taking {a} LTC failed: {e:?}"));
        println!("started {} for {a} LTC: {}", &s.swap_id[..8], s.status);
        ids.push(s.swap_id);
    }
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 3, "three different swaps");

    let deadline = Instant::now() + Duration::from_secs(420);
    let (mut round, mut last) = (0u32, String::new());
    loop {
        ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
        round += 1;
        let states: Vec<(String, String)> = ids.iter().map(|id| (maker.swaps_get(id.clone()).map(|i| i.state).unwrap_or_else(|_| "?".into()), taker.swaps_get(id.clone()).map(|i| i.state).unwrap_or_else(|_| "?".into()))).collect();
        let on_rdd = states.iter().any(|(m, t)| matches!(t.as_str(), "funding_b" | "waiting_for_secret") || m == "claiming_b");
        if on_rdd && round.is_multiple_of(3) {
            let _ = rdd.try_rpc("generatetoaddress", json!([1, taker_rdd]));
        }
        let now = states.iter().map(|(m, t)| format!("{m}/{t}")).collect::<Vec<_>>().join("  |  ");
        if now != last {
            println!("{now}");
            last = now;
        }
        if states.iter().all(|(m, t)| m == "completed" && t == "completed") {
            break;
        }
        for (m, t) in &states {
            assert!(!matches!(m.as_str(), "refunded" | "aborted") && !matches!(t.as_str(), "refunded" | "aborted"), "a swap did not complete: {last}");
        }
        assert!(Instant::now() < deadline, "the swaps did not finish in time: {last}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // each side holds the other's coin, minus network fees only
    ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
    let _ = rdd.try_rpc("generatetoaddress", json!([1, taker_rdd]));
    let total_ltc = (5 + 6 + 7) * UNIT / 10; // 1.8 LTC
    let total_rdd = total_ltc * 5; // 9 RDD
    wait_for("the maker's RDD and the taker's LTC", 90, || confirmed(&maker, CoinId::Rdd) > maker_rdd_before && confirmed(&taker, CoinId::Ltc) > taker_ltc_before).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (got_rdd, got_ltc) = (confirmed(&maker, CoinId::Rdd) - maker_rdd_before, confirmed(&taker, CoinId::Ltc) - taker_ltc_before);
    println!("maker received {got_rdd} RDD units (of {total_rdd}), taker received {got_ltc} LTC units (of {total_ltc})");
    assert!(got_rdd <= total_rdd && got_rdd > total_rdd - UNIT / 2, "the maker's RDD: {got_rdd}");
    assert!(got_ltc <= total_ltc && got_ltc > total_ltc - UNIT / 100, "the taker's LTC: {got_ltc}");
    // the maker's order: what is left, and what it was made for
    let own = maker.orders_list();
    assert_eq!(own.len(), 1, "one order left: {own:?}");
    assert_eq!((own[0].base_amount_units, own[0].original_base_amount_units), (3 * UNIT - total_ltc, 3 * UNIT), "{:?}", own[0]);
    // every swap is final and listed on both sides
    for node in [&maker, &taker] {
        let list = node.swaps_list().unwrap();
        assert_eq!(list.iter().filter(|s| s.finished).count(), 3, "{list:?}");
    }
}
