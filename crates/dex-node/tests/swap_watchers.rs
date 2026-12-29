//! Watchers on real litecoind and reddcoind (regtest): the taker's dexd is gone for good once its coins are locked, and
//! two dexds without a wallet bring the maker's coins to the taker's address.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_watchers -- --ignored --nocapture --test-threads=1

use dex_node::{Node, NodeSettings, WatchSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAKER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TAKER_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

async fn start_node(dir: &Path, ltc: &Daemon, rdd: &Daemon, watch: WatchSettings) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], ltc.p2p_port).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], rdd.p2p_port).into()])]);
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &connect);
    node.configure_watch(watch);
    let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
    // nobody meets anybody by chance: only the addresses given
    net.target_peers = 0;
    net.mdns = false;
    node.start_p2p(net).unwrap();
    node.start_watch().await;
    node.start_swaps().await;
    node
}

async fn address(n: &Node) -> String {
    for _ in 0..100 {
        if let Some(a) = n.net_info().await.unwrap().listen_addrs.first() {
            return a.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never started listening");
}

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

fn serve() -> WatchSettings {
    WatchSettings { serve: true, ..Default::default() }
}

fn state(n: &Node, id: &str) -> String {
    n.swaps_get(id.into()).map(|i| i.state).unwrap_or_default()
}

fn daemons(port: u16) -> Option<(Daemon, Daemon)> {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return None;
    };
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    Some((
        Daemon::start(&lb, "WATCHL", port, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]),
        Daemon::start(&rb, "WATCHR", port + 10, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]),
    ))
}

