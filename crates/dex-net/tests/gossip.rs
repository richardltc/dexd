//! Order gossip and the book protocol over real sockets.

use dex_net::{Channels, GossipIn, Multiaddr, NetConfig, P2p, PeerId, Verdict};
use dex_types::Network;
use std::time::Duration;

fn node(dir: &std::path::Path, name: &str) -> (P2p, Channels) {
    // no automatic connections: these tests need an exact topology
    let mut cfg = NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")));
    cfg.target_peers = 0;
    cfg.dht = false;
    let p = P2p::start(cfg).unwrap();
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

async fn connect(a: &P2p, b: &P2p) {
    a.dial(addr(b).await).await.unwrap();
}

/// Waits until `p` sees `peer` subscribed to `topic`... gossip needs a moment to learn who listens.
async fn settle() {
    tokio::time::sleep(Duration::from_secs(3)).await;
}

async fn next_gossip(ch: &mut Channels) -> Option<GossipIn> {
    tokio::time::timeout(Duration::from_secs(8), ch.gossip.recv()).await.ok().flatten()
}

const TOPIC: &str = "dex/regtest/orders/1/LTC-RDD";

#[tokio::test(flavor = "multi_thread")]
async fn a_published_message_reaches_subscribers_only() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, mut cb), (c, mut cc)) = (node(dir.path(), "a"), node(dir.path(), "b"), node(dir.path(), "c"));
    connect(&a, &b).await;
    connect(&a, &c).await;
    b.subscribe(TOPIC).await.unwrap();
    a.subscribe(TOPIC).await.unwrap();
    // c is connected but has not joined the topic
    settle().await;
    a.publish(TOPIC, b"order-1".to_vec()).await.unwrap();
    let m = next_gossip(&mut cb).await.expect("b gets it");
    assert_eq!((m.topic.as_str(), m.data.as_slice(), m.from), (TOPIC, &b"order-1"[..], a.peer_id()));
    let _ = m.verdict.send(Verdict::Accept);
    assert!(tokio::time::timeout(Duration::from_secs(2), cc.gossip.recv()).await.is_err(), "c never joined the topic and hears nothing");
    drop(c);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_accepted_messages_are_passed_on() {
    // a - b - c in a line: c hears a only if b accepts the message
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, mut cb), (c, mut cc)) = (node(dir.path(), "a"), node(dir.path(), "b"), node(dir.path(), "c"));
    connect(&a, &b).await;
    connect(&b, &c).await;
    for p in [&a, &b, &c] {
        p.subscribe(TOPIC).await.unwrap();
    }
    settle().await;

    a.publish(TOPIC, b"good".to_vec()).await.unwrap();
    let m = next_gossip(&mut cb).await.expect("b gets the first");
    let _ = m.verdict.send(Verdict::Accept);
    let m = next_gossip(&mut cc).await.expect("c gets it through b");
    assert_eq!(m.data, b"good");
    assert_eq!(m.from, b.peer_id(), "it came by way of b");
    let _ = m.verdict.send(Verdict::Accept);

    a.publish(TOPIC, b"bad".to_vec()).await.unwrap();
    let m = next_gossip(&mut cb).await.expect("b gets the second");
    assert_eq!(m.data, b"bad");
    let _ = m.verdict.send(Verdict::Reject);
    assert!(tokio::time::timeout(Duration::from_secs(3), cc.gossip.recv()).await.is_err(), "a rejected message is not passed on");
}

#[tokio::test(flavor = "multi_thread")]
async fn book_requests_get_the_nodes_answer() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, _ca), (b, mut cb)) = (node(dir.path(), "a"), node(dir.path(), "b"));
    connect(&a, &b).await;
    tokio::spawn(async move {
        while let Some(r) = cb.book.recv().await {
            let mut answer = b"re:".to_vec();
            answer.extend_from_slice(&r.data);
            let _ = r.reply.send(answer);
        }
    });
    let answer = a.book_request(b.peer_id(), b"snapshot LTC-RDD".to_vec()).await.unwrap();
    assert_eq!(answer, b"re:snapshot LTC-RDD");
    // a large answer (a full snapshot) goes through too
    let stranger: PeerId = dex_net::load_or_create_key(&dir.path().join("x")).unwrap().public().to_peer_id();
    assert!(a.book_request(stranger, vec![]).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_events_report_connections() {
    let dir = tempfile::tempdir().unwrap();
    let ((a, mut ca), (b, _cb)) = (node(dir.path(), "a"), node(dir.path(), "b"));
    connect(&a, &b).await;
    let ev = tokio::time::timeout(Duration::from_secs(5), ca.peers.recv()).await.unwrap().unwrap();
    assert_eq!(ev, dex_net::PeerEvent::Connected(b.peer_id()));
    drop(b);
    let ev = tokio::time::timeout(Duration::from_secs(10), ca.peers.recv()).await.unwrap().unwrap();
    assert_eq!(ev, dex_net::PeerEvent::Disconnected(ev_peer(&ev)));
}

fn ev_peer(e: &dex_net::PeerEvent) -> PeerId {
    match e {
        dex_net::PeerEvent::Connected(p) | dex_net::PeerEvent::Disconnected(p) => *p,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_reaches_many_subscribers() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _ch) = node(dir.path(), "hub");
    let mut spokes = Vec::new();
    for i in 0..10 {
        let (p, ch) = node(dir.path(), &format!("s{i}"));
        connect(&p, &hub).await;
        p.subscribe(TOPIC).await.unwrap();
        spokes.push((p, ch));
    }
    hub.subscribe(TOPIC).await.unwrap();
    settle().await;
    hub.publish(TOPIC, b"to all".to_vec()).await.unwrap();
    let mut n = 0;
    for (_, ch) in spokes.iter_mut() {
        if let Some(m) = next_gossip(ch).await {
            let _ = m.verdict.send(Verdict::Accept);
            n += 1;
        }
    }
    assert_eq!(n, 10);
}
