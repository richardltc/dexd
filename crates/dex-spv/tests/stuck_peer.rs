//! A peer that takes a request and then keeps the connection busy with other news (as real peers do, with pings and
//! transaction announcements) but never answers must not keep dexd waiting for ever: not for blocks, headers, one block,
//! nor for the greeting itself.

use std::time::{Duration, Instant};

use dex_chain::params;
use dex_spv::wire;
use dex_spv::{Peer, SpvError};
use dex_types::{CoinId, Network};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_never_sends_the_blocks_is_given_up_on() {
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // the fake peer: greets properly, then answers a request for blocks with an endless stream of `inv` messages
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let now = 1_800_000_000;
        loop {
            let m = wire::read_message(&mut s, p.magic).await.unwrap();
            if m.command == "version" {
                s.write_all(&wire::frame(p.magic, "version", &wire::version_payload(p, 42, now, "/stuck:1/", false))).await.unwrap();
                s.write_all(&wire::frame(p.magic, "verack", &[])).await.unwrap();
            }
            if m.command == "getdata" {
                break;
            }
        }
        loop {
            let news = wire::inv_payload(&[(wire::MSG_TX, [9; 32])]);
            if s.write_all(&wire::frame(p.magic, "inv", &news)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });

    // each message may take 300 ms; the news arrives every 50 ms, so no single message ever times out
    let mut peer = Peer::connect(addr, p, Duration::from_millis(300)).await.unwrap();
    let t = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(20), peer.get_blocks(&[[1; 32], [2; 32]])).await.expect("get_blocks hung: the peer's news kept its time limit from ever running out");
    let took = t.elapsed();
    println!("gave up after {took:?}: {r:?}");
    assert!(matches!(r, Err(SpvError::Timeout(_))), "expected a time-out, got {r:?}");
    assert!(took < Duration::from_secs(5), "took {took:?}");
}

/// A fake peer that greets properly (unless `greet` is false) and, from the first request it gets (or straight away if it
/// never greets), sends `flood` announcements at once and then a ping every 50 ms, never answering.
async fn stalling_peer(greet: bool, flood: usize) -> std::net::SocketAddr {
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        loop {
            let Ok(m) = wire::read_message(&mut s, p.magic).await else { return };
            if !greet {
                break;
            }
            if m.command == "version" {
                s.write_all(&wire::frame(p.magic, "version", &wire::version_payload(p, 42, 1_800_000_000, "/stuck:1/", false))).await.unwrap();
                s.write_all(&wire::frame(p.magic, "verack", &[])).await.unwrap();
            } else if m.command == "getheaders" || m.command == "getdata" {
                break;
            }
        }
        for i in 0..flood {
            let news = wire::inv_payload(&[(wire::MSG_BLOCK, [(i % 250) as u8; 32])]);
            if s.write_all(&wire::frame(p.magic, "inv", &news)).await.is_err() {
                return;
            }
        }
        loop {
            if s.write_all(&wire::frame(p.magic, "ping", &[1; 8])).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    addr
}

const STEP: Duration = Duration::from_millis(300);

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_never_greets_is_given_up_on() {
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let addr = stalling_peer(false, 0).await;
    let t = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(20), Peer::connect(addr, p, STEP)).await.expect("the handshake hung: pings kept its time limit from running out");
    assert!(matches!(r, Err(SpvError::Timeout(_))), "expected a time-out, got {:?}", r.map(|p| p.info));
    assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_never_sends_the_headers_is_given_up_on_and_its_news_is_capped() {
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let addr = stalling_peer(true, 3_000).await;
    let mut peer = Peer::connect(addr, p, STEP).await.unwrap();
    let t = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(20), peer.get_headers(&[p.genesis_hash])).await.expect("get_headers hung");
    assert!(matches!(r, Err(SpvError::Timeout(_))), "expected a time-out, got {r:?}");
    assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    assert_eq!(peer.inbox.len(), 1_000, "3,000 announcements arrived; only the newest 1,000 are kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_never_sends_the_block_is_given_up_on() {
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let addr = stalling_peer(true, 0).await;
    let mut peer = Peer::connect(addr, p, STEP).await.unwrap();
    let t = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(20), peer.get_block([1; 32])).await.expect("get_block hung");
    assert!(matches!(r, Err(SpvError::Timeout(_))), "expected a time-out, got {:?}", r.map(|b| b.header.hash()));
    assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
}
