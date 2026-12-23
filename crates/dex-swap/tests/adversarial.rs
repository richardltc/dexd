//! A hostile counterparty or peer. Whatever bytes or messages arrive, nothing may panic, no coins may be locked on
//! bad terms, and a message that is out of turn or for another swap must change nothing.

mod common;

use common::*;
use dex_swap::msg;
use dex_swap::*;
use proptest::prelude::*;

fn ctx() -> StepContext {
    let (a, b) = side_ctx_defaults();
    StepContext { now: T0, a, b, hold_lock: false }
}

fn taker() -> SwapState {
    SwapState::new_taker(proposal(), T0).0
}

fn maker() -> SwapState {
    SwapState::new_maker(proposal(), make_terms(), T0).0
}

fn msg_event(m: SwapMessage) -> Event {
    Event::Message(m)
}

fn accept(t: Terms) -> SwapMessage {
    SwapMessage::Accept { swap_id: proposal().swap_id, terms: t }
}

fn locks_coins(actions: &[Action]) -> bool {
    actions.iter().any(|a| matches!(a, Action::Build { .. } | Action::Broadcast { .. }))
}

// ---------- the wire format ----------

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test]
    fn random_bytes_never_panic_the_decoder(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        let _ = msg::decode(&bytes);
    }

    #[test]
    fn damaged_valid_messages_never_panic_and_never_decode_to_something_else_silently(pos in 0usize..400, byte in any::<u8>(), cut in 0usize..400) {
        let good = msg::encode(&accept(make_terms())).unwrap();
        let mut bad = good.clone();
        let i = pos % bad.len();
        bad[i] = byte;
        if let Ok(m) = msg::decode(&bad) {
            // whatever it decodes to must itself be a well-formed message
            prop_assert!(msg::decode(&msg::encode(&m).unwrap()).is_ok());
        }
        let _ = msg::decode(&good[..cut % good.len()]);
    }
}

