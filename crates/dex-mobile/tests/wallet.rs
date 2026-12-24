//! The app's wallet is dexd's: what the app kept before is taken over, payments and swaps choose from the same coins, and
//! reading starts at the wallet's date. Against a real daemon on regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-mobile --test wallet -- --ignored

use dex_chain::address::Address;
use dex_chain::htlc::SpendOptions;
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_chain::{Tx, params};
use dex_mobile::chains;
use dex_mobile::peers::{TestNet, use_test_net};
use dex_testnodes::Node;
use dex_types::{Amount, CoinId, Network};
use dex_wallet::Wallet;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const COIN: u64 = 100_000_000;

fn ask(method: &str, params: Value) -> Value {
    serde_json::from_str(&chains::swaps(&json!({ "method": method, "params": params }).to_string())).unwrap()
}

fn ok(method: &str, params: Value) -> Value {
    let v = ask(method, params);
    assert!(v["error"].is_null(), "{method}: {v}");
    v["result"].clone()
}

fn balance() -> (u64, bool) {
    let b = &ok("wallet.balance", json!({ "coin": "LTC" }))[0];
    (b["confirmed_units"].as_u64().unwrap(), b["scanning"].as_bool().unwrap())
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(90), "never: {what}; {}", ask("app.state", json!({})));
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
#[ignore = "needs LITECOIND"]
fn the_apps_wallet_is_taken_over_and_no_coin_is_offered_twice() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(CoinId::Ltc, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let address = |i: u32| w.receive_address(CoinId::Ltc, net, i).unwrap();
    let node = Node::start(&binary, "PHWAL", 29240, &["-listen=1", "-bind=127.0.0.1", "-fallbackfee=0.0002", "-vbparams=mweb:-2:-2"]);
    node.rpc("createwallet", json!(["t"]));
    let miner = node.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    let mine = |n: u32| node.rpc("generatetoaddress", json!([n, miner]));
    let pay = |to: String, ltc: u32| node.rpc("sendtoaddress", json!([to, ltc])).as_str().unwrap().to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    node.rpc("setmocktime", json!([now - 30 * 86_400]));
    mine(120);
    // from before the wallet's date: not this wallet's business
    pay(address(0), 7);
    mine(300);
    node.rpc("setmocktime", json!([0]));
    mine(500);
    let first = pay(address(0), 1);
    pay(address(3), 2);
    mine(3);

    // what the old app left behind: a signed payment of the first coin that nobody has seen yet
    let app = tempfile::tempdir().unwrap();
    std::fs::create_dir(app.path().join("no_backup")).unwrap();
    let dir = app.path().join("files");
    std::fs::create_dir(&dir).unwrap();
    // only its being there matters: the test hands over the words itself
    std::fs::write(dir.join("wallet.dexw"), "x").unwrap();
    let raw = node.rpc("getrawtransaction", json!([first])).as_str().unwrap().to_string();
    let funding = Tx::deserialize(&hex::decode(raw).unwrap(), p).unwrap();
    let script = |a: &str| Address::parse(a, p).unwrap().script_pubkey();
    let vout = funding.outputs.iter().position(|o| o.script_pubkey == script(&address(0))).unwrap() as u32;
    let coin = WalletUtxo { outpoint: dex_chain::OutPoint { txid: funding.txid(p), vout }, value: Amount(COIN), script_pubkey: script(&address(0)) };
    let payee = node.rpc("getnewaddress", json!(["", "legacy"])).as_str().unwrap().to_string();
    let old = build_payment(p, &[coin], &[(script(&payee), Amount(COIN / 2))], &script(&w.change_address(CoinId::Ltc, net, 0).unwrap()), Amount(100_000), &w.key_ring(CoinId::Ltc, net, 5, 5).unwrap(), 0, SpendOptions::default()).unwrap();
    let old_id = old.txid(p).to_string();
    let outbox = dir.join("outbox-LTC-regtest.json");
    std::fs::write(&outbox, json!([{ "tx_raw": hex::encode(old.serialize(p)), "sent_at": 1, "tried_at": 1, "peers": 0 }]).to_string()).unwrap();

    use_test_net(TestNet { coins: HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], node.p2p_port).into()])]), dexds: Vec::new() });
    chains::init(dir.to_str().unwrap(), "regtest").unwrap();
    let open = || ok("wallet.use", json!({ "words": WORDS, "backup_confirmed": true, "given_out": { "LTC": 4 }, "since": { "LTC": now } }));
    open();
    assert!(balance().1, "still being read, not empty");
    assert!(ask("wallet.send", json!({ "coin": "LTC", "address": payee, "amount": "1" }))["error"]["code"] == 1207, "no payment from a wallet not yet read");

    // only the coin the old payment does not spend; the one from before the date was never looked for
    until("the coins", || balance() == (2 * COIN, false));
    // the old payment is sent by itself, and the file is not read again
    until("the old payment to be sent", || node.rpc("getrawmempool", json!([])).as_array().unwrap().iter().any(|t| t == &json!(old_id)));
    assert!(!outbox.exists() && outbox.with_extension("moved").exists());
    // an address given out before is not given again
    assert_eq!(ok("wallet.new_address", json!({ "coin": "LTC" }))["address"], address(4));

    // a payment: its fee first, then sent, with its coins held back at once
    let dry = ok("wallet.send", json!({ "coin": "LTC", "address": payee, "amount": "1.5", "dry_run": true }));
    assert_eq!(balance().0, 2 * COIN, "a look at the fee changes nothing");
    let sent = ok("wallet.send", json!({ "coin": "LTC", "address": payee, "amount": "1.5" }));
    assert_eq!(sent["fee"], dry["fee"]);
    assert_eq!(balance().0, 0);
    let again = ask("wallet.send", json!({ "coin": "LTC", "address": payee, "amount": "0.1" }));
    assert!(again["error"]["message"].as_str().unwrap().contains("not enough funds"), "{again}");

    // the app is closed and opened again before a block comes: everything is still held back
    chains::stop();
    open();
    until("the wallet after a restart", || !balance().1);
    assert_eq!(balance().0, 0);

    mine(1);
    until("both payments in a block", || {
        let state = ok("app.state", json!({}));
        let rows = state["transactions"].as_array().unwrap().clone();
        [&json!(old_id), &sent["txid"]].iter().all(|id| rows.iter().any(|t| &&t["txid"] == id && t["confirmations"] == 1 && t["time"].as_u64() > Some(0)))
    });
    // each is listed once, and nothing is said to be still on its way
    let state = ok("app.state", json!({}));
    let ids: Vec<&Value> = state["transactions"].as_array().unwrap().iter().map(|t| &t["txid"]).collect();
    assert_eq!(ids.len(), ids.iter().map(|i| i.to_string()).collect::<std::collections::HashSet<_>>().len(), "{state}");
    assert_eq!(state["balances"][0]["unconfirmed_units"], 0);
    // the change of both is back, and nothing else is missing
    let fees = 2 * COIN - 3 * COIN / 2 - sent["change_units"].as_u64().unwrap();
    assert_eq!(fees, sent["fee_units"].as_u64().unwrap());
    let old_change = old.outputs.iter().find(|o| o.value.0 != COIN / 2).unwrap().value.0;
    ok("wallet.rescan", json!({ "coin": "LTC", "from": "2015-01-01" }));
    // asked to look further back, it finds the coin from before the date too
    until("the older coin", || {
        let (have, reading) = balance();
        !reading && have == old_change + sent["change_units"].as_u64().unwrap() + 7 * COIN
    });

    // locked, and then closed and opened again without the words: everything is still shown, and goes on being right
    let total = balance().0;
    let shown = || {
        let s = ok("app.state", json!({}));
        assert_eq!(s["unlocked"], false);
        let row = s["balances"].as_array().unwrap().iter().find(|b| b["coin"] == "LTC").cloned();
        (row.filter(|b| b["scanning"] == false).and_then(|b| b["confirmed_units"].as_u64()), s["transactions"].as_array().unwrap().len())
    };
    std::thread::sleep(Duration::from_secs(12)); // saved every 10 s
    ok("wallet.lock", json!({}));
    let rows = shown().1;
    assert_eq!(shown().0, Some(total));
    pay(address(4), 3);
    mine(1);
    until("a payment that came while locked", || shown() == (Some(total + 3 * COIN), rows + 1));
    std::thread::sleep(Duration::from_secs(12));
    chains::stop();
    pay(address(3), 4);
    mine(1);
    until("the wallet of a locked app just opened", || shown() == (Some(total + 7 * COIN), rows + 2));
    // looking is all it allows
    for (method, p) in [("wallet.send", json!({ "coin": "LTC", "address": payee, "amount": "1" })), ("wallet.new_address", json!({ "coin": "LTC" }))] {
        assert_eq!(ask(method, p)["error"]["code"], dex_types::ErrorCode::WalletLocked as i32, "{method}");
    }

    // a changed file is not believed, and what is spent from never comes from it
    chains::stop();
    let file = app.path().join("no_backup/view-LTC-regtest.bin");
    let mut bytes = std::fs::read(&file).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(shown(), (None, 0));
    open();
    until("the sealed copy", || balance() == (total + 7 * COIN, false));
    chains::stop();
}

#[test]
fn an_old_payment_that_cannot_be_read_keeps_the_wallet_shut() {
    let dir = tempfile::tempdir().unwrap();
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    assert!(dex_mobile::outbox::load(dir.path(), p).unwrap().is_empty());
    let file = dir.path().join("outbox-LTC-regtest.json");
    for bad in ["", "[{\"tx_raw\":\"00\"}]", "[{\"tx_raw\":\"zz\"}]", "{}"] {
        std::fs::write(&file, bad).unwrap();
        assert!(dex_mobile::outbox::load(dir.path(), p).is_err(), "{bad}");
        assert!(file.exists());
    }
}
