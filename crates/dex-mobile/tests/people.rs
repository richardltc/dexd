//! Moving the phone's dexd ID to another install: the engine takes it over without the app being closed.

use dex_mobile::chains;
use dex_mobile::peers::{TestNet, use_test_net};
use dex_types::CoinId;
use serde_json::{Value, json};
use std::collections::HashMap;

fn ask(method: &str, params: Value) -> Value {
    serde_json::from_str(&chains::swaps(&json!({ "method": method, "params": params }).to_string())).unwrap()
}

#[test]
fn an_id_is_taken_over_at_once_and_names_stay() {
    let dir = tempfile::tempdir().unwrap();
    use_test_net(TestNet { coins: HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()])]), dexds: Vec::new() });
    chains::init(dir.path().to_str().unwrap(), "regtest").unwrap();
    let code = || ask("people.list", json!({}))["result"]["code"].as_str().unwrap().to_string();
    let first = code();
    let other = dex_net::load_or_create_key(&dir.path().join("other")).unwrap().public().to_peer_id();
    let kay = dex_net::code_of(&other);
    assert_eq!(ask("people.save", json!({ "code": kay, "name": "Kay" }))["result"]["name"], "Kay");
    let backup = ask("people.id_backup", json!({ "password": "correct horse" }))["result"]["backup"].clone();
    // as if the app had been installed again: another ID, made at the first start
    chains::stop();
    std::fs::rename(dir.path().join("p2p.key"), dir.path().join("gone")).unwrap();
    let second = code();
    assert_ne!(first, second);
    let wrong = ask("people.id_restore", json!({ "backup": backup, "password": "wrong horse!" }));
    assert_eq!(wrong["error"]["code"], 1004, "{wrong}");
    assert_eq!(code(), second, "nothing changed");
    assert_eq!(ask("people.id_restore", json!({ "backup": backup, "password": "correct horse" }))["result"], first.as_str());
    assert_eq!(code(), first);
    assert_eq!(ask("people.list", json!({}))["result"]["people"][0]["name"], "Kay");
    chains::stop();
}
