//! Real-daemon regtest proof for `dex-gateway`:
//! indexes real `litecoind` and `reddcoind` blocks into `GatewayState`, executes a real HTLC claim
//! on `reddcoind`, lets `Watchtower` automatically complete the user's pre-signed LTC claim from
//! the revealed secret, and confirms real `litecoind` accepts and mines it.
//!
//! Run with:
//! `LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind cargo test -p dex-gateway --test regtest_watchtower -- --ignored --test-threads=1`

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::ScriptBuf;
use dex_chain::address::{Address, hash160, p2pkh_script};
use dex_chain::htlc::{HtlcParams, SpendOptions, build_claim, presign_spend, redeem_script, script_pubkey};
use dex_chain::{OutPoint, Txid, params};
use dex_gateway::server::GatewayState;
use dex_gateway::watchtower::{WatchAction, WatchJob};
use dex_spv::header::Block;
use dex_swap::exec::Presigned;
use dex_testnodes::Node;
use dex_types::{Amount, CoinId, Network};
use serde_json::json;

fn get_block(node: &Node, p: &dex_chain::ChainParams, height: u32) -> Block {
    let hash = node.rpc("getblockhash", json!([height])).as_str().unwrap().to_string();
    let hex_blk = node.rpc("getblock", json!([hash, 0])).as_str().unwrap().to_string();
    let raw = hex::decode(hex_blk).expect("valid block hex");
    Block::parse(&raw, p).expect("valid block bytes")
}

fn find_vout(node: &Node, txid: &str, expected_script: &ScriptBuf) -> (u32, u64) {
    let raw_hex = node.rpc("getrawtransaction", json!([txid, false])).as_str().unwrap().to_string();
    let decoded = node.rpc("decoderawtransaction", json!([raw_hex]));
    let expected_hex = hex::encode(expected_script.as_bytes());
    for vout in decoded["vout"].as_array().unwrap() {
        let spk = vout["scriptPubKey"]["hex"].as_str().unwrap_or("");
        if spk == expected_hex {
            let idx = vout["n"].as_u64().unwrap() as u32;
            let val_f64 = vout["value"].as_f64().unwrap();
            let units = (val_f64 * 100_000_000.0).round() as u64;
            return (idx, units);
        }
    }
    panic!("could not find HTLC output {expected_hex} in tx {txid}");
}

fn addr_from_p2pkh(node: &Node, pubkey: &PublicKey, coin: &str) -> (String, ScriptBuf) {
    let h = hash160(&pubkey.serialize());
    let spk = p2pkh_script(&h);
    let _ = coin;
    // Ask the daemon for a valid regtest address only when funding; payouts use our own script.
    let addr = node.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    (addr, spk)
}

