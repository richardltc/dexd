//! PEC (Pectara): parameters, native segwit addresses, BIP143 signatures, and the P2WSH hash time-locked contract.
//! The claim and refund are real transactions that pecd 0.6.5 accepted and mined on regtest
//! (`tools/spikes/htlc_spike_pec.py`, run 2026-12-12); rebuilding them must give the very same bytes.

use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use bitcoin::{Script, ScriptBuf};
use dex_chain::address::{Address, hash160, p2wpkh_script};
use dex_chain::htlc::{self, SpendOptions};
use dex_chain::payment::{KeySource, WalletUtxo, build_payment};
use dex_chain::{ChainError, OutPoint, Tx, Txid, params};
use dex_types::{Amount, CoinId, Network};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors/pec.json")).unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn key(hex_int: &str) -> SecretKey {
    let n = u64::from_str_radix(hex_int.trim_start_matches("0x"), 16).unwrap();
    let mut b = [0u8; 32];
    b[24..].copy_from_slice(&n.to_be_bytes());
    SecretKey::from_slice(&b).unwrap()
}

fn reg() -> &'static dex_chain::ChainParams {
    params(CoinId::Pec, Network::Regtest).unwrap()
}

fn tx(hexstr: &str) -> Tx {
    Tx::deserialize(&hex::decode(hexstr).unwrap(), reg()).unwrap()
}

#[test]
fn pec_has_testnet_and_regtest_parameters_but_no_mainnet_yet() {
    assert!(params(CoinId::Pec, Network::Mainnet).is_none(), "mainnet has not launched: no genesis, checkpoints or coin type");
    let t = params(CoinId::Pec, Network::Testnet).unwrap();
    let r = reg();
    assert_eq!((t.magic, t.default_port, t.bech32_hrp), ([0xda, 0xca, 0xc5, 0xf7], 48334, Some("tpec")));
    assert_eq!((r.magic, r.default_port, r.bech32_hrp), ([0xec, 0xd6, 0x8f, 0xfe], 48335, Some("rpec")));
    assert_ne!(t.genesis_hash, r.genesis_hash);
    assert!(t.segwit_only && r.segwit_only);
    assert_eq!(t.htlc_wrapper, dex_chain::params::HtlcWrapper::P2wsh);
    assert_eq!(t.checkpoints.len(), 1);
    assert_eq!(CoinId::Pec.decimals(), 6);
}

#[test]
fn bip143_official_vector_for_a_native_p2wpkh_input() {
    // BIP143, "Native P2WPKH": the unsigned transaction, input 1, script code of its key hash, 6 BTC.
    let raw = hex::decode("0100000002fff7f7881a8099afa6940d42d1e7f6362bec38171ea3edf433541db4e4ad969f0000000000eeffffffef51e1b804cc89d182d279655c3aa89e815b1b309fe287d9b2b55d57b90ec68a0100000000ffffffff02202cb206000000001976a9148280b37df378db99f66f85c95a783a76ac7a6d5988ac9093510d000000001976a9143bde42dbee7e4dbe6a21b2d50ce2f0167faa815988ac11000000").unwrap();
    let t = Tx::deserialize(&raw, params(CoinId::Btc, Network::Regtest).unwrap()).unwrap();
    let script_code = ScriptBuf::from_bytes(hex::decode("76a9141d0f172a0ecb48aee1be1f2687d2963ae33f71a188ac").unwrap());
    let digest = t.segwit_v0_sighash(1, &script_code, Amount(600_000_000));
    assert_eq!(hex::encode(digest), "c37af31116d1b27caf68aae9e3ac82f1477929014d5b917657d0eb49478cb670");
}

