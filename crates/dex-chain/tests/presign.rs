//! A spend signed ahead of time and finished later is byte for byte the spend built in one go.

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use dex_chain::address::p2pkh_script;
use dex_chain::htlc::{HtlcParams, SpendOptions, build_claim, build_refund, complete_presigned, presign_spend};
use dex_chain::{OutPoint, Txid, params};
use dex_types::{Amount, CoinId, Network};

fn setup() -> (HtlcParams, SecretKey, SecretKey, [u8; 32]) {
    let secp = Secp256k1::new();
    let (r, f) = (SecretKey::from_slice(&[3; 32]).unwrap(), SecretKey::from_slice(&[4; 32]).unwrap());
    let secret = [9u8; 32];
    let h = HtlcParams { secret_hash: sha256::Hash::hash(&secret).to_byte_array(), recipient: PublicKey::from_secret_key(&secp, &r), refund: PublicKey::from_secret_key(&secp, &f), locktime: 1_800_000_000 };
    (h, r, f, secret)
}

#[test]
fn presigned_claims_and_refunds_equal_direct_builds_on_every_chain() {
    let (h, r, f, secret) = setup();
    let utxo = (OutPoint { txid: Txid([7; 32]), vout: 1 }, Amount(1_000_000));
    let to = p2pkh_script(&[5; 20]);
    for coin in [CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
        let Some(p) = params(coin, Network::Regtest) else { continue };
        let o = SpendOptions::default();
        let (skel, sig) = presign_spend(p, utxo, &h, &r, &to, Amount(2_000), 1_700_000_000, o, true).unwrap();
        assert_eq!(complete_presigned(p, &skel, utxo.1, &sig, &h, Some(&secret)).unwrap(), build_claim(p, utxo, &h, &secret, &r, &to, Amount(2_000), 1_700_000_000, o).unwrap(), "{coin:?} claim");
        let (skel, sig) = presign_spend(p, utxo, &h, &f, &to, Amount(2_000), 1_700_000_000, o, false).unwrap();
        assert_eq!(complete_presigned(p, &skel, utxo.1, &sig, &h, None).unwrap(), build_refund(p, utxo, &h, &f, &to, Amount(2_000), 1_700_000_000, o).unwrap(), "{coin:?} refund");
    }
}

#[test]
fn a_damaged_or_mismatched_presigned_spend_is_refused() {
    let (h, r, f, secret) = setup();
    let p = params(CoinId::Ltc, Network::Regtest).unwrap();
    let utxo = (OutPoint { txid: Txid([7; 32]), vout: 1 }, Amount(1_000_000));
    let to = p2pkh_script(&[5; 20]);
    let o = SpendOptions::default();
    let (skel, sig) = presign_spend(p, utxo, &h, &r, &to, Amount(2_000), 0, o, true).unwrap();
    // wrong secret
    assert!(complete_presigned(p, &skel, utxo.1, &sig, &h, Some(&[1; 32])).is_err());
    // a claim signature cannot be used as a refund (it is checked against the refund key)
    assert!(complete_presigned(p, &skel, utxo.1, &sig, &h, None).is_err());
    // the payout changed after signing
    let mut changed = skel.clone();
    changed.outputs[0].script_pubkey = p2pkh_script(&[6; 20]);
    assert!(complete_presigned(p, &changed, utxo.1, &sig, &h, Some(&secret)).is_err());
    // a flipped bit in the signature
    let mut bad = sig.clone();
    bad[10] ^= 1;
    assert!(complete_presigned(p, &skel, utxo.1, &bad, &h, Some(&secret)).is_err());
    assert!(complete_presigned(p, &skel, utxo.1, &[], &h, Some(&secret)).is_err());
    // a key that is not the contract's
    assert!(presign_spend(p, utxo, &h, &f, &to, Amount(2_000), 0, o, true).is_err());
}
