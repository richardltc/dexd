//! A trade report is believed only if the chains show it: real transactions in real blocks, one secret on both chains.

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use dex_chain::address::p2pkh_script;
use dex_chain::htlc::{HtlcParams, SpendOptions, build_claim, script_pubkey};
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, OutPoint, Tx, TxIn, TxOut, Txid, params};
use dex_spv::header::{BlockHeader, merkle_root};
use dex_spv::Block;
use dex_swap::trade::*;
use dex_types::{Amount, CoinId, Network};

struct Chain {
    roots: Vec<(Hash32, u32)>, // index = height
}

impl HeaderView for Chain {
    fn tip_height(&self) -> u32 {
        self.roots.len() as u32 - 1
    }
    fn header(&self, h: u32) -> Option<(Hash32, u32)> {
        self.roots.get(h as usize).copied()
    }
}

fn plain(p: &ChainParams, tag: u8, outs: Vec<TxOut>) -> Tx {
    let _ = p;
    Tx { version: 1, time: None, inputs: vec![TxIn { prev: OutPoint { txid: Txid([tag; 32]), vout: 0 }, script_sig: bitcoin::ScriptBuf::from_bytes(vec![0x51; 30]), sequence: 0xffff_ffff, witness: vec![] }], outputs: outs, lock_time: 0 }
}

fn keys(n: u8) -> (SecretKey, PublicKey) {
    let sk = SecretKey::from_slice(&[n; 32]).unwrap();
    (sk, PublicKey::from_secret_key(&Secp256k1::new(), &sk))
}

struct Built {
    side: SideProof,
    chain: Chain,
}

/// One coin: a contract funded in a block at height 10 and claimed in a block at height 12, on a chain 30 blocks long.
fn build_side(coin: CoinId, secret: &[u8; 32], locktime: u32, amount: u64, ks: (u8, u8)) -> Built {
    let p = params(coin, Network::Regtest).unwrap();
    let (rsk, rpk) = keys(ks.0);
    let (_, fpk) = keys(ks.1);
    let h = HtlcParams { secret_hash: sha256::Hash::hash(secret).to_byte_array(), recipient: rpk, refund: fpk, locktime };
    let fund = plain(p, 1, vec![TxOut { value: Amount(amount), script_pubkey: script_pubkey(p, &h) }, TxOut { value: Amount(5), script_pubkey: p2pkh_script(&[1; 20]) }]);
    let fund_id = fund.txid(p);
    let claim = build_claim(p, (OutPoint { txid: fund_id, vout: 0 }, Amount(amount)), &h, secret, &rsk, &p2pkh_script(&[7; 20]), Amount(1_000), 1_700_000_000, SpendOptions::default()).unwrap();
    let block_of = |txs: Vec<Tx>, height: u32| Block {
        header: BlockHeader { version: 4, prev: [0; 32], merkle_root: merkle_root(&txs.iter().map(|t| t.txid(p).0).collect::<Vec<_>>()).unwrap(), time: 1_700_000_000 + height * 60, bits: 0, nonce: 0, accumulator: None },
        txs,
        trailer: vec![],
    };
    let fund_block = block_of(vec![plain(p, 2, vec![]), plain(p, 3, vec![]), fund.clone(), plain(p, 4, vec![])], 10);
    let claim_block = block_of(vec![plain(p, 5, vec![]), claim.clone(), plain(p, 6, vec![])], 12);
    let mut roots = vec![([9u8; 32], 1_700_000_000u32); 31];
    for (b, height) in [(&fund_block, 10usize), (&claim_block, 12)] {
        roots[height] = (b.header.merkle_root, b.header.time);
    }
    let side = SideProof {
        coin,
        vout: 0,
        fund: proof_from_block(&fund_block, 10, &fund_id.0, p).unwrap(),
        claim: proof_from_block(&claim_block, 12, &claim.txid(p).0, p).unwrap(),
    };
    Built { side, chain: Chain { roots } }
}

fn trade() -> (TradeReport, Chain, Chain) {
    let secret = [9u8; 32];
    // the maker's coin (A) is locked longer than the taker's (B)
    let a = build_side(CoinId::Ltc, &secret, 1_800_000_000 + 13 * 3600, 2_000_000, (3, 4));
    let b = build_side(CoinId::Rdd, &secret, 1_800_000_000, 3_500_000, (5, 6));
    (TradeReport { a: a.side, b: b.side }, a.chain, b.chain)
}

