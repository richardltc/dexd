//! Downloads a few real blocks from live peers and parses them (every transaction, and the check that the
//! transactions hash to the header's merkle root). A real-network check of a coin's transaction format.
//!
//!   cargo run --release -p dex-spv --example block_check -- BTC [mainnet] [<block hash to start after>] [count]
//!
//! With no hash it starts after the genesis block (tiny blocks); give a recent hash to read busy, modern ones.
//! Reads blocks only: nothing is sent except the standard handshake and block requests.

use dex_chain::params::Hash32;
use dex_spv::Peer;
use dex_types::{CoinId, Network};
use std::time::Duration;

fn parse_hash(s: &str) -> Hash32 {
    let mut b: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex")).collect();
    b.reverse();
    b.try_into().unwrap()
}

#[tokio::main]
async fn main() {
    let mut a = std::env::args().skip(1);
    let coin: CoinId = a.next().expect("usage: block_check COIN [network] [hash] [count]").parse().expect("unknown coin");
    let network: Network = a.next().map_or(Network::Mainnet, |n| n.parse().expect("unknown network"));
    let params = dex_chain::params(coin, network).expect("no parameters for that network");
    let start = a.next().filter(|h| !h.is_empty()).map_or(params.genesis_hash, |h| parse_hash(&h));
    let count: usize = a.next().map_or(5, |c| c.parse().expect("count"));

    let mut peer = None;
    for seed in params.dns_seeds {
        let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((*seed, params.default_port))).await else { continue };
        for addr in addrs.take(6) {
            match Peer::connect(addr, params, Duration::from_secs(8)).await {
                Ok(p) => {
                    println!("connected to {addr}: {} (protocol {}, height {})", p.info.user_agent, p.info.version, p.info.start_height);
                    peer = Some(p);
                    break;
                }
                Err(e) => println!("{addr}: {e}"),
            }
        }
        if peer.is_some() {
            break;
        }
    }
    let mut peer = peer.expect("no peer answered");
    let headers = peer.get_headers(&[start]).await.expect("getheaders");
    println!("{} headers follow the starting block", headers.len());
    let (mut txs, mut bytes_in) = (0usize, 0usize);
    for h in headers.iter().take(count) {
        let block = peer.get_block(h.hash()).await.expect("block");
        let ins: usize = block.txs.iter().map(|t| t.inputs.len()).sum();
        let outs: usize = block.txs.iter().map(|t| t.outputs.len()).sum();
        println!("ok  block {} : {} transactions, {ins} inputs, {outs} outputs, merkle root matches", h.hash().iter().rev().map(|b| format!("{b:02x}")).collect::<String>(), block.txs.len());
        txs += block.txs.len();
        bytes_in += block.txs.iter().map(|t| t.serialize(params).len()).sum::<usize>();
    }
    println!("done: {txs} transactions ({bytes_in} bytes) parsed and merkle-checked");
}
