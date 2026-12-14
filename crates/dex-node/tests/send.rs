//! wallet.send against a real litecoind on regtest, through the node API.
//!
//!   LITECOIND=~/.boxwallet/litecoind cargo test -p dex-node --test send -- --ignored

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore, Wallet};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(90) {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND"]
async fn send_dry_run_real_and_pending() {
    let Ok(binary) = std::env::var("LITECOIND") else {
        eprintln!("LITECOIND is not set: skipping");
        return;
    };
    let daemon = Daemon::start(&binary, "SEND", 28710, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let addr = ([127, 0, 0, 1], daemon.p2p_port).into();
    node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![addr])]));

    // a locked wallet cannot do any of this
    assert_eq!(node.wallet_balance(None).unwrap_err().code, ErrorCode::WalletLocked);
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();

    let a = node.wallet_new_address(CoinId::Ltc).await.unwrap();
    let b = node.wallet_new_address(CoinId::Ltc).await.unwrap();
    assert_ne!(a.address, b.address, "an address is never handed out twice");
    assert_eq!((a.index, b.index), (0, 1));

    daemon.rpc("generatetoaddress", json!([1, a.address]));
    daemon.rpc("generatetoaddress", json!([105, a.address]));
    wait_for("the wallet to see 106 blocks", || node.wallet_balance(Some(CoinId::Ltc)).map(|v| !v[0].scanning && v[0].scanned_height == Some(106)).unwrap_or(false)).await;
    let bal = node.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
    assert_eq!(bal.confirmed_units, 7 * 50 * 100_000_000, "blocks 1-7 have 100 confirmations at height 106");
    assert_eq!(bal.immature_units, 99 * 50 * 100_000_000);

    let dest = Wallet::from_words(WORDS).unwrap().receive_address(CoinId::Ltc, Network::Regtest, 97).unwrap();

    // refusals come with codes
    let e = node.wallet_send(CoinId::Ltc, "not-an-address".into(), "1".into(), None, false).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidAddress);
    let e = node.wallet_send(CoinId::Ltc, dest.clone(), "1.123456789".into(), None, false).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidAmount);
    let e = node.wallet_send(CoinId::Ltc, dest.clone(), "100000".into(), None, false).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InsufficientFunds);

    // a dry run changes nothing
    let dry = node.wallet_send(CoinId::Ltc, dest.clone(), "10".into(), None, true).await.unwrap();
    assert!(dry.dry_run && dry.broadcast_peers == 0 && dry.fee_units > 0);
    assert!(dry.summary.starts_with("Sends 10.0 LTC to "), "{}", dry.summary);
    assert_eq!(daemon.rpc("getrawmempool", json!([])).as_array().unwrap().len(), 0);
    assert!(node.wallet_transactions(CoinId::Ltc, None, None).unwrap().iter().all(|t| t.status == "confirmed"));

    // the real thing
    let sent = node.wallet_send(CoinId::Ltc, dest.clone(), "10".into(), None, false).await.unwrap();
    assert!(sent.broadcast_peers >= 1, "{sent:?}");
    assert_eq!(sent.amount_units, 10 * 100_000_000);
    assert_eq!(sent.amount_units + sent.fee_units + sent.change_units, 50 * 100_000_000, "one 50 LTC coin in, three parts out");
    wait_for("the node to take the payment", || daemon.rpc("getrawmempool", json!([])).as_array().unwrap().iter().any(|v| v.as_str() == Some(&sent.txid))).await;

    // before it confirms: pending, its coin is reserved, the change shows as unconfirmed
    let pending = node.wallet_transactions(CoinId::Ltc, None, None).unwrap();
    assert_eq!((pending[0].status.as_str(), pending[0].direction.as_str(), pending[0].txid.as_str()), ("pending", "sent", sent.txid.as_str()));
    let bal = node.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
    assert_eq!(bal.unconfirmed_units, sent.change_units);
    assert_eq!(bal.confirmed_units, 6 * 50 * 100_000_000, "the spent coin is reserved");

    // a second send cannot reuse the reserved coin: 7 coins (350) were mature, one is reserved, so only 300 are spendable; 310 would need the reserved one
    let second = node.wallet_send(CoinId::Ltc, dest.clone(), "310".into(), None, false).await.unwrap_err();
    assert_eq!(second.code, ErrorCode::InsufficientFunds, "{}", second.message);

    // mined: confirmed, no longer pending, balance settled
    daemon.rpc("generatetoaddress", json!([1, b.address]));
    wait_for("the payment to confirm", || node.wallet_transactions(CoinId::Ltc, None, None).map(|t| t.iter().any(|t| t.status == "confirmed" && t.txid == sent.txid)).unwrap_or(false)).await;
    node.rebroadcast_pending().await;
    let bal = node.wallet_balance(Some(CoinId::Ltc)).unwrap().remove(0);
    assert_eq!(bal.unconfirmed_units, 0);
    let all = node.wallet_transactions(CoinId::Ltc, None, None).unwrap();
    assert!(all.iter().all(|t| t.status == "confirmed"), "nothing is pending any more");
    let t = all.iter().find(|t| t.txid == sent.txid).unwrap();
    // the destination (address 97) is beyond the watched gap, so only the change comes back: it is an outgoing payment
    assert_eq!((t.direction.as_str(), t.confirmations, t.txid.as_str()), ("sent", 1, sent.txid.as_str()));
    assert!(t.net.starts_with('-'), "{}", t.net);
}
