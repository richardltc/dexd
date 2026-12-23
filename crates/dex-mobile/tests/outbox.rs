//! A payment sent by the phone, against a real daemon on regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-mobile --test outbox -- --ignored

use dex_chain::address::Address;
use dex_chain::params;
use dex_mobile::api::{BuildPaymentRequest, PaymentUtxoInput, build_signed_payment};
use dex_mobile::outbox::{self, StateRequest};
use dex_spv::SyncConfig;
use dex_testnodes::Node;
use dex_types::{CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use std::time::Duration;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn a_payment_is_saved_sent_held_back_and_let_go_once_confirmed() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(CoinId::Ltc, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let script = |a: String| Address::parse(&a, p).unwrap().script_pubkey();
    let mine = script(w.receive_address(CoinId::Ltc, net, 0).unwrap());
    let change = script(w.change_address(CoinId::Ltc, net, 0).unwrap());
    let node = Node::start(&binary, "OUTB", 19851, &["-listen=1", "-bind=127.0.0.1", "-fallbackfee=0.0002"]);
    node.rpc("createwallet", json!(["t"]));
    let miner = node.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    node.rpc("generatetoaddress", json!([150, miner]));
    node.rpc("sendtoaddress", json!([w.receive_address(CoinId::Ltc, net, 0).unwrap(), 1]));
    node.rpc("generatetoaddress", json!([1, miner]));

    let mut cfg = SyncConfig::for_network(net);
    cfg.connect = vec![([127, 0, 0, 1], node.p2p_port).into()];
    (cfg.target_peers, cfg.quorum, cfg.mempool) = (1, 1, false);
    let handle = dex_spv::sync::spawn(p, cfg);
    handle.watch(&[mine.clone(), change.clone()], 0, true);
    let coin = loop {
        if let Some(u) = handle.utxos().into_iter().next() {
            break u;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    let from = coin.outpoint.txid;
    let vout = coin.outpoint.vout;
    let payee: String = node.rpc("getnewaddress", json!(["", "legacy"])).as_str().unwrap().into();
    // signed by the same code the app's Send button uses
    let built = build_signed_payment(BuildPaymentRequest {
        words: WORDS.into(),
        coin: "LTC".into(),
        network: net.name().into(),
        to_address: payee.clone(),
        amount_units: "40000000".into(),
        utxos: vec![PaymentUtxoInput { txid: hex::encode(from.0), vout, prev_tx_raw: node.rpc("getrawtransaction", json!([from.to_string()])).as_str().unwrap().into() }],
        max_receive_index: 0,
        max_change_index: 0,
        fee_per_kb_units: Some("10000".into()),
    })
    .unwrap();
    // the node writes a txid the other way round from the wire
    let txid = dex_chain::Txid(<[u8; 32]>::try_from(hex::decode(&built.txid).unwrap()).unwrap()).to_string();
    let raw = built.tx_raw.clone();

    let dir = tempfile::tempdir().unwrap();
    let request = StateRequest {
        coin: "LTC".into(),
        own_scripts: vec![hex::encode(mine.as_bytes()), hex::encode(change.as_bytes())],
        listed: Some(vec![format!("{}:{vout}", hex::encode(from.0))]),
    };
    let look = || outbox::state(dir.path(), p, Some(&handle), &request, now(), |_| {}).unwrap();

    // saved before it leaves: the coin is held back from then on
    let tx = outbox::record(dir.path(), p, &raw, now()).unwrap();
    let s = look();
    assert_eq!((s.waiting, s.undelivered, s.spent.clone()), (1, 1, vec![format!("{}:{vout}", hex::encode(from.0))]));
    assert!(s.change_units.parse::<u64>().unwrap() > 50_000_000, "the change is on its way back");
    assert_eq!((s.payments[0].txid.as_str(), s.payments[0].paid_units.as_str()), (built.txid.as_str(), "40000000"));

    // the payee, listening for it as the Receive screen does
    let listening = handle.listen(vec![Address::parse(&payee, p).unwrap().script_pubkey()]);
    for _ in 0..100 {
        if listening.connected() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(listening.connected() > 0);
    assert_eq!(outbox::deliver(dir.path(), p, &handle, &tx).await, 1);
    for _ in 0..300 {
        if !listening.found().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(listening.found().iter().map(|i| (i.txid.to_string(), i.value)).collect::<Vec<_>>(), vec![(txid.clone(), 40_000_000)], "seen before it is mined");
    drop(listening);
    assert_eq!(look().undelivered, 0);
    assert!(node.rpc("getrawmempool", json!([])).as_array().unwrap().iter().any(|t| t == &json!(txid)), "the node has it");

    // due again later: handed back to be sent once more
    let again = std::cell::Cell::new(0);
    outbox::state(dir.path(), p, Some(&handle), &request, now() + outbox::RETRY_SECS, |_| again.set(again.get() + 1)).unwrap();
    assert_eq!(again.get(), 1);

    node.rpc("generatetoaddress", json!([p.min_confirmations, miner]));
    for _ in 0..300 {
        if look().waiting == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("a confirmed payment was not let go");
}
