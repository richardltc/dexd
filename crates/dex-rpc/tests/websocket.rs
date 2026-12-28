//! Subscriptions over WebSocket, and the two ways to present the token.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use dex_node::{BookPush, BookView, Node, NodeSettings, SwapInfo, SwapPush};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use jsonrpsee::core::client::{ClientT, SubscriptionClientT};
use jsonrpsee::core::params::ObjectParams;
use jsonrpsee::ws_client::{HeaderMap, HeaderValue, WsClientBuilder};
use serde_json::Value;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

async fn start() -> (tempfile::TempDir, Arc<Node>, SocketAddr, jsonrpsee::server::ServerHandle) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest }, keystore, store);
    let (handle, addr) = dex_rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), TOKEN.into()).await.unwrap();
    (dir, node, addr, handle)
}

fn info() -> SwapInfo {
    SwapInfo {
        swap_id: "ab".repeat(32),
        role: "maker".into(), locks_first: true,
        state: "waiting_for_b".into(),
        coin_a: "LTC".into(),
        coin_b: "RDD".into(),
        amount_a_units: 1,
        amount_b_units: 5,
        status: "Waiting".into(),
        progress_percent: 40,
        deadline: None,
        user_action: None,
        finished: false,
        reason: None,
        sides: vec![], watchers: None, person: None,
        steps: vec![],
    }
}

fn push(id: &str, seq: u64) -> SwapPush {
    SwapPush { kind: "event".into(), swap_id: id.into(), seq: Some(seq), entry: Some("tick -> waiting_for_b".into()), message: None, info: info() }
}

