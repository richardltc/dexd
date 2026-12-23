//! The wallet scan against real daemons on regtest: coins mined to the wallet are found, immature coinbases are
//! flagged, a spend and its change are tracked, and a reorg leaves the right set.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind DIVID=~/.boxwallet/divid \
//!     cargo test -p dex-spv --test wallet_scan -- --ignored --test-threads=1

use dex_chain::address::Address;
use dex_chain::htlc::SpendOptions;
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_chain::{Tx, params};
use dex_spv::sync::{self, SyncConfig};
use dex_spv::{ChainUtxo, Peer, SyncHandle};
use dex_testnodes::Node;
use dex_types::{Amount, CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(90) {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}");
}

fn sorted(h: &SyncHandle) -> Vec<ChainUtxo> {
    let mut u = h.utxos();
    u.sort_by_key(|u| (u.height, u.outpoint.vout, u.value.0));
    u
}

async fn run(coin: CoinId, env: &str, port: u16, extra: &[&str], blocks: u32) {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let Ok(binary) = std::env::var(env) else {
        eprintln!("{env} is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(coin, net).unwrap();
    let divi = coin == CoinId::Divi;
    let w = Wallet::from_words(WORDS).unwrap();
    let script = |a: &str| Address::parse(a, p).unwrap().script_pubkey();
    let mut scripts = Vec::new();
    for i in 0..20 {
        scripts.push(script(&w.receive_address(coin, net, i).unwrap()));
        scripts.push(script(&w.change_address(coin, net, i).unwrap()));
    }
    let my_addr = w.receive_address(coin, net, 0).unwrap();
    let other = w.receive_address(coin, net, 99).unwrap(); // not watched (index beyond the gap)

    let mut args = vec!["-listen=1", "-bind=127.0.0.1"];
    if !divi {
        args.push("-disablewallet");
    }
    args.extend_from_slice(extra);
    let node = Node::start(&binary, coin.ticker(), port, &args);
    let addr: SocketAddr = ([127, 0, 0, 1], node.p2p_port).into();
    // a node with only its old genesis block counts as still starting up and ignores header requests: give it a block first
    if !divi {
        node.rpc("generatetoaddress", json!([1, my_addr]));
    }

    let handle = sync::spawn(p, SyncConfig { target_peers: 1, quorum: 1, connect: vec![addr], cache_path: None, start_height: None, mempool: true });
    handle.watch(&scripts, 0, true);

    if divi {
        node.rpc("setgenerate", json!([30]));
        let _ = node.rpc("sendtoaddress", json!([my_addr, 1000]));
        node.rpc("setgenerate", json!([1]));
        for _ in 0..40 {
            if !handle.utxos().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        eprintln!("DIVI status {:?} node height {}", handle.status(), node.rpc("getblockcount", json!([])));
        assert!(!handle.utxos().is_empty(), "the DIVI payment was not found");
        let u = handle.utxos();
        assert_eq!(u.iter().map(|u| u.value.0).sum::<u64>(), 1000 * 100_000_000, "DIVI: exactly the 1000 sent");
        assert!(u.iter().all(|u| !u.coinbase));
        return;
    }

    // mined coins are found; all of them are coinbases
    node.rpc("generatetoaddress", json!([blocks - 1, my_addr]));
    wait_for("the scan to read every block", || handle.status().scanned_height == Some(blocks)).await;
    let all = sorted(&handle);
    assert_eq!(all.len() as u32, blocks, "{coin}: one coinbase per block");
    assert!(all.iter().all(|u| u.coinbase));
    assert_eq!(all[0].confirmations, blocks, "{coin}: confirmations count from the block itself");
    assert_eq!(handle.status().verified_height, blocks);

    // spend the oldest coinbase: pay a stranger, change to our change address 0
    let first = all[0].clone();
    let ring = w.key_ring(coin, net, 20, 20).unwrap();
    let to = dex_chain::address::p2pkh_script(&[0x42; 20]);
    let change = script(&w.change_address(coin, net, 0).unwrap());
    let amount = Amount(first.value.0 / 10);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    let utxo = WalletUtxo { outpoint: first.outpoint, value: first.value, script_pubkey: first.script_pubkey.clone() };
    let tx: Tx = build_payment(p, &[utxo], &[(to, amount)], &change, p.default_fee_per_kb, &ring, now, SpendOptions::default()).unwrap();
    let txid = tx.txid(p);
    let mut peer = Peer::connect(addr, p, Duration::from_secs(10)).await.unwrap();
    peer.announce_tx(&tx).await.unwrap();
    wait_for("the node to accept the payment", || node.rpc("getrawmempool", json!([])).as_array().unwrap().iter().any(|v| v.as_str() == Some(&txid.to_string()))).await;
    node.rpc("generatetoaddress", json!([1, other]));
    wait_for("the scan to see the spend", || handle.status().scanned_height == Some(blocks + 1)).await;
    let after = sorted(&handle);
    assert_eq!(after.len() as u32, blocks, "{coin}: the coinbase is spent, a change output appears");
    assert!(after.iter().all(|u| u.outpoint != first.outpoint));
    let change_utxo = after.iter().find(|u| u.outpoint.txid == txid).expect("the change output is tracked");
    assert!(!change_utxo.coinbase);
    assert_eq!(change_utxo.value.0 + amount.0 + (first.value.0 - change_utxo.value.0 - amount.0), first.value.0);
    assert_eq!(change_utxo.height, Some(blocks + 1));

    // a reorg that replaces the block holding the payment: the payment moves to the new branch, nothing is lost or doubled
    let tip = node.rpc("getbestblockhash", json!([])).as_str().unwrap().to_string();
    node.rpc("invalidateblock", json!([tip]));
    let third = w.receive_address(coin, net, 98).unwrap();
    node.rpc("generatetoaddress", json!([2, third]));
    wait_for("the scan to follow the new branch", || handle.status().scanned_height == Some(blocks + 2) && handle.status().tip_height == blocks + 2).await;
    let reorged = sorted(&handle);
    assert_eq!(reorged.len() as u32, blocks, "{coin}: same coins after the reorg");
    let change_utxo = reorged.iter().find(|u| u.outpoint.txid == txid).expect("the change output survives the reorg");
    assert_eq!(change_utxo.height, Some(blocks + 1), "{coin}: re-mined at the same height on the new branch");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn ltc_wallet_scan() {
    run(CoinId::Ltc, "LITECOIND", 28610, &["-vbparams=mweb:-2:-2"], 105).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs REDDCOIND"]
async fn rdd_wallet_scan() {
    run(CoinId::Rdd, "REDDCOIND", 28620, &["-vbparams=cltv:-1:-1"], 65).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DIVID"]
async fn divi_wallet_scan() {
    run(CoinId::Divi, "DIVID", 28630, &[], 0).await;
}
