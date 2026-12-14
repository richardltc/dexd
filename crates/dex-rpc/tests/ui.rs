//! The embedded web UI: served without the token, but only to this machine's own names, with a strict policy.
#![cfg(feature = "web-ui")]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};

async fn start() -> (tempfile::TempDir, SocketAddr, jsonrpsee::server::ServerHandle) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest }, keystore, store);
    let (handle, addr) = dex_rpc::serve(node, "127.0.0.1:0".parse().unwrap(), "secret-token".into()).await.unwrap();
    (dir, addr, handle)
}

fn get(addr: SocketAddr, method: &str, path: &str, host: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_is_served_without_a_token_with_a_strict_policy() {
    let (_d, addr, _h) = start().await;
    let r = tokio::task::spawn_blocking(move || get(addr, "GET", "/ui/", &addr.to_string())).await.unwrap();
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    let lower = r.to_ascii_lowercase();
    assert!(lower.contains("content-security-policy: default-src 'none'; script-src 'self'; style-src 'self'"), "{r}");
    assert!(lower.contains("frame-ancestors 'none'") && lower.contains("x-frame-options: deny") && lower.contains("no-store"), "{r}");
    assert!(!lower.contains("unsafe-inline") && !lower.contains("unsafe-eval"));
    assert!(r.contains("<title>dexd</title>") && r.contains("/ui/app.js"));
    // the files themselves must not contain inline code or outside resources, or the policy would break the page
    let html = r.split("\r\n\r\n").nth(1).unwrap();
    assert!(!html.contains("<script>") && !html.contains("style=") && !html.contains("onclick="));
    assert!(!html.contains("http://") && !html.contains("https://"));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_file_has_its_type_and_unknown_paths_are_404() {
    let (_d, addr, _h) = start().await;
    let host = addr.to_string();
    let (js, css, svg, nope, bare) = tokio::task::spawn_blocking(move || {
        (get(addr, "GET", "/ui/app.js", &host), get(addr, "GET", "/ui/style.css", &host), get(addr, "GET", "/ui/favicon.svg", &host), get(addr, "GET", "/ui/../etc/passwd", &host), get(addr, "GET", "/ui", &host))
    })
    .await
    .unwrap();
    assert!(js.to_ascii_lowercase().contains("content-type: text/javascript"), "{js}");
    assert!(css.to_ascii_lowercase().contains("content-type: text/css"), "{css}");
    assert!(svg.to_ascii_lowercase().contains("content-type: image/svg+xml"), "{svg}");
    assert!(nope.starts_with("HTTP/1.1 404"), "{nope}");
    assert!(bare.starts_with("HTTP/1.1 308") && bare.to_ascii_lowercase().contains("location: /ui/"), "{bare}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_coin_logos_are_served_and_hold_no_code() {
    let (_d, addr, _h) = start().await;
    let host = addr.to_string();
    for coin in ["btc", "ltc", "rdd"] {
        let (h, path) = (host.clone(), format!("/ui/coins/{coin}.svg"));
        let r = tokio::task::spawn_blocking(move || get(addr, "GET", &path, &h)).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 200"), "{coin}: {r}");
        assert!(r.to_ascii_lowercase().contains("content-type: image/svg+xml"), "{coin}");
        let body = r.split("\r\n\r\n").nth(1).unwrap().to_ascii_lowercase();
        // pictures only: no script, no event handlers, no outside links
        for bad in ["<script", "onload", "onclick", "href=", "<foreignobject", "http://www.w3.org/1999/xlink"] {
            assert!(!body.contains(bad), "{coin} contains {bad}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_divi_logo_is_a_png_picture() {
    let (_d, addr, _h) = start().await;
    let host = addr.to_string();
    let r = tokio::task::spawn_blocking(move || get(addr, "GET", "/ui/coins/divi.png", &host)).await.unwrap();
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.to_ascii_lowercase().contains("content-type: image/png"));
    let body = r.split("\r\n\r\n").nth(1).unwrap();
    // the helper reads the reply as text, so the PNG signature's first byte (0x89) shows as U+FFFD
    assert!(body.starts_with("\u{fffd}PNG"), "a PNG file");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_reached_through_another_name_is_refused() {
    let (_d, addr, _h) = start().await;
    let port = addr.port();
    // what a DNS-rebinding page sends: its own name, pointing at 127.0.0.1
    for host in [format!("evil.example:{port}"), format!("127.0.0.1.evil.example:{port}"), String::new()] {
        let r = tokio::task::spawn_blocking(move || get(addr, "GET", "/ui/", &host)).await.unwrap();
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        assert!(!r.contains("<title>"), "nothing is served");
    }
    let ok = tokio::task::spawn_blocking(move || get(addr, "GET", "/ui/", &format!("localhost:{port}"))).await.unwrap();
    assert!(ok.starts_with("HTTP/1.1 200"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_still_needs_the_token_and_the_page_only_gets_and_heads() {
    let (_d, addr, _h) = start().await;
    let (rpc, post, head) = tokio::task::spawn_blocking(move || {
        let host = addr.to_string();
        (get(addr, "GET", "/", &host), get(addr, "POST", "/ui/", &host), get(addr, "HEAD", "/ui/", &host))
    })
    .await
    .unwrap();
    assert!(rpc.starts_with("HTTP/1.1 401"), "{rpc}");
    assert!(!post.starts_with("HTTP/1.1 200"), "a POST to /ui/ must not return the page: {post}");
    assert!(head.starts_with("HTTP/1.1 200") && !head.contains("<title>"), "{head}");
}
