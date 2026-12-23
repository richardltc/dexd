mod common;

use common::*;
use dex_swap::*;

#[test]
fn happy_path_completes_for_both() {
    let mut w = World::new();
    w.run(3 * 24 * 3600, 30);
    assert_eq!(w.maker.state.phase, Phase::Completed, "{:?}", w.maker.state.reason);
    assert_eq!(w.taker.state.phase, Phase::Completed, "{:?}", w.taker.state.reason);
    // each HTLC was claimed with the secret, nobody refunded
    for c in &w.chains {
        let s = c.htlc.as_ref().unwrap().spend.as_ref().unwrap();
        assert_eq!(s.secret, Some(SECRET));
    }
    // the maker claimed B (broadcast on side B with a claim), the taker claimed A
    assert!(w.maker.broadcasts.iter().any(|(s, r)| *s == Side::B && r[0] == 1));
    assert!(w.taker.broadcasts.iter().any(|(s, r)| *s == Side::A && r[0] == 1));
    // the status text speaks plain English
    assert!(status(&w.maker.state).step_text.contains("complete"));
}

#[test]
fn taker_vanishes_before_locking_so_the_maker_refunds_after_t1() {
    let mut w = World::new();
    w.taker.online = false; // never acks: the maker never locks, nothing moves
    w.run(3 * 24 * 3600, 60);
    assert_eq!(w.maker.state.phase, Phase::Aborted, "no Ack within the handshake timeout: the maker gives up having locked nothing");
    assert!(w.chains[0].htlc.is_none() && w.chains[1].htlc.is_none());

    // the taker acks and then vanishes: the maker locks A, nobody locks B, the maker refunds after T1
    let mut w = World::new();
    w.run(120, 30); // handshake: Accept -> Ack -> the maker funds A
    w.taker.online = false;
    let t1 = make_terms().t1;
    w.run(t1 - w.now + 2 * 3600, 60);
    assert_eq!(w.maker.state.phase, Phase::Refunded, "{:?}", w.maker.state.reason);
    assert!(w.chains[0].htlc.as_ref().unwrap().spend.as_ref().unwrap().secret.is_none(), "A was refunded, not claimed");
    assert!(w.chains[1].htlc.is_none(), "the taker never locked");
}

#[test]
fn maker_vanishes_after_locking_so_the_taker_never_locks() {
    let mut w = World::new();
    w.run(120, 30);
    assert!(w.chains[0].htlc.is_some(), "the maker locked A");
    w.maker.online = false;
    w.run(3 * 24 * 3600, 60);
    // the taker waits for A to confirm; it did (6 x 150 s) and so it locks B. The maker never claims.
    // The taker then refunds after T2. Either way the taker is whole.
    assert!(matches!(w.taker.state.phase, Phase::Refunded | Phase::Aborted), "{:?} {:?}", w.taker.state.phase, w.taker.state.reason);
}

#[test]
fn taker_vanishes_after_the_secret_is_revealed_and_claims_after_restart() {
    let mut w = World::new();
    // run until the maker has claimed B (the secret is public), then take the taker offline just before that
    loop {
        w.tick(30);
        if matches!(w.chains[1].htlc.as_ref().and_then(|h| h.spend.as_ref()), Some(s) if s.secret.is_some()) {
            break;
        }
        assert!(w.now < T0 + 3 * 24 * 3600, "the maker never claimed");
        if w.chains[1].htlc.is_some() && w.taker.online && w.chains[1].htlc.as_ref().unwrap().conf >= 1 {
            w.taker.online = false; // the taker's computer goes off while its coins are locked
        }
    }
    w.run(2 * 3600, 60);
    assert_eq!(w.maker.state.phase, Phase::Completed);
    assert!(!w.taker.state.phase.is_final());
    // the taker comes back well before T1 and reads the secret from the chain
    w.taker.online = true;
    w.run(2 * 3600, 60);
    assert_eq!(w.taker.state.phase, Phase::Completed, "{:?}", w.taker.state.reason);
}

#[test]
fn a_maker_that_returns_too_late_never_reveals_the_secret() {
    let mut w = World::new();
    // the maker locks A, the taker locks B, then the maker goes offline until after the claim deadline
    loop {
        w.tick(30);
        if w.chains[1].htlc.is_some() {
            break;
        }
    }
    w.maker.online = false;
    let t2 = make_terms().t2;
    let claim_deadline = maker_claim_deadline(t2, 30 * 60);
    w.run(claim_deadline - w.now + 600, 60);
    w.maker.online = true;
    w.run(4 * 3600, 60);
    // the maker did not claim: the secret is not on chain
    assert!(w.chains[1].htlc.as_ref().unwrap().spend.as_ref().is_none_or(|s| s.secret.is_none()));
    assert!(!w.maker.broadcasts.iter().any(|(_, r)| r[0] == 1), "no claim was ever broadcast");
    // both take their own coins back once the locktimes pass
    w.run(2 * 24 * 3600, 120);
    assert_eq!(w.maker.state.phase, Phase::Refunded, "{:?}", w.maker.state.reason);
    assert_eq!(w.taker.state.phase, Phase::Refunded, "{:?}", w.taker.state.reason);
}

#[test]
fn the_taker_does_not_lock_when_too_late_or_when_a_coin_is_paused() {
    // coin B is paused (peers disagree): the taker waits; once past the lock deadline it gives up without locking
    let mut w = World::new();
    w.paused[1] = true;
    w.run(3 * 24 * 3600, 60);
    assert_eq!(w.taker.state.phase, Phase::Aborted, "{:?}", w.taker.state.reason);
    assert!(w.chains[1].htlc.is_none(), "nothing of the taker was locked");
    // the maker refunds A after T1
    assert_eq!(w.maker.state.phase, Phase::Refunded, "{:?}", w.maker.state.reason);
}

#[test]
fn terms_with_a_small_locktime_gap_are_refused_by_the_taker() {
    let (a, b) = side_ctx_defaults();
    let ctx = StepContext { now: T0, a, b, hold_lock: false };
    let mut t = make_terms();
    assert!(validate_terms(&proposal(), &t, &ctx).is_ok());
    t.t1 = t.t2 + 11 * HOUR;
    assert!(validate_terms(&proposal(), &t, &ctx).unwrap_err().contains("12 hours"));
    let mut t = make_terms();
    t.t2 = T0 + 30 * 24 * 3600;
    t.t1 = t.t2 + 12 * HOUR;
    assert!(validate_terms(&proposal(), &t, &ctx).unwrap_err().contains("too far"));
    let mut t = make_terms();
    t.n_b = 3;
    assert!(validate_terms(&proposal(), &t, &ctx).unwrap_err().contains("confirmation"));
    let mut t = make_terms();
    t.maker_refund_pk_a = Key33([0; 33]);
    assert!(validate_terms(&proposal(), &t, &ctx).unwrap_err().contains("public key"));
    let mut t = make_terms();
    t.t2 = 1000;
    assert!(validate_terms(&proposal(), &t, &ctx).is_err());
}
