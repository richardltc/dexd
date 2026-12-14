//! Misbehaving peers lose standing and are banned.

use dex_net::{Channels, Multiaddr, NetConfig, P2p, Verdict};
use dex_types::Network;
use std::time::{Duration, Instant};

const TOPIC: &str = "dex/regtest/orders/1/LTC-RDD";

fn node(dir: &std::path::Path, name: &str) -> (P2p, Channels) {
    let mut c = NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")));
    c.target_peers = 0;
    c.dht = false;
    let p = P2p::start(c).unwrap();
    let ch = p.take_channels().unwrap();
    (p, ch)
}

async fn addr(p: &P2p) -> Multiaddr {
    for _ in 0..100 {
        if let Some(a) = p.info().await.unwrap().listen_addrs.first() {
            return format!("{a}/p2p/{}", p.peer_id()).parse().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not listening");
}

async fn until(what: &str, secs: u64, mut f: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !f().await {
        assert!(t.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_keeps_sending_invalid_messages_is_banned() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, mut cb)) = (node(dir.path(), "a"), node(dir.path(), "b"));
    a.dial(addr(&b).await).await.unwrap();
    a.subscribe(TOPIC).await.unwrap();
    b.subscribe(TOPIC).await.unwrap();
    // b rejects everything it gets
    tokio::spawn(async move {
        while let Some(g) = cb.gossip.recv().await {
            let _ = g.verdict.send(Verdict::Reject);
        }
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    let a_id = a.peer_id();
    for i in 0..10u32 {
        let _ = a.publish(TOPIC, format!("junk {i}").into_bytes()).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    until("b to ban a", 20, async || b.info().await.unwrap().bans.iter().any(|(p, _)| *p == a_id)).await;
    let i = b.info().await.unwrap();
    assert!(!i.peers.iter().any(|p| p.peer_id == a_id), "the banned peer is disconnected");
    // it cannot come back, nor can we reach it
    let _ = a.dial(addr(&b).await).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!b.info().await.unwrap().peers.iter().any(|p| p.peer_id == a_id), "a ban keeps the peer out");
    assert!(b.dial(addr(&a).await).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn bans_can_be_made_and_lifted_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, _cb)) = (node(dir.path(), "a"), node(dir.path(), "b"));
    let b_addr = addr(&b).await;
    a.dial(b_addr.clone()).await.unwrap();
    until("b to see a", 10, async || b.info().await.unwrap().peers.len() == 1).await;
    b.ban(a.peer_id(), 600).await;
    until("a to be disconnected", 10, async || b.info().await.unwrap().peers.is_empty()).await;
    assert!(b.info().await.unwrap().bans[0].1 > 590);
    assert!(b.unban(a.peer_id()).await);
    assert!(!b.unban(a.peer_id()).await);
    a.dial(b_addr).await.unwrap();
    until("a to be back", 10, async || b.info().await.unwrap().peers.len() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swap_counterparty_is_never_banned_automatically() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, _cb)) = (node(dir.path(), "a"), node(dir.path(), "b"));
    a.dial(addr(&b).await).await.unwrap();
    until("connection", 10, async || b.info().await.unwrap().peers.len() == 1).await;
    b.set_protected(vec![a.peer_id()]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..5 {
        b.penalize(a.peer_id(), 100).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let i = b.info().await.unwrap();
    assert!(i.bans.is_empty() && i.peers.len() == 1);
    // once the swap is over the protection ends
    b.set_protected(vec![]).await;
    b.penalize(a.peer_id(), 100).await;
    until("the ban", 10, async || b.info().await.unwrap().bans.len() == 1).await;
}
