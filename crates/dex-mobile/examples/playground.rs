//! A small dexd world of test coins on this computer, for trying the phone app's swaps on an emulator or a real phone:
//! bitcoind and litecoind on regtest, a dexd that offers Bitcoin for Litecoin, and two dexds that watch swaps. Blocks are
//! made every few seconds. See docs/spec/09-phone-swaps.md, "Trying it".
//!
//!   BITCOIND=/path/to/bitcoind LITECOIND=/path/to/litecoind cargo run -p dex-mobile --example playground
//!
//! It listens on this computer only, unless `LISTEN` gives this computer's address on the home network, so that a phone on
//! the same Wi-Fi can reach it. The coins are worthless and the nodes' control ports are never opened to the network.
//!
//! Then type `pay LTC <address>` to give the phone test coins or `quit`.

use dex_node::{Node, NodeSettings, WatchSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;
use std::collections::HashMap;
use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

const PORT: u16 = 29200;
const OWNER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const NOBODY_WORDS: &str = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";

fn mine(d: &Daemon, n: u32, to: &str) {
    d.rpc("generatetoaddress", json!([n, to]));
}

#[tokio::main]
async fn main() {
    let (Ok(bitcoind), Ok(litecoind)) = (std::env::var("BITCOIND"), std::env::var("LITECOIND")) else {
        eprintln!("set BITCOIND and LITECOIND");
        return;
    };
    let every = std::env::var("BLOCK_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    let listen: std::net::Ipv4Addr = std::env::var("LISTEN").map_or(std::net::Ipv4Addr::LOCALHOST, |l| l.parse().expect("LISTEN is an IPv4 address"));
    let bind = format!("-bind={listen}");
    let args = ["-listen=1", bind.as_str(), "-disablewallet"];
    let btc = Daemon::start(&bitcoind, "PLAYBTC", PORT, &args);
    let ltc = Daemon::start(&litecoind, "PLAYLTC", PORT + 10, &[&args[..], &["-vbparams=mweb:-2:-2"]].concat());
    let connect = HashMap::from([(CoinId::Btc, vec![(listen, btc.p2p_port).into()]), (CoinId::Ltc, vec![(listen, ltc.p2p_port).into()])]);
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut nodes = Vec::new();
    for (i, d) in dirs.iter().enumerate() {
        let store = Arc::new(Store::open(&d.path().join("dexd.redb")).unwrap());
        let keystore = Keystore::new(d.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
        let node = Node::new(NodeSettings { data_dir: d.path().into(), rpc_listen: String::new(), network: Network::Regtest }, keystore, store);
        node.start_chains(&[CoinId::Btc, CoinId::Ltc], &connect);
        node.configure_watch(WatchSettings { serve: i > 0, ..Default::default() });
        let mut net = dex_net::NetConfig::new(Network::Regtest, vec![format!("/ip4/{listen}/tcp/{}", PORT + 20 + i as u16).parse().unwrap()], d.path().join("p2p.key"));
        net.target_peers = 0;
        net.mdns = false;
        node.start_p2p(net).unwrap();
        node.start_watch().await;
        nodes.push(node);
    }
    let owner = nodes[0].clone();
    for i in 1..3 {
        owner.net_connect(format!("{listen}:{}", PORT + 20 + i)).await.unwrap();
    }
    owner.wallet_restore("playground".into(), OWNER_WORDS.into()).await.unwrap();
    owner.start_swaps().await;
    owner.start_orders().await;
    owner.allow_lock_first(true);
    let nobody = dex_wallet::Wallet::from_words(NOBODY_WORDS).unwrap();
    let to = [CoinId::Btc, CoinId::Ltc].map(|c| nobody.receive_address(c, Network::Regtest, 0).unwrap());
    mine(&btc, 20, &owner.wallet_new_address(CoinId::Btc).await.unwrap().address);
    mine(&btc, 101, &to[0]);
    // a stock to pay from, made at once: regtest halves what a block earns every 150 blocks
    mine(&ltc, 100, &owner.wallet_new_address(CoinId::Ltc).await.unwrap().address);
    mine(&ltc, 101, &to[1]);
    while [CoinId::Btc, CoinId::Ltc].iter().any(|c| owner.wallet_balance(Some(*c)).is_ok_and(|b| b[0].confirmed_units == 0)) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // 100 BTC on offer at 50 LTC each
    owner.orders_create("BTC-LTC".into(), "sell".into(), "100".into(), "50".into(), Some("0.001".into()), None).await.unwrap();
    println!("ports: {} {} {} {} {}", btc.p2p_port, ltc.p2p_port, PORT + 20, PORT + 21, PORT + 22);
    println!("ready");

    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    // the app's "Get test coins" button sends one such line
    let faucet = tokio::net::TcpListener::bind((listen, PORT + 30)).await.unwrap();
    let asked = tell.clone();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        loop {
            let Ok((from, _)) = faucet.accept().await else { continue };
            let mut line = String::new();
            let _ = tokio::time::timeout(Duration::from_secs(5), from.take(200).read_to_string(&mut line)).await;
            if line.starts_with("pay ") {
                let _ = asked.send(line);
            }
        }
    });
    std::thread::spawn(move || std::io::stdin().lock().lines().map_while(Result::ok).for_each(|l| drop(tell.send(l))));
    let mut last = String::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(every), told.recv()).await {
            Ok(Some(line)) => match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                ["pay", coin, address] => {
                    let (coin, amount) = if *coin == "BTC" { (CoinId::Btc, "1") } else { (CoinId::Ltc, "50") };
                    match owner.wallet_send(coin, address.to_string(), amount.into(), None, false).await {
                        Ok(_) => println!("paid {amount} {coin} to {address}"),
                        Err(e) => println!("not paid: {}", e.message),
                    }
                }
                ["quit"] => break,
                _ => println!("pay LTC <address> | quit"),
            },
            Ok(None) => tokio::time::sleep(Duration::from_secs(every)).await,
            Err(_) => {}
        }
        mine(&btc, 1, &to[0]);
        mine(&ltc, 1, &to[1]);
        let now: Vec<_> = owner.swaps_list().unwrap_or_default().iter().map(|s| format!("{} {}", &s.swap_id[..8], s.state)).collect();
        let now = format!("owner: {now:?}; watching: {:?}", nodes[1..].iter().map(|n| n.watch_status().swaps).collect::<Vec<_>>());
        if now != last {
            println!("{now}");
            last = now;
        }
    }
}
