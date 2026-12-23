//! The refund paths on real litecoind and reddcoind (regtest): when the other side vanishes, each side gets its own
//! coins back, by a real refund transaction that the real daemon checks against the contract's timelock.
//!
//! The timelocks are many hours long, so the tests move time forward: the test daemons with `setmocktime`, and dexd's
//! own clocks with `Node::advance_clocks`. Each test funds its wallet with exactly one block reward, and mines
//! everything else to another address, so a balance can be compared before and after.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_refund -- --ignored --nocapture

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
const JUMP: u32 = 72 * 3600;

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

/// A test daemon's clock set `ahead` seconds from now, and kept running: a clock that stands still stops the daemon
/// from ever asking for a transaction it was told about (it waits a couple of seconds first).
fn set_clock(d: &Daemon, started: &Instant, base: u64) {
    d.rpc("setmocktime", json!([base + started.elapsed().as_secs()]));
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

struct World {
    ltc: Daemon,
    rdd: Daemon,
    maker: Arc<Node>,
    taker: Arc<Node>,
    maker_store: Arc<Store>,
    taker_store: Arc<Store>,
    // every block except the single reward each side starts with is mined to the *other* side's address
    maker_ltc: String,
    maker_rdd: String,
    taker_ltc: String,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

/// Two nodes, the maker holding exactly one LTC block reward and the taker exactly one RDD block reward.
async fn world(base_port: u16, name: &str) -> Option<World> {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return None;
    };
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let ltc = Daemon::start(&lb, &format!("{name}L"), base_port, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, &format!("{name}R"), base_port + 10, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ((maker, maker_store), (taker, taker_store)) = (start_node(dirs.0.path(), &ltc, &rdd).await, start_node(dirs.1.path(), &ltc, &rdd).await);
    maker.wallet_restore("a-test-password".into(), MAKER_WORDS.into()).await.unwrap();
    taker.wallet_restore("a-test-password".into(), TAKER_WORDS.into()).await.unwrap();
    maker.start_swaps().await;
    taker.start_swaps().await;
    let maker_ltc = maker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let maker_rdd = maker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    let taker_ltc = taker.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let taker_rdd = taker.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    ltc.rpc("generatetoaddress", json!([1, maker_ltc]));
    ltc.rpc("generatetoaddress", json!([105, taker_ltc]));
    rdd.rpc("generatetoaddress", json!([1, taker_rdd]));
    // RDD regtest accepts proof-of-work blocks only up to about height 89: plenty for its 60-block maturity
    rdd.rpc("generatetoaddress", json!([61, maker_rdd]));
    wait_for("funds to become spendable", 120, || confirmed(&maker, CoinId::Ltc) > 0 && confirmed(&taker, CoinId::Rdd) > 0).await;
    Some(World { ltc, rdd, maker, taker, maker_store, taker_store, maker_ltc, maker_rdd, taker_ltc, _dirs: dirs })
}

/// Carries the swap messages by hand between the two nodes; the maker accepts what the taker proposes.
async fn carry(w: &World, deliver_to_taker: bool) {
    for m in w.taker.swaps_outbox() {
        let r = w.maker.swaps_receive(m.message).await.unwrap();
        if r.kind == "proposal" {
            w.maker.swaps_accept(r.swap_id).await.unwrap();
        }
    }
    let out = w.maker.swaps_outbox();
    if deliver_to_taker {
        for m in out {
            w.taker.swaps_receive(m.message).await.unwrap();
        }
    }
}

/// The contract output of a funding transaction while it is unspent on the real chain: the output that pays a script
/// hash. `None` once it has been spent (by a claim or a refund), or if the transaction is not on the chain.
fn unspent_contract(d: &Daemon, txid: &str) -> Option<u32> {
    (0..4u32).find(|n| {
        d.try_rpc("gettxout", json!([txid, n, true])).ok().filter(|v| !v.is_null()).and_then(|v| v["scriptPubKey"]["type"].as_str().map(|t| t.contains("scripthash"))).unwrap_or(false)
    })
}

fn funding_txid(n: &Node, id: &str, coin: &str) -> Option<String> {
    n.swaps_get(id.into()).ok()?.sides.into_iter().find(|s| s.coin == coin && s.locked_by == "you").and_then(|s| s.txid)
}

fn state(n: &Node, id: &str) -> String {
    n.swaps_get(id.into()).map(|i| i.state).unwrap_or_else(|_| "?".into())
}

/// The taker proposes and takes part in the handshake only as far as the proposal: the maker accepts and locks its
/// LTC, and the taker is never heard from again. After a real timelock the maker takes its LTC back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn the_maker_gets_its_litecoin_back_when_the_taker_vanishes() {
    let Some(w) = world(28920, "RFA").await else { return };
    let before = confirmed(&w.maker, CoinId::Ltc);
    assert!(before > 0);
    let id = w.taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), None).await.unwrap().swap_id;
    // the handshake: the maker accepts, the taker answers, and the maker locks its coins; then the taker disappears.
    // No block is mined until it has, so it cannot have locked anything.
    carry(&w, true).await;
    carry(&w, true).await;
    w.taker.release_swaps().await;
    let (taker, taker_store) = (w.taker.clone(), w.taker_store.clone());
    drop(taker);
    drop(taker_store);
    let t = Instant::now();
    while state(&w.maker, &id) != "waiting_for_b" {
        assert!(t.elapsed() < Duration::from_secs(90), "the maker never locked: {}", state(&w.maker, &id));
        w.ltc.rpc("generatetoaddress", json!([1, w.taker_ltc]));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // the contract is on the real chain, unspent, holding the maker's 1 LTC
    let funding = funding_txid(&w.maker, &id, "LTC").expect("the maker's funding transaction");
    wait_for("the contract to be on the chain", 30, || {
        w.ltc.rpc("generatetoaddress", json!([1, w.taker_ltc]));
        unspent_contract(&w.ltc, &funding).is_some()
    })
    .await;
    println!("maker LTC {before}; contract {funding} is on the chain");

    // nobody comes; time passes (the daemon's clock, and dexd's), and blocks follow so the median time passes the lock
    let (base, started) = (now() + u64::from(JUMP), Instant::now());
    set_clock(&w.ltc, &started, base);
    w.maker.advance_clocks(JUMP);
    w.ltc.rpc("generatetoaddress", json!([12, w.taker_ltc]));
    let t = Instant::now();
    while state(&w.maker, &id) != "refunded" {
        assert!(t.elapsed() < Duration::from_secs(150), "the maker was not refunded: {:?}", w.maker.swaps_get(id.clone()));
        set_clock(&w.ltc, &started, base);
        w.ltc.rpc("generatetoaddress", json!([1, w.taker_ltc]));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    w.ltc.rpc("generatetoaddress", json!([2, w.taker_ltc]));
    // the refund spent the contract on the real chain, and the coins are back in the maker's wallet
    assert!(unspent_contract(&w.ltc, &funding).is_none(), "the contract output is spent");
    wait_for("the refund to be spendable", 60, || confirmed(&w.maker, CoinId::Ltc) > 0).await;
    let after = confirmed(&w.maker, CoinId::Ltc);
    println!("maker LTC after the refund: {after} (started with {before})");
    assert!(after <= before && before - after < 1_000_000, "the maker got everything back, less only the network fees: {before} -> {after}");
    let info = w.maker.swaps_get(id).unwrap();
    assert!(info.finished && info.state == "refunded", "{info:?}");
}

/// Both sides lock. The maker then vanishes without claiming, so the secret never appears on the chain. After a real
/// timelock the taker takes its RDD back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn the_taker_gets_its_reddcoin_back_when_the_maker_vanishes() {
    let Some(w) = world(28940, "RFB").await else { return };
    let before = confirmed(&w.taker, CoinId::Rdd);
    assert!(before > 0);
    let id = w.taker.swaps_propose(CoinId::Ltc, CoinId::Rdd, "1".into(), "5".into(), None).await.unwrap().swap_id;
    // LTC blocks confirm the maker's contract; RDD blocks are not mined, so the taker's contract stays unconfirmed and
    // the maker does not claim it yet
    let t = Instant::now();
    while state(&w.taker, &id) != "waiting_for_secret" {
        assert!(t.elapsed() < Duration::from_secs(120), "the taker never locked: maker {} taker {}", state(&w.maker, &id), state(&w.taker, &id));
        carry(&w, true).await;
        w.ltc.rpc("generatetoaddress", json!([1, w.maker_ltc]));
        // one RDD block makes the taker's contract count as locked; the maker needs several before it claims, so only that
        // one is mined
        if state(&w.taker, &id) == "funding_b" && w.rdd.rpc("getrawmempool", json!([])).as_array().is_some_and(|m| !m.is_empty()) {
            let _ = w.rdd.try_rpc("generatetoaddress", json!([1, w.maker_rdd]));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let funding = funding_txid(&w.taker, &id, "RDD").expect("the taker's funding transaction");
    assert!(unspent_contract(&w.rdd, &funding).is_some(), "the taker's contract is on the real chain, unspent");
    println!("taker RDD {before}; contract {funding} is on the chain, not claimed");
    // the maker disappears before it can claim
    w.maker.release_swaps().await;
    let (maker, maker_store) = (w.maker.clone(), w.maker_store.clone());
    drop(maker);
    drop(maker_store);

    let (base, started) = (now() + u64::from(JUMP), Instant::now());
    set_clock(&w.rdd, &started, base);
    w.taker.advance_clocks(JUMP);
    w.rdd.rpc("generatetoaddress", json!([12, w.maker_rdd]));
    let t = Instant::now();
    while state(&w.taker, &id) != "refunded" {
        assert!(t.elapsed() < Duration::from_secs(150), "the taker was not refunded: {:?}", w.taker.swaps_get(id.clone()));
        // RDD regtest can mine only to about height 89, so the clock runs on and blocks are mined only when needed
        set_clock(&w.rdd, &started, base);
        // once the refund has been sent, blocks confirm it (it needs several); not before, to stay under that height
        if state(&w.taker, &id) == "refunding_b" && t.elapsed() > Duration::from_secs(8) {
            let _ = w.rdd.try_rpc("generatetoaddress", json!([1, w.maker_rdd]));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let _ = w.rdd.try_rpc("generatetoaddress", json!([1, w.maker_rdd]));
    assert!(unspent_contract(&w.rdd, &funding).is_none(), "the contract output is spent");
    wait_for("the refund to be spendable", 60, || confirmed(&w.taker, CoinId::Rdd) > 0).await;
    let after = confirmed(&w.taker, CoinId::Rdd);
    println!("taker RDD after the refund: {after} (started with {before})");
    assert!(after <= before && before - after < 100_000_000, "the taker got everything back, less only the network fees: {before} -> {after}");
    let info = w.taker.swaps_get(id).unwrap();
    assert!(info.finished && info.state == "refunded", "{info:?}");
}