#[test]
#[ignore]
fn real_litecoind_and_reddcoind_watchtower_claim_recovery() {
    let Ok(ltc_bin) = std::env::var("LITECOIND") else {
        println!("skipping: LITECOIND not set");
        return;
    };
    let Ok(rdd_bin) = std::env::var("REDDCOIND") else {
        println!("skipping: REDDCOIND not set");
        return;
    };

    let ltc_p = params::params(CoinId::Ltc, Network::Regtest).unwrap();
    let rdd_p = params::params(CoinId::Rdd, Network::Regtest).unwrap();

    let ltc = Node::start(&ltc_bin, "gw-ltc", 18443, &[]);
    let rdd = Node::start(&rdd_bin, "gw-rdd", 18453, &["-vbparams=cltv:-1:-1"]);

    // Ensure wallets exist on newer Litecoin Core (no-op on older daemons that create one by default).
    let _ = ltc.try_rpc("createwallet", json!(["test"]));
    let _ = rdd.try_rpc("createwallet", json!(["test"]));

    let ltc_mine_addr = ltc.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    let rdd_mine_addr = rdd.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    ltc.rpc("generatetoaddress", json!([105, ltc_mine_addr]));
    rdd.rpc("generatetoaddress", json!([65, rdd_mine_addr]));

    let secp = Secp256k1::new();
    let user_sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let user_pk = PublicKey::from_secret_key(&secp, &user_sk);
    let maker_sk = SecretKey::from_slice(&[0x22; 32]).unwrap();
    let maker_pk = PublicKey::from_secret_key(&secp, &maker_sk);
    let secret = [0x42u8; 32];
    let secret_hash = sha256::Hash::hash(&secret).to_byte_array();

    let now_ltc = ltc.rpc("getblockheader", json!([ltc.rpc("getbestblockhash", json!([])).as_str().unwrap()]))["time"].as_u64().unwrap() as u32;
    let now_rdd = rdd.rpc("getblockheader", json!([rdd.rpc("getbestblockhash", json!([])).as_str().unwrap()]))["time"].as_u64().unwrap() as u32;

    let (_, user_ltc_payout) = addr_from_p2pkh(&ltc, &user_pk, "LTC");
    let (_, user_rdd_payout) = addr_from_p2pkh(&rdd, &user_pk, "RDD");
    let (_, maker_rdd_payout) = addr_from_p2pkh(&rdd, &maker_pk, "RDD");

    // User expects to claim LTC (maker funded), refunds RDD (user funded).
    let ltc_htlc = HtlcParams { secret_hash, recipient: user_pk, refund: maker_pk, locktime: now_ltc + 3600 };
    let rdd_htlc = HtlcParams { secret_hash, recipient: maker_pk, refund: user_pk, locktime: now_rdd + 7200 };
    let ltc_spk = script_pubkey(ltc_p, &ltc_htlc);
    let rdd_spk = script_pubkey(rdd_p, &rdd_htlc);

    let ltc_htlc_addr = Address::P2sh(hash160(redeem_script(&ltc_htlc).as_bytes())).encode(ltc_p).expect("ltc htlc addr");
    let rdd_htlc_addr = Address::P2sh(hash160(redeem_script(&rdd_htlc).as_bytes())).encode(rdd_p).expect("rdd htlc addr");

    // Fund both HTLCs on real regtest daemons and mine them.
    let ltc_fund_txid = ltc.rpc("sendtoaddress", json!([ltc_htlc_addr, 0.5])).as_str().unwrap().to_string();
    let rdd_fund_txid = rdd.rpc("sendtoaddress", json!([rdd_htlc_addr, 10.0])).as_str().unwrap().to_string();
    ltc.rpc("generatetoaddress", json!([1, ltc_mine_addr]));
    rdd.rpc("generatetoaddress", json!([1, rdd_mine_addr]));

    let (ltc_vout, ltc_val) = find_vout(&ltc, &ltc_fund_txid, &ltc_spk);
    let (rdd_vout, rdd_val) = find_vout(&rdd, &rdd_fund_txid, &rdd_spk);

    let ltc_outpoint = OutPoint { txid: Txid(hex::decode(&ltc_fund_txid).unwrap().into_iter().rev().collect::<Vec<_>>().try_into().unwrap()), vout: ltc_vout };
    let rdd_outpoint = OutPoint { txid: Txid(hex::decode(&rdd_fund_txid).unwrap().into_iter().rev().collect::<Vec<_>>().try_into().unwrap()), vout: rdd_vout };

    // Pre-sign user's LTC claim and RDD refund before going "offline".
    let (claim_skel, claim_sig) = presign_spend(ltc_p, (ltc_outpoint, Amount(ltc_val)), &ltc_htlc, &user_sk, &user_ltc_payout, Amount(10_000), now_ltc, SpendOptions::default(), true).unwrap();
    let (refund_skel, refund_sig) = presign_spend(rdd_p, (rdd_outpoint, Amount(rdd_val)), &rdd_htlc, &user_sk, &user_rdd_payout, Amount(100_000), now_rdd, SpendOptions::default(), false).unwrap();

    let state = GatewayState::new(Network::Regtest);
    let job = WatchJob {
        swap_id: [0x77; 32],
        claim_coin: CoinId::Ltc,
        claim_htlc: ltc_htlc,
        claim_outpoint: ltc_outpoint,
        claim_value: Amount(ltc_val),
        presigned_claim: Presigned { skeleton: claim_skel.serialize(ltc_p), sig: claim_sig, secret: None, value: ltc_val },
        refund_coin: CoinId::Rdd,
        refund_htlc: rdd_htlc,
        refund_outpoint: rdd_outpoint,
        refund_value: Amount(rdd_val),
        presigned_refund: Presigned { skeleton: refund_skel.serialize(rdd_p), sig: refund_sig, secret: None, value: rdd_val },
        completed: false,
    };
    state.watchtower.write().unwrap().register(ltc_p, rdd_p, job).expect("register watch job");

    // Maker claims RDD HTLC on real reddcoind, revealing the secret in a real mined block.
    let maker_claim = build_claim(rdd_p, (rdd_outpoint, Amount(rdd_val)), &rdd_htlc, &secret, &maker_sk, &maker_rdd_payout, Amount(100_000), now_rdd, SpendOptions::default()).unwrap();
    let maker_claim_txid = rdd.rpc("sendrawtransaction", json!([hex::encode(maker_claim.serialize(rdd_p))])).as_str().unwrap().to_string();
    rdd.rpc("generatetoaddress", json!([1, rdd_mine_addr]));
    let rdd_tip = rdd.rpc("getblockcount", json!([])).as_u64().unwrap() as u32;
    let rdd_block = get_block(&rdd, rdd_p, rdd_tip);

    // Feed real reddcoind block into dex-gateway -> watchtower emits pre-signed LTC claim.
    let actions = state.apply_block(CoinId::Rdd, rdd_tip, &rdd_block).expect("apply real rdd block");
    assert_eq!(actions.len(), 1, "expected watchtower to emit BroadcastClaim after maker claimed {maker_claim_txid}");
    let WatchAction::BroadcastClaim { coin: CoinId::Ltc, tx: claim_tx, .. } = &actions[0] else {
        panic!("expected BroadcastClaim for LTC");
    };

    // Broadcast watchtower's claim to REAL litecoind and confirm it mines!
    let claim_raw = hex::encode(claim_tx.serialize(ltc_p));
    let ltc_claim_txid = ltc.rpc("sendrawtransaction", json!([claim_raw])).as_str().unwrap().to_string();
    ltc.rpc("generatetoaddress", json!([1, ltc_mine_addr]));
    let confs = ltc.rpc("getrawtransaction", json!([ltc_claim_txid, true]))["confirmations"].as_u64().unwrap();
    assert!(confs >= 1, "real litecoind mined the watchtower's pre-signed claim!");
}

