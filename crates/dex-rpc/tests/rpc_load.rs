//! The RPC port under load: many clients at once, a flood of wrong tokens, idle and half-finished connections, and a
//! huge request. Real calls must keep working, quickly, through all of it. Prints timings (run with `--nocapture`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dex_rpc::client::{self, ClientError};
use dex_rpc::{Node, NodeSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use serde_json::{Value, json};

const TOKEN: &str = "test-token";

struct Harness {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    _handle: jsonrpsee::server::ServerHandle,
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let settings = NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest };
    let node = Node::new(settings, keystore, store);
    let (handle, addr) = dex_rpc::serve(node, "127.0.0.1:0".parse().unwrap(), TOKEN.into()).await.unwrap();
    Harness { _dir: dir, addr, _handle: handle }
}

const METHODS: [&str; 3] = ["wallet.status", "coins.list", "node.methods"];

/// Runs `clients` threads, each making `calls` calls with `token`; returns each call's result and how long it took.
fn hammer(addr: SocketAddr, token: &'static str, clients: usize, calls: usize) -> Vec<(Result<Value, ClientError>, Duration)> {
    let threads: Vec<_> = (0..clients)
        .map(|c| {
            std::thread::spawn(move || {
                (0..calls)
                    .map(|i| {
                        let t = Instant::now();
                        let r = client::call(addr, token, METHODS[(c + i) % METHODS.len()], json!({}));
                        (r, t.elapsed())
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
}

fn percentile(v: &mut [Duration], p: f64) -> Duration {
    v.sort();
    v[((v.len() as f64 * p) as usize).min(v.len() - 1)]
}

fn report(what: &str, results: &[(Result<Value, ClientError>, Duration)]) -> (usize, Duration) {
    let ok = results.iter().filter(|(r, _)| r.is_ok()).count();
    let mut times: Vec<Duration> = results.iter().map(|(_, d)| *d).collect();
    let p99 = percentile(&mut times, 0.99);
    println!("{what}: {ok}/{} ok, median {:?}, p99 {p99:?}, slowest {:?}", results.len(), percentile(&mut times, 0.5), times.last().unwrap());
    for (r, _) in results.iter().filter(|(r, _)| r.is_err()).take(3) {
        println!("   a failure: {}", r.as_ref().unwrap_err());
    }
    (ok, p99)
}

#[tokio::test(flavor = "multi_thread")]
async fn many_clients_at_once_all_get_answers() {
    let h = start().await;
    let addr = h.addr;
    // up to 64 clients at the same moment (far more than one person's programs) must all be answered, quickly
    for clients in [16, 64] {
        let results = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, clients, 40)).await.unwrap();
        let (ok, p99) = report(&format!("{clients} clients x 40 calls"), &results);
        assert_eq!(ok, results.len(), "{clients} clients: some calls failed");
        assert!(p99 < Duration::from_secs(3), "{clients} clients: the slowest 1% took {p99:?}");
    }
}

/// Past the server's limit on open connections (about 100) a client is told so plainly (HTTP 429) and may try again:
/// nothing hangs, crashes or answers wrongly, and everything works again as soon as the crowd is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_beyond_the_limit_is_told_to_wait_and_dexd_recovers() {
    let h = start().await;
    let addr = h.addr;
    let results = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, 256, 40)).await.unwrap();
    let (ok, p99) = report("256 clients x 40 calls", &results);
    let refused = results.iter().filter(|(r, _)| matches!(r, Err(ClientError::Protocol(m)) if m.contains("429") && m.contains("Too many connections"))).count();
    assert_eq!(ok + refused, results.len(), "every call must either be answered or be told to wait (429); nothing else");
    assert!(ok > 0, "no call at all was answered");
    assert!(p99 < Duration::from_secs(5), "even refusals must be quick, the slowest 1% took {p99:?}");
    println!("answered {ok}, told to wait {refused}");
    let after = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, 8, 20)).await.unwrap();
    let (ok_after, _) = report("after the crowd", &after);
    assert_eq!(ok_after, after.len(), "dexd did not recover after the crowd");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_wrong_tokens_does_not_slow_real_calls() {
    let h = start().await;
    let addr = h.addr;
    let flood = std::thread::spawn(move || hammer(addr, "wrong", 32, 100));
    let good = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, 4, 100)).await.unwrap();
    let bad = flood.join().unwrap();
    assert!(bad.iter().all(|(r, _)| matches!(r, Err(ClientError::Unauthorized) | Err(ClientError::Connect(_)))), "a wrong token must never get through");
    let (ok, p99) = report("real calls during a flood of wrong tokens", &good);
    assert_eq!(ok, good.len());
    assert!(p99 < Duration::from_secs(3), "the slowest 1% took {p99:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_and_half_finished_connections_do_not_lock_out_real_calls() {
    let h = start().await;
    let addr = h.addr;
    let mut held = Vec::new();
    // 150 connections that send nothing, and 50 that start a request and never finish it
    for _ in 0..150 {
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            held.push(s);
        }
    }
    for _ in 0..50 {
        if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            let _ = s.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\n\r\n{\"jsonrpc\"");
            held.push(s);
        }
    }
    println!("holding {} connections open", held.len());
    let results = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, 1, 20)).await.unwrap();
    let (ok, _) = report("20 real calls while those are held", &results);
    drop(held);
    // and once they are gone, everything is back to normal
    let after = tokio::task::spawn_blocking(move || hammer(addr, TOKEN, 1, 20)).await.unwrap();
    let (ok_after, _) = report("20 real calls after they closed", &after);
    assert_eq!(ok_after, 20, "dexd did not recover after the idle connections closed");
    assert_eq!(ok, 20, "real calls were refused while idle connections were held open");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_request_is_refused_and_dexd_carries_on() {
    let h = start().await;
    let addr = h.addr;
    let r = tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let junk = vec![b'a'; 64 * 1024 * 1024];
        let head = format!("POST / HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", junk.len());
        let _ = s.write_all(head.as_bytes());
        let _ = s.write_all(&junk); // may fail part-way once dexd closes: that is the right answer
        let mut reply = Vec::new();
        let _ = s.read_to_end(&mut reply);
        String::from_utf8_lossy(&reply[..reply.len().min(40)]).to_string()
    })
    .await
    .unwrap();
    println!("reply to a 64 MB request: {r:?}");
    assert!(!r.contains(" 200 "), "a 64 MB request must not be accepted");
    let ok = tokio::task::spawn_blocking(move || client::call(addr, TOKEN, "wallet.status", json!({}))).await.unwrap();
    assert!(ok.is_ok(), "dexd stopped answering after a huge request: {ok:?}");
}
