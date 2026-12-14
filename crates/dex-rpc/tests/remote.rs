//! The HTTPS listener for paired devices: encryption, no master token, the page only under the right names, pairing
//! through it, and the WebSocket upgrade a browser uses.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dex_rpc::devices::Devices;
use dex_rpc::{Node, NodeSettings, tls};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use rustls::pki_types::{CertificateDer, ServerName};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MASTER: &str = "0123456789abcdef0123456789abcdef";

struct World {
    _dir: tempfile::TempDir,
    local: SocketAddr,
    remote: SocketAddr,
    cert: Vec<u8>,
    _h1: jsonrpsee::server::ServerHandle,
    _h2: jsonrpsee::server::ServerHandle,
}

async fn start() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest }, keystore, store.clone());
    let devices = Devices::open(store);
    let (h1, local) = dex_rpc::serve_with(node.clone(), "127.0.0.1:0".parse().unwrap(), Some(MASTER.into()), devices.clone()).await.unwrap();
    let identity = tls::load_or_create(dir.path(), vec!["127.0.0.1".into(), "localhost".into()]).unwrap();
    let cert = std::fs::read(dir.path().join("remote-cert.der")).unwrap();
    let (h2, remote) = dex_rpc::remote::serve_remote(node, devices, "127.0.0.1:0".parse().unwrap(), &identity, "https://127.0.0.1:0".into()).await.unwrap();
    World { _dir: dir, local, remote, cert, _h1: h1, _h2: h2 }
}

fn connector(cert: &[u8]) -> tokio_rustls::TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(cert.to_vec())).expect("the certificate is a usable trust anchor");
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(config))
}

/// One request over TLS; returns the whole reply (status line, headers and body as text).
async fn https(w: &World, request: String) -> String {
    let tcp = tokio::net::TcpStream::connect(w.remote).await.unwrap();
    let mut tls = connector(&w.cert).connect(ServerName::try_from("127.0.0.1").unwrap(), tcp).await.expect("the certificate checks out for 127.0.0.1");
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), tls.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).to_string()
}

fn req(w: &World, method: &str, path: &str, host: &str, headers: &str, body: &str) -> String {
    let _ = w;
    format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn status(reply: &str) -> u16 {
    reply.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}

async fn local_call(w: &World, method: &str, params: Value) -> Value {
    let (addr, m) = (w.local, method.to_owned());
    tokio::task::spawn_blocking(move || dex_rpc::client::call(addr, MASTER, &m, params)).await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_pair_and_work_over_https_and_the_master_token_does_not() {
    let w = start().await;
    let host = format!("127.0.0.1:{}", w.remote.port());
    let call = |token: &str, method: &str| req(&w, "POST", "/", &host, &format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n"), &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": []}).to_string());

    // the master token is not accepted here, whatever it can do locally
    assert_eq!(status(&https(&w, call(MASTER, "wallet.status")).await), 401);
    assert_eq!(status(&https(&w, call("", "wallet.status")).await), 401);
    // the page, under a name the certificate covers; and not under another
    let page = https(&w, req(&w, "GET", "/ui/", &host, "", "")).await;
    assert_eq!(status(&page), 200, "{page}");
    assert!(page.contains("connect-src 'self' wss://127.0.0.1:"), "the page may open only a secure WebSocket: {page}");
    assert_eq!(status(&https(&w, req(&w, "GET", "/ui/", "evil.example", "", "")).await), 403);
    assert_eq!(status(&https(&w, req(&w, "GET", "/ui/app.js", "192.168.9.9:7652", "", "")).await), 403);

    // pair through the HTTPS listener (the owner approves on the local one)
    let offer = local_call(&w, "pair.start", json!({"role": "full"})).await;
    assert!(offer["url"].is_string() && offer["fingerprint"].as_str().unwrap().len() == 95, "{offer}");
    assert!(offer["url"].as_str().unwrap().ends_with(&format!("/ui/#pair={}", offer["code"].as_str().unwrap())));
    let body = json!({"code": offer["code"], "name": "Phone"}).to_string();
    let pairing = {
        let (reqtext, w2) = (req(&w, "POST", "/pair", &host, "Content-Type: application/json\r\n", &body), (w.remote, w.cert.clone()));
        tokio::spawn(async move {
            let tcp = tokio::net::TcpStream::connect(w2.0).await.unwrap();
            let mut tls = connector(&w2.1).connect(ServerName::try_from("127.0.0.1").unwrap(), tcp).await.unwrap();
            tls.write_all(reqtext.as_bytes()).await.unwrap();
            let mut out = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(20), tls.read_to_end(&mut out)).await;
            String::from_utf8_lossy(&out).to_string()
        })
    };
    let mut id = None;
    for _ in 0..100 {
        if let Some(p) = local_call(&w, "pair.pending", json!({})).await.as_array().and_then(|a| a.first().cloned()) {
            id = Some(p["id"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    local_call(&w, "pair.approve", json!({"id": id.unwrap()})).await;
    let reply = pairing.await.unwrap();
    assert_eq!(status(&reply), 200, "{reply}");
    let token = serde_json::from_str::<Value>(&reply[reply.find('{').unwrap()..reply.rfind('}').unwrap() + 1]).unwrap()["token"].as_str().unwrap().to_string();

    // the device works over TLS, within its role
    let ok = https(&w, call(&token, "wallet.status")).await;
    assert_eq!(status(&ok), 200);
    assert!(ok.contains("\"exists\""), "{ok}");
    let refused = https(&w, call(&token, "node.stop")).await;
    assert!(refused.contains("1400"), "{refused}");

    // the WebSocket a browser opens: same origin, token as the protocol
    let ws = https(&w, req(&w, "GET", "/", &host, &format!("Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: https://{host}\r\nSec-WebSocket-Protocol: dex.token.{token}\r\n"), "")).await;
    assert_eq!(status(&ws), 101, "{ws}");
    assert!(ws.to_lowercase().contains(&format!("sec-websocket-protocol: dex.token.{token}")), "{ws}");
    // from another origin it is refused
    let cross = https(&w, req(&w, "GET", "/", &host, &format!("Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: https://evil.example\r\nSec-WebSocket-Protocol: dex.token.{token}\r\n"), "")).await;
    assert_eq!(status(&cross), 401, "{cross}");

    // plain HTTP to the TLS port gets nowhere
    let mut tcp = tokio::net::TcpStream::connect(w.remote).await.unwrap();
    tcp.write_all(b"GET /ui/ HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut out)).await;
    assert!(!String::from_utf8_lossy(&out).contains("200 OK"));

    // revoking on the computer ends the device's access on this listener too
    let id = local_call(&w, "devices.list", json!({})).await[0]["id"].as_str().unwrap().to_string();
    local_call(&w, "devices.revoke", json!({"id": id})).await;
    assert_eq!(status(&https(&w, call(&token, "wallet.status")).await), 401);
}
