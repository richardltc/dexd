//! Proposals from strangers: whatever arrives is checked before it can reach the user or the wallet.
//! No coin daemon is needed; the chains are enabled but never reachable.

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_swap::{Key33, Proposal, SwapMessage, msg};
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore};
use std::collections::HashMap;
use std::sync::Arc;

const G: [u8; 33] = [0x02, 0x79, 0xBE, 0x66, 0x7E, 0xF9, 0xDC, 0xBB, 0xAC, 0x55, 0xA0, 0x62, 0x95, 0xCE, 0x87, 0x0B, 0x07, 0x02, 0x9B, 0xFC, 0xDB, 0x2D, 0xCE, 0x28, 0xD9, 0x59, 0xF2, 0x81, 0x5B, 0x16, 0xF8, 0x17, 0x98];

fn node() -> (Arc<Node>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let dead = ([127, 0, 0, 1], 1).into();
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![dead]), (CoinId::Rdd, vec![dead])]));
    (node, dir)
}

fn proposal(n: u8) -> Proposal {
    Proposal { swap_id: [n; 32], order_id: [2; 32], coin_a: CoinId::Ltc, coin_b: CoinId::Rdd, amount_a: 1_000, amount_b: 5_000, taker_recipient_pk_a: Key33(G), taker_refund_pk_b: Key33(G) }
}

fn hex_of(m: &SwapMessage) -> String {
    msg::encode(m).unwrap().iter().map(|b| format!("{b:02x}")).collect()
}

async fn code(node: &Arc<Node>, m: SwapMessage) -> Option<ErrorCode> {
    node.swaps_receive(hex_of(&m)).await.err().map(|e| e.code)
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_proposals_never_reach_the_user() {
    let (node, _dir) = node();
    assert_eq!(code(&node, SwapMessage::Propose(proposal(1))).await, None, "a good proposal is queued");
    assert_eq!(node.swaps_proposals().len(), 1);

    let bad = |f: &dyn Fn(&mut Proposal)| {
        let mut p = proposal(9);
        f(&mut p);
        SwapMessage::Propose(p)
    };
    let invalid = Some(ErrorCode::InvalidSwapMessage);
    assert_eq!(code(&node, bad(&|p| p.amount_a = 0)).await, invalid);
    assert_eq!(code(&node, bad(&|p| p.amount_b = 0)).await, invalid);
    assert_eq!(code(&node, bad(&|p| p.coin_b = p.coin_a)).await, invalid);
    assert_eq!(code(&node, bad(&|p| p.taker_recipient_pk_a = Key33([0; 33]))).await, invalid);
    assert_eq!(code(&node, bad(&|p| p.taker_refund_pk_b = Key33([4; 33]))).await, invalid);
    // a coin this dexd does not run
    assert_eq!(code(&node, bad(&|p| p.coin_b = CoinId::Divi)).await, Some(ErrorCode::SwapNotPossible));
    assert_eq!(node.swaps_proposals().len(), 1, "none of the bad ones was queued");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_proposals_is_capped() {
    let (node, _dir) = node();
    for n in 0..64u8 {
        assert_eq!(code(&node, SwapMessage::Propose(proposal(n))).await, None);
    }
    assert_eq!(code(&node, SwapMessage::Propose(proposal(200))).await, Some(ErrorCode::SwapNotPossible));
    assert_eq!(node.swaps_proposals().len(), 64);
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_for_unknown_swaps_and_garbage_are_refused() {
    let (node, _dir) = node();
    // an Accept, Ack or Abort for a swap we never had
    for m in [SwapMessage::Ack { swap_id: [7; 32] }, SwapMessage::Abort { swap_id: [7; 32], reason_code: 1, message: "x".into() }] {
        assert!(code(&node, m).await.is_some());
    }
    for text in ["", "zz", "00", "8201", &"ab".repeat(70_000)] {
        assert_eq!(node.swaps_receive(text.into()).await.unwrap_err().code, ErrorCode::InvalidSwapMessage, "{text:.20}");
    }
    assert!(node.swaps_proposals().is_empty());
}