#[test]
fn addresses_are_native_segwit_only() {
    let r = reg();
    let h = hash160(&PublicKey::from_secret_key(&Secp256k1::new(), &key("0x1111")).serialize());
    let a = Address::P2wpkh(h);
    let text = a.encode(r).unwrap();
    assert!(text.starts_with("rpec1q"), "{text}");
    assert_eq!(Address::parse(&text, r).unwrap(), a);
    assert!(Address::parse(&text, params(CoinId::Pec, Network::Testnet).unwrap()).is_err(), "regtest address on testnet");
    // the address pecd accepted for this key in the spike (witness v0, HRP rpec)
    assert_eq!(text, "rpec1qjfw5q2ygp0gvn450h3lu0hlwjanfsc5uvmjyrr");
    // no Base58 on PEC, in either direction
    assert!(matches!(Address::P2pkh(h).encode(r), Err(ChainError::Address(_))));
    assert!(matches!(Address::P2sh(h).encode(r), Err(ChainError::Address(_))));
    let btc = Address::P2pkh(h).encode(params(CoinId::Btc, Network::Mainnet).unwrap()).unwrap();
    assert!(Address::parse(&btc, r).is_err(), "a Bitcoin address is not accepted");
    // a script-hash address can be written (the contract) but is not accepted as a payment destination
    let w = Address::P2wsh([7; 32]).encode(r).unwrap();
    assert!(w.starts_with("rpec1q"));
    assert!(Address::parse(&w, r).is_err());
}

#[test]
fn every_vector_transaction_round_trips_with_the_right_txid() {
    let v = vectors();
    for (what, hexstr, id) in [("funding", &v["funding"]["hex"], &v["funding"]["txid"]), ("claim", &v["claim"]["hex"], &v["claim"]["txid"]), ("refund", &v["refund"]["hex"], &v["refund"]["txid"])] {
        let raw = hex::decode(s(hexstr)).unwrap();
        let t = Tx::deserialize(&raw, reg()).unwrap();
        assert_eq!(t.serialize(reg()), raw, "{what}: round trip");
        assert_eq!(t.txid(reg()).to_string(), s(id), "{what}: txid ignores the witness");
        assert!(t.time.is_none(), "PEC has no nTime");
        assert!(t.vsize(reg()) < raw.len() as u64, "{what}: witness bytes count a quarter");
        let mut longer = raw.clone();
        longer.push(0);
        assert_eq!(Tx::deserialize(&longer, reg()), Err(ChainError::TrailingBytes(1)));
        for cut in [1, raw.len() / 2, raw.len() - 1] {
            assert!(Tx::deserialize(&raw[..cut], reg()).is_err(), "{what}: truncated at {cut}");
        }
    }
}

struct Case {
    h: htlc::HtlcParams,
    secret: [u8; 32],
    out: OutPoint,
    value: Amount,
}

fn claim_case() -> (Case, Value) {
    let v = vectors();
    let redeem = hex::decode(s(&v["redeem_script_hex"])).unwrap();
    let h = htlc::parse_redeem_script(Script::from_bytes(&redeem)).expect("the spike's redeem script parses");
    assert_eq!(htlc::redeem_script(&h).as_bytes(), &redeem[..]);
    assert_eq!(h.locktime as u64, v["locktime"].as_u64().unwrap());
    let funding = tx(s(&v["funding"]["hex"]));
    let claim = tx(s(&v["claim"]["hex"]));
    let out = claim.inputs[0].prev;
    assert_eq!(out, OutPoint { txid: funding.txid(reg()), vout: 0 });
    assert_eq!(funding.outputs[0].script_pubkey, htlc::script_pubkey(reg(), &h), "a P2WSH output: OP_0 <sha256 of the script>");
    assert!(funding.outputs[0].script_pubkey.is_p2wsh());
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&hex::decode(s(&v["claim"]["secret"])).unwrap());
    (Case { h, secret, out, value: funding.outputs[0].value }, v)
}

