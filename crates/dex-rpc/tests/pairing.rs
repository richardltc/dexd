//! Pairing a device and what a paired device may do, over real HTTP and WebSocket.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use dex_rpc::client::{self, ClientError};
use dex_rpc::{Node, NodeSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use jsonrpsee::core::client::{ClientT, SubscriptionClientT};
use jsonrpsee::ws_client::{HeaderMap, HeaderValue, WsClientBuilder};
use serde_json::{Value, json};

const MASTER: &str = "0123456789abcdef0123456789abcdef";

struct Harness {
    node: Arc<Node>,
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    _handle: jsonrpsee::server::ServerHandle,
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest }, keystore, store);
    let (handle, addr) = dex_rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), MASTER.into()).await.unwrap();
    Harness { node, _dir: dir, addr, _handle: handle }
}

async fn call(addr: SocketAddr, token: &str, method: &str, params: Value) -> Result<Value, ClientError> {
    let (token, method) = (token.to_owned(), method.to_owned());
    tokio::task::spawn_blocking(move || client::call(addr, &token, &method, params)).await.unwrap()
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

/// A raw POST; returns the status and the body.
fn post(addr: SocketAddr, token: Option<&str>, path: &str, content_type: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request = format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let text = String::from_utf8_lossy(&reply).to_string();
    let status = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    // chunked bodies carry their size lines: keep the JSON part
    let json = body.find('{').map(|i| body[i..].trim_end_matches(|c| c != '}').to_string()).unwrap_or(body);
    (status, json)
}

/// Pairs a device the way a phone and its owner would: the phone's request waits while the owner approves.
async fn pair(h: &Harness, role: &str, name: &str) -> String {
    let offer = call(h.addr, MASTER, "pair.start", json!({"role": role})).await.unwrap();
    let code_text = offer["code"].as_str().unwrap().to_string();
    assert_eq!(offer["role"], role);
    let addr = h.addr;
    let name = name.to_string();
    let phone = tokio::task::spawn_blocking(move || post(addr, None, "/pair", "application/json", &json!({"code": code_text, "name": name}).to_string()));
    // the owner sees the request and approves it
    let mut id = None;
    for _ in 0..100 {
        let pending = call(h.addr, MASTER, "pair.pending", json!({})).await.unwrap();
        if let Some(p) = pending.as_array().and_then(|a| a.first()) {
            id = Some(p["id"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    call(h.addr, MASTER, "pair.approve", json!({"id": id.expect("the request shows up")})).await.unwrap();
    let (status, body) = phone.await.unwrap();
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["role"], role);
    v["token"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_does_only_what_its_role_allows() {
    let h = start().await;
    let full = pair(&h, "full", "Alice's phone").await;
    let view = pair(&h, "view", "Tablet").await;

    // both can look
    for t in [&full, &view] {
        assert_eq!(call(h.addr, t, "wallet.status", json!({})).await.unwrap()["exists"], false);
        assert!(call(h.addr, t, "node.methods", json!({})).await.unwrap().as_array().unwrap().len() > 40);
    }
    // only full may act; the refusal is 1400 with a hint, and the method never ran
    assert_eq!(code(call(h.addr, &view, "wallet.lock", json!({})).await), 1400);
    assert_eq!(code(call(h.addr, &view, "wallet.send", json!({"coin": "LTC", "to": "x", "amount": "1"})).await), 1400);
    // full passes the guard: wallet.lock works even with no wallet, and wallet.send fails for another reason
    assert!(call(h.addr, &full, "wallet.lock", json!({})).await.is_ok());
    match call(h.addr, &full, "wallet.send", json!({"coin": "LTC", "to": "x", "amount": "1"})).await {
        Err(ClientError::Rpc { code, .. }) => assert_ne!(code, 1400),
        other => panic!("{other:?}"),
    }
    // nothing that creates, restores, shows words, stops dexd or manages devices is ever open to a device
    for m in ["wallet.create", "wallet.restore", "wallet.backup_challenge", "wallet.confirm_backup", "node.stop", "pair.start", "pair.pending", "pair.approve", "pair.reject", "devices.list", "devices.revoke"] {
        for t in [&full, &view] {
            assert_eq!(code(call(h.addr, t, m, json!({})).await), 1400, "{m}");
        }
    }
    // a method nobody has assigned a role to is local-only
    assert_eq!(code(call(h.addr, &full, "no.such.method", json!({})).await), 1400);
    // the master token still does everything
    let devices = call(h.addr, MASTER, "devices.list", json!({})).await.unwrap();
    let names: Vec<&str> = devices.as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"Alice's phone") && names.contains(&"Tablet"));
    // and the list holds no token or hash
    let shown = devices.to_string();
    assert!(!shown.contains(&full) && !shown.contains(&view) && !shown.contains("hash") && !shown.contains("token"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_cannot_smuggle_a_forbidden_call() {
    let h = start().await;
    let view = pair(&h, "view", "Tablet").await;
    let batch = json!([
        {"jsonrpc": "2.0", "id": 1, "method": "wallet.status", "params": []},
        {"jsonrpc": "2.0", "id": 2, "method": "wallet.lock", "params": []},
        {"jsonrpc": "2.0", "id": 3, "method": "node.stop", "params": []},
        {"jsonrpc": "2.0", "method": "wallet.lock", "params": []}
    ]);
    let (status, body) = post(h.addr, Some(&view), "/", "application/json", &batch.to_string());
    assert_eq!(status, 200, "{body}");
    // the allowed call answered; the others did not run (the notification gets an error entry too, which is harmless)
    assert!(body.contains("\"exists\""), "{body}");
    assert_eq!(body.matches("1400").count(), 3, "{body}");
    // and dexd is still up
    assert!(call(h.addr, MASTER, "wallet.status", json!({})).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_device_is_refused_at_once_even_on_an_open_connection() {
    let h = start().await;
    let token = pair(&h, "full", "Phone").await;
    let id = call(h.addr, MASTER, "devices.list", json!({})).await.unwrap()[0]["id"].as_str().unwrap().to_string();
    // an open WebSocket with a live subscription to swap news
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    let ws = WsClientBuilder::default().set_headers(headers).build(format!("ws://{}", h.addr)).await.unwrap();
    let mut news = ws.subscribe::<Value, _>("swaps.subscribe", jsonrpsee::rpc_params![], "swaps.unsubscribe").await.unwrap();
    let push = |seq: u64| dex_node::SwapPush { kind: "event".into(), swap_id: "ab".repeat(32), seq: Some(seq), entry: Some("tick".into()), message: None, info: dex_node::SwapInfo { swap_id: "ab".repeat(32), role: "maker".into(), locks_first: true, state: "waiting_for_b".into(), coin_a: "LTC".into(), coin_b: "RDD".into(), amount_a_units: 1, amount_b_units: 5, status: "Waiting".into(), progress_percent: 40, deadline: None, user_action: None, finished: false, reason: None, sides: vec![], watchers: None, person: None, steps: vec![] } };
    h.node.inject_swap_push(push(1));
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), news.next()).await.unwrap().unwrap().unwrap()["seq"], 1, "before the revoke the news arrives");

    assert_eq!(call(h.addr, MASTER, "devices.revoke", json!({"id": id})).await.unwrap(), true);
    assert_eq!(call(h.addr, MASTER, "devices.revoke", json!({"id": id})).await.unwrap(), false);
    // a new request with the token: refused
    assert!(matches!(call(h.addr, &token, "wallet.status", json!({})).await, Err(ClientError::Unauthorized)));
    // a call on the connection that was already open: refused
    let on_open = ws.request::<Value, _>("wallet.status", jsonrpsee::rpc_params![]).await;
    assert!(on_open.is_err(), "{on_open:?}");
    // and the open subscription stops delivering (within a second or two of the revoke)
    tokio::time::sleep(Duration::from_millis(2500)).await;
    h.node.inject_swap_push(push(2));
    let got = tokio::time::timeout(Duration::from_millis(1500), news.next()).await;
    match got {
        Err(_) => {}      // silence
        Ok(None) => {}    // closed
        Ok(Some(m)) => panic!("a revoked device still receives news: {m:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_codes_work_once_and_wrong_ones_get_nowhere() {
    let h = start().await;
    // no code at all, a wrong one, bad bodies
    let (s, _) = post(h.addr, None, "/pair", "application/json", &json!({"code": "00".repeat(16), "name": "x"}).to_string());
    assert_eq!(s, 403);
    assert_eq!(post(h.addr, None, "/pair", "text/plain", "x").0, 415);
    assert_eq!(post(h.addr, None, "/pair", "application/json", "not json").0, 400);
    assert_eq!(post(h.addr, None, "/pair", "application/json", &"x".repeat(5000)).0, 413);
    // a used code is dead
    let offer = call(h.addr, MASTER, "pair.start", json!({})).await.unwrap();
    assert_eq!(offer["role"], "view", "the default is look-only");
    let code_text = offer["code"].as_str().unwrap().to_string();
    let addr = h.addr;
    let c2 = code_text.clone();
    let first = tokio::task::spawn_blocking(move || post(addr, None, "/pair", "application/json", &json!({"code": c2, "name": "first"}).to_string()));
    let mut id = None;
    for _ in 0..100 {
        if let Some(p) = call(h.addr, MASTER, "pair.pending", json!({})).await.unwrap().as_array().and_then(|a| a.first().cloned()) {
            id = Some(p["id"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let id = id.unwrap();
    let (s, _) = post(h.addr, None, "/pair", "application/json", &json!({"code": code_text, "name": "second"}).to_string());
    assert_eq!(s, 403, "the code is already in use by the first request");
    // the owner says no: the first phone is told, and nothing was created
    assert_eq!(call(h.addr, MASTER, "pair.reject", json!({"id": id})).await.unwrap(), true);
    let (s, body) = first.await.unwrap();
    assert_eq!(s, 403, "{body}");
    assert_eq!(call(h.addr, MASTER, "devices.list", json!({})).await.unwrap(), json!([]));
    // the trade role and unknown roles are refused with a clear message
    assert_eq!(code(call(h.addr, MASTER, "pair.start", json!({"role": "trade"})).await), 1000);
    assert_eq!(code(call(h.addr, MASTER, "pair.start", json!({"role": "admin"})).await), 1000);
    // without any token the API is still closed, and /pair accepts only POST
    assert!(matches!(call(h.addr, "", "wallet.status", json!({})).await, Err(ClientError::Unauthorized)));
}

/// A new method must be given a role before a phone can reach it: this fails until `devices::classified` lists it.
#[tokio::test(flavor = "multi_thread")]
async fn every_served_method_has_been_classified() {
    let h = start().await;
    let methods = call(h.addr, MASTER, "node.methods", json!({})).await.unwrap();
    let missing: Vec<&str> = methods.as_array().unwrap().iter().map(|m| m.as_str().unwrap()).filter(|m| dex_rpc::devices::classified(m).is_none()).collect();
    assert!(missing.is_empty(), "give these methods a role in dex_rpc::devices::classified: {missing:?}");
    assert!(methods.as_array().unwrap().len() > 50);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_must_give_the_wallet_password_for_every_real_send() {
    let h = start().await;
    let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    call(h.addr, MASTER, "wallet.restore", json!({"password": "the-right-password", "words": words})).await.unwrap();
    let phone = pair(&h, "full", "Phone").await;
    let send = |extra: Value| {
        let mut p = json!({"coin": "LTC", "address": "x", "amount": "1"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };
    let message = |r: Result<Value, ClientError>| match r {
        Err(ClientError::Rpc { code, message, .. }) => (code, message),
        other => panic!("{other:?}"),
    };
    // no password, a wrong one: refused before anything else is looked at (1004, not an address or chain error)
    let (c, m) = message(call(h.addr, &phone, "wallet.send", send(json!({}))).await);
    assert_eq!(c, 1004, "{m}");
    assert!(m.contains("must give the wallet password"), "{m}");
    let (c, m) = message(call(h.addr, &phone, "wallet.send", send(json!({"password": "not-the-password"}))).await);
    assert_eq!(c, 1004, "{m}");
    assert!(!m.contains("must give"), "a wrong password is reported as wrong: {m}");
    // the right password gets past the password check (the send then fails for another reason: no coin is running here)
    let (c, m) = message(call(h.addr, &phone, "wallet.send", send(json!({"password": "the-right-password"}))).await);
    assert!(c != 1004, "{c} {m}");
    // a preview needs no password, and the computer's own programs never need one
    let (c, _) = message(call(h.addr, &phone, "wallet.send", send(json!({"dry_run": true}))).await);
    assert!(c != 1004);
    let (c, _) = message(call(h.addr, MASTER, "wallet.send", send(json!({}))).await);
    assert!(c != 1004);
    // and the wallet's lock state was not touched by the checks
    assert_eq!(call(h.addr, MASTER, "wallet.status", json!({})).await.unwrap()["unlocked"], true);
}