/// Gives the maker LTC and the taker RDD, and returns the addresses to mine to.
async fn fund(maker: &Arc<Node>, taker: &Arc<Node>, ltc: &Daemon, rdd: &Daemon) -> (String, String) {
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    let to_ltc = maker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let to_rdd = taker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    ltc.rpc("generatetoaddress", json!([106, to_ltc]));
    rdd.rpc("generatetoaddress", json!([62, to_rdd]));
    let t = Instant::now();
    while !(confirmed(maker, CoinId::Ltc) > 0 && confirmed(taker, CoinId::Rdd) > 0) {
        assert!(t.elapsed() < Duration::from_secs(120), "the funds never became spendable");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    (to_ltc, to_rdd)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn watchers_finish_the_swap_of_a_taker_who_is_gone() {
    let Some((ltc, rdd)) = daemons(29000) else { return };
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let w1 = start_node(dirs[2].path(), &ltc, &rdd, serve()).await;
    let w2 = start_node(dirs[3].path(), &ltc, &rdd, serve()).await;
    // one watcher is named in the settings; the other is only known to the first, and found through it
    let first = address(&w1).await;
    w2.net_connect(first.clone()).await.unwrap();
    let maker = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings::default()).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings { require: true, peers: vec![first.parse().unwrap()], ..Default::default() }).await;
    let (to_ltc, to_rdd) = fund(&maker, &taker, &ltc, &rdd).await;
    let maker_at = address(&maker).await;

    // the second watcher says it is there a few seconds after it starts; until then the swap is refused, with nothing begun
    let t = Instant::now();
    let id = loop {
        match taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), Some(maker_at.clone())).await {
            Ok(i) => break i.swap_id,
            Err(e) => {
                assert_eq!(e.code, ErrorCode::SwapNotPossible, "{}", e.message);
                assert!(taker.swaps_list().unwrap().is_empty());
                assert!(t.elapsed() < Duration::from_secs(90), "the second watcher was never found: {}", e.message);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut taker = Some(taker);
    let mut w1 = Some(w1);
    let mut round = 0u32;
    let mut last = String::new();
    loop {
        for p in maker.swaps_proposals() {
            let _ = maker.swaps_accept(p.swap_id).await;
        }
        ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        let m = state(&maker, &id);
        round += 1;
        if let Some(t) = &taker {
            let info = t.swaps_get(id.clone()).unwrap();
            let now = format!("maker {m} / taker {} (watchers {:?})", info.state, info.watchers);
            if now != last {
                println!("{now}");
                last = now;
            }
            if info.state == "waiting_for_secret" {
                assert_eq!(info.watchers, Some(2), "the coins left only once two dexds were watching");
                assert_eq!((w1.as_ref().unwrap().watch_status().swaps, w2.watch_status().swaps), (2, 2), "one job for each side");
                println!("--- the taker is gone, and one watcher restarts ---");
                let t = taker.take().unwrap();
                t.release_swaps().await;
                let w = w1.take().unwrap();
                drop(w);
                tokio::time::sleep(Duration::from_secs(12)).await;
                let w = start_node(dirs[2].path(), &ltc, &rdd, serve()).await;
                assert_eq!(w.watch_status().swaps, 2, "it still has both jobs");
                w1 = Some(w);
                // the taker's dexd stays off: nothing of it runs any more (its swap loop has nothing left to do)
                std::mem::forget(t);
            }
        }
        if (taker.is_none() || matches!(m.as_str(), "waiting_for_b" | "claiming_b")) && m != "completed" && round.is_multiple_of(3) {
            let _ = rdd.try_rpc("generatetoaddress", json!([1, to_rdd]));
        }
        if taker.is_none() && m == "completed" {
            break;
        }
        assert!(Instant::now() < deadline, "never finished: {last}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    println!("--- the maker has the taker's coins; the watchers' turn ---");
    let w1 = w1.unwrap();
    // a round to notice, then the time they leave to the owner's own dexd
    tokio::time::sleep(Duration::from_secs(15)).await;
    let (n1, n2) = (w1.watch_status().swaps, w2.watch_status().swaps);
    assert!(n1 >= 1 && n2 >= 1, "not done yet: {n1} and {n2}");
    let locked = maker.swaps_get(id.clone()).unwrap().sides.into_iter().find(|s| s.coin == "LTC").and_then(|s| s.txid).expect("the maker's funding");
    assert!(unspent_contract(&ltc, &locked), "they first let the owner's own dexd act");
    for w in [&w1, &w2] {
        w.advance_swap_clock(1000);
    }
    let t = Instant::now();
    while w1.watch_status().swaps + w2.watch_status().swaps > 0 {
        ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        assert!(t.elapsed() < Duration::from_secs(150), "the watchers never finished");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // a fresh dexd with the taker's words finds the maker's coins at the taker's own address
    let again = tempfile::tempdir().unwrap();
    let back = start_node(again.path(), &ltc, &rdd, WatchSettings::default()).await;
    back.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    let t = Instant::now();
    while confirmed(&back, CoinId::Ltc) == 0 {
        assert!(t.elapsed() < Duration::from_secs(60), "the taker's words do not show the coins");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let got = confirmed(&back, CoinId::Ltc);
    println!("the taker has {got} LTC units");
    assert!(got > 99_000_000 && got < 100_000_000);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn without_watchers_a_swap_goes_on_unless_they_are_required() {
    let Some((ltc, rdd)) = daemons(29020) else { return };
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let maker = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings::default()).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings::default()).await;
    let (to_ltc, to_rdd) = fund(&maker, &taker, &ltc, &rdd).await;
    let id = taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), Some(address(&maker).await)).await.unwrap().swap_id;
    let t = Instant::now();
    let mut round = 0u32;
    let mut told = false;
    while !(state(&maker, &id) == "completed" && state(&taker, &id) == "completed") {
        for p in maker.swaps_proposals() {
            let _ = maker.swaps_accept(p.swap_id).await;
        }
        if state(&maker, &id) == "waiting_for_b" && !told {
            told = true;
            println!("the maker's coins left after {:?}, with nobody watching", t.elapsed());
            assert_eq!(maker.swaps_get(id.clone()).unwrap().watchers, Some(0), "and its owner is told so");
        }
        ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        round += 1;
        if state(&taker, &id) == "waiting_for_secret" || (state(&taker, &id) == "funding_b" && round.is_multiple_of(3)) || state(&maker, &id) == "claiming_b" {
            assert!(taker.swaps_get(id.clone()).unwrap().watchers.unwrap_or(0) == 0);
            if round.is_multiple_of(3) {
                let _ = rdd.try_rpc("generatetoaddress", json!([1, to_rdd]));
            }
        }
        assert!(t.elapsed() < Duration::from_secs(240), "never finished: {} / {}", state(&maker, &id), state(&taker, &id));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(told);
}

fn unspent_contract(d: &Daemon, txid: &str) -> bool {
    (0..4u32).any(|n| d.try_rpc("gettxout", json!([txid, n, true])).ok().and_then(|v| v["scriptPubKey"]["type"].as_str().map(|t| t.contains("scripthash"))).unwrap_or(false))
}

/// Both sides lock and both vanish: the maker never claims. After T2, and well before the maker could refund (T1), the
/// watchers send the taker's refund, which the real daemon checks against the contract's timelock.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn watchers_refund_a_taker_who_is_gone_when_nobody_claims() {
    const JUMP: u32 = 30 * 3600;
    let Some((ltc, rdd)) = daemons(29040) else { return };
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let w1 = start_node(dirs[2].path(), &ltc, &rdd, serve()).await;
    let w2 = start_node(dirs[3].path(), &ltc, &rdd, serve()).await;
    let peers = vec![address(&w1).await.parse().unwrap(), address(&w2).await.parse().unwrap()];
    let maker = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings::default()).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings { require: true, peers, ..Default::default() }).await;
    let (to_ltc, to_rdd) = fund(&maker, &taker, &ltc, &rdd).await;
    let maker_at = address(&maker).await;
    let id = taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), Some(maker_at)).await.unwrap().swap_id;
    let t = Instant::now();
    while state(&taker, &id) != "waiting_for_secret" {
        assert!(t.elapsed() < Duration::from_secs(120), "the taker never locked: {}", state(&taker, &id));
        for p in maker.swaps_proposals() {
            let _ = maker.swaps_accept(p.swap_id).await;
        }
        ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        // one block makes the taker's coins count as locked; the maker needs several before it claims, so it never does
        if state(&taker, &id) == "funding_b" && rdd.rpc("getrawmempool", json!([])).as_array().is_some_and(|m| !m.is_empty()) {
            let _ = rdd.try_rpc("generatetoaddress", json!([1, to_rdd]));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    maker.release_swaps().await;
    taker.release_swaps().await;
    let funding = taker.swaps_get(id).unwrap().sides.into_iter().find(|s| s.coin == "RDD").and_then(|s| s.txid).expect("the taker's funding");
    assert!(unspent_contract(&rdd, &funding));

    // time passes T2 but not T1
    let base = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + u64::from(JUMP);
    let started = Instant::now();
    let clock = || rdd.rpc("setmocktime", json!([base + started.elapsed().as_secs()]));
    clock();
    for w in [&w1, &w2] {
        w.advance_clocks(JUMP);
    }
    rdd.rpc("generatetoaddress", json!([12, to_rdd]));
    // a round to see that the time has come, then the 15 minutes left to the owner's own dexd
    tokio::time::sleep(Duration::from_secs(25)).await;
    assert!(unspent_contract(&rdd, &funding), "they let the owner's own dexd go first");
    for w in [&w1, &w2] {
        w.advance_clocks(1000);
    }
    // the maker, gone as well, has its own job there: that one waits for T1
    while (w1.watch_status().swaps, w2.watch_status().swaps) != (1, 1) {
        assert!(started.elapsed() < Duration::from_secs(200), "the watchers never finished");
        clock();
        // regtest has few blocks left to mine: only once the refund waits for one, or has been mined
        if !unspent_contract(&rdd, &funding) {
            let _ = rdd.try_rpc("generatetoaddress", json!([1, to_rdd]));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    assert!(!unspent_contract(&rdd, &funding), "the taker's contract is spent, by the refund: nobody had the secret");
}

/// An ordinary desktop, with the settings dexd comes with, locks first, and its computer is lost for good. The other side
/// never locks. The watchers send the refund once its time has come, and the recovery words alone show the coins.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_lost_computer_that_locked_first_gets_its_coins_back() {
    const JUMP: u32 = 70 * 3600;
    let Some((ltc, rdd)) = daemons(29380) else { return };
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let w1 = start_node(dirs[2].path(), &ltc, &rdd, serve()).await;
    let w2 = start_node(dirs[3].path(), &ltc, &rdd, serve()).await;
    let peers = vec![address(&w1).await.parse().unwrap(), address(&w2).await.parse().unwrap()];
    let maker = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings { peers, ..Default::default() }).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings::default()).await;
    let (to_ltc, _) = fund(&maker, &taker, &ltc, &rdd).await;
    let id = taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), Some(address(&maker).await)).await.unwrap().swap_id;
    let t = Instant::now();
    while state(&maker, &id) != "waiting_for_b" {
        assert!(t.elapsed() < Duration::from_secs(120), "the maker never locked: {}", state(&maker, &id));
        for p in maker.swaps_proposals() {
            let _ = maker.swaps_accept(p.swap_id).await;
        }
        // one block shows the maker its lock; the taker waits for more, so it never locks
        if ltc.rpc("getrawmempool", json!([])).as_array().is_some_and(|m| !m.is_empty()) {
            ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let info = maker.swaps_get(id).unwrap();
    assert_eq!(info.watchers, Some(2), "the coins left only once two dexds held the refund");
    assert_eq!((w1.watch_status().swaps, w2.watch_status().swaps), (1, 1));
    let funding = info.sides.into_iter().find(|s| s.coin == "LTC").and_then(|s| s.txid).expect("the maker's funding");
    println!("--- the maker's computer is lost, with everything on it ---");
    maker.release_swaps().await;
    taker.release_swaps().await;
    std::fs::remove_file(dirs[0].path().join("dexd.redb")).unwrap();
    std::fs::remove_file(dirs[0].path().join("wallet.dexw")).unwrap();
    ltc.rpc("generatetoaddress", json!([1, to_ltc]));
    assert!(unspent_contract(&ltc, &funding));

    let base = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + u64::from(JUMP);
    let started = Instant::now();
    let mine = |n: u32| {
        for d in [&ltc, &rdd] {
            d.rpc("setmocktime", json!([base + started.elapsed().as_secs()]));
        }
        ltc.rpc("generatetoaddress", json!([n, to_ltc]));
    };
    for w in [&w1, &w2] {
        w.advance_clocks(JUMP);
    }
    mine(12);
    tokio::time::sleep(Duration::from_secs(25)).await;
    assert!(unspent_contract(&ltc, &funding), "they let the owner's own dexd go first");
    for w in [&w1, &w2] {
        w.advance_clocks(1000);
    }
    let mut refund = None;
    while w1.watch_status().swaps + w2.watch_status().swaps > 0 {
        assert!(started.elapsed() < Duration::from_secs(200), "the watchers never finished");
        for tx in ltc.rpc("getrawmempool", json!([])).as_array().unwrap() {
            let v = ltc.rpc("getrawtransaction", json!([tx, 1]));
            if v["vin"][0]["txid"] == funding.as_str() {
                refund = Some(tx.as_str().unwrap().to_string());
            }
        }
        mine(1);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let refund = refund.expect("the refund was seen on its way");
    let again = tempfile::tempdir().unwrap();
    let back = start_node(again.path(), &ltc, &rdd, WatchSettings::default()).await;
    back.advance_clocks(JUMP + 1000);
    back.wallet_restore("a-new-password".into(), MAKER_WORDS.into()).await.unwrap();
    let t = Instant::now();
    while !serde_json::to_string(&back.wallet_transactions(CoinId::Ltc, Some(500), None).unwrap_or_default()).unwrap().contains(&refund) {
        assert!(t.elapsed() < Duration::from_secs(60), "the words do not show the refund {refund}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// `[watch] require` on a desktop: its own offer is taken while nobody watches. The one who took it is told no at once,
/// nothing is locked, and the offer is whole again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_desktop_that_requires_watchers_says_no_at_once() {
    let Some((ltc, rdd)) = daemons(29420) else { return };
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let maker = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings { require: true, ..Default::default() }).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings::default()).await;
    fund(&maker, &taker, &ltc, &rdd).await;
    maker.start_orders().await;
    taker.start_orders().await;
    taker.net_connect(address(&maker).await).await.unwrap();
    let _ = taker.book_watch("LTC-RDD".into()).await;
    let offer = maker.offer_make("1 LTC", "5 RDD", false).await.unwrap();
    let t = Instant::now();
    while !taker.live_offers("LTC-RDD").iter().any(|o| o.order_id == offer.order_id) {
        assert!(t.elapsed() < Duration::from_secs(60), "the offer never arrived");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let id = taker.swaps_take(offer.order_id, "1".into()).await.unwrap().swap_id;
    let t = Instant::now();
    while state(&taker, &id) != "aborted" {
        assert!(t.elapsed() < Duration::from_secs(60), "the taker was left waiting: {}", state(&taker, &id));
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(maker.swaps_list().unwrap().is_empty() && maker.swaps_proposals().is_empty());
    assert_eq!(maker.orders_list()[0].base_amount_units, 100_000_000);
}

/// An offer made on a phone and taken by an ordinary dexd. The phone locks first, so without watchers nothing may begin;
/// with them its coins leave only once both hold its refund, and the swap ends as any other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_phones_own_offer_waits_for_its_watchers() {
    let Some((ltc, rdd)) = daemons(29340) else { return };
    let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let phone = start_node(dirs[0].path(), &ltc, &rdd, WatchSettings { require: true, always: true, ..Default::default() }).await;
    let taker = start_node(dirs[1].path(), &ltc, &rdd, WatchSettings::default()).await;
    let (to_ltc, to_rdd) = fund(&phone, &taker, &ltc, &rdd).await;
    phone.start_orders().await;
    taker.start_orders().await;
    taker.net_connect(address(&phone).await).await.unwrap();
    let _ = taker.book_watch("LTC-RDD".into()).await;
    let offer = phone.offer_make("1 LTC", "5 RDD", false).await.unwrap();
    assert_eq!(phone.offers_up(), (1, 0));
    let t = Instant::now();
    while !taker.live_offers("LTC-RDD").iter().any(|o| o.order_id == offer.order_id) {
        assert!(t.elapsed() < Duration::from_secs(60), "the offer never arrived");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    // nobody watches: the taker is told no, the phone has no swap, and the offer is whole again
    let id = taker.swaps_take(offer.order_id.clone(), "1".into()).await.unwrap().swap_id;
    let t = Instant::now();
    while state(&taker, &id) != "aborted" {
        assert!(t.elapsed() < Duration::from_secs(60), "the taker was left waiting: {}", state(&taker, &id));
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(phone.swaps_list().unwrap().is_empty() && phone.swaps_proposals().is_empty());
    assert_eq!(phone.orders_list()[0].base_amount_units, 100_000_000);

    let w1 = start_node(dirs[2].path(), &ltc, &rdd, serve()).await;
    let w2 = start_node(dirs[3].path(), &ltc, &rdd, serve()).await;
    for w in [&w1, &w2] {
        w.net_connect(address(&phone).await).await.unwrap();
    }
    let t = Instant::now();
    let id = loop {
        let id = taker.swaps_take(phone.orders_list()[0].order_id.clone(), "1".into()).await.unwrap().swap_id;
        while state(&taker, &id) == "proposed" {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        if state(&taker, &id) != "aborted" {
            break id;
        }
        assert!(t.elapsed() < Duration::from_secs(90), "the watchers were never found");
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let t = Instant::now();
    let (mut round, mut locked) = (0u32, false);
    while !(state(&phone, &id) == "completed" && state(&taker, &id) == "completed") {
        let info = phone.swaps_get(id.clone()).unwrap();
        if !locked && info.state == "waiting_for_b" {
            locked = true;
            assert_eq!(info.watchers, Some(2), "the coins left only once two dexds held the refund");
            assert_eq!((w1.watch_status().swaps, w2.watch_status().swaps), (1, 1));
        }
        ltc.rpc("generatetoaddress", json!([1, to_ltc]));
        round += 1;
        if round.is_multiple_of(3) {
            let _ = rdd.try_rpc("generatetoaddress", json!([1, to_rdd]));
        }
        assert!(t.elapsed() < Duration::from_secs(240), "never finished: {} / {}", state(&phone, &id), state(&taker, &id));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(locked);
    assert!(phone.orders_list().is_empty(), "all of it was taken");
}