#[test]
fn rebuilt_claim_is_byte_identical_to_the_one_pecd_accepted() {
    let (c, v) = claim_case();
    let original = tx(s(&v["claim"]["hex"]));
    assert!(original.inputs[0].script_sig.is_empty(), "everything is in the witness");
    assert_eq!(original.inputs[0].witness.len(), 4, "sig, secret, 0x01, script");
    let fee = Amount(c.value.0 - original.outputs[0].value.0);
    let rebuilt = htlc::build_claim(reg(), (c.out, c.value), &c.h, &c.secret, &key(s(&v["keys"]["recipient"])), &original.outputs[0].script_pubkey, fee, 0, SpendOptions::default()).unwrap();
    assert_eq!(rebuilt.serialize(reg()), original.serialize(reg()), "claim bytes");
    assert_eq!(rebuilt.txid(reg()), original.txid(reg()));
    assert_eq!(htlc::extract_secret(reg(), &original, &c.out, &c.h), Some(c.secret), "the secret is readable from the witness");
}

#[test]
fn rebuilt_refund_is_byte_identical_to_the_one_pecd_accepted() {
    let (_, v) = claim_case();
    let original = tx(s(&v["refund"]["hex"]));
    let funding = tx(s(&v["funding"]["hex"]));
    let out = original.inputs[0].prev;
    assert_eq!((out.txid, out.vout), (funding.txid(reg()), 1));
    let value = funding.outputs[1].value;
    // the refund's contract has its own secret hash: its script is the last witness item
    let w = &original.inputs[0].witness;
    assert_eq!(w.len(), 3, "sig, empty, script");
    assert!(w[1].is_empty(), "the refund branch selector is empty (MINIMALIF)");
    let h = htlc::parse_redeem_script(Script::from_bytes(&w[2])).unwrap();
    assert_eq!(funding.outputs[1].script_pubkey, htlc::script_pubkey(reg(), &h));
    let fee = Amount(value.0 - original.outputs[0].value.0);
    let rebuilt = htlc::build_refund(reg(), (out, value), &h, &key(s(&v["keys"]["refund"])), &original.outputs[0].script_pubkey, fee, 0, SpendOptions::default()).unwrap();
    assert_eq!(rebuilt.serialize(reg()), original.serialize(reg()), "refund bytes");
    assert_eq!((rebuilt.lock_time, rebuilt.inputs[0].sequence), (h.locktime, 0xFFFF_FFFE));
}

#[test]
fn a_spend_signed_ahead_finishes_to_the_same_bytes_and_a_wrong_amount_is_refused() {
    let (c, v) = claim_case();
    let to = tx(s(&v["claim"]["hex"])).outputs[0].script_pubkey.clone();
    let (rk, fk) = (key(s(&v["keys"]["recipient"])), key(s(&v["keys"]["refund"])));
    let utxo = (c.out, c.value);
    let o = SpendOptions::default();
    let (skel, sig) = htlc::presign_spend(reg(), utxo, &c.h, &rk, &to, Amount(2_000), 0, o, true).unwrap();
    assert!(skel.inputs[0].witness.is_empty() && skel.inputs[0].script_sig.is_empty());
    assert_eq!(htlc::complete_presigned(reg(), &skel, c.value, &sig, &c.h, Some(&c.secret)).unwrap(), htlc::build_claim(reg(), utxo, &c.h, &c.secret, &rk, &to, Amount(2_000), 0, o).unwrap());
    // a segwit signature commits to the amount: finishing with another amount must be refused
    assert!(htlc::complete_presigned(reg(), &skel, Amount(c.value.0 + 1), &sig, &c.h, Some(&c.secret)).is_err());
    assert!(htlc::complete_presigned(reg(), &skel, c.value, &sig, &c.h, Some(&[1; 32])).is_err(), "wrong secret");
    assert!(htlc::complete_presigned(reg(), &skel, c.value, &sig, &c.h, None).is_err(), "a claim signature is not a refund's");
    let (skel_r, sig_r) = htlc::presign_spend(reg(), utxo, &c.h, &fk, &to, Amount(2_000), 0, o, false).unwrap();
    assert_eq!(htlc::complete_presigned(reg(), &skel_r, c.value, &sig_r, &c.h, None).unwrap(), htlc::build_refund(reg(), utxo, &c.h, &fk, &to, Amount(2_000), 0, o).unwrap());
}

