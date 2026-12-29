//! End to end on a real regtest node: dexd's wallet keys, `build_payment`, and the HTLC code fund, claim and
//! refund contracts that litecoind / reddcoind accept and confirm.
//!
//!   BITCOIND=/path/to/bitcoind LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-wallet --test regtest -- --ignored --test-threads=1
//!
//! Each node runs in a scratch folder with no peers; nothing touches any real data folder.

use dex_chain::address::{Address, p2pkh_script};
use dex_chain::htlc::{self, HtlcParams, SpendOptions};
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_chain::{OutPoint, Tx, Txid, params};
use dex_types::{Amount, CoinId, Network};
use dex_wallet::Wallet;
use serde_json::json;
use dex_testnodes::Node;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn now() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32
}

/// The same claim with another value that also means "yes" where the contract asks which way it is spent. The signature
/// does not cover it, so the one who claims, or anyone who passes the claim on, can choose it.
fn with_selector(claim: &Tx, h: &HtlcParams, selector: &[u8]) -> Tx {
    let mut out = claim.clone();
    let mut bytes = claim.inputs[0].script_sig.to_bytes();
    let at = bytes.len() - (htlc::redeem_script(h).len() + 2) - 1; // the script is pushed with two bytes in front
    assert_eq!(bytes[at], 0x51, "OP_1");
    bytes.splice(at..=at, selector.iter().copied());
    out.inputs[0].script_sig = bitcoin::ScriptBuf::from_bytes(bytes);
    out
}

/// OP_2, OP_16, OP_1NEGATE and a pushed byte.
const OTHER_YES: [&[u8]; 4] = [&[0x52], &[0x60], &[0x4f], &[0x01, 0x20]];

/// Real nodes take claims in these forms, so the secret must be readable from every one of them: otherwise whoever locked
/// second would lose their coins to it.
fn claims_in_other_forms(node: &Node, coin: CoinId, ftxid: Txid, first_vout: u32, amount: Amount, cases: &[(HtlcParams, bitcoin::secp256k1::SecretKey, [u8; 32])], time: u32, mine: &dyn Fn()) {
    let p = params(coin, Network::Regtest).unwrap();
    for (i, (h, key, secret)) in cases.iter().enumerate() {
        let op = OutPoint { txid: ftxid, vout: first_vout + i as u32 };
        let plain = htlc::build_claim(p, (op, amount), h, secret, key, &p2pkh_script(&[0x43; 20]), Amount(p.default_fee_per_kb.0 * 3), time, SpendOptions::default()).unwrap();
        let other = with_selector(&plain, h, OTHER_YES[i]);
        let id = node.try_rpc("sendrawtransaction", json!([hex::encode(other.serialize(p))]));
        eprintln!("{coin}: a claim with {:02x?}: {id:?}", OTHER_YES[i]);
        let id = id.unwrap();
        mine();
        assert!(node.rpc("getrawtransaction", json!([id, 1]))["confirmations"].as_u64().unwrap() >= 1, "{coin}: it confirmed");
        assert_eq!(htlc::extract_secret(p, &other, &op, h), Some(*secret), "{coin}: the secret is read from a claim with {:02x?}", OTHER_YES[i]);
    }
}

