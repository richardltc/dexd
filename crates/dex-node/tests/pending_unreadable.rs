//! The payments a wallet has signed but not yet seen settle are saved, and their coins are reserved. If that list cannot
//! be read, dexd must refuse to pay or fund a swap on that coin (it could spend the reserved coins twice), say so on the
//! balance, and never overwrite the saved list. Other coins carry on as before.

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_types::{Amount, CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore, Wallet};
use std::collections::HashMap;
use std::sync::Arc;

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

async fn check(saved: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    store.set_meta("pending.LTC", saved).unwrap();
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store.clone());
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let dest = w.receive_address(CoinId::Ltc, Network::Regtest, 3).unwrap();

    for dry_run in [true, false] {
        let e = node.wallet_send(CoinId::Ltc, dest.clone(), "1".into(), None, dry_run).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Storage, "dry_run={dry_run}: {}", e.message);
        assert!(e.message.contains("cannot read the LTC payments"), "{}", e.message);
    }
    // funding a swap is refused the same way
    let script = dex_chain::Address::parse(&dest, dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap()).unwrap().script_pubkey();
    let e = node.fund_script(CoinId::Ltc, script, Amount(100_000)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Storage, "{}", e.message);
    // the balance says so
    let b = &node.wallet_balance(Some(CoinId::Ltc)).unwrap()[0];
    assert!(b.warnings.iter().any(|w| w.contains("cannot read the LTC payments")), "{:?}", b.warnings);
    // rebroadcasting leaves it alone, and nothing overwrote the saved list
    node.rebroadcast_pending().await;
    assert_eq!(store.get_meta("pending.LTC").unwrap().as_deref(), Some(saved), "the saved list must stay exactly as it was");
    // another coin is not affected: it gets as far as the usual check (its wallet is still being read)
    let rdd = w.receive_address(CoinId::Rdd, Network::Regtest, 3).unwrap();
    assert_eq!(node.wallet_send(CoinId::Rdd, rdd, "1".into(), None, true).await.unwrap_err().code, ErrorCode::WalletScanning);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_list_cut_short_stops_payments_on_that_coin() {
    check(&[40, 0, 0, 0, 1, 2, 3]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_list_with_an_unreadable_transaction_stops_payments_on_that_coin() {
    check(&[4, 0, 0, 0, 0xde, 0xad, 0xbe, 0xef]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_readable_pending_list_still_loads() {
    let p = dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap();
    let tx = dex_chain::Tx { version: 2, time: None, inputs: vec![dex_chain::TxIn { prev: dex_chain::OutPoint { txid: dex_chain::Txid([7; 32]), vout: 1 }, script_sig: bitcoin::ScriptBuf::new(), sequence: 0xffff_fffd, witness: vec![] }], outputs: vec![dex_chain::TxOut { value: Amount(50_000), script_pubkey: bitcoin::ScriptBuf::new() }], lock_time: 0 };
    let raw = tx.serialize(p);
    let mut saved = (raw.len() as u32).to_le_bytes().to_vec();
    saved.extend_from_slice(&raw);

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    store.set_meta("pending.LTC", &saved).unwrap();
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store.clone());
    node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()])]));
    node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();
    let pending: Vec<_> = node.wallet_transactions(CoinId::Ltc, None, None).unwrap().into_iter().filter(|t| t.status == "pending").collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].txid, tx.txid(p).to_string());
    assert!(node.wallet_balance(Some(CoinId::Ltc)).unwrap()[0].warnings.iter().all(|w| !w.contains("cannot read")));
    let dest = Wallet::from_words(WORDS).unwrap().receive_address(CoinId::Ltc, Network::Regtest, 3).unwrap();
    assert_eq!(node.wallet_send(CoinId::Ltc, dest, "1".into(), None, true).await.unwrap_err().code, ErrorCode::WalletScanning, "past the pending check");
}
