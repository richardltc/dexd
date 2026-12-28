//! A complete LTC <-> RDD atomic swap between two dexd nodes, on real litecoind and reddcoind (regtest).
//! The real daemons check the contract scripts, the claims and the timelocks.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_e2e -- --ignored --nocapture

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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_between_two_nodes() {
    run_swap(false, false, false, false, false, 28740).await;
}

/// The same swap, but the two nodes talk to each other over the peer network.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_over_the_peer_network() {
    run_swap(true, false, false, false, false, 28760).await;
}

/// The same swap, started from an order in the book: the maker announces it, the taker finds it and takes it, and
/// the maker accepts by itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_from_an_order() {
    run_swap(true, true, false, false, false, 28780).await;
}

/// The same swap carried by hand, but each node is stopped and started again in the middle (the maker once its coins
/// are locked, the taker once its coins are locked): the swaps resume from what was saved and still finish.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_survives_restarts() {
    run_swap(false, false, true, false, false, 28800).await;
}

/// The restart test again, but the taker's wallet stays locked after its restart. Both its spends were signed ahead,
/// so the swap still finishes and the taker gets the maker's coins without anyone unlocking anything.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_finishes_with_a_locked_wallet() {
    run_swap(false, false, true, true, false, 28820).await;
}

/// The whole trade through the high-level calls only: the maker lists an order, the taker asks `swap.quote` and runs
/// `swap.start`, and follows it to the end.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn ltc_rdd_swap_with_quote_and_start() {
    run_swap(true, true, false, false, true, 28840).await;
}

