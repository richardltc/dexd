//! A network of 50 dexd peer networks in one process (real sockets on localhost): how fast do peers find each other,
//! does an order announcement reach nearly everyone exactly once, and does it all survive peers leaving?
//!
//! Run with `cargo test -p dex-net --test sim -- --ignored --nocapture` (takes about a minute).

use dex_net::{Multiaddr, NetConfig, P2p};
use dex_types::Network;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOPIC: &str = "dex/regtest/orders/1/LTC-RDD";
const NODES: usize = 50;
const SEEDS: usize = 3;
/// Nodes that only dial out, as if behind a NAT.
const DIAL_ONLY: usize = 10;

struct Peer {
    p2p: P2p,
    /// Messages this node has been given by gossip, with how many times each arrived.
    got: Arc<Mutex<Vec<Vec<u8>>>>,
}

fn start(dir: &Path, name: &str, listen: bool, bootstrap: Vec<Multiaddr>, peers_file: Option<&str>) -> Peer {
    let mut c = NetConfig::new(Network::Regtest, if listen { vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()] } else { vec![] }, dir.join(format!("{name}.key")));
    c.bootstrap = bootstrap;
    c.peers_path = peers_file.map(|f| dir.join(f));
    let p2p = P2p::start(c).unwrap();
    let mut ch = p2p.take_channels().unwrap();
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = got.clone();
    tokio::spawn(async move {
        while let Some(m) = ch.gossip.recv().await {
            g.lock().unwrap().push(m.data);
            let _ = m.verdict.send(dex_net::Verdict::Accept);
        }
    });
    tokio::spawn(async move {
        while let Some(r) = ch.book.recv().await {
            let _ = r.reply.send(b"the book".to_vec());
        }
    });
    // keep the other channels drained
    tokio::spawn(async move { while ch.swap.recv().await.is_some() {} });
    tokio::spawn(async move { while ch.peers.recv().await.is_some() {} });
    Peer { p2p, got }
}