async fn client(addr: SocketAddr, token: &str) -> Result<jsonrpsee::ws_client::WsClient, jsonrpsee::core::ClientError> {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    WsClientBuilder::default().set_headers(headers).build(format!("ws://{addr}")).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_receives_pushed_swap_news_and_can_filter_by_swap() {
    let (_dir, node, addr, _h) = start().await;
    let c = client(addr, TOKEN).await.unwrap();
    let mine = "ab".repeat(32);
    let other = "cd".repeat(32);
    let mut all = c.subscribe::<Value, _>("swaps.subscribe", jsonrpsee::rpc_params![], "swaps.unsubscribe").await.unwrap();
    let mut params = ObjectParams::new();
    params.insert("swap_id", mine.clone()).unwrap();
    let mut only_mine = c.subscribe::<Value, _>("swaps.subscribe", params, "swaps.unsubscribe").await.unwrap();
    node.inject_swap_push(push(&other, 1));
    node.inject_swap_push(push(&mine, 2));
    assert_eq!(next(&mut all).await["swap_id"], other);
    assert_eq!(next(&mut all).await["seq"], 2);
    // the filtered one never saw the other swap's news
    let first = next(&mut only_mine).await;
    assert_eq!((first["swap_id"].as_str().unwrap(), first["seq"].as_u64().unwrap()), (mine.as_str(), 2));
    assert_eq!(first["info"]["state"], "waiting_for_b");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_swap_id_is_refused_and_ordinary_calls_work_over_the_socket() {
    let (_dir, _node, addr, _h) = start().await;
    let c = client(addr, TOKEN).await.unwrap();
    let mut params = ObjectParams::new();
    params.insert("swap_id", "nope").unwrap();
    assert!(c.subscribe::<Value, _>("swaps.subscribe", params, "swaps.unsubscribe").await.is_err());
    let status: Value = c.request("wallet.status", jsonrpsee::rpc_params![]).await.unwrap();
    assert_eq!(status["exists"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_needs_the_token() {
    let (_dir, _node, addr, _h) = start().await;
    assert!(client(addr, "wrong").await.is_err());
    assert!(WsClientBuilder::default().build(format!("ws://{addr}")).await.is_err());
}

async fn next(s: &mut jsonrpsee::core::client::Subscription<Value>) -> Value {
    tokio::time::timeout(Duration::from_secs(5), s.next()).await.expect("a notification").unwrap().unwrap()
}

fn handshake(addr: SocketAddr, extra: &[(&str, String)]) -> String {
    let mut req = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = [0u8; 2048];
    let n = s.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_page_of_dexds_own_origin_can_present_the_token_as_a_protocol() {
    let (_dir, _node, addr, _h) = start().await;
    let proto = format!("dex.token.{TOKEN}");
    let ok = tokio::task::spawn_blocking(move || handshake(addr, &[("Origin", format!("http://{addr}")), ("Sec-WebSocket-Protocol", format!("dex.token.{TOKEN}"))])).await.unwrap();
    assert!(ok.starts_with("HTTP/1.1 101"), "{ok}");
    assert!(ok.to_ascii_lowercase().contains(&format!("sec-websocket-protocol: {proto}")), "the protocol is echoed so browsers accept it: {ok}");
    // another website cannot use it, nor can a missing or wrong origin
    let other = tokio::task::spawn_blocking(move || handshake(addr, &[("Origin", "http://evil.example".into()), ("Sec-WebSocket-Protocol", format!("dex.token.{TOKEN}"))])).await.unwrap();
    assert!(other.starts_with("HTTP/1.1 401"), "{other}");
    let none = tokio::task::spawn_blocking(move || handshake(addr, &[("Sec-WebSocket-Protocol", format!("dex.token.{TOKEN}"))])).await.unwrap();
    assert!(none.starts_with("HTTP/1.1 401"), "{none}");
    let wrong = tokio::task::spawn_blocking(move || handshake(addr, &[("Origin", format!("http://{addr}")), ("Sec-WebSocket-Protocol", "dex.token.deadbeef".into())])).await.unwrap();
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
}

#[tokio::test(flavor = "multi_thread")]
async fn book_subscribers_get_their_pair_and_always_their_own_orders() {
    let (_dir, node, addr, _h) = start().await;
    let c = client(addr, TOKEN).await.unwrap();
    let mut params = ObjectParams::new();
    params.insert("pair", "LTC-RDD").unwrap();
    let mut sub = c.subscribe::<Value, _>("book.subscribe", params, "book.unsubscribe").await.unwrap();
    let view = |pair: &str| BookView { pair: pair.into(), asks: vec![], bids: vec![], suggested_price: None, suggested_basis: None, suggested_source: None, least_base_units: 0, least_quote_units: 0, ask_count: 0, bid_count: 0, yours_ask_count: 0, yours_bid_count: 0, offered_base_units: 0, offered_quote_units: 0, yours_base_units: 0, yours_quote_units: 0, offerable_base_units: None, offerable_quote_units: None, claim_fee_base_units: 0, claim_fee_quote_units: 0, hidden_count: 0 };
    node.inject_book_push(BookPush { kind: "book".into(), pair: Some("DIVI-LTC".into()), book: Some(view("DIVI-LTC")), own: None });
    node.inject_book_push(BookPush { kind: "own".into(), pair: None, book: None, own: Some(vec![]) });
    node.inject_book_push(BookPush { kind: "book".into(), pair: Some("LTC-RDD".into()), book: Some(view("LTC-RDD")), own: None });
    // the other pair's book is skipped; own orders and the wanted pair arrive, in order
    assert_eq!(next(&mut sub).await["kind"], "own");
    let n = next(&mut sub).await;
    assert_eq!((n["kind"].as_str().unwrap(), n["book"]["pair"].as_str().unwrap()), ("book", "LTC-RDD"));
}

#[tokio::test(flavor = "multi_thread")]
async fn event_subscribers_hear_hello_then_only_what_changed() {
    async fn next(ms: u64, events: &mut jsonrpsee::core::client::Subscription<Value>) -> Result<Option<Result<Value, serde_json::Error>>, tokio::time::error::Elapsed> {
        tokio::time::timeout(Duration::from_millis(ms), events.next()).await
    }
    let (_dir, node, addr, _h) = start().await;
    let c = client(addr, TOKEN).await.unwrap();
    let mut events = c.subscribe::<Value, _>("events.subscribe", jsonrpsee::rpc_params![], "events.unsubscribe").await.unwrap();
    // first: everything, once (this is also what a reconnect gets)
    let hello = next(3000, &mut events).await.expect("hello in time").unwrap().unwrap();
    assert_eq!(hello["kind"], "hello");
    assert_eq!(hello["topics"], serde_json::json!(["wallet", "coins", "network", "history", "swaps", "trades"]));
    // nothing happens, nothing is sent
    assert!(next(1500, &mut events).await.is_err(), "no notice while nothing changes");
    // a wallet appears: the wallet topic changes, and only what the wallet touches
    node.wallet_restore("a-test-password".into(), "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".into()).await.unwrap();
    let changed = next(3000, &mut events).await.expect("a notice after the change").unwrap().unwrap();
    assert_eq!(changed["kind"], "changed");
    let topics = changed["topics"].as_array().unwrap();
    assert!(topics.iter().any(|t| t == "wallet"), "{changed}");
    assert!(!topics.iter().any(|t| t == "coins" || t == "network"), "{changed}");
    // a second subscriber gets its own hello, not the first one's news
    let c2 = client(addr, TOKEN).await.unwrap();
    let mut other = c2.subscribe::<Value, _>("events.subscribe", jsonrpsee::rpc_params![], "events.unsubscribe").await.unwrap();
    assert_eq!(next(3000, &mut other).await.unwrap().unwrap().unwrap()["kind"], "hello");
    // and it needs the token like everything else
    assert!(client(addr, "wrong-token-wrong-token-wrong-tok").await.is_err());
}