#[test]
#[ignore]
fn real_reddcoind_watchtower_refund_recovery() {
    let Ok(rdd_bin) = std::env::var("REDDCOIND") else {
        println!("skipping: REDDCOIND not set");
        return;
    };

    let ltc_p = params::params(CoinId::Ltc, Network::Regtest).unwrap();
    let rdd_p = params::params(CoinId::Rdd, Network::Regtest).unwrap();

    let rdd = Node::start(&rdd_bin, "gw-rdd-ref", 18463, &["-vbparams=cltv:-1:-1"]);
    let _ = rdd.try_rpc("createwallet", json!(["test"]));
    let rdd_mine_addr = rdd.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    rdd.rpc("generatetoaddress", json!([65, rdd_mine_addr]));

    let secp = Secp256k1::new();
    let user_sk = SecretKey::from_slice(&[0x33; 32]).unwrap();
    let user_pk = PublicKey::from_secret_key(&secp, &user_sk);
    let maker_sk = SecretKey::from_slice(&[0x44; 32]).unwrap();
    let maker_pk = PublicKey::from_secret_key(&secp, &maker_sk);
    let secret_hash = sha256::Hash::hash(&[0x99u8; 32]).to_byte_array();

    let now_rdd = rdd.rpc("getblockheader", json!([rdd.rpc("getbestblockhash", json!([])).as_str().unwrap()]))["time"].as_u64().unwrap() as u32;
    let (_, user_rdd_payout) = addr_from_p2pkh(&rdd, &user_pk, "RDD");
    let (_, user_ltc_payout) = addr_from_p2pkh(&rdd, &user_pk, "LTC");

    let locktime = now_rdd + 3600;
    let rdd_htlc = HtlcParams { secret_hash, recipient: maker_pk, refund: user_pk, locktime };
    let ltc_htlc = HtlcParams { secret_hash, recipient: user_pk, refund: maker_pk, locktime: now_rdd + 7200 };
    let rdd_spk = script_pubkey(rdd_p, &rdd_htlc);
    let rdd_htlc_addr = Address::P2sh(hash160(redeem_script(&rdd_htlc).as_bytes())).encode(rdd_p).expect("rdd htlc addr");

    let rdd_fund_txid = rdd.rpc("sendtoaddress", json!([rdd_htlc_addr, 10.0])).as_str().unwrap().to_string();
    rdd.rpc("generatetoaddress", json!([1, rdd_mine_addr]));
    let fund_height = rdd.rpc("getblockcount", json!([])).as_u64().unwrap() as u32;
    let fund_blk = get_block(&rdd, rdd_p, fund_height);
    let (rdd_vout, rdd_val) = find_vout(&rdd, &rdd_fund_txid, &rdd_spk);

    let rdd_outpoint = OutPoint { txid: Txid(hex::decode(&rdd_fund_txid).unwrap().into_iter().rev().collect::<Vec<_>>().try_into().unwrap()), vout: rdd_vout };
    let ltc_outpoint = OutPoint { txid: Txid([0xaa; 32]), vout: 0 };

    let (claim_skel, claim_sig) = presign_spend(ltc_p, (ltc_outpoint, Amount(500_000)), &ltc_htlc, &user_sk, &user_ltc_payout, Amount(5_000), now_rdd, SpendOptions::default(), true).unwrap();
    let (refund_skel, refund_sig) = presign_spend(rdd_p, (rdd_outpoint, Amount(rdd_val)), &rdd_htlc, &user_sk, &user_rdd_payout, Amount(100_000), now_rdd, SpendOptions::default(), false).unwrap();

    let state = GatewayState::new(Network::Regtest);
    let job = WatchJob {
        swap_id: [0x88; 32],
        claim_coin: CoinId::Ltc,
        claim_htlc: ltc_htlc,
        claim_outpoint: ltc_outpoint,
        claim_value: Amount(500_000),
        presigned_claim: Presigned { skeleton: claim_skel.serialize(ltc_p), sig: claim_sig, secret: None, value: 500_000 },
        refund_coin: CoinId::Rdd,
        refund_htlc: rdd_htlc,
        refund_outpoint: rdd_outpoint,
        refund_value: Amount(rdd_val),
        presigned_refund: Presigned { skeleton: refund_skel.serialize(rdd_p), sig: refund_sig, secret: None, value: rdd_val },
        completed: false,
    };
    state.watchtower.write().unwrap().register(ltc_p, rdd_p, job).expect("register watch job");

    // Feed funding block before locktime -> no refund emitted.
    assert!(state.apply_block(CoinId::Rdd, fund_height, &fund_blk).unwrap().is_empty());

    // Advance mock time past locktime and mine a block -> watchtower emits refund automatically.
    rdd.rpc("setmocktime", json!([locktime + 7200]));
    rdd.rpc("generatetoaddress", json!([12, rdd_mine_addr]));
    let tip = rdd.rpc("getblockcount", json!([])).as_u64().unwrap() as u32;
    let mut actions = Vec::new();
    for h in (fund_height + 1)..=tip {
        let blk = get_block(&rdd, rdd_p, h);
        let got = state.apply_block(CoinId::Rdd, h, &blk).unwrap();
        actions.extend(got);
    }

    assert_eq!(actions.len(), 1, "expected watchtower to emit BroadcastRefund after locktime");
    let WatchAction::BroadcastRefund { coin: CoinId::Rdd, tx: refund_tx, .. } = &actions[0] else {
        panic!("expected BroadcastRefund for RDD");
    };

    let refund_txid = rdd.rpc("sendrawtransaction", json!([hex::encode(refund_tx.serialize(rdd_p))])).as_str().unwrap().to_string();
    rdd.rpc("generatetoaddress", json!([1, rdd_mine_addr]));
    let confs = rdd.rpc("getrawtransaction", json!([refund_txid, true]))["confirmations"].as_u64().unwrap();
    assert!(confs >= 1, "real reddcoind mined the watchtower's pre-signed refund!");
}