#[test]
fn a_real_trade_checks_out_and_every_figure_comes_from_the_chains() {
    let (r, ca, cb) = trade();
    let v = verify(&r, Network::Regtest, &ca, &cb).unwrap();
    assert_eq!((v.coin_a, v.coin_b, v.amount_a, v.amount_b), (CoinId::Ltc, CoinId::Rdd, 2_000_000, 3_500_000));
    assert_eq!(v.time, 1_700_000_000 + 12 * 60);
    assert_eq!(v.secret_hash, sha256::Hash::hash(&[9u8; 32]).to_byte_array());
    // it survives the wire, and stays small
    let bytes = encode(&r).unwrap();
    assert!(bytes.len() < 4_000, "{} bytes", bytes.len());
    assert_eq!(decode(&bytes).unwrap(), r);
}

#[test]
fn a_changed_figure_or_a_missing_proof_is_refused() {
    let (r, ca, cb) = trade();
    let ok = |r: &TradeReport| verify(r, Network::Regtest, &ca, &cb);
    // a transaction that is not in the block it names
    let mut x = r.clone();
    x.a.fund.index ^= 1;
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
    // a flipped byte in a transaction
    let mut x = r.clone();
    let n = x.b.claim.raw.len() - 8;
    x.b.claim.raw[n] ^= 1;
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
    // a branch cut short
    let mut x = r.clone();
    x.b.fund.branch.truncate(32);
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
    // the funding of one contract used as the other's
    let mut x = r.clone();
    x.a.fund = r.a.claim.clone();
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
    // the same coin twice
    let mut x = r.clone();
    x.b.coin = CoinId::Ltc;
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
    // a wrong output number
    let mut x = r.clone();
    x.a.vout = 1;
    assert!(matches!(ok(&x), Err(Refusal::Invalid(_))));
}

#[test]
fn two_contracts_with_different_secrets_are_not_one_trade() {
    let a = build_side(CoinId::Ltc, &[9; 32], 1_800_000_000 + 13 * 3600, 2_000_000, (3, 4));
    let b = build_side(CoinId::Rdd, &[8; 32], 1_800_000_000, 3_500_000, (5, 6));
    let r = TradeReport { a: a.side, b: b.side };
    assert_eq!(verify(&r, Network::Regtest, &a.chain, &b.chain), Err(Refusal::Invalid("the two contracts do not share a secret")));
}

#[test]
fn refund_times_that_a_dexd_swap_would_never_use_are_refused() {
    let a = build_side(CoinId::Ltc, &[9; 32], 1_800_000_000 + 3600, 2_000_000, (3, 4));
    let b = build_side(CoinId::Rdd, &[9; 32], 1_800_000_000, 3_500_000, (5, 6));
    let r = TradeReport { a: a.side, b: b.side };
    assert!(matches!(verify(&r, Network::Regtest, &a.chain, &b.chain), Err(Refusal::Invalid(_))));
}

#[test]
fn a_header_this_client_lacks_or_a_claim_too_shallow_is_not_a_verdict() {
    let (r, mut ca, cb) = trade();
    // the client has not synced up to the claim's block yet
    ca.roots.truncate(12);
    assert!(matches!(verify(&r, Network::Regtest, &ca, &cb), Err(Refusal::Unknown(_))));
    // synced, but only 3 blocks deep
    let (r, mut ca, cb) = trade();
    ca.roots.truncate(15);
    assert!(matches!(verify(&r, Network::Regtest, &ca, &cb), Err(Refusal::Unknown(_))));
}

#[test]
fn a_plain_payment_is_not_a_contract_and_garbage_does_not_decode() {
    let (mut r, ca, cb) = trade();
    // the "claim" is some other transaction in the same block
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let other = plain(p, 5, vec![]);
    r.a.claim.raw = other.serialize(p);
    assert!(matches!(verify(&r, Network::Regtest, &ca, &cb), Err(Refusal::Invalid(_))));
    assert_eq!(decode(&[]), Err(ReportError::Malformed));
    assert_eq!(decode(&[0x82, 0x02, 0x80]), Err(ReportError::Version(2)));
    assert_eq!(decode(&vec![0u8; MAX_LEN + 1]), Err(ReportError::TooLarge));
}
