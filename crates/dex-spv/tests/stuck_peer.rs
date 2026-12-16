//! A peer that takes a request for blocks and then keeps the connection busy with other news (as real peers do, with
//! transaction announcements) but never sends the blocks must not keep dexd waiting for ever.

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
