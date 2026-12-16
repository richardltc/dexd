//! End-to-end tests of the wallet RPC methods over real HTTP.

use std::net::SocketAddr;
use std::sync::Arc;

use dex_rpc::client::{self, ClientError};
use dex_rpc::{Node, NodeSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use serde_json::{Value, json};

const TOKEN: &str = "test-token";
const ABANDON: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

struct Harness {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    _handle: jsonrpsee::server::ServerHandle,
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let settings = NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest };
    let node = Node::new(settings, keystore, store);
    let (handle, addr) = dex_rpc::serve(node, "127.0.0.1:0".parse().unwrap(), TOKEN.into()).await.unwrap();
    Harness { _dir: dir, addr, _handle: handle }
}

async fn call_with(addr: SocketAddr, token: &str, method: &str, params: Value) -> Result<Value, ClientError> {
    let (token, method) = (token.to_owned(), method.to_owned());
    tokio::task::spawn_blocking(move || client::call(addr, &token, &method, params)).await.unwrap()
}

async fn call(h: &Harness, method: &str, params: Value) -> Result<Value, ClientError> {
    call_with(h.addr, TOKEN, method, params).await
}

fn code(r: Result<Value, ClientError>) -> i64 {
    match r {
        Err(ClientError::Rpc { code, hint, .. }) => {
            assert!(hint.is_some(), "every error carries a hint");
            code
        }
        other => panic!("expected an RPC error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_is_rejected() {
    let h = start().await;
    assert!(matches!(call_with(h.addr, "nope", "wallet.status", json!({})).await, Err(ClientError::Unauthorized)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_backup_check_asks_for_the_words_smallest_number_first() {
    let h = start().await;
    call(&h, "wallet.create", json!({"password": "correct horse"})).await.unwrap();
    // many challenges, so a chance ordering cannot pass by luck
    for _ in 0..40 {
        let ch = call(&h, "wallet.backup_challenge", json!({})).await.unwrap();
        let positions: Vec<u64> = serde_json::from_value(ch["positions"].clone()).unwrap();
        assert_eq!(positions.len(), 3);
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "positions must be distinct and ascending: {positions:?}");
        let text = ch["instructions"].as_str().unwrap();
        let first = text.find(&format!("#{}", positions[0])).unwrap();
        let last = text.find(&format!("#{}", positions[2])).unwrap();
        assert!(first < last, "the instructions list them in the same order: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn create_confirm_lock_unlock() {
    let h = start().await;
    let s = call(&h, "wallet.status", json!({})).await.unwrap();
    assert_eq!(s["exists"], false);

    let created = call(&h, "wallet.create", json!({"password": "correct horse"})).await.unwrap();
    let words: Vec<String> = serde_json::from_value(created["words"].clone()).unwrap();
    assert_eq!(words.len(), 24);
    assert_eq!(code(call(&h, "wallet.create", json!({"password": "correct horse"})).await), 1001);

    // A wrong answer fails and closes the challenge.
    let ch = call(&h, "wallet.backup_challenge", json!({})).await.unwrap();
    let positions: Vec<usize> = serde_json::from_value(ch["positions"].clone()).unwrap();
    assert_eq!(code(call(&h, "wallet.confirm_backup", json!({"words": ["x", "y", "z"]})).await), 1007);
    let answers: Vec<&String> = positions.iter().map(|p| &words[p - 1]).collect();
    assert_eq!(code(call(&h, "wallet.confirm_backup", json!({"words": answers})).await), 1008);

    // The right answer, with sloppy case and spaces, succeeds.
    let ch = call(&h, "wallet.backup_challenge", json!({})).await.unwrap();
    let positions: Vec<usize> = serde_json::from_value(ch["positions"].clone()).unwrap();
    let answers: Vec<String> = positions.iter().map(|p| format!(" {} ", words[p - 1].to_uppercase())).collect();
    let s = call(&h, "wallet.confirm_backup", json!({"words": answers})).await.unwrap();
    assert_eq!(s["backup_confirmed"], true);
    assert_eq!(s["next_step"], "The wallet is ready.");

    let s = call(&h, "wallet.lock", json!({})).await.unwrap();
    assert_eq!(s["unlocked"], false);
    assert_eq!(code(call(&h, "wallet.backup_challenge", json!({})).await), 1003);
    assert_eq!(code(call(&h, "wallet.unlock", json!({"password": "wrong horse"})).await), 1004);
    let s = call(&h, "wallet.unlock", json!({"password": "correct horse"})).await.unwrap();
    assert_eq!(s["unlocked"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_and_auto_lock() {
    let h = start().await;
    assert_eq!(code(call(&h, "wallet.restore", json!({"password": "correct horse", "words": "abandon about"})).await), 1005);
    let s = call(&h, "wallet.restore", json!({"password": "correct horse", "words": ABANDON})).await.unwrap();
    assert_eq!(s["unlocked"], true);
    assert_eq!(s["backup_confirmed"], true);

    let s = call(&h, "wallet.unlock", json!({"password": "correct horse", "timeout_secs": 1})).await.unwrap();
    assert!(s["unlocked_until"].is_u64());
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let s = call(&h, "wallet.status", json!({})).await.unwrap();
    assert_eq!(s["unlocked"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn positional_params_and_method_list() {
    let h = start().await;
    call(&h, "wallet.create", json!(["correct horse", 12])).await.unwrap();
    let methods = call(&h, "node.methods", json!([])).await.unwrap();
    assert!(methods.as_array().unwrap().iter().any(|m| m == "wallet.create"));
}
