//! End-to-end test connecting a gateway client (`GatewayChainBackend` + `HttpGatewayClient` +
//! `GatewaySwapTransport`) to two live `dex-gateway` servers over localhost HTTP JSON-RPC.

use std::sync::Arc;

use bitcoin::ScriptBuf;
use dex_chain::{OutPoint, Tx, TxIn, TxOut, Txid, params};
use dex_gateway::server::{GatewayState, serve};
use dex_spv::ChainBackend;
use dex_spv::header::{Block, BlockHeader, merkle_root};
use dex_swap::SwapMessage;
use dex_swap::exec::SwapTransport;
use dex_types::{Amount, CoinId, Network};

mod client;
use client::backend::GatewayChainBackend;
use client::rpc_client::HttpGatewayClient;
use client::transport::GatewaySwapTransport;

fn coinbase(script: ScriptBuf, value: u64, tag: u8) -> Tx {
    Tx {
        version: 1,
        time: None,
        inputs: vec![TxIn {
            prev: OutPoint { txid: Txid([0; 32]), vout: u32::MAX },
            script_sig: ScriptBuf::from_bytes(vec![tag, 0x01]),
            sequence: u32::MAX,
            witness: Vec::new(),
        }],
        outputs: vec![TxOut { value: Amount(value), script_pubkey: script }],
        lock_time: 0,
    }
}

fn spend(prev: OutPoint, script: ScriptBuf, value: u64) -> Tx {
    Tx {
        version: 1,
        time: None,
        inputs: vec![TxIn { prev, script_sig: ScriptBuf::new(), sequence: u32::MAX, witness: Vec::new() }],
        outputs: vec![TxOut { value: Amount(value), script_pubkey: script }],
        lock_time: 0,
    }
}

#[tokio::test]
async fn mobile_verifies_utxos_spends_quorum_and_relays_over_live_gateways() {
    let ltc = params::params(CoinId::Ltc, Network::Regtest).unwrap();
    let script_a = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0a]);
    let script_b = ScriptBuf::from_bytes(vec![0x51, 0x01, 0x0b]);

    let cb1 = coinbase(script_a.clone(), 100_000, 1);
    let cb1_out = OutPoint { txid: cb1.txid(ltc), vout: 0 };
    let tx1 = spend(cb1_out, script_b.clone(), 95_000);
    let root = merkle_root(&[cb1.txid(ltc).0, tx1.txid(ltc).0]).unwrap();
    let hdr = BlockHeader {
        version: 1,
        prev: [0; 32],
        merkle_root: root,
        time: 1_700_000_000,
        bits: 0x207fffff,
        nonce: 0,
        accumulator: None,
    };
    let blk = Block { header: hdr.clone(), txs: vec![cb1, tx1.clone()], trailer: Vec::new() };

    let gw1_state = GatewayState::new(Network::Regtest);
    let gw2_state = GatewayState::new(Network::Regtest);
    gw1_state.indexes.write().unwrap().get_mut(&CoinId::Ltc).unwrap().apply_block(1, &blk).unwrap();
    gw2_state.indexes.write().unwrap().get_mut(&CoinId::Ltc).unwrap().apply_block(1, &blk).unwrap();

    let (h1, addr1) = serve(gw1_state, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let (h2, addr2) = serve(gw2_state, "127.0.0.1:0".parse().unwrap()).await.unwrap();

    let c1 = Arc::new(HttpGatewayClient::new("gw1", addr1, Network::Regtest));
    let c2 = Arc::new(HttpGatewayClient::new("gw2", addr2, Network::Regtest));

    let backend = GatewayChainBackend::new(CoinId::Ltc, ltc, vec![c1.clone(), c2.clone()], false);
    backend.insert_header(1, hdr);

    // 1. Multi-gateway tip quorum succeeds when both gateways agree.
    let tip = backend.tip().await.expect("quorum tip agreed");
    assert_eq!(tip.height, 1);
    assert!(!backend.status().swaps_paused);

    // 2. UTXO query verifies Merkle inclusion proof locally.
    let utxos = backend.utxos(&[script_b]).await.expect("verified utxos");
    assert_eq!(utxos.len(), 1);
    assert_eq!(utxos[0].value, Amount(95_000));
    assert_eq!(utxos[0].confirmations, 1);

    // 3. spend_of query verifies Merkle inclusion proof locally.
    let seen = backend.spend_of(&cb1_out).await.expect("spend query").expect("spend found");
    assert_eq!(seen.tx.txid(ltc), tx1.txid(ltc));

    // 4. Broadcast sends signed raw tx to gateway and returns matching txid.
    let broadcast_txid = backend.broadcast(&tx1).await.expect("broadcast accepted");
    assert_eq!(broadcast_txid, tx1.txid(ltc));

    // 5. Relay transport sends v1 CBOR message to both live gateways.
    let transport = GatewaySwapTransport::new("mobile-test", vec![c1, c2]);
    let swap_id = [0xab; 32];
    transport.send(&swap_id, SwapMessage::Ack { swap_id }).await;

    h1.stop().unwrap();
    h2.stop().unwrap();
}
