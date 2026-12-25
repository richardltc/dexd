//! A peer that nobody can dial directly is still reachable through a relay.

use dex_net::{Multiaddr, NetConfig, P2p};
use dex_types::Network;
use std::time::{Duration, Instant};

fn node(dir: &std::path::Path, name: &str) -> P2p {
    let mut c = NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")));
    // an exact topology: nobody connects by themselves
    c.target_peers = 0;
    c.dht = false;
    P2p::start(c).unwrap()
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

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_is_reached_through_a_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (relay, hidden, client) = (node(dir.path(), "relay"), node(dir.path(), "hidden"), node(dir.path(), "client"));
    let mut hidden_rx = hidden.take_channels().unwrap().swap;
    let relay_addr = addr(&relay).await;
    // a relay must be reachable: it says so (normally AutoNAT finds this out, or the user sets it)
    relay.add_external_address(relay_addr.iter().take(2).collect()).await;

    // the hidden peer connects out to the relay and asks it to carry connections to it
    hidden.dial(relay_addr.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    hidden.reserve_relay(relay_addr.clone()).await.unwrap();
    // the client only knows the relay, and reaches the hidden peer through it
    client.dial(relay_addr.clone()).await.unwrap();
    let circuit: Multiaddr = format!("{relay_addr}/p2p-circuit/p2p/{}", hidden.peer_id()).parse().unwrap();
    let t = Instant::now();
    let reached = loop {
        match client.dial(circuit.clone()).await {
            Ok(p) => break p,
            Err(e) => {
                assert!(t.elapsed() < Duration::from_secs(20), "never reached the hidden peer: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    };
    assert_eq!(reached, hidden.peer_id());
    client.send(hidden.peer_id(), b"hello through the relay".to_vec()).await.unwrap();
    let m = tokio::time::timeout(Duration::from_secs(5), hidden_rx.recv()).await.unwrap().unwrap();
    assert_eq!((m.peer, m.data.as_slice()), (client.peer_id(), &b"hello through the relay"[..]));
    assert_eq!(hidden.info().await.unwrap().relays, vec![relay.peer_id()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn reachability_starts_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let a = node(dir.path(), "a");
    let i = a.info().await.unwrap();
    assert_eq!((i.nat.as_str(), i.external_addrs.len(), i.relays.len()), ("unknown", 0, 0));
}

/// A real run (0.1.4, `net.connect` to a relay address from a dexd that was not yet connected to the relay) answered
/// "oneshot canceled" although the connection came up: dexd's own background dialing (every 3 s) raced the requested
/// dial, and the losing dial's failure was reported to the caller. Two dials at once to the same relayed address are
/// the same race without depending on the clock: both must succeed.
#[tokio::test(flavor = "multi_thread")]
async fn two_dials_at_once_through_a_relay_both_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let (relay, hidden, client) = (node(dir.path(), "relay"), node(dir.path(), "hidden"), node(dir.path(), "client"));
    let relay_addr = addr(&relay).await;
    relay.add_external_address(relay_addr.iter().take(2).collect()).await;
    hidden.dial(relay_addr.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    hidden.reserve_relay(relay_addr.clone()).await.unwrap();
    let t = Instant::now();
    while !hidden.info().await.unwrap().listen_addrs.iter().any(|a| a.to_string().contains("p2p-circuit")) {
        assert!(t.elapsed() < Duration::from_secs(20), "the relay never confirmed the reservation");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // the client has never talked to the relay: these dials have to bring up the relay and the circuit
    let circuit: Multiaddr = format!("{relay_addr}/p2p-circuit/p2p/{}", hidden.peer_id()).parse().unwrap();
    let (a, b) = tokio::join!(client.dial(circuit.clone()), client.dial(circuit));
    assert_eq!(a.expect("the first dial must succeed"), hidden.peer_id());
    assert_eq!(b.expect("the second dial must succeed"), hidden.peer_id());
}

async fn wait_circuit(p: &P2p) {
    let t = Instant::now();
    while !p.info().await.unwrap().listen_addrs.iter().any(|a| a.to_string().contains("p2p-circuit")) {
        assert!(t.elapsed() < Duration::from_secs(20), "the relay never confirmed the reservation");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Found on the real network with a friend's Windows dexd: a private dexd that already held a relayed connection and
/// then obtained its own relay reservation (its first external address) crashed. libp2p-relay 0.22 tells every
/// connection when the node starts or stops offering relay service, including relayed ones, and panics on those.
/// dexd now decides that itself, and a circuit address never turns the service on.
#[tokio::test(flavor = "multi_thread")]
async fn getting_a_relay_reservation_while_holding_a_relayed_connection_does_not_crash() {
    let dir = tempfile::tempdir().unwrap();
    let (relay, hidden, client) = (node(dir.path(), "relay"), node(dir.path(), "hidden"), node(dir.path(), "client"));
    let mut hidden_rx = hidden.take_channels().unwrap().swap;
    let relay_addr = addr(&relay).await;
    relay.add_external_address(relay_addr.iter().take(2).collect()).await;
    hidden.dial(relay_addr.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    hidden.reserve_relay(relay_addr.clone()).await.unwrap();
    wait_circuit(&hidden).await;
    // the client reaches the hidden peer through the relay: it now holds a relayed connection, and has no external address
    let circuit: Multiaddr = format!("{relay_addr}/p2p-circuit/p2p/{}", hidden.peer_id()).parse().unwrap();
    assert_eq!(client.dial(circuit).await.unwrap(), hidden.peer_id());
    // now the client gets its own reservation: its first external address appears
    client.reserve_relay(relay_addr.clone()).await.unwrap();
    wait_circuit(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    // it is still alive and the relayed connection still carries messages
    client.info().await.expect("the client's network task must still be running");
    client.send(hidden.peer_id(), b"still here".to_vec()).await.unwrap();
    let m = tokio::time::timeout(Duration::from_secs(5), hidden_rx.recv()).await.unwrap().unwrap();
    assert_eq!(m.data, b"still here");
    // a node that is only reachable through a relay does not offer relay service itself
    assert!(!client.info().await.unwrap().external_addrs.is_empty());
}

/// A relay that refuses (or later drops) our slot closes the listener behind it. dexd used to ignore that and went on
/// believing the relay carried its connections, so it never asked again and nobody could reach it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_relay_slot_is_not_counted_as_held() {
    let dir = tempfile::tempdir().unwrap();
    // no external address: this peer does not offer to relay
    let (not_a_relay, hidden) = (node(dir.path(), "plain"), node(dir.path(), "hidden"));
    let a = addr(&not_a_relay).await;
    hidden.dial(a.clone()).await.unwrap();
    hidden.reserve_relay(a).await.unwrap();
    let t = Instant::now();
    while !hidden.info().await.unwrap().relays.is_empty() {
        assert!(t.elapsed() < Duration::from_secs(20), "a slot we do not have is still counted");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(hidden.info().await.unwrap().peers.len(), 1, "the connection itself is kept");
}
