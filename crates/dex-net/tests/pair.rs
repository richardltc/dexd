//! Real sockets on localhost: two nodes find each other by address and exchange messages.

use dex_net::{Incoming, Multiaddr, NetConfig, NetError, P2p};
use dex_types::Network;
use std::time::Duration;

fn node(dir: &std::path::Path, name: &str, network: Network) -> P2p {
    P2p::start(NetConfig::new(network, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")))).unwrap()
}

async fn address_of(p: &P2p) -> Multiaddr {
    for _ in 0..100 {
        if let Some(a) = p.info().await.unwrap().listen_addrs.first() {
            return format!("{a}/p2p/{}", p.peer_id()).parse().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the node never started listening");
}

async fn next(rx: &mut tokio::sync::mpsc::Receiver<Incoming>) -> Incoming {
    tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("a message in time").expect("channel open")
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_exchange_messages_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path(), "a", Network::Regtest), node(dir.path(), "b", Network::Regtest));
    let (mut rx_a, mut rx_b) = (a.take_channels().unwrap().swap, b.take_channels().unwrap().swap);
    assert!(a.take_channels().is_none(), "there is only one set of receivers");
    let addr_b = address_of(&b).await;

    assert_eq!(a.dial(addr_b).await.unwrap(), b.peer_id());
    a.send(b.peer_id(), b"hello".to_vec()).await.unwrap();
    let m = next(&mut rx_b).await;
    assert_eq!((m.peer, m.data.as_slice()), (a.peer_id(), &b"hello"[..]));

    // b did not know a's address, but the connection is open: it can answer
    b.send(a.peer_id(), b"world".to_vec()).await.unwrap();
    let m = next(&mut rx_a).await;
    assert_eq!((m.peer, m.data.as_slice()), (b.peer_id(), &b"world"[..]));

    let info = a.info().await.unwrap();
    assert_eq!(info.peers.len(), 1);
    assert!(info.peers[0].outbound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_to_an_unknown_peer_fails_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let a = node(dir.path(), "a", Network::Regtest);
    let stranger = libp2p_peer();
    let e = a.send(stranger, b"x".to_vec()).await.unwrap_err();
    assert!(matches!(e, NetError::Unreachable(_)), "{e}");
    // an address without a peer id is tried; nobody answers there
    let e = a.dial("/ip4/127.0.0.1/tcp/1".parse().unwrap()).await.unwrap_err();
    assert!(matches!(e, NetError::Unreachable(_)), "{e}");
    // something that is no network address is refused outright
    let e = a.dial("/p2p-circuit".parse().unwrap()).await.unwrap_err();
    assert!(matches!(e, NetError::BadAddress(_)), "{e}");
}

fn libp2p_peer() -> dex_net::PeerId {
    let dir = tempfile::tempdir().unwrap();
    dex_net::load_or_create_key(&dir.path().join("k")).unwrap().public().to_peer_id()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_re_made_when_sending() {
    let dir = tempfile::tempdir().unwrap();
    let a = node(dir.path(), "a", Network::Regtest);
    let b = node(dir.path(), "b", Network::Regtest);
    let mut rx_b = b.take_channels().unwrap().swap;
    let addr_b = address_of(&b).await;
    let port = addr_b.to_string().split('/').nth(4).unwrap().to_string();
    let b_id = b.peer_id();
    a.dial(addr_b).await.unwrap();
    a.send(b_id, b"one".to_vec()).await.unwrap();
    assert_eq!(next(&mut rx_b).await.data, b"one");

    // b restarts: same identity, same port
    drop(b);
    drop(rx_b);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let b2 = P2p::start(NetConfig::new(Network::Regtest, vec![format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()], dir.path().join("b.key"))).unwrap();
    assert_eq!(b2.peer_id(), b_id);
    let mut rx_b2 = b2.take_channels().unwrap().swap;

    // a is told nothing: its next send finds the connection gone, dials the address it remembers and delivers
    a.send(b_id, b"two".to_vec()).await.unwrap();
    assert_eq!(next(&mut rx_b2).await.data, b"two");
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_of_different_networks_never_stay_connected() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path(), "a", Network::Regtest), node(dir.path(), "b", Network::Mainnet));
    let addr_b = address_of(&b).await;
    let _ = a.dial(addr_b).await; // the transport connects; identify then notices and drops it
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(a.info().await.unwrap().peers.is_empty(), "a regtest node must not keep a mainnet peer");
    assert!(b.info().await.unwrap().peers.is_empty());
    let e = a.send(b.peer_id(), b"hi".to_vec()).await.unwrap_err();
    assert!(matches!(e, NetError::Unreachable(_) | NetError::NotDelivered(_)), "{e}");
}

#[test]
fn the_identity_is_created_once_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("p2p.key");
    let first = dex_net::load_or_create_key(&path).unwrap().public().to_peer_id();
    let second = dex_net::load_or_create_key(&path).unwrap().public().to_peer_id();
    assert_eq!(first, second);
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
    std::fs::write(&path, b"garbage").unwrap();
    assert!(dex_net::load_or_create_key(&path).is_err(), "a damaged key is reported, never replaced");
    assert_eq!(std::fs::read(&path).unwrap(), b"garbage");
}
