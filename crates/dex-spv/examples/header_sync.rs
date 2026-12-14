//! Syncs one coin's whole header chain from its checkpoint (or genesis) against live peers found through the
//! coin's DNS seeds, checking every header's proof of work and every difficulty change on the way. A real-network
//! check of a coin's parameters (magic bytes, ports, handshake, hashing, retarget rule).
//!
//!   cargo run --release -p dex-spv --example header_sync -- BTC [mainnet] [max seconds]
//!
//! Reads nothing from your wallet and writes only a temporary header file.

use dex_spv::sync::{self, SyncConfig};
use dex_types::{CoinId, Network};
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let mut a = std::env::args().skip(1);
    let coin: CoinId = a.next().expect("usage: header_sync COIN [network] [max seconds]").parse().expect("unknown coin");
    let network: Network = a.next().map_or(Network::Mainnet, |n| n.parse().expect("unknown network"));
    let max = Duration::from_secs(a.next().map_or(1800, |s| s.parse().expect("seconds")));
    let params = dex_chain::params(coin, network).expect("this coin has no parameters on that network");
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("headers.bin");
    let cfg = SyncConfig { cache_path: Some(cache.clone()), ..SyncConfig::for_network(network) };
    println!("{coin} {network}: magic {:02x?}, genesis {}, checkpoint {:?}", params.magic, hex(&params.genesis_hash), params.checkpoints.last().map(|c| c.0));
    let handle = sync::spawn(params, cfg);
    let start = Instant::now();
    let mut last_print = Instant::now() - Duration::from_secs(10);
    loop {
        let s = handle.status();
        if last_print.elapsed() >= Duration::from_secs(5) {
            println!("{:>5}s  {:<10} peers {:<2} height {:>8} / {:>8}  warnings {:?}", start.elapsed().as_secs(), s.state, s.peers, s.tip_height, s.peer_height, s.warnings);
            last_print = Instant::now();
        }
        if s.state == "synced" && s.tip_height > 0 && s.tip_height + 2 >= s.peer_height {
            let (h, hash, time) = handle.tip();
            println!("DONE in {:?}: tip {h} hash {} time {time}", start.elapsed(), hex(&hash));
            break;
        }
        if start.elapsed() > max {
            let (h, hash, _) = handle.tip();
            println!("TIMEOUT after {max:?}: tip {h} hash {}", hex(&hash));
            std::process::exit(1);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // the saved headers (what a restart would continue from)
    tokio::time::sleep(Duration::from_secs(8)).await;
    println!("header file: {} bytes", std::fs::metadata(&cache).map_or(0, |m| m.len()));
}

/// A hash in the usual display order (reversed).
fn hex(h: &[u8; 32]) -> String {
    h.iter().rev().map(|b| format!("{b:02x}")).collect()
}
