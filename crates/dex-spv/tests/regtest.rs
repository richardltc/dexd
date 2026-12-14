//! The light client's peer connection against real daemons on regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind DIVID=~/.boxwallet/divid \
//!     cargo test -p dex-spv --test regtest -- --ignored --test-threads=1

use dex_chain::address::Address;
use dex_chain::htlc::SpendOptions;
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_chain::{OutPoint, Tx, params};
use dex_spv::{HeaderChain, Peer};
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use dex_wallet::Wallet;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Duration;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const WAIT: Duration = Duration::from_secs(10);

fn hex_hash(h: &[u8; 32]) -> String {
    h.iter().rev().map(|b| format!("{b:02x}")).collect()
}

async fn run(coin: CoinId, env: &str, port: u16, extra: &[&str]) {
    let Ok(binary) = std::env::var(env) else {
        eprintln!("{env} is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(coin, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let my_addr = w.receive_address(coin, net, 0).unwrap();
    let my_script = Address::parse(&my_addr, p).unwrap().script_pubkey();
    let divi = coin == CoinId::Divi;

    let mut args = vec!["-listen=1"];
    if !divi {
        args.push("-disablewallet");
    }
    args.extend_from_slice(extra);
    let node = Node::start(&binary, coin.ticker(), port, &args);

    // a funded wallet coin
    let utxo: WalletUtxo = if divi {
        node.rpc("setgenerate", json!([30]));
        let sent = node.rpc("sendtoaddress", json!([my_addr, 1000]));
        node.rpc("setgenerate", json!([1]));
        let raw = node.rpc("getrawtransaction", json!([sent, 1]));
        let tx = Tx::deserialize(&hex::decode(raw["hex"].as_str().unwrap()).unwrap(), p).unwrap();
        let vout = tx.outputs.iter().position(|o| o.script_pubkey == my_script).unwrap();
        WalletUtxo { outpoint: OutPoint { txid: tx.txid(p), vout: vout as u32 }, value: tx.outputs[vout].value, script_pubkey: my_script.clone() }
    } else {
        let blocks = if coin == CoinId::Rdd { 65 } else { 110 };
        node.rpc("generatetoaddress", json!([blocks, my_addr]));
        let h1 = node.rpc("getblockhash", json!([1]));
        let hex = node.rpc("getblock", json!([h1, 2]))["tx"][0]["hex"].as_str().unwrap().to_string();
        let cb = Tx::deserialize(&hex::decode(hex).unwrap(), p).unwrap();
        WalletUtxo { outpoint: OutPoint { txid: cb.txid(p), vout: 0 }, value: cb.outputs[0].value, script_pubkey: cb.outputs[0].script_pubkey.clone() }
    };

    let addr: SocketAddr = ([127, 0, 0, 1], node.p2p_port).into();
    let mut peer = Peer::connect(addr, p, WAIT).await.expect("handshake");
    let height = node.rpc("getblockcount", json!([])).as_u64().unwrap();
    assert!(peer.info.serves_blocks(), "{coin}: the peer serves blocks");
    assert!(!peer.info.user_agent.is_empty());
    assert_eq!(peer.info.start_height as u64, height, "{coin}: the peer reports its height");

    // the whole header chain, linked to our genesis, matching the node's block hashes
    let headers = peer.verify_chain().await.expect("this is the right chain");
    assert_eq!(headers.len() as u64, height, "{coin}: one header per block");
    let mut prev = p.genesis_hash;
    for (i, h) in headers.iter().enumerate() {
        assert_eq!(h.prev, prev, "{coin}: header {} links to the one before", i + 1);
        prev = h.hash();
        let expected = node.rpc("getblockhash", json!([i + 1]));
        assert_eq!(hex_hash(&prev), expected.as_str().unwrap(), "{coin}: header {} hashes to the node's block id", i + 1);
    }

    // the header chain accepts them: links, proof of work (LTC), timestamps; and ends at the node's tip
    let mut chain = HeaderChain::from_genesis(p);
    let u = chain.add_headers(&headers, now()).expect("every header is valid for this chain");
    assert_eq!((u.added as u64, chain.tip_height() as u64, chain.tip_hash()), (height, height, prev), "{coin}");
    assert_eq!(u.reorg, None);
    // a block, with its merkle root checked
    let tip = prev;
    let block = peer.get_block(tip).await.expect("tip block");
    let ids: Vec<String> = node.rpc("getblock", json!([hex_hash(&tip), if divi { json!(true) } else { json!(1) }]))["tx"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(block.txs.iter().map(|t| t.txid(p).to_string()).collect::<Vec<_>>(), ids, "{coin}: transactions match the node's");
    // asking for a block we do not have is an error, not a hang
    assert!(peer.get_block([0xab; 32]).await.is_err());

    // announce a payment through the peer connection; the node must take it into its mempool
    let ring = w.key_ring(coin, net, 2, 2).unwrap();
    let to = dex_chain::address::p2pkh_script(&[0x42; 20]);
    let amount = dex_types::Amount(utxo.value.0 / 10);
    let tx = build_payment(p, &[utxo], &[(to, amount)], &my_script, p.default_fee_per_kb, &ring, now(), SpendOptions::default()).unwrap();
    peer.announce_tx(&tx).await.expect("the peer asked for the transaction");
    let id = tx.txid(p).to_string();
    let mut in_pool = false;
    for _ in 0..50 {
        let pool: Value = node.rpc("getrawmempool", json!([]));
        if pool.as_array().unwrap().iter().any(|v| v.as_str() == Some(&id)) {
            in_pool = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(in_pool, "{coin}: the node accepted the transaction announced by the light client");

    // mine it, and read the new block with two transactions through the peer
    if divi {
        node.rpc("setgenerate", json!([1]));
    } else {
        node.rpc("generatetoaddress", json!([1, my_addr]));
    }
    let more = peer.get_headers(&[tip]).await.expect("headers after the old tip");
    assert_eq!(more.len(), 1);
    assert_eq!(more[0].prev, tip);
    let block2 = peer.get_block(more[0].hash()).await.unwrap();
    assert_eq!(block2.txs.len(), 2, "{coin}: coinbase and our payment (merkle root of a real two-transaction tree)");
    assert_eq!(block2.txs[1].txid(p).to_string(), id);
    // several blocks in one request come back in the order asked for, and an unknown hash fails the whole request
    let both = peer.get_blocks(&[more[0].hash(), tip]).await.unwrap();
    assert_eq!((both[0].header.hash(), both[1].header.hash()), (more[0].hash(), tip));
    assert!(peer.get_blocks(&[more[0].hash(), [0xab; 32]]).await.is_err());
    chain.add_headers(&more, now()).unwrap();
    assert_eq!(chain.tip_hash(), more[0].hash());

    // a reorg made on the node (proof-of-work chains mine instantly): the chain follows and reports the fork point
    if !divi {
        let old_tip = more[0].hash();
        node.rpc("invalidateblock", json!([hex_hash(&old_tip)]));
        let other = w.receive_address(coin, net, 5).unwrap(); // a different coinbase, so the new blocks differ from the invalidated one
        node.rpc("generatetoaddress", json!([2, other]));
        let fork = peer.get_headers(&chain.locator()).await.expect("new headers");
        let u = chain.add_headers(&fork, now()).expect("the new branch is valid");
        let r = u.reorg.expect("a reorg is reported");
        assert_eq!((r.fork_height as u64, r.old_tip), (height, old_tip), "{coin}: the fork is at the old tip's parent");
        assert_eq!(chain.tip_height() as u64, height + 2, "{coin}");
        assert_eq!(hex_hash(&chain.tip_hash()), node.rpc("getbestblockhash", json!([])).as_str().unwrap());
    }

    // a peer on another chain is recognised by its genesis, even when the magic bytes are the same
    if coin == CoinId::Rdd {
        let ltc = params(CoinId::Ltc, net).unwrap();
        assert_eq!(ltc.magic, p.magic, "LTC and RDD regtest share their magic bytes");
        // either the node drops the foreign handshake, or the genesis check catches it: never accepted as RDD
        match Peer::connect(addr, ltc, WAIT).await {
            Err(_) => {}
            Ok(mut wrong) => assert!(wrong.verify_chain().await.is_err(), "a peer on another chain is refused"),
        }
    }
    if divi {
        let ltc = params(CoinId::Ltc, net).unwrap();
        assert!(Peer::connect(addr, ltc, Duration::from_secs(3)).await.is_err(), "another network's magic is refused");
    }
}

fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs BITCOIND"]
async fn btc_peer_against_a_real_node() {
    run(CoinId::Btc, "BITCOIND", 28540, &["-bind=127.0.0.1"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn ltc_peer_against_a_real_node() {
    run(CoinId::Ltc, "LITECOIND", 28510, &["-vbparams=mweb:-2:-2", "-bind=127.0.0.1"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs REDDCOIND"]
async fn rdd_peer_against_a_real_node() {
    run(CoinId::Rdd, "REDDCOIND", 28520, &["-vbparams=cltv:-1:-1", "-bind=127.0.0.1"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs DIVID"]
async fn divi_peer_against_a_real_node() {
    run(CoinId::Divi, "DIVID", 28530, &["-bind=127.0.0.1"]).await;
}
