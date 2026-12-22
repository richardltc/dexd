//! A replaced block, on real regtest daemons: the gateway takes it back out and follows the new
//! chain, and a coin spent after a restart does not stay in the balance.
//!
//! `LITECOIND=~/.boxwallet/litecoind DIVID=~/.boxwallet/divid cargo test -p dex-gateway --test regtest_reorg -- --ignored --test-threads=1`

use std::net::SocketAddr;
use std::sync::Arc;

use dex_gateway::server::GatewayState;
use dex_gateway::sync::Follower;
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use serde_json::{Value, json};

fn best(node: &Node) -> (u64, String) {
    let height = node.rpc("getblockcount", json!([])).as_u64().unwrap();
    (height, node.rpc("getblockhash", json!([height])).as_str().unwrap().to_string())
}

/// The gateway's tip, with the hash the way daemons print it.
fn tip(state: &GatewayState, coin: CoinId) -> (u64, String) {
    let indexes = state.indexes.read().unwrap();
    let (height, header) = indexes.get(&coin).unwrap().tip().expect("a tip");
    (height.into(), header.hash().iter().rev().map(|b| format!("{b:02x}")).collect())
}

async fn catch_up(state: &Arc<GatewayState>, follower: &mut Follower, coin: CoinId, node: &Node) {
    let began = std::time::Instant::now();
    while began.elapsed().as_secs() < 90 {
        // a peer may not have answered yet: that is not a failure here
        let progress = follower.step().await.map(|p| p.blocks).unwrap_or(0);
        if state.indexes.read().unwrap().get(&coin).unwrap().tip().is_some() && tip(state, coin) == best(node) {
            return;
        }
        if progress == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    panic!("gateway at {:?}, node at {:?}", tip(state, coin), best(node));
}

/// Opens the store again once the last follower's tasks have let go of it.
async fn reopen(dir: &std::path::Path) -> Arc<GatewayState> {
    for _ in 0..50 {
        if let Ok(state) = GatewayState::open(Network::Regtest, dir) {
            return state;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the store stays locked");
}

/// (value of the script's unspent coins, sum of its history), in base units.
fn balance(state: &GatewayState, coin: CoinId, script: &[u8]) -> (u64, i128) {
    let store = state.index_store.as_ref().unwrap();
    let coins = store.utxos_for_scripts(coin, &[script]).unwrap();
    let history = store.history_for_scripts(coin, &[script], 100).unwrap();
    for c in &coins {
        assert!(store.tx_proof(coin, &c.outpoint.txid).unwrap().is_some(), "an unspent coin has its proof");
    }
    (coins.iter().map(|c| c.value.0).sum(), history.iter().map(|h| h.delta_units).sum())
}

#[tokio::test]
#[ignore = "needs LITECOIND"]
async fn litecoin_replaced_block_and_spend_after_restart() {
    let Ok(binary) = std::env::var("LITECOIND") else { return };
    let coin = CoinId::Ltc;
    let node = Node::start(&binary, "gw-reorg-ltc", 18483, &["-listen=1", "-bind=127.0.0.1"]);
    let _ = node.try_rpc("createwallet", json!(["test"]));
    let peer: SocketAddr = ([127, 0, 0, 1], node.p2p_port).into();
    let text = |v: Value| v.as_str().unwrap().to_string();
    let miner = text(node.rpc("getnewaddress", json!([])));
    let mine = |n: u32| node.rpc("generatetoaddress", json!([n, miner]));
    mine(105);

    let mine_to = text(node.rpc("getnewaddress", json!([])));
    let script = hex::decode(node.rpc("getaddressinfo", json!([mine_to]))["scriptPubKey"].as_str().unwrap()).unwrap();
    let funding = text(node.rpc("sendtoaddress", json!([mine_to, 1.0])));
    let decoded = node.rpc("getrawtransaction", json!([funding, true]));
    let vout = decoded["vout"].as_array().unwrap().iter().find(|o| o["scriptPubKey"]["hex"] == hex::encode(&script)).unwrap()["n"].clone();
    mine(1);

    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::open(Network::Regtest, dir.path()).unwrap();
    // a new index starts at a checkpoint, and must count heights from there
    let at = text(node.rpc("getblockhash", json!([100])));
    let mut hash: [u8; 32] = hex::decode(at).unwrap().try_into().unwrap();
    hash.reverse();
    state.start_checkpoints.write().unwrap().insert(coin, (100, hash));
    let mut follower = Follower::new(state.clone(), coin, vec![peer]).unwrap();
    catch_up(&state, &mut follower, coin, &node).await;
    assert_eq!(balance(&state, coin, &script), (100_000_000, 100_000_000));

    // after a restart the coin is only in the store
    drop(follower);
    drop(state);
    let state = reopen(dir.path()).await;
    let mut follower = Follower::new(state.clone(), coin, vec![peer]).unwrap();
    let elsewhere = text(node.rpc("getnewaddress", json!([])));
    let raw = node.rpc("createrawtransaction", json!([[{ "txid": funding, "vout": vout }], [{ elsewhere: 0.999 }]]));
    let signed = node.rpc("signrawtransactionwithwallet", json!([raw]))["hex"].clone();
    node.rpc("sendrawtransaction", json!([signed]));
    mine(1);
    catch_up(&state, &mut follower, coin, &node).await;
    assert_eq!(balance(&state, coin, &script), (0, 0), "spent");

    // the block with the spend is replaced by two without it
    let replaced = best(&node).1;
    node.rpc("invalidateblock", json!([replaced]));
    let empty: [&str; 0] = [];
    node.rpc("generateblock", json!([miner, empty]));
    node.rpc("generateblock", json!([miner, empty]));
    catch_up(&state, &mut follower, coin, &node).await;
    assert_eq!(balance(&state, coin, &script), (100_000_000, 100_000_000), "unspent again");

    // and the spend is mined after all
    mine(1);
    catch_up(&state, &mut follower, coin, &node).await;
    assert_eq!(balance(&state, coin, &script), (0, 0));
}

#[tokio::test]
#[ignore = "needs DIVID"]
async fn divi_replaced_blocks() {
    let Ok(binary) = std::env::var("DIVID") else { return };
    let coin = CoinId::Divi;
    let node = Node::start(&binary, "gw-reorg-divi", 18493, &["-listen=1"]);
    let peer: SocketAddr = ([127, 0, 0, 1], node.p2p_port).into();
    node.rpc("setgenerate", json!([30]));

    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::open(Network::Regtest, dir.path()).unwrap();
    let mut follower = Follower::new(state.clone(), coin, vec![peer]).unwrap();
    catch_up(&state, &mut follower, coin, &node).await;

    // two blocks are replaced by three
    let second = node.rpc("getblockhash", json!([best(&node).0 - 1]));
    node.rpc("invalidateblock", json!([second]));
    // a different time, so the new blocks differ from the old
    std::thread::sleep(std::time::Duration::from_secs(2));
    node.rpc("sendtoaddress", json!([node.rpc("getnewaddress", json!([])), 10]));
    node.rpc("setgenerate", json!([3]));
    catch_up(&state, &mut follower, coin, &node).await;
}