#[test]
#[ignore]
fn real_litecoind_p2p_sync_indexes_blocks() {
    let Ok(ltc_bin) = std::env::var("LITECOIND") else {
        println!("skipping: LITECOIND not set");
        return;
    };

    let ltc = Node::start(&ltc_bin, "gw-ltc-p2p", 18473, &["-listen=1", "-bind=127.0.0.1"]);
    let _ = ltc.try_rpc("createwallet", json!(["test"]));
    let addr = ltc.rpc("getnewaddress", json!([])).as_str().unwrap().to_string();
    ltc.rpc("generatetoaddress", json!([5, addr]));

    let p2p_addr = format!("127.0.0.1:{}", ltc.p2p_port).parse().unwrap();
    let state = dex_gateway::server::GatewayState::new(Network::Regtest);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let (indexed, actions) = rt.block_on(async {
        let mut follower = dex_gateway::sync::Follower::new(state.clone(), CoinId::Ltc, vec![p2p_addr]).expect("follow");
        let (mut indexed, mut actions) = (0, Vec::new());
        for _ in 0..300 {
            let progress = follower.step().await.expect("P2P sync succeeds against real litecoind");
            indexed += progress.blocks;
            actions.extend(progress.actions);
            if indexed >= 5 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        (indexed, actions)
    });

    assert_eq!(indexed, 5);
    assert!(actions.is_empty());
    assert_eq!(state.indexes.read().unwrap().get(&CoinId::Ltc).unwrap().tip().unwrap().0, 5);
}