async fn run_swap(over_p2p: bool, from_order: bool, restart: bool, stay_locked: bool, use_quote: bool, base_port: u16) {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return;
    };
    tracing_subscriber_init();
    let ltc = Daemon::start(&lb, "SWAPL", base_port, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, "SWAPR", base_port + 10, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let (dm, dt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ((mut maker, mut maker_store), (mut taker, mut _taker_store)) = (start_node(dm.path(), &ltc, &rdd).await, start_node(dt.path(), &ltc, &rdd).await);
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    let mut maker_addr = None;
    if over_p2p {
        for (node, dir) in [(&maker, dm.path()), (&taker, dt.path())] {
            let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
            // in the order test the two nodes must find each other only through the seed and the DHT
            if from_order {
                net.target_peers = 0;
            }
            node.start_p2p(net).unwrap();
        }
        for _ in 0..100 {
            if let Some(a) = maker.net_info().await.unwrap().listen_addrs.first() {
                maker_addr = Some(a.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(maker_addr.is_some(), "the maker never started listening");
    }
    maker.start_swaps().await;
    taker.start_swaps().await;
    let mut maker_pushes = maker.swap_pushes();

    // the maker holds LTC (coin A), the taker holds RDD (coin B)
    let maker_ltc = maker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let maker_rdd = maker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    let taker_rdd = taker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    let taker_ltc = taker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
    rdd.rpc("generatetoaddress", json!([1, taker_rdd]));
    ltc.rpc("generatetoaddress", json!([105, maker_ltc]));
    // RDD regtest accepts proof-of-work blocks only up to about height 89: plenty for its 60-block maturity
    rdd.rpc("generatetoaddress", json!([61, taker_rdd]));
    let t = Instant::now();
    while !(confirmed(&maker, CoinId::Ltc) > 0 && confirmed(&taker, CoinId::Rdd) > 0) {
        if t.elapsed() > Duration::from_secs(120) {
            panic!("funds never became spendable: maker {:?} / taker {:?} / coins {:?}", maker.wallet_balance(None), taker.wallet_balance(None), maker.coins_list());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (maker_rdd_before, taker_ltc_before) = (confirmed(&maker, CoinId::Rdd), confirmed(&taker, CoinId::Ltc));

    // the taker proposes: it gives 5 RDD and gets 1 LTC
    let started = if from_order {
        maker.start_orders().await;
        taker.start_orders().await;
        // a seed that both know; the maker and the taker never connect by hand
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
        // the maker sells 2 LTC at 5 RDD each, at least 0.5 at a time
        let order = maker.orders_create("LTC-RDD".into(), "sell".into(), "2".into(), "5".into(), Some("0.5".into()), None).await.unwrap();
        println!("order: {}", order.summary);
        let b = maker.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
        assert_eq!((b.in_offers_units, b.available_units), (200_000_000, b.confirmed_units - 200_000_000), "{b:?}");
        // a payment that needs the coins of the offer says so before it is sent, and one that does not is quiet about it
        let to = maker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
        let said = |units: u64| maker.wallet_send(CoinId::Ltc, to.clone(), dex_types::Amount(units).format(8), None, true);
        let needs = "1 of your offers needs these coins";
        assert!(said(b.confirmed_units - 150_000_000).await.unwrap().warnings.iter().any(|w| w.starts_with(needs)));
        assert!(!said(100_000_000).await.unwrap().warnings.iter().any(|w| w.starts_with(needs)));
        tokio::time::sleep(Duration::from_secs(2)).await;
        taker.net_connect(seed_addr).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        taker.book_watch("LTC-RDD".into()).await.unwrap();
        wait_for("the order to reach the taker", 40, || taker.book_get("LTC-RDD".into(), None).map(|b| b.asks.iter().any(|o| o.order_id == order.order_id)).unwrap_or(false)).await;
        if use_quote {
            // 5 RDD for 1 LTC at 5 RDD per LTC; asking for 1 LTC in exchange for RDD
            let q = taker.swap_quote("RDD".into(), "1 LTC".into()).await.unwrap();
            println!("quote: give {} get {} price {} fills {} fees {:?} warnings {:?}", q.give, q.get, q.price, q.fills.len(), q.fees, q.warnings);
            assert_eq!((q.give.as_str(), q.get.as_str(), q.price.as_str()), ("5.0 RDD", "1.0 LTC", "5.00000000"));
            assert_eq!(q.fills.len(), 1);
            // what arrives: the fee for collecting comes out of it, the one for sending does not
            assert_eq!((q.fees[1].coin.as_str(), q.receive_units + q.fees[1].units), ("LTC", q.get_units));
            assert_eq!(taker.book_get("LTC-RDD".into(), None).unwrap().claim_fee_base_units, q.fees[1].units);
            assert!(q.estimated_duration_secs > 0 && q.fees.len() == 2);
            // the other direction prices from the same order, and a quote can be started only once
            let by_give = taker.swap_quote("10 RDD".into(), "LTC".into()).await.unwrap();
            assert_eq!(by_give.get, "2.0 LTC");
            assert_eq!(taker.swap_quote("20 RDD".into(), "LTC".into()).await.unwrap().get, "2.0 LTC", "the order holds only 2 LTC");
            let small = taker.swap_quote("1 RDD".into(), "LTC".into()).await.unwrap_err();
            assert_eq!(small.code, dex_types::ErrorCode::NotEnoughLiquidity, "0.2 LTC is under the order's minimum of 0.5");
            assert!(small.message.contains("the smallest takes 2.5 RDD"), "{}", small.message);
            // the list says the same least, and one offer can be asked for by itself
            let seen = taker.live_offers("LTC-RDD").into_iter().find(|o| o.order_id == order.order_id).unwrap();
            assert_eq!((seen.get_units, seen.least_get_units, seen.least_give_units), (1_000_000_000, 250_000_000, 50_000_000));
            let one = taker.swap_quote_as("2.5 RDD".into(), "LTC".into(), Some(order.order_id.clone()), false).await.unwrap();
            assert_eq!((one.get.as_str(), one.fills[0].order_id == order.order_id), ("0.5 LTC", true));
            let gone = taker.swap_quote_as("2.5 RDD".into(), "LTC".into(), Some("00".repeat(32)), false).await.unwrap_err();
            assert_eq!(gone.code, dex_types::ErrorCode::NotEnoughLiquidity);
            let started = taker.swap_start(q.quote_id.clone()).await.unwrap();
            assert_eq!(started.swaps.len(), 1);
            assert_eq!(taker.swap_start(q.quote_id).await.unwrap_err().code, dex_types::ErrorCode::QuoteExpired);
            started.swaps[0].clone()
        } else {
            taker.swaps_take(order.order_id, "1".into()).await.unwrap()
        }
    } else {
        taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), maker_addr.clone()).await.unwrap()
    };
    println!("proposed: {}", started.status);
    assert_eq!(started.person.is_some(), over_p2p, "who the other side is, from the start");
    let id = started.swap_id.clone();

    let deadline = Instant::now() + Duration::from_secs(150);
    let mut accepted = false;
    let (mut maker_restarted, mut taker_restarted) = (false, false);
    let mut round = 0u32;
    let mut last = String::new();
    let (mut maker_locked, mut taker_locked) = (0, 0);
    loop {
        if over_p2p && !from_order {
            for p in maker.swaps_proposals() {
                println!("maker sees: {}", p.summary);
                                maker.swaps_accept(p.swap_id).await.unwrap();
                accepted = true;
            }
        }
        for m in taker.swaps_outbox() {
            let r = maker.swaps_receive(m.message).await.unwrap();
            if r.kind == "proposal" && !accepted {
                println!("maker sees: {}", r.proposal.unwrap().summary);
                maker.swaps_accept(r.swap_id).await.unwrap();
                accepted = true;
            }
        }
        for m in maker.swaps_outbox() {
            taker.swaps_receive(m.message).await.unwrap();
        }
        // blocks keep coming, as on a real network. RDD regtest can mine only to about height 89, so its blocks are
        // mined only while the swap is waiting for confirmations on RDD.
        ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
        if let (Ok(m), Ok(t)) = (maker.swaps_get(id.clone()), taker.swaps_get(id.clone())) {
            let on_rdd = matches!(t.state.as_str(), "funding_b" | "waiting_for_secret") || m.state == "claiming_b";
            round += 1;
            if on_rdd && round.is_multiple_of(3) {
                let _ = rdd.try_rpc("generatetoaddress", json!([1, taker_rdd]));
            }
        }
        if restart {
            let state = |n: &Node| n.swaps_get(id.clone()).map(|i| i.state).unwrap_or_default();
            if !maker_restarted && state(&maker) == "waiting_for_b" {
                println!("--- restarting the maker ---");
                maker.release_swaps().await;
                drop(maker);
                drop(maker_store);
                tokio::time::sleep(Duration::from_millis(500)).await;
                (maker, maker_store) = start_node(dm.path(), &ltc, &rdd).await;
                // a restarted dexd has a locked wallet: the swap says so and waits
                maker.start_swaps().await;
                let info = maker.swaps_get(id.clone()).unwrap();
                assert!(info.user_action.as_deref().is_some_and(|a| a.contains("Unlock")), "a locked wallet must be flagged: {info:?}");
                maker.wallet_unlock("a-test-password".into(), None).await.unwrap();
                maker_restarted = true;
            }
            if !taker_restarted && state(&taker) == "waiting_for_secret" {
                println!("--- restarting the taker ---");
                taker.release_swaps().await;
                drop(taker);
                drop(_taker_store);
                tokio::time::sleep(Duration::from_millis(500)).await;
                (taker, _taker_store) = start_node(dt.path(), &ltc, &rdd).await;
                taker.start_swaps().await;
                if stay_locked {
                    let info = taker.swaps_get(id.clone()).unwrap();
                    assert!(info.user_action.as_deref().is_some_and(|a| a.contains("already signed") && !a.contains("Unlock")), "a swap signed ahead needs no unlock: {info:?}");
                } else {
                    taker.wallet_unlock("a-test-password".into(), None).await.unwrap();
                }
                taker_restarted = true;
            }
        }
        // what the wallets say is claimed always adds up, and shows what is locked while it is
        for (node, coin, locked) in [(&maker, CoinId::Ltc, &mut maker_locked), (&taker, CoinId::Rdd, &mut taker_locked)] {
            if let Some(b) = node.wallet_balance(Some(coin)).ok().and_then(|mut v| v.pop()) {
                assert_eq!(b.available_units + b.in_offers_units + b.for_swaps_units, b.confirmed_units, "{b:?}");
                *locked = b.locked_in_swaps_units.max(*locked);
            }
        }
        let (m, t) = (maker.swaps_get(id.clone()), taker.swaps_get(id.clone()));
        if let (Ok(m), Ok(t)) = (&m, &t) {
            let now = format!("maker: {} / taker: {}", m.state, t.state);
            if now != last {
                println!("{now}");
                last = now;
            }
            if m.finished && t.finished {
                assert_eq!((m.state.as_str(), t.state.as_str()), ("completed", "completed"), "{m:?} {t:?}");
                assert_eq!((maker_locked, taker_locked), (100_000_000, 500_000_000), "each side saw its own coins locked");
                for (node, coin) in [(&maker, CoinId::Ltc), (&taker, CoinId::Rdd)] {
                    if let Ok(b) = node.wallet_balance(Some(coin)) {
                        assert_eq!((b[0].locked_in_swaps_units, b[0].for_swaps_units), (0, 0), "{b:?}");
                    }
                }
                break;
            }
        }
        if Instant::now() > deadline {
            println!("maker: {:?}\ntaker: {:?}\nrdd mempool: {}\nrdd height {}", maker.swaps_get(id.clone()), taker.swaps_get(id.clone()), rdd.rpc("getrawmempool", json!([])), rdd.rpc("getblockcount", json!([])));
            if let Ok(rows) = maker_store.list_swaps() {
                for (_, b) in rows {
                    if let Ok(rec) = dex_swap::exec::decode_record(&b) {
                        if let dex_swap::Phase::ClaimingB { tx: Some(raw) } = &rec.state.phase {
                            let hexed: String = raw.iter().map(|x| format!("{x:02x}")).collect();
                            println!("claim tx hex: {hexed}\ntestmempoolaccept: {:?}", rdd.try_rpc("testmempoolaccept", json!([[hexed]])));
                        } else {
                            println!("maker phase: {}", rec.state.phase.name());
                        }
                    }
                }
            }
            for sub in ["regtest", ""] {
                let log = rdd.dir().join(sub).join("debug.log");
                if let Ok(t) = std::fs::read_to_string(&log) {
                    let lines: Vec<&str> = t.lines().filter(|l| l.contains("AcceptToMemoryPool") || l.contains("reject") || l.contains("script") || l.contains("mandatory") || l.contains("not accepted")).collect();
                    println!("--- {} ---\n{}", log.display(), lines.iter().rev().take(15).rev().cloned().collect::<Vec<_>>().join("\n"));
                }
            }
            panic!("the swap did not finish in time: {last}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    if stay_locked {
        // the swap is over without the wallet ever being unlocked; unlocking now only lets the test read the balance
        assert!(taker.wallet_balance(None).is_err(), "the taker's wallet is still locked");
        taker.wallet_unlock("a-test-password".into(), None).await.unwrap();
    }
    // each side now holds the other's coin
    ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
    let _ = rdd.try_rpc("generatetoaddress", json!([1, taker_rdd]));
    let _ = (&maker_rdd, &taker_ltc);
    wait_for("the maker's RDD and the taker's LTC", 90, || confirmed(&maker, CoinId::Rdd) > maker_rdd_before && confirmed(&taker, CoinId::Ltc) > taker_ltc_before).await;
    let got_rdd = confirmed(&maker, CoinId::Rdd) - maker_rdd_before;
    let got_ltc = confirmed(&taker, CoinId::Ltc) - taker_ltc_before;
    println!("maker received {got_rdd} RDD units, taker received {got_ltc} LTC units");
    assert!(got_rdd > 4 * 100_000_000 && got_rdd <= 5 * 100_000_000);
    assert!(got_ltc > 99_000_000 / 2 * 2 - 1_000_000 && got_ltc <= 100_000_000);
    if over_p2p {
        assert!(taker.swaps_outbox().is_empty() && maker.swaps_outbox().is_empty(), "nothing was carried by hand");
        // each knows the other now, and has one completed swap with them
        for (me, other) in [(&maker, &taker), (&taker, &maker)] {
            let code = other.people_list().unwrap().code;
            let person = me.swaps_get(id.clone()).unwrap().person.unwrap();
            assert_eq!((Some(person.code), person.swaps_done), (code.clone(), 1));
            assert_eq!(me.people_list().unwrap().people.iter().map(|p| Some(p.code.clone())).collect::<Vec<_>>(), vec![code]);
        }
    }
    if restart {
        assert!(maker_restarted && taker_restarted, "the restarts never happened");
    }
    // the live notifications carried every step, in order, ending with the outcome
    let mut pushed: Vec<(u64, String)> = Vec::new();
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until && !pushed.last().is_some_and(|p| p.1.ends_with("completed")) {
        while let Ok(p) = maker_pushes.try_recv() {
            if p.kind == "event" && p.swap_id == id {
                pushed.push((p.seq.unwrap(), p.entry.unwrap()));
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if !restart {
        assert!(pushed.len() >= 5, "{pushed:?}");
        assert!(pushed.windows(2).all(|w| w[0].0 < w[1].0), "in order: {pushed:?}");
        assert!(pushed.last().unwrap().1.ends_with("completed"), "{pushed:?}");
    }
    // the history, the export and the second copy on disk
    let ev = maker.swaps_events(id.clone(), None).unwrap();
    assert!(ev.events.len() >= 5 && ev.events.last().unwrap().entry.ends_with("completed"), "{ev:?}");
    assert!(ev.events.windows(2).all(|w| w[0].seq < w[1].seq));
    assert!(maker.swaps_events(id.clone(), Some(ev.next)).unwrap().events.is_empty(), "nothing is new after `next`");
    assert_eq!(maker.swaps_events(id.clone(), Some(ev.events[1].seq)).unwrap().events.len(), ev.events.len() - 2);
    let export = maker.swaps_export(id.clone()).unwrap();
    assert_eq!(export["phase"], "completed");
    assert_eq!(export["a"]["coin"], "LTC");
    assert!(export["a"]["funding"]["txid"].is_string() && export["b"]["funding"]["txid"].is_string());
    let copy = std::fs::read_to_string(dm.path().join("swaps").join(format!("{id}.json"))).expect("the second copy is on disk");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&copy).unwrap()["phase"], "completed");
    // a finished swap leaves the wallet free to lock again
    maker.wallet_lock().await.unwrap();
}

fn tracing_subscriber_init() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
}
