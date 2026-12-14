//! Limits and memory that keep a node safe: bans that outlive a restart, connection caps, dialling by address alone.

use dex_net::{Multiaddr, NetConfig, P2p};
use dex_types::Network;
use std::path::Path;
use std::time::{Duration, Instant};

fn cfg(dir: &Path, name: &str) -> NetConfig {
    let mut c = NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")));
    // exact topologies: nobody connects to anybody by itself
    c.dht = false;
    c.target_peers = 0;
    c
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
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_without_a_peer_id_is_enough_to_connect() {
    let dir = tempfile::tempdir().unwrap();
    let a = P2p::start(cfg(dir.path(), "a")).unwrap();
    let full = addr(&a).await;
    let bare: Multiaddr = full.to_string().rsplit_once("/p2p/").unwrap().0.parse().unwrap();
    let b = P2p::start(cfg(dir.path(), "b")).unwrap();
    // the answer is the peer id learned from the handshake
    assert_eq!(b.dial(bare.clone()).await.unwrap(), a.peer_id());
    // asking again for a peer we are connected to just answers
    assert_eq!(b.dial(bare).await.unwrap(), a.peer_id());
    // a dead address fails with a message instead of hanging
    let dead: Multiaddr = "/ip4/127.0.0.1/tcp/1".parse().unwrap();
    assert!(b.dial(dead).await.is_err());
    // an address that is no network address at all is refused
    assert!(b.dial("/p2p-circuit".parse().unwrap()).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn bans_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let bans = dir.path().join("bans.txt");
    let a = P2p::start(cfg(dir.path(), "a")).unwrap();
    let a_addr = addr(&a).await;
    let mut c1 = cfg(dir.path(), "b");
    c1.bans_path = Some(bans.clone());
    let b = P2p::start(c1).unwrap();
    b.dial(a_addr.clone()).await.unwrap();
    b.ban(a.peer_id(), 3600).await;
    until("the ban to be written", 10, async || std::fs::read_to_string(&bans).map(|t| t.contains(&a.peer_id().to_string())).unwrap_or(false)).await;
    drop(b);
    tokio::time::sleep(Duration::from_millis(500)).await;

    // a new run with the same identity and ban file still refuses that peer
    let mut c2 = cfg(dir.path(), "b");
    c2.bans_path = Some(bans.clone());
    let b2 = P2p::start(c2).unwrap();
    let info = b2.info().await.unwrap();
    assert_eq!(info.bans.len(), 1);
    assert_eq!(info.bans[0].0, a.peer_id());
    assert!(b2.dial(a_addr.clone()).await.is_err());

    // lifting the ban is saved too
    assert!(b2.unban(a.peer_id()).await);
    until("the lifted ban to be written", 10, async || !std::fs::read_to_string(&bans).map(|t| t.contains(&a.peer_id().to_string())).unwrap_or(true)).await;
    assert_eq!(b2.dial(a_addr).await.unwrap(), a.peer_id());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_ban_file_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let bans = dir.path().join("bans.txt");
    std::fs::write(&bans, "not a time\nrubbish\n").unwrap();
    let mut c = cfg(dir.path(), "a");
    c.bans_path = Some(bans);
    let a = P2p::start(c).unwrap();
    assert!(a.info().await.unwrap().bans.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path(), "hub");
    c.max_inbound = 2;
    c.max_connections = 2;
    let hub = P2p::start(c).unwrap();
    let hub_addr = addr(&hub).await;
    let mut others = vec![];
    for i in 0..4 {
        let p = P2p::start(cfg(dir.path(), &format!("p{i}"))).unwrap();
        let _ = p.dial(hub_addr.clone()).await;
        others.push(p);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(hub.info().await.unwrap().peers.len(), 2, "only two of the four got in");
}