async fn addr(p: &P2p) -> Multiaddr {
    for _ in 0..200 {
        if let Some(a) = p.info().await.unwrap().listen_addrs.first() {
            return format!("{a}/p2p/{}", p.peer_id()).parse().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not listening");
}

async fn peer_count(p: &P2p) -> usize {
    p.info().await.map(|i| i.peers.len()).unwrap_or(0)
}

fn percentile(sorted: &[Duration], pct: usize) -> Duration {
    sorted[(sorted.len() * pct / 100).min(sorted.len() - 1)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "takes about a minute"]
async fn fifty_peers_find_each_other_and_share_orders() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes: Vec<Option<Peer>> = Vec::new();
    let mut seeds = Vec::new();
    for i in 0..SEEDS {
        // the seeds know each other, as published seeds would
        let p = start(dir.path(), &format!("n{i}"), true, seeds.clone(), None);
        seeds.push(addr(&p.p2p).await);
        nodes.push(Some(p));
    }
    let t0 = Instant::now();
    for i in SEEDS..NODES {
        // each peer is told about one seed only
        let seed = seeds[i % SEEDS].clone();
        nodes.push(Some(start(dir.path(), &format!("n{i}"), i >= DIAL_ONLY, vec![seed], None)));
    }
    for n in nodes.iter().flatten() {
        n.p2p.subscribe(TOPIC).await.unwrap();
    }

    // 1. everybody gets at least 3 peers
    let mut ready: Vec<Option<Duration>> = vec![None; NODES];
    let deadline = Instant::now() + Duration::from_secs(60);
    while ready.iter().any(|r| r.is_none()) && Instant::now() < deadline {
        for (i, n) in nodes.iter().enumerate() {
            if ready[i].is_none() && peer_count(&n.as_ref().unwrap().p2p).await >= 3 {
                ready[i] = Some(t0.elapsed());
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let mut times: Vec<Duration> = ready.iter().flatten().copied().collect();
    times.sort();
    println!("{} of {NODES} peers had 3+ peers; median {:?}, 90th percentile {:?}, slowest {:?}", times.len(), percentile(&times, 50), percentile(&times, 90), times.last().unwrap());
    assert!(times.len() >= NODES * 9 / 10, "too few peers found others");
    let mut counts = Vec::new();
    for n in nodes.iter().flatten() {
        counts.push(peer_count(&n.p2p).await);
    }
    counts.sort();
    println!("connections per peer: min {}, median {}, max {}", counts[0], counts[NODES / 2], counts[NODES - 1]);

    // 2. an announcement from a dial-only peer reaches nearly everyone, once
    tokio::time::sleep(Duration::from_secs(8)).await; // let the gossip mesh form
    let reach = |nodes: &Vec<Option<Peer>>, msg: &[u8]| -> (usize, usize) {
        let mut seen = 0;
        let mut dupes = 0;
        for n in nodes.iter().flatten() {
            let c = n.got.lock().unwrap().iter().filter(|m| m.as_slice() == msg).count();
            seen += usize::from(c > 0);
            dupes += c.saturating_sub(1);
        }
        (seen, dupes)
    };
    let alive = |nodes: &Vec<Option<Peer>>| nodes.iter().flatten().count();
    let msg = b"order one".to_vec();
    let t = Instant::now();
    nodes[0].as_ref().unwrap().p2p.publish(TOPIC, msg.clone()).await.unwrap();
    let mut full = None;
    while t.elapsed() < Duration::from_secs(20) {
        if reach(&nodes, &msg).0 >= NODES * 95 / 100 {
            full = Some(t.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (seen, dupes) = reach(&nodes, &msg);
    println!("announcement reached {seen} of {NODES} peers ({:?} to 95%), {dupes} duplicate deliveries", full);
    if full.is_none() {
        for (i, n) in nodes.iter().enumerate() {
            let n = n.as_ref().unwrap();
            println!("node {i}: {} peers, got {}", peer_count(&n.p2p).await, n.got.lock().unwrap().len());
        }
    }
    assert!(full.is_some(), "announcement did not reach 95% of peers");
    assert_eq!(dupes, 0, "a peer was given the same message twice");

    // 3. ten peers leave at once; the rest still hear announcements
    for n in nodes.iter_mut().skip(SEEDS + 5).take(10) {
        *n = None;
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    let msg2 = b"order two".to_vec();
    nodes[1].as_ref().unwrap().p2p.publish(TOPIC, msg2.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let (seen2, _) = reach(&nodes, &msg2);
    let survivors = alive(&nodes);
    println!("after 10 peers left: announcement reached {seen2} of {survivors} remaining peers");
    assert!(seen2 >= survivors * 9 / 10, "churn broke gossip");

    // 4. a new peer, told about one seed: how long to its first peer and its first answer from the order book
    let t = Instant::now();
    let fresh = start(dir.path(), "fresh", true, vec![seeds[0].clone()], Some("fresh-peers.txt"));
    while peer_count(&fresh.p2p).await == 0 {
        assert!(t.elapsed() < Duration::from_secs(20), "the new peer found nobody");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let first_peer = t.elapsed();
    let first = fresh.p2p.info().await.unwrap().peers[0].peer_id;
    assert_eq!(fresh.p2p.book_request(first, b"snapshot".to_vec()).await.unwrap(), b"the book");
    let first_book = t.elapsed();
    println!("cold start: first peer after {first_peer:?}, first order-book answer after {first_book:?}");
    assert!(first_peer < Duration::from_secs(5));

    // 5. warm start: the same peer restarts with only its remembered peers
    while peer_count(&fresh.p2p).await < 3 {
        assert!(t.elapsed() < Duration::from_secs(40), "no more peers");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_secs(4)).await; // the address book is saved by the maintenance tick
    drop(fresh);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = Instant::now();
    let again = start(dir.path(), "fresh", true, vec![], Some("fresh-peers.txt"));
    while peer_count(&again.p2p).await < 3 {
        assert!(t.elapsed() < Duration::from_secs(20), "the warm start found too few peers");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("warm start: 3 peers after {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(8));
}
