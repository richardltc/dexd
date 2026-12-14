//! Checks that a real relay (a dexd with a reachable address) carries a connection between two peers that
//! only know the relay. Starts two throw-away peers on this machine (no wallet, no coins, no coin networks), has
//! both connect to the relay, asks the relay to carry connections for one, and sends a message from the other
//! one through the relay.
//!
//!   cargo run -p dex-net --example relay_check -- <relay address ending in /p2p/<peer id>> [mainnet|testnet|regtest]
//!
//! To use a relay whose port you cannot reach directly, forward it first, e.g.
//!   ssh -N -L 127.0.0.1:17651:127.0.0.1:7651 user@relay-host
//! and give `/ip4/127.0.0.1/tcp/17651/p2p/<relay peer id>`.

use dex_net::{Multiaddr, NetConfig, P2p};
use dex_types::Network;
use std::time::{Duration, Instant};

fn node(dir: &std::path::Path, name: &str, network: Network) -> P2p {
    let mut c = NetConfig::new(network, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join(format!("{name}.key")));
    // an exact topology: nothing connects by itself, nothing is announced to the wider network
    c.dht = false;
    c.target_peers = 0;
    c.mdns = false;
    c.upnp = false;
    c.relay_server = false;
    P2p::start(c).expect("start")
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let relay: Multiaddr = args.next().expect("usage: relay_check <relay address>/p2p/<id> [network]").parse().expect("not a valid address");
    let network = match args.next().as_deref() {
        None | Some("mainnet") => Network::Mainnet,
        Some("testnet") => Network::Testnet,
        Some("regtest") => Network::Regtest,
        Some(other) => panic!("unknown network {other}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (node(dir.path(), "a", network), node(dir.path(), "b", network));
    let mut a_in = a.take_channels().unwrap();
    println!("A = {}\nB = {}", a.peer_id(), b.peer_id());

    let t = Instant::now();
    let relay_id = a.dial(relay.clone()).await.expect("A cannot connect to the relay");
    b.dial(relay.clone()).await.expect("B cannot connect to the relay");
    println!("ok   both connected to the relay {relay_id} in {:?}", t.elapsed());

    a.reserve_relay(relay.clone()).await.expect("the relay refused A's reservation request");
    // the reservation is answered asynchronously: wait until A lists the relay's circuit address
    let t = Instant::now();
    let circuit = loop {
        let info = a.info().await.unwrap();
        if let Some(addr) = info.listen_addrs.iter().find(|x| x.to_string().contains("p2p-circuit")) {
            break addr.clone();
        }
        assert!(t.elapsed() < Duration::from_secs(20), "FAIL the relay never confirmed a reservation for A (does it run with relay = true and a confirmed external address?)");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    println!("ok   the relay reserved a slot for A in {:?}: {circuit}", t.elapsed());

    // B reaches A through the relay: the relay's address, then the circuit, then A
    let via: Multiaddr = format!("{}/p2p-circuit/p2p/{}", relay, a.peer_id()).parse().unwrap();
    let t = Instant::now();
    let reached = b.dial(via).await.expect("FAIL B could not reach A through the relay");
    assert_eq!(reached, a.peer_id());
    println!("ok   B connected to A through the relay in {:?}", t.elapsed());

    b.send(a.peer_id(), b"hello through the relay".to_vec()).await.expect("FAIL the message was not delivered");
    let got = tokio::time::timeout(Duration::from_secs(10), a_in.swap.recv()).await.expect("A heard nothing").expect("channel closed");
    assert_eq!(got.data, b"hello through the relay");
    assert_eq!(got.peer, b.peer_id());
    println!("ok   a message went B -> relay -> A and was acknowledged");

    // does the direct connection come afterwards (hole punching)? Only reported: on one machine behind a tunnel it need not.
    tokio::time::sleep(Duration::from_secs(10)).await;
    for p in b.info().await.unwrap().peers.iter().filter(|p| p.peer_id == a.peer_id()) {
        println!("info B's connection to A: {}", p.address);
    }
    println!("done");
}
