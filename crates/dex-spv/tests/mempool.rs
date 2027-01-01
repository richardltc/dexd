//! The light client sees an HTLC claim as soon as the node announces it, before it is mined.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-spv --test mempool -- --ignored

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use dex_chain::address::Address;
use dex_chain::htlc::{HtlcParams, SpendOptions, build_claim, extract_secret, p2sh_script_pubkey};
use dex_chain::params;
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_spv::sync::{self, SyncConfig};
use dex_testnodes::Node;
use dex_types::{Amount, CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn a_claim_is_seen_before_it_is_mined() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(CoinId::Ltc, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let my = w.receive_address(CoinId::Ltc, net, 0).unwrap();
    let script = |a: &str| Address::parse(a, p).unwrap().script_pubkey();
    let node = Node::start(&binary, "MEMP", 28650, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let addr = ([127, 0, 0, 1], node.p2p_port).into();
    let handle = sync::spawn(p, SyncConfig { target_peers: 1, quorum: 1, connect: vec![addr], cache_path: None, start_height: None, mempool: true });
    let mut scripts: Vec<_> = (0..20).map(|i| script(&w.receive_address(CoinId::Ltc, net, i).unwrap())).collect();
    scripts.extend((0..20).map(|i| script(&w.change_address(CoinId::Ltc, net, i).unwrap())));
    handle.watch(&scripts, 0, true);
    node.rpc("generatetoaddress", json!([102, my]));
    wait_for("the scan", 60, || handle.status().scanned_height == Some(102)).await;

    // lock 1 LTC in an HTLC
    let secp = Secp256k1::new();
    let (recipient_key, refund_key) = (SecretKey::from_slice(&[3u8; 32]).unwrap(), SecretKey::from_slice(&[4u8; 32]).unwrap());
    let secret = [9u8; 32];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    let htlc = HtlcParams { secret_hash: sha256::Hash::hash(&secret).to_byte_array(), recipient: PublicKey::from_secret_key(&secp, &recipient_key), refund: PublicKey::from_secret_key(&secp, &refund_key), locktime: now + 7200 };
    let contract = p2sh_script_pubkey(&htlc);
    assert_eq!(handle.mempool_peers(), 0, "no contract is open yet");
    handle.watch_contract(std::slice::from_ref(&contract), 100);
    let coin = handle.utxos().into_iter().find(|u| !u.coinbase || u.confirmations > 100).expect("a mature coin");
    let ring = w.key_ring(CoinId::Ltc, net, 20, 20).unwrap();
    let change = script(&w.change_address(CoinId::Ltc, net, 0).unwrap());
    let utxo = WalletUtxo { outpoint: coin.outpoint, value: coin.value, script_pubkey: coin.script_pubkey.clone() };
    let fund = build_payment(p, &[utxo], &[(contract.clone(), Amount(100_000_000))], &change, p.default_fee_per_kb, &ring, now, SpendOptions::default()).unwrap();
    let hexed = |tx: &dex_chain::Tx| tx.serialize(p).iter().map(|b| format!("{b:02x}")).collect::<String>();
    node.rpc("sendrawtransaction", json!([hexed(&fund)]));
    node.rpc("generatetoaddress", json!([1, my]));
    let funding = dex_chain::OutPoint { txid: fund.txid(p), vout: fund.outputs.iter().position(|o| o.script_pubkey == contract).unwrap() as u32 };
    wait_for("the funding to be seen", 60, || handle.utxos().iter().any(|u| u.outpoint == funding)).await;

    // the claim goes to the node's mempool only: no block holds it
    let claim = build_claim(p, (funding, Amount(100_000_000)), &htlc, &secret, &recipient_key, &change, Amount(10_000), now, SpendOptions::default()).unwrap();
    node.rpc("sendrawtransaction", json!([hexed(&claim)]));
    wait_for("the claim in the mempool view", 30, || handle.mempool_spend_of(&funding).is_some()).await;
    assert!(handle.spend_of(&funding).is_none(), "nothing is mined yet");
    let seen = handle.mempool_spend_of(&funding).unwrap();
    assert_eq!(extract_secret(p, &seen, &funding, &htlc), Some(secret), "the secret can be read from it");

    // once mined it is a confirmed spend and leaves the mempool view
    node.rpc("generatetoaddress", json!([1, my]));
    wait_for("the confirmed spend", 30, || handle.spend_of(&funding).is_some()).await;
    wait_for("the mempool entry to go", 10, || handle.mempool_spend_of(&funding).is_none()).await;

    // the swap is over: nothing is downloaded for it any more
    handle.release_contract(std::slice::from_ref(&contract));
    wait_for("the mempool watch to stop", 20, || handle.mempool_peers() == 0).await;
}