#[test]
fn nesting_bombs_and_absurd_lengths_are_refused_without_blowing_up() {
    // 100 000 nested arrays
    let mut deep = vec![0x82, 0x01];
    deep.extend(std::iter::repeat_n(0x81u8, 100_000));
    assert!(msg::decode(&deep).is_err());
    // an array that claims 2^64-1 items, a byte string that claims 2^64-1 bytes
    assert!(msg::decode(&[0x82, 0x01, 0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
    assert!(msg::decode(&[0x82, 0x01, 0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
    // a text string claiming 4 GB
    assert!(msg::decode(&[0x82, 0x01, 0x7a, 0xff, 0xff, 0xff, 0xff]).is_err());
}

// ---------- the taker checks the maker's terms ----------

fn refused(t: Terms, ctx: &StepContext) {
    let (st, actions) = step(&taker(), &msg_event(accept(t.clone())), ctx);
    assert_eq!(st.phase, Phase::Aborted, "terms {t:?} must be refused");
    assert!(!locks_coins(&actions), "nothing may be locked on refused terms");
    assert!(st.terms.is_none());
}

#[test]
fn the_taker_refuses_every_kind_of_bad_terms() {
    let c = ctx();
    let good = make_terms();
    assert_eq!(step(&taker(), &msg_event(accept(good.clone())), &c).0.phase, Phase::WaitingForA, "the good terms are accepted");

    refused(Terms { maker_refund_pk_a: Key33([0; 33]), ..good.clone() }, &c);
    refused(Terms { maker_recipient_pk_b: Key33([5; 33]), ..good.clone() }, &c);
    // locktimes that are block heights, not timestamps
    refused(Terms { t1: 700_000, ..good.clone() }, &c);
    refused(Terms { t2: 0, ..good.clone() }, &c);
    // too small a gap between the two locks, none, or the wrong way round
    refused(Terms { t1: good.t2 + 3600, ..good.clone() }, &c);
    refused(Terms { t1: good.t2, ..good.clone() }, &c);
    refused(Terms { t1: good.t2 - 1, ..good.clone() }, &c);
    refused(Terms { t1: good.t2 + 11 * 3600, ..good.clone() }, &c);
    // the taker's coins would be locked for a very long time
    refused(Terms { t1: good.t1 + 400 * 86_400, t2: good.t2 + 400 * 86_400, ..good.clone() }, &c);
    refused(Terms { t2: u32::MAX, ..good.clone() }, &c);
    refused(Terms { t1: u32::MAX, t2: u32::MAX - 1, ..good.clone() }, &c);
    // confirmation counts below the chain's minimum, or absurdly high
    refused(Terms { n_a: 0, ..good.clone() }, &c);
    refused(Terms { n_b: 1, ..good.clone() }, &c);
    refused(Terms { n_a: 1001, ..good.clone() }, &c);
    refused(Terms { n_b: u32::MAX, ..good.clone() }, &c);
    // too late: the locks would be too close for the taker to fund safely
    let late = StepContext { now: good.t2, ..ctx() };
    refused(good.clone(), &late);
}

#[test]
fn a_proposal_for_nothing_is_refused_by_the_taker() {
    let mut p = proposal();
    p.amount_b = 0;
    let st = SwapState::new_taker(p.clone(), T0).0;
    let (st, actions) = step(&st, &msg_event(SwapMessage::Accept { swap_id: p.swap_id, terms: make_terms() }), &ctx());
    assert_eq!(st.phase, Phase::Aborted);
    assert!(!locks_coins(&actions));
}

// ---------- messages that are out of turn, repeated, forged or for another swap ----------

fn unchanged(st: &SwapState, m: SwapMessage) {
    let (after, actions) = step(st, &msg_event(m.clone()), &ctx());
    assert_eq!(&after, st, "{m:?} must change nothing in {:?}", st.phase);
    assert!(actions.is_empty(), "{m:?} must trigger nothing in {:?}: {actions:?}", st.phase);
}

fn all_messages(id: [u8; 32]) -> Vec<SwapMessage> {
    let k = Key33([2; 33]);
    vec![
        SwapMessage::Propose(Proposal { swap_id: id, ..proposal() }),
        SwapMessage::Accept { swap_id: id, terms: make_terms() },
        SwapMessage::Reject { swap_id: id, reason_code: 1, message: "no".into() },
        SwapMessage::Ack { swap_id: id },
        SwapMessage::FundingNotice { swap_id: id, coin: dex_types::CoinId::Ltc, txid: [9; 32], vout: 0 },
        SwapMessage::Abort { swap_id: id, reason_code: 1, message: "bye".into() },
        SwapMessage::Accept { swap_id: id, terms: Terms { maker_refund_pk_a: k, ..make_terms() } },
    ]
}

#[test]
fn messages_for_another_swap_change_nothing() {
    for st in [taker(), maker()] {
        for m in all_messages([0xEE; 32]) {
            unchanged(&st, m);
        }
    }
}

#[test]
fn a_proposal_message_never_changes_a_running_swap() {
    for st in [taker(), maker()] {
        unchanged(&st, SwapMessage::Propose(proposal()));
    }
}

#[test]
fn the_taker_ignores_messages_only_a_taker_sends() {
    let st = taker();
    unchanged(&st, SwapMessage::Ack { swap_id: proposal().swap_id });
    unchanged(&st, SwapMessage::FundingNotice { swap_id: proposal().swap_id, coin: dex_types::CoinId::Ltc, txid: [9; 32], vout: 0 });
}

#[test]
fn the_maker_ignores_messages_only_a_maker_sends() {
    let st = maker();
    unchanged(&st, accept(make_terms()));
    unchanged(&st, SwapMessage::Reject { swap_id: proposal().swap_id, reason_code: 1, message: "x".into() });
}

#[test]
fn a_repeated_accept_cannot_change_agreed_terms() {
    let (st, _) = step(&taker(), &msg_event(accept(make_terms())), &ctx());
    assert_eq!(st.phase, Phase::WaitingForA);
    // a second Accept, even with better-looking terms, is ignored once the first was taken
    let other = Terms { n_a: 7, ..make_terms() };
    unchanged(&st, accept(other));
    unchanged(&st, accept(make_terms()));
}

#[test]
fn an_abort_or_reject_after_coins_are_locked_does_not_cancel_anything() {
    // the maker, once it has funded or is waiting for B
    for phase in [Phase::FundingA { tx: None }, Phase::WaitingForB, Phase::ClaimingB { tx: None }, Phase::WaitingToRefundA, Phase::RefundingA { tx: None }] {
        let mut st = maker();
        st.phase = phase.clone();
        for m in all_messages(proposal().swap_id) {
            let (after, _) = step(&st, &msg_event(m.clone()), &ctx());
            assert_eq!(after.phase, st.phase, "{m:?} moved the maker out of {phase:?}");
        }
    }
    // the taker, once it has seen the maker's lock
    for phase in [Phase::FundingB { tx: None }, Phase::WaitingForSecret, Phase::WaitingToRefundB, Phase::RefundingB { tx: None }] {
        let mut st = taker();
        st.phase = phase.clone();
        for m in all_messages(proposal().swap_id) {
            let (after, _) = step(&st, &msg_event(m.clone()), &ctx());
            assert_eq!(after.phase, st.phase, "{m:?} moved the taker out of {phase:?}");
        }
    }
}

#[test]
fn a_finished_swap_ignores_everything() {
    for phase in [Phase::Completed, Phase::Refunded, Phase::Aborted, Phase::Failed] {
        for mut st in [taker(), maker()] {
            st.phase = phase.clone();
            for m in all_messages(proposal().swap_id) {
                unchanged(&st, m);
            }
        }
    }
}

// ---------- lies about the chains ----------

fn obs(value: u64, conf: u32, secret: Option<[u8; 32]>) -> HtlcObs {
    HtlcObs { txid: [3; 32], vout: 0, value, confirmations: conf, spend: secret.map(|s| SpendObs { confirmations: 1, secret: Some(s) }) }
}

#[test]
fn the_taker_does_not_lock_against_an_underfunded_or_unconfirmed_contract() {
    let (mut st, _) = step(&taker(), &msg_event(accept(make_terms())), &ctx());
    assert_eq!(st.phase, Phase::WaitingForA);
    let p = proposal();
    // one unit short, however many confirmations
    for o in [obs(p.amount_a - 1, 10_000, None), obs(0, 10_000, None), obs(p.amount_a, 0, None), obs(p.amount_a, make_terms().n_a - 1, None)] {
        let (after, actions) = step(&st, &Event::Observed { a: Some(o.clone()), b: None }, &ctx());
        let (after, more) = step(&after, &Event::Tick, &ctx());
        assert_eq!(after.phase, Phase::WaitingForA, "{o:?}");
        assert!(!locks_coins(&actions) && !locks_coins(&more), "{o:?} must not make the taker lock coins");
        st = after;
    }
    // exactly enough is accepted: the funding is built at once
    let (after, actions) = step(&st, &Event::Observed { a: Some(obs(p.amount_a, make_terms().n_a, None)), b: None }, &ctx());
    assert!(matches!(after.phase, Phase::FundingB { .. }), "{:?}", after.phase);
    assert!(actions.iter().any(|a| matches!(a, Action::Build { purpose: BuildPurpose::FundB, .. })), "{actions:?}");
}

#[test]
fn a_wrong_secret_on_the_chain_is_never_used() {
    // the maker's contract B was spent with a secret that does not match the hash: the taker must not claim with it
    let mut st = taker();
    st.terms = Some(make_terms());
    st.phase = Phase::WaitingForSecret;
    st.a = Some(obs(proposal().amount_a, 100, None));
    st.b = Some(obs(proposal().amount_b, 100, None));
    let (after, actions) = step(&st, &Event::Observed { a: st.a.clone(), b: Some(obs(proposal().amount_b, 100, Some([0xAA; 32]))) }, &ctx());
    let (after, more) = step(&after, &Event::Tick, &ctx());
    assert!(!matches!(after.phase, Phase::ClaimingA { .. }), "{:?}", after.phase);
    assert!(!locks_coins(&actions) && !locks_coins(&more));
    // the right secret is used
    let (after, _) = step(&st, &Event::Observed { a: st.a.clone(), b: Some(obs(proposal().amount_b, 100, Some(SECRET))) }, &ctx());
    let (after, _) = step(&after, &Event::Tick, &ctx());
    assert!(matches!(after.phase, Phase::ClaimingA { .. }), "{:?}", after.phase);
}
