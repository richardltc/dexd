//! A complete DIVI <-> RDD atomic swap between two dexd nodes, in both directions, on real divid and reddcoind
//! (regtest). The real daemons check the contract scripts, the claims and the timelocks. Messages are carried by
//! hand between the nodes (the peer network is tested in `swap_e2e`).
//!
//! Divi's RPC is older: no `generatetoaddress` and no `-disablewallet` mining. `setgenerate` pays divid's own wallet,
//! which then sends coins to dexd's address.
//!
//!   DIVID=~/.boxwallet/divid REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_divi -- --ignored --nocapture --test-threads=1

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

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

fn start_daemon(coin: CoinId, port: u16) -> Option<Daemon> {
    let (var, args): (&str, &[&str]) = match coin {
        CoinId::Divi => ("DIVID", &["-bind=127.0.0.1"]),
        CoinId::Rdd => ("REDDCOIND", &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]),
        _ => unreachable!(),
    };
    let Ok(binary) = std::env::var(var) else {
        eprintln!("{var} is not set: skipping");
        return None;
    };
    Some(Daemon::start(&binary, &format!("SWD{}", coin.ticker()), port, args))
}

/// Mines `n` blocks. RDD pays the address; DIVI pays divid's own wallet (the address is ignored).
fn mine(d: &Daemon, coin: CoinId, n: u32, address: &str) {
    match coin {
        CoinId::Divi => {
            d.rpc("setgenerate", json!([n]));
        }
        _ => {
            d.rpc("generatetoaddress", json!([n, address]));
        }
    }
}

/// RDD regtest can mine only about 27 blocks after the 62 that fund a wallet, so during the swap it gets a block only
/// now and then; DIVI gets one every time.
fn mine_during_swap(d: &Daemon, coin: CoinId, round: u32, address: &str) {
    if coin != CoinId::Rdd || round % 4 == 0 {
        mine(d, coin, 1, address);
    }
}

/// Gives `address` spendable coins on `coin`.
fn fund(d: &Daemon, coin: CoinId, address: &str) {
    match coin {
        CoinId::Divi => {
            d.rpc("setgenerate", json!([30])); // maturity is 20 blocks
            d.rpc("sendtoaddress", json!([address, 1000]));
            d.rpc("setgenerate", json!([30]));
        }
        _ => {
            d.rpc("generatetoaddress", json!([1, address]));
            // RDD regtest accepts proof-of-work blocks only up to about height 89: plenty for its 60-block maturity
            d.rpc("generatetoaddress", json!([61, address]));
        }
    }
}

fn start_node(dir: &std::path::Path, a: (CoinId, &Daemon), b: (CoinId, &Daemon)) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(a.0, vec![([127, 0, 0, 1], a.1.p2p_port).into()]), (b.0, vec![([127, 0, 0, 1], b.1.p2p_port).into()])]);
    node.start_chains(&[a.0, b.0], &connect);
    node
}

/// The maker holds `coin_a` and the taker holds `coin_b`; the taker proposes to get 1 of A for 5 of B.
async fn swap(coin_a: CoinId, coin_b: CoinId, base_port: u16) {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let Some(da) = start_daemon(coin_a, base_port) else { return };
    let Some(db) = start_daemon(coin_b, base_port + 10) else { return };
    let (dm, dt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let maker = start_node(dm.path(), (coin_a, &da), (coin_b, &db));
    let taker = start_node(dt.path(), (coin_a, &da), (coin_b, &db));
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    maker.start_swaps().await;
    taker.start_swaps().await;

    let maker_a = maker.wallet_new_address(coin_a).await.unwrap().address;
    let maker_b = maker.wallet_new_address(coin_b).await.unwrap().address;
    let taker_b = taker.wallet_new_address(coin_b).await.unwrap().address;
    let taker_a = taker.wallet_new_address(coin_a).await.unwrap().address;
    fund(&da, coin_a, &maker_a);
    fund(&db, coin_b, &taker_b);
    let t = Instant::now();
    while !(confirmed(&maker, coin_a) > 0 && confirmed(&taker, coin_b) > 0) {
        assert!(t.elapsed() < Duration::from_secs(120), "funds never became spendable: maker {:?} / taker {:?}", maker.wallet_balance(None), taker.wallet_balance(None));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (maker_b_before, taker_a_before) = (confirmed(&maker, coin_b), confirmed(&taker, coin_a));

    let started = taker.swaps_propose(coin_a, coin_b, "1".into(), "5".into(), None).await.unwrap();
    println!("proposed: {}", started.status);
    let id = started.swap_id.clone();
    let deadline = Instant::now() + Duration::from_secs(240);
    let (mut accepted, mut last, mut round) = (false, String::new(), 0u32);
    loop {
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
        // blocks keep coming on both chains, as on a real network
        round += 1;
        mine_during_swap(&da, coin_a, round, &maker_a);
        mine_during_swap(&db, coin_b, round, &taker_b);
        if let (Ok(m), Ok(t)) = (maker.swaps_get(id.clone()), taker.swaps_get(id.clone())) {
            let now = format!("maker: {} / taker: {}", m.state, t.state);
            if now != last {
                println!("{now}");
                last = now;
            }
            if m.finished && t.finished {
                assert_eq!((m.state.as_str(), t.state.as_str()), ("completed", "completed"), "{m:?} {t:?}");
                break;
            }
        }
        if Instant::now() > deadline {
            println!("maker: {:?}\ntaker: {:?}", maker.swaps_get(id.clone()), taker.swaps_get(id.clone()));
            println!("taker events: {:?}", taker.swaps_events(id.clone(), None).map(|e| e.events.into_iter().map(|x| x.entry).collect::<Vec<_>>()));
            println!("daemon heights: A {} B {}", da.rpc("getblockcount", json!([])), db.rpc("getblockcount", json!([])));
            println!("taker balances: {:?}", taker.wallet_balance(None));
            for (name, d) in [("A", &da), ("B", &db)] {
                println!("{name} mempool: {}", d.rpc("getrawmempool", json!([])));
            }
            panic!("the swap did not finish in time: {last}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // each side now holds the other's coin
    mine(&da, coin_a, 1, &maker_a);
    mine(&db, coin_b, 1, &taker_b);
    let _ = (&maker_b, &taker_a);
    let t = Instant::now();
    while !(confirmed(&maker, coin_b) > maker_b_before && confirmed(&taker, coin_a) > taker_a_before) {
        assert!(t.elapsed() < Duration::from_secs(240), "the swapped coins never arrived");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (got_b, got_a) = (confirmed(&maker, coin_b) - maker_b_before, confirmed(&taker, coin_a) - taker_a_before);
    println!("maker received {got_b} {coin_b} units, taker received {got_a} {coin_a} units");
    // 5 B and 1 A, less the claim fee
    assert!(got_b > 4 * 100_000_000 && got_b <= 5 * 100_000_000);
    assert!(got_a > 99_000_000 / 2 * 2 - 1_000_000 && got_a <= 100_000_000);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DIVID and REDDCOIND"]
async fn rdd_then_divi_swap_where_the_maker_holds_reddcoin() {
    swap(CoinId::Rdd, CoinId::Divi, 28940).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DIVID and REDDCOIND"]
async fn divi_then_rdd_swap_where_the_maker_holds_divi() {
    swap(CoinId::Divi, CoinId::Rdd, 28960).await;
}