fn run(coin: CoinId, env: &str, port: u16, extra: &[&str], mine_before: u64) {
    let Ok(binary) = std::env::var(env) else {
        eprintln!("{env} is not set: skipping");
        return;
    };
    let net = Network::Regtest;
    let p = params(coin, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    let mut args = vec!["-listen=0", "-disablewallet"];
    args.extend_from_slice(extra);
    let node = Node::start(&binary, coin.ticker(), port, &args);

    // fund: mine to our first receive address, then spend a mature coinbase with build_payment
    let my_addr = w.receive_address(coin, net, 0).unwrap();
    let my_script = Address::parse(&my_addr, p).unwrap().script_pubkey();
    node.rpc("generatetoaddress", json!([mine_before, my_addr]));
    let h1 = node.rpc("getblockhash", json!([1]));
    let cb_hex = node.rpc("getblock", json!([h1, 2]))["tx"][0]["hex"].as_str().unwrap().to_string();
    let cb = Tx::deserialize(&hex::decode(cb_hex).unwrap(), p).unwrap();
    let coin_utxo = WalletUtxo { outpoint: OutPoint { txid: cb.txid(p), vout: 0 }, value: cb.outputs[0].value, script_pubkey: cb.outputs[0].script_pubkey.clone() };
    assert_eq!(coin_utxo.script_pubkey, my_script, "the coinbase pays our wallet key");

    let ring = w.key_ring(coin, net, 2, 2).unwrap();
    let locktime = now() + 3600;
    let mk_htlc = |swap_index: u32, id: &[u8]| {
        let recipient = w.swap_key(coin, net, 100 + swap_index).unwrap();
        let refund = w.swap_key(coin, net, swap_index).unwrap();
        let secret = w.swap_secret(coin, net, swap_index, id).unwrap();
        let secp = bitcoin::secp256k1::Secp256k1::signing_only();
        let rk = bitcoin::secp256k1::SecretKey::from_slice(&recipient[..]).unwrap();
        let fk = bitcoin::secp256k1::SecretKey::from_slice(&refund[..]).unwrap();
        use bitcoin::hashes::{Hash, sha256};
        let h = HtlcParams {
            secret_hash: sha256::Hash::hash(&secret[..]).to_byte_array(),
            recipient: bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &rk),
            refund: bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &fk),
            locktime,
        };
        (h, rk, fk, *secret)
    };
    let (h_claim, rk_claim, _, secret_claim) = mk_htlc(0, b"claim-swap");
    let (h_refund, _, fk_refund, _) = mk_htlc(1, b"refund-swap");

    let amount = Amount(1_000_000_000_000_u64.min(cb.outputs[0].value.0 / 8));
    let others: Vec<_> = (2..6).map(|i| mk_htlc(i, b"other-form")).map(|(h, rk, _, secret)| (h, rk, secret)).collect();
    let mut outputs = vec![(htlc::p2sh_script_pubkey(&h_claim), amount), (htlc::p2sh_script_pubkey(&h_refund), amount)];
    outputs.extend(others.iter().map(|(h, _, _)| (htlc::p2sh_script_pubkey(h), amount)));
    let funding = build_payment(p, &[coin_utxo], &outputs, &my_script, p.default_fee_per_kb, &ring, now(), SpendOptions::default()).unwrap();
    let id = node.rpc("sendrawtransaction", json!([hex::encode(funding.serialize(p))]));
    assert_eq!(id.as_str().unwrap(), funding.txid(p).to_string(), "the node computes the same txid");
    node.rpc("generatetoaddress", json!([1, my_addr]));
    let ftxid: Txid = id.as_str().unwrap().parse().unwrap();

    // claim with the secret
    let to = p2pkh_script(&[0x42; 20]);
    let claim = htlc::build_claim(p, (OutPoint { txid: ftxid, vout: 0 }, amount), &h_claim, &secret_claim, &rk_claim, &to, Amount(p.default_fee_per_kb.0 * 3), now(), SpendOptions::default()).unwrap();
    let cid = node.rpc("sendrawtransaction", json!([hex::encode(claim.serialize(p))]));
    node.rpc("generatetoaddress", json!([1, my_addr]));
    let conf = node.rpc("getrawtransaction", json!([cid, 1]))["confirmations"].as_u64().unwrap();
    assert!(conf >= 1, "{coin}: the claim confirmed");
    assert_eq!(htlc::extract_secret(p, &claim, &OutPoint { txid: ftxid, vout: 0 }, &h_claim), Some(secret_claim));

    claims_in_other_forms(&node, coin, ftxid, 2, amount, &others, now(), &|| {
        node.rpc("generatetoaddress", json!([1, my_addr]));
    });

    // refund before the locktime is refused by the node, after it is accepted
    let refund_fee = Amount(p.default_fee_per_kb.0 * 3);
    let early = htlc::build_refund(p, (OutPoint { txid: ftxid, vout: 1 }, amount), &h_refund, &fk_refund, &to, refund_fee, now(), SpendOptions::default()).unwrap();
    let err = node.try_rpc("sendrawtransaction", json!([hex::encode(early.serialize(p))])).unwrap_err();
    assert!(err.contains("non-final"), "{coin}: early refund must be refused, got: {err}");
    let later = locktime + 7200;
    node.rpc("setmocktime", json!([later]));
    node.rpc("generatetoaddress", json!([12, my_addr]));
    // a fee bump: the first refund allows replacement, and a version paying 50% more takes its place
    let rbf = SpendOptions { rbf: true, ..Default::default() };
    let first = htlc::build_refund(p, (OutPoint { txid: ftxid, vout: 1 }, amount), &h_refund, &fk_refund, &to, refund_fee, later, rbf).unwrap();
    let first_id = node.rpc("sendrawtransaction", json!([hex::encode(first.serialize(p))]));
    let bumped_fee = Amount(refund_fee.0 * 3 / 2);
    let bump_opts = SpendOptions { rbf: true, allow_high_fee: true };
    let refund = htlc::build_refund(p, (OutPoint { txid: ftxid, vout: 1 }, amount), &h_refund, &fk_refund, &to, bumped_fee, later, bump_opts).unwrap();
    // a replacement that pays less is refused and leaves the first in place
    let weaker = htlc::build_refund(p, (OutPoint { txid: ftxid, vout: 1 }, amount), &h_refund, &fk_refund, &to, Amount(refund_fee.0 / 2), later, bump_opts).unwrap();
    assert!(node.try_rpc("sendrawtransaction", json!([hex::encode(weaker.serialize(p))])).is_err(), "{coin}: a cheaper replacement must be refused");
    let rid = node.rpc("sendrawtransaction", json!([hex::encode(refund.serialize(p))]));
    assert_ne!(rid, first_id, "{coin}: the replacement is a different transaction");
    let pool = node.rpc("getrawmempool", json!([]));
    let pool: Vec<&str> = pool.as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(pool.contains(&rid.as_str().unwrap()) && !pool.contains(&first_id.as_str().unwrap()), "{coin}: the replacement replaced the original: {pool:?}");
    node.rpc("generatetoaddress", json!([1, my_addr]));
    assert!(node.try_rpc("getrawtransaction", json!([first_id, 1])).is_err(), "{coin}: the replaced version is gone");
    let conf = node.rpc("getrawtransaction", json!([rid, 1]))["confirmations"].as_u64().unwrap();
    assert!(conf >= 1, "{coin}: the refund confirmed");
}

