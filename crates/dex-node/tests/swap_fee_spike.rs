//! A fee spike on Bitcoin during a real swap. The maker locks Bitcoin and the taker locks Litecoin; the maker claims
//! the Litecoin (revealing the secret) and the taker then has to claim the Bitcoin. From the moment the taker starts
//! that claim, the test plays a fee market on the real bitcoind: blocks are made with `generateblock` and hold only
//! transactions paying at least 50 sat/vB, so dexd's first versions (20 sat/vB and then 30, 45) stay in the mempool
//! unmined. The taker's swap clock is moved forward so the three-block wait before each bump passes at once.
//!
//! What must happen: dexd bumps (each version replaces the last in the mempool), a version that pays enough is mined,
//! the swap completes, the taker gets its Bitcoin minus the fee that was needed, and the earlier versions are gone.
//!
//!   BITCOIND=/path/to/bitcoind LITECOIND=~/.boxwallet/litecoind \
//!     cargo test -p dex-node --test swap_fee_spike -- --ignored --nocapture --test-threads=1

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAKER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TAKER_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";
/// Satoshis per virtual byte that the spike demands before a transaction is mined.
const SPIKE: f64 = 50.0;

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

fn start_node(dir: &std::path::Path, a: (CoinId, &Daemon), b: (CoinId, &Daemon)) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(a.0, vec![([127, 0, 0, 1], a.1.p2p_port).into()]), (b.0, vec![([127, 0, 0, 1], b.1.p2p_port).into()])]);
    node.start_chains(&[a.0, b.0], &connect);
    node
}

