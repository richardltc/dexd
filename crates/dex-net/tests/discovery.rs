//! Finding peers without being told about each one.

use dex_net::{Multiaddr, NetConfig, P2p};
use dex_types::Network;
use std::path::Path;
use std::time::{Duration, Instant};

fn cfg(dir: &Path, name: &str) -> NetConfig {
    NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")))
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

async fn connected(p: &P2p) -> usize {
    p.info().await.unwrap().peers.len()
}

async fn until(what: &str, secs: u64, mut f: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !f().await {
        assert!(t.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn peers_learn_of_each_other_through_a_common_peer() {
    let dir = tempfile::tempdir().unwrap();
    let a = P2p::start(cfg(dir.path(), "a")).unwrap();
    let seed = addr(&a).await;
    let (mut cb, mut cc) = (cfg(dir.path(), "b"), cfg(dir.path(), "c"));
    cb.bootstrap = vec![seed.clone()];
    cc.bootstrap = vec![seed];
    let (b, c) = (P2p::start(cb).unwrap(), P2p::start(cc).unwrap());
    // b and c were only given a's address, yet end up connected to everyone
    until("b and c to find each other", 40, async || connected(&b).await == 2 && connected(&c).await == 2).await;
    assert!(b.info().await.unwrap().peers.iter().any(|p| p.peer_id == c.peer_id()));
}

#[tokio::test(flavor = "multi_thread")]
async fn remembered_peers_are_used_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let a = P2p::start(cfg(dir.path(), "a")).unwrap();
    let seed = addr(&a).await;
    let book = dir.path().join("peers.txt");
    let mut c1 = cfg(dir.path(), "d");
    c1.bootstrap = vec![seed];
    c1.peers_path = Some(book.clone());
    let d = P2p::start(c1).unwrap();
    until("the first connection", 20, async || connected(&d).await == 1).await;
    // the address book is written by the maintenance tick
    until("the address book to be saved", 20, async || std::fs::read_to_string(&book).map(|t| t.contains(&a.peer_id().to_string())).unwrap_or(false)).await;
    drop(d);
    tokio::time::sleep(Duration::from_millis(500)).await;

    // no bootstrap this time: only what was remembered
    let mut c2 = cfg(dir.path(), "d");
    c2.peers_path = Some(book);
    let t = Instant::now();
    let d2 = P2p::start(c2).unwrap();
    until("the reconnection from memory", 20, async || connected(&d2).await == 1).await;
    println!("reconnected from the address book in {:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_address_does_not_stop_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let a = P2p::start(cfg(dir.path(), "a")).unwrap();
    let dead: Multiaddr = format!("/ip4/127.0.0.1/tcp/1/p2p/{}", P2p::start(cfg(dir.path(), "ghost")).unwrap().peer_id()).parse().unwrap();
    let mut c = cfg(dir.path(), "e");
    c.bootstrap = vec![dead, addr(&a).await];
    let e = P2p::start(c).unwrap();
    until("the live peer", 20, async || connected(&e).await == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn providers_of_a_key_are_found_through_the_network() {
    // a - b - c in a line: c is not connected to a, but finds it through b and can then connect
    let dir = tempfile::tempdir().unwrap();
    let line = |name: &str| {
        let mut c = cfg(dir.path(), name);
        c.target_peers = 0;
        c
    };
    let (a, b, c) = (P2p::start(line("a")).unwrap(), P2p::start(line("b")).unwrap(), P2p::start(line("c")).unwrap());
    let (addr_a, addr_b) = (addr(&a).await, addr(&b).await);
    b.dial(addr_a).await.unwrap();
    c.dial(addr_b).await.unwrap();
    // let identify tell each node about the other's addresses
    tokio::time::sleep(Duration::from_secs(2)).await;
    a.provide("dex/regtest/pair/LTC-RDD").await;
    until("c to find a", 30, async || {
        c.find_providers("dex/regtest/pair/LTC-RDD").await.map(|v| v.contains(&a.peer_id())).unwrap_or(false)
    })
    .await;
    assert!(c.find_providers("dex/regtest/pair/LTC-XYZ").await.unwrap().is_empty());
    c.dial_peer(a.peer_id()).await.expect("c connects to a by id alone");
    assert!(c.info().await.unwrap().peers.iter().any(|p| p.peer_id == a.peer_id()));
}

/// Asking for the same peer twice at once (or while dexd's own background dialing is already reaching it) used to fail the
/// second request with "dial condition was configured to only happen when both disconnected ... NotDialing". It must wait
/// for the connection that is already being made.
#[tokio::test(flavor = "multi_thread")]
async fn two_requests_to_dial_the_same_peer_both_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let quiet = |name: &str| {
        let mut c = cfg(dir.path(), name);
        c.target_peers = 0;
        c
    };
    let (a, b) = (P2p::start(quiet("a")).unwrap(), P2p::start(quiet("b")).unwrap());
    // connect once so the two learn each other's addresses, then drop the connection (a ban cuts it, lifting it allows a new one)
    a.dial(addr(&b).await).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    a.ban(b.peer_id(), 60).await;
    until("the connection to drop", 10, async || !a.info().await.unwrap().peers.iter().any(|p| p.peer_id == b.peer_id())).await;
    assert!(a.unban(b.peer_id()).await);
    let (r1, r2, r3) = tokio::join!(a.dial_peer(b.peer_id()), a.dial_peer(b.peer_id()), a.dial_peer(b.peer_id()));
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok(), "{r1:?} {r2:?} {r3:?}");
    assert!(a.info().await.unwrap().peers.iter().any(|p| p.peer_id == b.peer_id()));
}

#[test]
fn addresses_can_be_written_as_ip_and_port() {
    let ok = |s: &str, want: &str| assert_eq!(dex_net::parse_address(s).unwrap().to_string(), want, "{s}");
    ok("203.0.113.5:7651", "/ip4/203.0.113.5/tcp/7651");
    ok(" 203.0.113.5:7651 ", "/ip4/203.0.113.5/tcp/7651");
    ok("[2001:db8::1]:7651", "/ip6/2001:db8::1/tcp/7651");
    ok("/ip4/203.0.113.5/tcp/7651", "/ip4/203.0.113.5/tcp/7651");
    for bad in ["", "203.0.113.5", "example.com:7651", "203.0.113.5:99999", "/nonsense"] {
        assert!(dex_net::parse_address(bad).is_err(), "{bad:?} must be refused");
    }
}

/// The master node case: a peer is given only the IP and port of a seed (no peer id). It connects, learns who it is,
/// remembers it with its peer id, and the other peers it learns of through it work as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_seed_given_only_as_an_ip_and_port_is_enough() {
    let dir = tempfile::tempdir().unwrap();
    let seed_node = P2p::start(cfg(dir.path(), "seed")).unwrap();
    let full = addr(&seed_node).await.to_string();
    let bare = dex_net::parse_address(full.split("/p2p/").next().unwrap().trim_start_matches("/ip4/").split_once("/tcp/").map(|(ip, port)| format!("{ip}:{port}")).unwrap().as_str()).unwrap();
    assert!(!bare.to_string().contains("p2p"));
    let book = dir.path().join("peers.txt");
    let (mut cb, mut cc) = (cfg(dir.path(), "b"), cfg(dir.path(), "c"));
    cb.bootstrap = vec![bare.clone()];
    cb.peers_path = Some(book.clone());
    cc.bootstrap = vec![bare];
    let (b, c) = (P2p::start(cb).unwrap(), P2p::start(cc).unwrap());
    until("both to reach the seed and each other", 40, async || connected(&b).await == 2 && connected(&c).await == 2).await;
    assert!(b.info().await.unwrap().peers.iter().any(|p| p.peer_id == seed_node.peer_id()));
    // the seed is now remembered with its peer id
    until("the seed to be saved with its peer id", 20, async || std::fs::read_to_string(&book).map(|t| t.contains(&seed_node.peer_id().to_string())).unwrap_or(false)).await;
}

/// A seed that is not up yet is tried again, with growing pauses, until it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_seed_that_starts_later_is_found() {
    let dir = tempfile::tempdir().unwrap();
    // reserve a port, then free it: nothing listens there at first
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut cb = cfg(dir.path(), "b");
    cb.bootstrap = vec![dex_net::parse_address(&format!("127.0.0.1:{port}")).unwrap()];
    let b = P2p::start(cb).unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(connected(&b).await, 0);
    let mut sc = cfg(dir.path(), "seed");
    sc.listen = vec![format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()];
    let _seed = P2p::start(sc).unwrap();
    until("b to find the seed once it is up", 60, async || connected(&b).await == 1).await;
}

/// Peers that nobody can reach stop holding records and answering lookups (they would only be dialled in vain), but
/// what they offer is still announced, and they still find what others offer.
#[tokio::test(flavor = "multi_thread")]
async fn peers_that_cannot_be_reached_still_announce_and_find() {
    let dir = tempfile::tempdir().unwrap();
    let hidden = |name: &str| {
        let mut c = cfg(dir.path(), name);
        (c.target_peers, c.listen) = (0, vec![]);
        P2p::start(c).unwrap()
    };
    let mut c = cfg(dir.path(), "seed");
    c.target_peers = 0;
    let seed = P2p::start(c).unwrap();
    let (maker, taker, at) = (hidden("maker"), hidden("taker"), addr(&seed).await);
    maker.dial(at.clone()).await.unwrap();
    taker.dial(at).await.unwrap();
    for p in [&maker, &taker] {
        until("the peer to learn that it cannot be reached", 60, async || p.info().await.unwrap().nat == "private").await;
    }
    maker.provide("dex/regtest/pair/LTC-RDD").await;
    // the announcement can get lost (see `PROVIDE_AGAIN`), so this covers its repeats
    until("the taker to find the maker", 60, async || {
        taker.find_providers("dex/regtest/pair/LTC-RDD").await.map(|v| v.contains(&maker.peer_id())).unwrap_or(false)
    })
    .await;
}

/// Two dexds that ask each other "can I be reached?" (AutoNAT) open new connections for it. Gossip used to keep all of them
/// for good. Now one is left, on both sides, and messages still pass.
#[tokio::test(flavor = "multi_thread")]
async fn connections_opened_to_test_reachability_do_not_stay() {
    let dir = tempfile::tempdir().unwrap();
    let start = |name: &str| {
        let mut c = cfg(dir.path(), name);
        c.target_peers = 0;
        c.extra_after = Duration::from_secs(4);
        P2p::start(c).unwrap()
    };
    let (a, b) = (start("a"), start("b"));
    let mut from_a = b.take_channels().unwrap();
    for p in [&a, &b] {
        p.subscribe("dex/regtest/orders/1/LTC-RDD").await.unwrap();
    }
    a.dial(addr(&b).await).await.unwrap();
    let count = async |p: &P2p| p.info().await.unwrap().peers.first().map_or(0, |i| i.connections);
    until("a reachability test", 60, async || count(&a).await > 1 || count(&b).await > 1).await;
    until("one connection to be left", 30, async || count(&a).await == 1 && count(&b).await == 1).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!((count(&a).await, count(&b).await), (1, 1), "neither none nor more");
    a.publish("dex/regtest/orders/1/LTC-RDD", b"still here".to_vec()).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(10), from_a.gossip.recv()).await.expect("the message arrives").unwrap();
    assert_eq!(got.data, b"still here");
}

/// A peer that others still name but that is gone for good: the DHT may not dial it again and again. And once it is back,
/// it is found.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_gone_is_not_dialled_all_the_time() {
    let dir = tempfile::tempdir().unwrap();
    let hub = P2p::start(cfg(dir.path(), "hub")).unwrap();
    let ghost = P2p::start(cfg(dir.path(), "ghost")).unwrap();
    let at = addr(&ghost).await;
    drop(ghost);
    tokio::time::sleep(Duration::from_millis(500)).await;
    // stands where the ghost was: counts who knocks and hangs up
    let port = at.iter().find_map(|p| if let libp2p::multiaddr::Protocol::Tcp(t) = p { Some(t) } else { None }).unwrap();
    let door = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let knocks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let n = knocks.clone();
    let waiting = tokio::spawn(async move {
        while door.accept().await.is_ok() {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let mut c = cfg(dir.path(), "x");
    c.bootstrap = vec![addr(&hub).await, at];
    let x = P2p::start(c).unwrap();
    until("the hub", 20, async || connected(&x).await == 1).await;
    for i in 0..40 {
        let _ = x.find_providers(&format!("dex/regtest/pair/{i}")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let seen = knocks.load(std::sync::atomic::Ordering::SeqCst);
    println!("{seen} knocks");
    assert!((1..=3).contains(&seen), "{seen} tries in 20 seconds");
    waiting.abort();
    let _ = waiting.await;
    let mut back = cfg(dir.path(), "ghost");
    back.listen = vec![format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()];
    let ghost = P2p::start(back).unwrap();
    until("the peer that came back", 100, async || x.info().await.unwrap().peers.iter().any(|p| p.peer_id == ghost.peer_id())).await;
}