/// Divi's RPC is older: no `generatetoaddress`, `setmocktime` or `-disablewallet` mining. `setgenerate` pays the
/// node's own wallet, which then sends coins to dexd's key; the refund waits in real time for the locktime.
fn run_divi(binary: &str) {
    let net = Network::Regtest;
    let coin = CoinId::Divi;
    let p = params(coin, net).unwrap();
    let w = Wallet::from_words(WORDS).unwrap();
    // unlike the other nodes this one needs its wallet
    let node = Node::start(binary, "DIVI", 28430, &["-listen=0"]);
    node.rpc("setgenerate", json!([30])); // the node wallet earns the block rewards; maturity is 20 blocks
    let my_addr = w.receive_address(coin, net, 0).unwrap();
    let my_script = Address::parse(&my_addr, p).unwrap().script_pubkey();
    let sent = node.rpc("sendtoaddress", json!([my_addr, 1000]));
    node.rpc("setgenerate", json!([1]));
    let raw = node.rpc("getrawtransaction", json!([sent, 1]));
    let tx = Tx::deserialize(&hex::decode(raw["hex"].as_str().unwrap()).unwrap(), p).unwrap();
    let vout = tx.outputs.iter().position(|o| o.script_pubkey == my_script).expect("the node paid our key") as u32;
    let coin_utxo = WalletUtxo { outpoint: OutPoint { txid: tx.txid(p), vout }, value: tx.outputs[vout as usize].value, script_pubkey: my_script.clone() };

    let ring = w.key_ring(coin, net, 2, 2).unwrap();
    let locktime = now() + 25; // Divi has no setmocktime: the test really waits
    let secp = bitcoin::secp256k1::Secp256k1::signing_only();
    use bitcoin::hashes::{Hash, sha256};
    let mk = |swap_index: u32, id: &[u8]| {
        let rk = bitcoin::secp256k1::SecretKey::from_slice(&w.swap_key(coin, net, 100 + swap_index).unwrap()[..]).unwrap();
        let fk = bitcoin::secp256k1::SecretKey::from_slice(&w.swap_key(coin, net, swap_index).unwrap()[..]).unwrap();
        let secret = *w.swap_secret(coin, net, swap_index, id).unwrap();
        let h = HtlcParams {
            secret_hash: sha256::Hash::hash(&secret).to_byte_array(),
            recipient: bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &rk),
            refund: bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &fk),
            locktime,
        };
        (h, rk, fk, secret)
    };
    let (h_claim, rk_claim, _, secret_claim) = mk(0, b"claim-swap");
    let (h_refund, _, fk_refund, _) = mk(1, b"refund-swap");
    let amount = Amount(10_000_000_000);
    let others: Vec<_> = (2..6).map(|i| mk(i, b"other-form")).map(|(h, rk, _, secret)| (h, rk, secret)).collect();
    let mut outputs = vec![(htlc::p2sh_script_pubkey(&h_claim), amount), (htlc::p2sh_script_pubkey(&h_refund), amount)];
    outputs.extend(others.iter().map(|(h, _, _)| (htlc::p2sh_script_pubkey(h), amount)));
    let funding = build_payment(p, &[coin_utxo], &outputs, &my_script, p.default_fee_per_kb, &ring, 0, SpendOptions::default()).unwrap();
    let id = node.rpc("sendrawtransaction", json!([hex::encode(funding.serialize(p))]));
    assert_eq!(id.as_str().unwrap(), funding.txid(p).to_string());
    node.rpc("setgenerate", json!([1]));
    let ftxid: Txid = id.as_str().unwrap().parse().unwrap();

    let to = p2pkh_script(&[0x42; 20]);
    let fee = Amount(p.default_fee_per_kb.0 * 3);
    let claim = htlc::build_claim(p, (OutPoint { txid: ftxid, vout: 0 }, amount), &h_claim, &secret_claim, &rk_claim, &to, fee, 0, SpendOptions::default()).unwrap();
    let cid = node.rpc("sendrawtransaction", json!([hex::encode(claim.serialize(p))]));
    node.rpc("setgenerate", json!([1]));
    assert!(node.rpc("getrawtransaction", json!([cid, 1]))["confirmations"].as_u64().unwrap() >= 1, "the claim confirmed");
    assert_eq!(htlc::extract_secret(p, &claim, &OutPoint { txid: ftxid, vout: 0 }, &h_claim), Some(secret_claim));

    claims_in_other_forms(&node, coin, ftxid, 2, amount, &others, 0, &|| {
        node.rpc("setgenerate", json!([1]));
    });

    let early = htlc::build_refund(p, (OutPoint { txid: ftxid, vout: 1 }, amount), &h_refund, &fk_refund, &to, fee, 0, SpendOptions::default()).unwrap();
    let err = node.try_rpc("sendrawtransaction", json!([hex::encode(early.serialize(p))])).unwrap_err();
    assert!(err.contains("non-final"), "early refund must be refused, got: {err}");
    while now() < locktime + 3 {
        std::thread::sleep(Duration::from_secs(1));
    }
    node.rpc("setgenerate", json!([12]));
    let rid = node.rpc("sendrawtransaction", json!([hex::encode(early.serialize(p))]));
    node.rpc("setgenerate", json!([1]));
    assert!(node.rpc("getrawtransaction", json!([rid, 1]))["confirmations"].as_u64().unwrap() >= 1, "the refund confirmed");
}

#[test]
#[ignore = "needs DIVID (path to divid)"]
fn divi_fund_claim_and_refund_on_regtest() {
    match std::env::var("DIVID") {
        Ok(b) => run_divi(&b),
        Err(_) => eprintln!("DIVID is not set: skipping"),
    }
}

#[test]
#[ignore = "needs BITCOIND (path to bitcoind)"]
fn btc_fund_claim_and_refund_on_regtest() {
    run(CoinId::Btc, "BITCOIND", 28430, &[], 110);
}

#[test]
#[ignore = "needs LITECOIND (path to litecoind)"]
fn ltc_fund_claim_and_refund_on_regtest() {
    // Litecoin Core 0.21 ships with -mempoolreplacement=0, so the bump part needs it switched on here
    run(CoinId::Ltc, "LITECOIND", 28410, &["-vbparams=mweb:-2:-2", "-mempoolreplacement=1"], 110);
}

#[test]
#[ignore = "needs REDDCOIND (path to reddcoind)"]
fn rdd_fund_claim_and_refund_on_regtest() {
    run(CoinId::Rdd, "REDDCOIND", 28420, &["-vbparams=cltv:-1:-1"], 65);
}