#[test]
fn secret_extraction_checks_the_witness_shape_and_the_hash() {
    let (c, v) = claim_case();
    let claim = tx(s(&v["claim"]["hex"]));
    let mut other = c.h;
    other.secret_hash = [9; 32];
    assert_eq!(htlc::extract_secret(reg(), &claim, &c.out, &other), None, "wrong hash");
    assert_eq!(htlc::extract_secret(reg(), &claim, &OutPoint { txid: Txid([1; 32]), vout: 0 }, &c.h), None, "wrong outpoint");
    let mut t = claim.clone();
    t.inputs[0].witness[2] = vec![0x02];
    assert_eq!(htlc::extract_secret(reg(), &t, &c.out, &c.h), None, "a branch selector that is not 0x01");
    let mut t = claim.clone();
    t.inputs[0].witness.pop();
    assert_eq!(htlc::extract_secret(reg(), &t, &c.out, &c.h), None, "no script");
    // the refund spend has no secret
    let refund = tx(s(&v["refund"]["hex"]));
    assert_eq!(htlc::extract_secret(reg(), &refund, &refund.inputs[0].prev, &c.h), None);
}

struct One(SecretKey);
impl KeySource for One {
    fn secret_key_for(&self, _: &Script) -> Option<SecretKey> {
        Some(self.0)
    }
}

#[test]
fn a_payment_from_p2wpkh_coins_is_signed_with_bip143_and_charged_on_virtual_size() {
    let sk = key("0x1111");
    let secp = Secp256k1::new();
    let pk = PublicKey::from_secret_key(&secp, &sk);
    let mine = p2wpkh_script(&hash160(&pk.serialize()));
    let coin = |n: u8, value: u64| WalletUtxo { outpoint: OutPoint { txid: Txid([n; 32]), vout: 0 }, value: Amount(value), script_pubkey: mine.clone() };
    let utxos = [coin(1, 600_000), coin(2, 900_000)];
    let dest = ScriptBuf::from_bytes(p2wpkh_script(&[5; 20]).into_bytes());
    let t = build_payment(reg(), &utxos, &[(dest, Amount(1_200_000))], &mine, Amount(10_000), &One(sk), 0, SpendOptions::default()).unwrap();
    assert_eq!(t.inputs.len(), 2);
    for (i, input) in t.inputs.iter().enumerate() {
        assert!(input.script_sig.is_empty(), "a segwit input has an empty scriptSig");
        assert_eq!(input.witness.len(), 2);
        // the signature verifies against the BIP143 digest of this input and amount
        let u = utxos.iter().find(|u| u.outpoint == input.prev).unwrap();
        let code = dex_chain::address::p2pkh_script(&hash160(&pk.serialize()));
        let digest = t.segwit_v0_sighash(i, &code, u.value);
        let (flag, der) = input.witness[0].split_last().map(|(f, d)| (*f, d)).unwrap();
        assert_eq!(flag, 1);
        let sig = bitcoin::secp256k1::ecdsa::Signature::from_der(der).unwrap();
        secp.verify_ecdsa(&Message::from_digest(digest), &sig, &pk).expect("valid BIP143 signature");
        assert_eq!(input.witness[1], pk.serialize());
    }
    // fee: at least the minimum relay rate on the virtual size, and not wasteful
    let paid = 1_500_000 - t.outputs.iter().map(|o| o.value.0).sum::<u64>();
    let vsize = t.vsize(reg());
    assert!(paid >= vsize * 10 && paid <= (vsize + 4) * 10, "fee {paid} for {vsize} vbytes at 10 per vbyte");
    assert!(t.serialize(reg()).len() as u64 > vsize, "witness bytes are discounted");
    assert_eq!(Tx::deserialize(&t.serialize(reg()), reg()).unwrap(), t);
}