/// The mempool as (txid, satoshis per virtual byte).
fn mempool(d: &Daemon) -> Vec<(String, f64)> {
    let pool = d.rpc("getrawmempool", json!([true]));
    let mut out: Vec<(String, f64)> = pool
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(txid, e)| {
                    let fee_btc = e["fees"]["base"].as_f64().unwrap_or(0.0);
                    let vsize = e["vsize"].as_f64().unwrap_or(1.0);
                    (txid.clone(), fee_btc * 1e8 / vsize)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// One Bitcoin block: normal, or (in a spike, with what was `seen` in the mempool) only with transactions that pay at
/// least `SPIKE`. The caller notes the same `seen`, so a version cannot be mined without having been noted.
fn mine_btc(d: &Daemon, to: &str, seen: Option<Vec<(String, f64)>>) {
    let Some(seen) = seen else {
        d.rpc("generatetoaddress", json!([1, to]));
        return;
    };
    let paying: Vec<String> = seen.into_iter().filter(|(_, rate)| *rate >= SPIKE).map(|(t, _)| t).collect();
    d.rpc("generateblock", json!([to, paying]));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs BITCOIND and LITECOIND"]
async fn a_claim_stuck_in_a_fee_spike_is_bumped_until_it_is_mined() {
    let (Ok(bitcoind), Ok(litecoind)) = (std::env::var("BITCOIND"), std::env::var("LITECOIND")) else {
        eprintln!("BITCOIND and LITECOIND are not set: skipping");
        return;
    };
    let common = ["-listen=1", "-bind=127.0.0.1", "-disablewallet"];
    let da = Daemon::start(&bitcoind, "SPKBTC", 28940, &common);
    let mut ltc_args = common.to_vec();
    ltc_args.push("-vbparams=mweb:-2:-2");
    let db = Daemon::start(&litecoind, "SPKLTC", 28950, &ltc_args);
    let (coin_a, coin_b) = (CoinId::Btc, CoinId::Ltc);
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
    da.rpc("generatetoaddress", json!([1, maker_a]));
    db.rpc("generatetoaddress", json!([1, taker_b]));
    da.rpc("generatetoaddress", json!([105, maker_a]));
    db.rpc("generatetoaddress", json!([105, taker_b]));
    let t = Instant::now();
    while !(confirmed(&maker, coin_a) > 0 && confirmed(&taker, coin_b) > 0) {
        assert!(t.elapsed() < Duration::from_secs(120), "funds never became spendable");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let taker_a_before = confirmed(&taker, coin_a);

    let started = taker.swaps_propose(coin_a, coin_b, "1".into(), "5".into(), None).await.unwrap();
    let id = started.swap_id.clone();
    let deadline = Instant::now() + Duration::from_secs(420);
    let (mut accepted, mut last, mut spike) = (false, String::new(), false);
    // every claim version seen in the Bitcoin mempool during the spike, in order of appearance, with its fee rate
    let mut versions: Vec<(String, f64)> = Vec::new();
    loop {
        for m in taker.swaps_outbox() {
            let r = maker.swaps_receive(m.message).await.unwrap();
            if r.kind == "proposal" && !accepted {
                maker.swaps_accept(r.swap_id).await.unwrap();
                accepted = true;
            }
        }
        for m in maker.swaps_outbox() {
            taker.swaps_receive(m.message).await.unwrap();
        }
        // look at the mempool before the block is made: a version that pays enough is mined at once
        let seen = spike.then(|| mempool(&da));
        if let Some(seen) = &seen {
            for (txid, rate) in seen.iter().cloned() {
                if !versions.iter().any(|(v, _)| *v == txid) {
                    println!("  Bitcoin mempool: new version {} at {rate:.1} sat/vB", &txid[..12]);
                    versions.push((txid, rate));
                }
            }
        }
        mine_btc(&da, &maker_a, seen);
        db.rpc("generatetoaddress", json!([1, taker_b]));
        if let (Ok(m), Ok(t)) = (maker.swaps_get(id.clone()), taker.swaps_get(id.clone())) {
            let now = format!("maker: {} / taker: {}", m.state, t.state);
            if now != last {
                println!("{now}");
                last = now;
            }
            if !spike && t.state == "claiming_a" {
                println!("the taker starts claiming its Bitcoin: the fee spike begins (blocks take only >= {SPIKE} sat/vB)");
                spike = true;
            }
            if spike && !t.finished {
                // the three block intervals dexd waits before each bump, five minutes of its clock per loop
                taker.advance_swap_clock(300);
            }
            if m.finished && t.finished {
                assert_eq!((m.state.as_str(), t.state.as_str()), ("completed", "completed"), "{m:?} {t:?}");
                break;
            }
        }
        if Instant::now() > deadline {
            println!("maker: {:?}\ntaker: {:?}\nversions: {versions:?}\nmempool: {:?}", maker.swaps_get(id.clone()), taker.swaps_get(id.clone()), mempool(&da));
            panic!("the swap did not finish in time: {last}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // what the spike did: several versions, each paying more, the last one paying enough and mined, the others gone
    assert!(versions.len() >= 3, "dexd should have bumped at least twice: {versions:?}");
    assert!(versions.windows(2).all(|w| w[1].1 > w[0].1), "every version must pay more than the one before: {versions:?}");
    assert!(versions[0].1 < SPIKE, "the first version should have been stuck: {versions:?}");
    let (winner, rate) = versions.last().unwrap().clone();
    assert!(rate >= SPIKE, "the last version paid {rate:.1} sat/vB, not enough to be mined");
    let tx: Value = da.rpc("getrawtransaction", json!([winner, true]));
    assert!(tx["confirmations"].as_u64().unwrap_or(0) >= 1, "the last version was not mined: {tx}");
    for (older, _) in &versions[..versions.len() - 1] {
        assert!(da.try_rpc("getrawtransaction", json!([older, true])).is_err(), "a replaced version {older} must be gone");
    }
    assert!(mempool(&da).is_empty(), "nothing is left in the mempool: {:?}", mempool(&da));

    // the taker got its Bitcoin, less the fee that was needed (and well under the half-of-contract cap)
    da.rpc("generatetoaddress", json!([1, maker_a]));
    let t = Instant::now();
    while confirmed(&taker, coin_a) <= taker_a_before {
        assert!(t.elapsed() < Duration::from_secs(90), "the Bitcoin never arrived");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let got = confirmed(&taker, coin_a) - taker_a_before;
    println!("taker received {got} satoshis ({} sat/vB version won after {} versions)", rate.round(), versions.len());
    assert!(got < 100_000_000 - 8_000, "the fee that got the claim mined must show: {got}");
    assert!(got > 50_000_000, "a bump must never take more than half the contract: {got}");
    let _ = (&maker_b, &taker_a);
}
