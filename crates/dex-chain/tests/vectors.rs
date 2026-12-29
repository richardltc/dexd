//! M0 spike vectors (real transactions accepted by litecoind and reddcoind on regtest) and daemon-generated
//! address vectors. Rebuilding the claim and refund must give the very same bytes.

use bitcoin::secp256k1::SecretKey;
use dex_chain::address::{Address, p2sh_script, p2wpkh_script};
use dex_chain::htlc::{self, SpendOptions};
use dex_chain::{ChainError, OutPoint, Tx, Txid, params};
use dex_types::{Amount, CoinId, Network};
use serde_json::Value;

fn vectors(coin: &str) -> Value {
    let text = match coin {
        "ltc" => include_str!("vectors/ltc.json"),
        "rdd" => include_str!("vectors/rdd.json"),
        "divi" => include_str!("vectors/divi.json"),
        _ => unreachable!(),
    };
    serde_json::from_str(text).unwrap()
}

fn key(hex_int: &str) -> SecretKey {
    let n = u64::from_str_radix(hex_int.trim_start_matches("0x"), 16).unwrap();
    let mut b = [0u8; 32];
    b[24..].copy_from_slice(&n.to_be_bytes());
    SecretKey::from_slice(&b).unwrap()
}

fn tx(coin: CoinId, hexstr: &str) -> Tx {
    Tx::deserialize(&hex::decode(hexstr).unwrap(), params(coin, Network::Regtest).unwrap()).unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn each_coin() -> [(CoinId, &'static str); 3] {
    [(CoinId::Ltc, "ltc"), (CoinId::Rdd, "rdd"), (CoinId::Divi, "divi")]
}

#[test]
fn every_vector_transaction_round_trips_with_the_right_txid() {
    for (coin, name) in each_coin() {
        let p = params(coin, Network::Regtest).unwrap();
        let v = vectors(name);
        let mut txs: Vec<(&str, &str)> = vec![(s(&v["claim"]["hex"]), s(&v["claim"]["txid"])), (s(&v["refund"]["hex"]), s(&v["refund"]["txid"]))];
        for f in v["funding"].as_object().unwrap().values() {
            txs.push((s(&f["hex"]), s(&f["txid"])));
        }
        assert!(txs.len() >= 4);
        for (h, id) in txs {
            let raw = hex::decode(h).unwrap();
            let t = Tx::deserialize(&raw, p).unwrap();
            assert_eq!(t.serialize(p), raw, "{name}: round trip");
            assert_eq!(t.txid(p).to_string(), id, "{name}: txid");
            let mut longer = raw.clone();
            longer.push(0);
            assert_eq!(Tx::deserialize(&longer, p), Err(ChainError::TrailingBytes(1)), "{name}: trailing byte");
            for cut in [1, raw.len() / 2, raw.len() - 1] {
                assert!(Tx::deserialize(&raw[..cut], p).is_err(), "{name}: truncated at {cut}");
            }
        }
    }
}

struct Case {
    h: htlc::HtlcParams,
    secret: [u8; 32],
    funding_out: OutPoint,
    funding_value: Amount,
}

fn case(coin: CoinId, name: &str) -> (Case, Value) {
    let v = vectors(name);
    let redeem = hex::decode(s(&v["redeem_script_hex"])).unwrap();
    let h = htlc::parse_redeem_script(bitcoin::Script::from_bytes(&redeem)).expect("the spike's redeem script parses");
    assert_eq!(htlc::redeem_script(&h).as_bytes(), &redeem[..], "{name}: rebuilt redeem script is byte-identical");
    let claim = tx(coin, s(&v["claim"]["hex"]));
    let fund = tx(coin, s(&v["funding"]["claim"]["hex"]));
    assert_eq!(claim.inputs[0].prev, OutPoint { txid: fund.txid(params(coin, Network::Regtest).unwrap()), vout: 0 });
    assert_eq!(fund.outputs[0].script_pubkey, htlc::p2sh_script_pubkey(&h), "{name}: P2SH script of the funding output");
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&hex::decode(s(&v["claim"]["secret"])).unwrap());
    (Case { h, secret, funding_out: claim.inputs[0].prev, funding_value: fund.outputs[0].value }, v)
}

#[test]
fn rebuilt_claim_is_byte_identical_to_the_one_the_node_accepted() {
    for (coin, name) in each_coin() {
        let p = params(coin, Network::Regtest).unwrap();
        let (c, v) = case(coin, name);
        let original = tx(coin, s(&v["claim"]["hex"]));
        let fee = Amount(c.funding_value.0 - original.outputs[0].value.0);
        let rebuilt = htlc::build_claim(p, (c.funding_out, c.funding_value), &c.h, &c.secret, &key(s(&v["keys"]["recipient"])), &original.outputs[0].script_pubkey, fee, original.time.unwrap_or(0), SpendOptions::default()).unwrap();
        assert_eq!(rebuilt.serialize(p), original.serialize(p), "{name}: claim bytes");
        assert_eq!(htlc::extract_secret(p, &original, &c.funding_out, &c.h), Some(c.secret), "{name}: secret is readable from the claim");
    }
}

#[test]
fn rebuilt_refund_is_byte_identical_to_the_one_the_node_accepted() {
    for (coin, name) in each_coin() {
        let p = params(coin, Network::Regtest).unwrap();
        let (c, v) = case(coin, name);
        let original = tx(coin, s(&v["refund"]["hex"]));
        let out = original.inputs[0].prev;
        let fund = tx(coin, s(&v["funding"]["refund"]["hex"]));
        let value = fund.outputs[0].value;
        // the refund's HTLC has its own secret hash, so rebuild its parameters from the funding output's redeem script in the refund's scriptSig
        let redeem = original.inputs[0].script_sig.instructions().last().unwrap().unwrap();
        let bitcoin::script::Instruction::PushBytes(r) = redeem else { panic!("no redeem script") };
        let h = htlc::parse_redeem_script(bitcoin::Script::from_bytes(r.as_bytes())).unwrap();
        assert_eq!(h.locktime as u64, v["locktime"].as_u64().unwrap());
        let fee = Amount(value.0 - original.outputs[0].value.0);
        let rebuilt = htlc::build_refund(p, (out, value), &h, &key(s(&v["keys"]["refund"])), &original.outputs[0].script_pubkey, fee, original.time.unwrap_or(0), SpendOptions::default()).unwrap();
        assert_eq!(rebuilt.serialize(p), original.serialize(p), "{name}: refund bytes");
        assert_eq!(rebuilt.lock_time, h.locktime);
        assert_eq!(rebuilt.inputs[0].sequence, 0xFFFF_FFFE);
        let _ = c;
    }
}

#[test]
fn rdd_ntime_is_not_signed_and_changes_the_txid() {
    let p = params(CoinId::Rdd, Network::Regtest).unwrap();
    let v = vectors("rdd");
    let a = tx(CoinId::Rdd, s(&v["ntime_malleability"]["v1"]));
    let b = tx(CoinId::Rdd, s(&v["ntime_malleability"]["v2"]));
    assert_ne!(a.time, b.time);
    assert_ne!(a.txid(p), b.txid(p), "different nTime, different txid");
    let redeem = a.inputs[0].script_sig.instructions().last().unwrap().unwrap();
    let bitcoin::script::Instruction::PushBytes(r) = redeem else { panic!() };
    assert_eq!(a.legacy_sighash(0, bitcoin::Script::from_bytes(r.as_bytes())), b.legacy_sighash(0, bitcoin::Script::from_bytes(r.as_bytes())), "the signature hash ignores nTime");
    assert_eq!(a.inputs[0].script_sig, b.inputs[0].script_sig, "so the same signature is valid for both");
}

#[test]
fn spends_are_refused_when_unsafe() {
    let (coin, name) = (CoinId::Ltc, "ltc");
    let p = params(coin, Network::Regtest).unwrap();
    let (c, v) = case(coin, name);
    let original = tx(coin, s(&v["claim"]["hex"]));
    let to = &original.outputs[0].script_pubkey;
    let (rk, fk) = (key(s(&v["keys"]["recipient"])), key(s(&v["keys"]["refund"])));
    let utxo = (c.funding_out, c.funding_value);
    let go = |secret: &[u8; 32], k: &SecretKey, fee: u64, opts| htlc::build_claim(p, utxo, &c.h, secret, k, to, Amount(fee), 0, opts);
    assert!(matches!(go(&[7u8; 32], &rk, 1000, SpendOptions::default()), Err(ChainError::Htlc(_))), "wrong secret");
    assert!(matches!(go(&c.secret, &fk, 1000, SpendOptions::default()), Err(ChainError::Htlc(_))), "wrong key");
    assert!(matches!(go(&c.secret, &rk, c.funding_value.0 / 5, SpendOptions::default()), Err(ChainError::FeeTooHigh { .. })));
    assert!(go(&c.secret, &rk, c.funding_value.0 / 5, SpendOptions { allow_high_fee: true, ..Default::default() }).is_ok(), "explicit override");
    assert!(matches!(go(&c.secret, &rk, c.funding_value.0 + 1, SpendOptions::default()), Err(ChainError::AmountBelowFee { .. })));
    let dust_fee = c.funding_value.0 - 100;
    assert!(matches!(go(&c.secret, &rk, dust_fee, SpendOptions { allow_high_fee: true, ..Default::default() }), Err(ChainError::Dust { .. })));
}

#[test]
fn parse_rejects_every_structural_mutation_and_extract_secret_checks_the_hash() {
    let (c, v) = case(CoinId::Ltc, "ltc");
    let good = htlc::redeem_script(&c.h);
    let g = good.as_bytes();
    // data fields (hash 7..39, recipient key 41..74, locktime 76..80, refund key 83..116) may change into another valid
    // script, which then must NOT equal the original; every other byte is structure and must be refused.
    let is_data = |i: usize| (7..39).contains(&i) || (41..74).contains(&i) || (76..80).contains(&i) || (83..116).contains(&i);
    for i in 0..g.len() {
        for delta in [1u8, 0x80, 0xff] {
            let mut m = g.to_vec();
            m[i] ^= delta;
            let parsed = htlc::parse_redeem_script(bitcoin::Script::from_bytes(&m));
            if is_data(i) {
                assert_ne!(parsed, Some(c.h), "byte {i} changed but parse returned the original");
            } else {
                assert!(parsed.is_none(), "structural byte {i} mutated yet parse accepted it");
            }
        }
    }
    assert!(htlc::parse_redeem_script(bitcoin::Script::from_bytes(&g[..g.len() - 1])).is_none());
    let mut longer = g.to_vec();
    longer.push(0xac);
    assert!(htlc::parse_redeem_script(bitcoin::Script::from_bytes(&longer)).is_none());
    // extract_secret
    let claim = tx(CoinId::Ltc, s(&v["claim"]["hex"]));
    let mut other = c.h;
    other.secret_hash = [9u8; 32];
    assert_eq!(htlc::extract_secret(params(CoinId::Ltc, Network::Regtest).unwrap(), &claim, &c.funding_out, &other), None, "wrong hash");
    let wrong_outpoint = OutPoint { txid: Txid([1; 32]), vout: 0 };
    assert_eq!(htlc::extract_secret(params(CoinId::Ltc, Network::Regtest).unwrap(), &claim, &wrong_outpoint, &c.h), None, "wrong outpoint");
}

/// The secret is read from whatever the contract itself takes as a claim, and from nothing else.
#[test]
fn the_secret_is_read_from_every_form_of_claim_the_network_takes() {
    for (coin, name) in each_coin() {
        let p = params(coin, Network::Regtest).unwrap();
        let (c, v) = case(coin, name);
        let claim = tx(coin, s(&v["claim"]["hex"]));
        let sig = claim.inputs[0].script_sig.to_bytes();
        let at = sig.len() - htlc::redeem_script(&c.h).len() - 3;
        assert_eq!(sig[at], 0x51);
        let read = |front: &[u8], selector: &[u8]| {
            let mut t = claim.clone();
            t.inputs[0].script_sig = bitcoin::ScriptBuf::from_bytes([front, &sig[..at], selector, &sig[at + 1..]].concat());
            htlc::extract_secret(p, &t, &c.funding_out, &c.h)
        };
        let mut yes: Vec<Vec<u8>> = (0x51..=0x60).map(|op| vec![op]).collect();
        yes.extend([vec![0x4f], vec![1, 1], vec![1, 0x81], vec![2, 0, 1], vec![2, 0x80, 0], vec![0x4c, 1, 7], vec![0x4d, 1, 0, 7]]);
        for y in &yes {
            assert_eq!(read(&[], y), Some(c.secret), "{name}: {y:02x?}");
            assert_eq!(read(&[0x00, 0x52, 2, 9, 9], y), Some(c.secret), "{name}: {y:02x?} with items below that nobody looks at");
        }
        // zero in any form opens the refund instead; something that is no push cannot be in a claim at all
        for no in [vec![0x00], vec![1, 0], vec![1, 0x80], vec![2, 0, 0x80], vec![0x50], vec![0x61], vec![]] {
            assert_eq!(read(&[], &no), None, "{name}: {no:02x?}");
        }
    }
}

#[test]
fn locktime_is_minimally_encoded() {
    let (mut c, _) = case(CoinId::Ltc, "ltc");
    for lt in [500_000_000u32, 1_796_903_459, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
        c.h.locktime = lt;
        let s = htlc::redeem_script(&c.h);
        assert_eq!(htlc::parse_redeem_script(&s).map(|h| h.locktime), Some(lt), "locktime {lt}");
    }
}

#[test]
fn addresses_match_what_the_daemons_generated() {
    let all: Value = serde_json::from_str(include_str!("vectors/addresses.json")).unwrap();
    let mut checked = 0;
    for (coin, name) in each_coin() {
        for (net, network) in [("mainnet", Network::Mainnet), ("testnet", Network::Testnet), ("regtest", Network::Regtest)] {
            let p = params(coin, network).unwrap();
            for row in all[name][net].as_array().unwrap() {
                let addr = s(&row["address"]);
                let parsed = Address::parse(addr, p).unwrap_or_else(|e| panic!("{name} {net} {addr}: {e}"));
                assert_eq!(hex::encode(parsed.script_pubkey().as_bytes()), s(&row["script_pubkey"]), "{name} {net} {addr}");
                assert_eq!(parsed.encode(p).unwrap(), addr, "re-encoding");
                checked += 1;
            }
        }
    }
    assert!(checked >= 40, "only {checked} address vectors");
}

#[test]
fn addresses_for_another_network_or_coin_are_refused_with_a_plain_message() {
    let all: Value = serde_json::from_str(include_str!("vectors/addresses.json")).unwrap();
    let ltc_main = params(CoinId::Ltc, Network::Mainnet).unwrap();
    let ltc_test = params(CoinId::Ltc, Network::Testnet).unwrap();
    let rdd_main = params(CoinId::Rdd, Network::Mainnet).unwrap();
    let testnet_addr = s(&all["ltc"]["testnet"][0]["address"]);
    let msg = Address::parse(testnet_addr, ltc_main).unwrap_err().to_string();
    assert!(msg.contains("testnet") && msg.contains("Litecoin") && msg.contains("mainnet"), "{msg}");
    let rdd_addr = s(&all["rdd"]["mainnet"][0]["address"]);
    let msg = Address::parse(rdd_addr, ltc_main).unwrap_err().to_string();
    assert!(msg.contains("ReddCoin"), "{msg}");
    let bech = all["ltc"]["mainnet"].as_array().unwrap().iter().find(|r| r["kind"] == "p2wpkh").unwrap();
    let msg = Address::parse(s(&bech["address"]), ltc_test).unwrap_err().to_string();
    assert!(msg.contains("Litecoin mainnet"), "{msg}");
    // a typo in the checksum, empty input, junk, and a P2WSH-length program
    let good = s(&all["ltc"]["mainnet"][0]["address"]);
    let mut typo = good.to_string();
    typo.pop();
    typo.push('x');
    assert!(Address::parse(&typo, ltc_main).is_err());
    for bad in ["", " ", "hello", "ltc1", "0x1234"] {
        assert!(Address::parse(bad, ltc_main).is_err(), "{bad:?}");
    }
    assert!(Address::parse(s(&all["rdd"]["mainnet"][0]["address"]), rdd_main).is_ok());
    let _ = (p2sh_script(&[0; 20]), p2wpkh_script(&[0; 20]));
}
