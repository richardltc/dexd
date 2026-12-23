//! Fee bumps: a claim or refund that does not confirm is rebuilt with a higher fee, on every coin, whatever its block
//! time. (On a coin with 10-minute blocks the wait is 30 minutes, longer than the 10-minute rebroadcast; the bump
//! must not be postponed by the rebroadcasts, nor by broadcasts that fail.)

mod common;

use common::*;
use dex_swap::*;

fn maker_claiming(b: SideCtx) -> (SwapState, StepContext) {
    let (a, _) = side_ctx_defaults();
    let ctx = StepContext { now: T0, a, b, hold_lock: false };
    let (mut st, _) = SwapState::new_maker(proposal(), make_terms(), T0);
    st.phase = Phase::ClaimingB { tx: None };
    (st, ctx)
}

/// Ticks every `dt` seconds for `secs`, answering builds at once (as the executor does) and optionally failing every
/// broadcast (the executor then clears `last_action_at`). With `seen_unconfirmed`, once a claim has been sent the chain
/// shows it in the mempool, secret and all, and it never confirms. Returns (seconds since the start, what happened).
fn run_seen(mut st: SwapState, mut ctx: StepContext, secs: u32, dt: u32, broadcasts_fail: bool, seen_unconfirmed: bool) -> (SwapState, Vec<(u32, String)>) {
    let mut log: Vec<(u32, String)> = vec![];
    let start = ctx.now;
    while ctx.now - start <= secs {
        let mut events = vec![Event::Tick];
        if seen_unconfirmed && log.iter().any(|(_, w)| w.starts_with("send")) {
            let obs = HtlcObs { txid: [9; 32], vout: 0, value: 5_000, confirmations: 40, spend: Some(SpendObs { secret: Some(SECRET), confirmations: 0 }) };
            events.push(Event::Observed { a: None, b: Some(obs) }); // popped first, so the tick sees it
        }
        while let Some(ev) = events.pop() {
            let (next, actions) = step(&st, &ev, &ctx);
            st = next;
            for a in actions {
                match a {
                    Action::Build { purpose, attempt, .. } => {
                        log.push((ctx.now - start, format!("build {attempt}")));
                        // the executor answers with a transaction; its first byte says which attempt it is
                        events.push(Event::TxBuilt { purpose, raw: vec![attempt as u8, 1, 2, 3] });
                    }
                    Action::Broadcast { raw, .. } => {
                        log.push((ctx.now - start, format!("send {}", raw[0])));
                        if broadcasts_fail {
                            st.last_action_at = None;
                        }
                    }
                    _ => {}
                }
            }
        }
        ctx.now += dt;
    }
    (st, log)
}

fn run(st: SwapState, ctx: StepContext, secs: u32, dt: u32, broadcasts_fail: bool) -> (SwapState, Vec<(u32, String)>) {
    run_seen(st, ctx, secs, dt, broadcasts_fail, false)
}

fn builds(log: &[(u32, String)]) -> Vec<(u32, String)> {
    log.iter().filter(|(_, w)| w.starts_with("build")).cloned().collect()
}

#[test]
fn a_bitcoin_speed_claim_is_bumped_after_three_blocks_despite_rebroadcasts() {
    let (_, d) = side_ctx_defaults();
    let (st, ctx) = maker_claiming(SideCtx { target_secs: 600, min_conf: 6, ..d });
    let (st, log) = run(st, ctx, 4000, 30, false);
    // built at the start, then rebuilt 1800 s (three blocks) after each version was first sent
    let b = builds(&log);
    assert_eq!(b[0], (0, "build 0".into()), "{log:?}");
    assert_eq!(b[1].1, "build 1", "{log:?}");
    assert!((1800..=1860).contains(&b[1].0), "the first bump comes after three blocks, got {}", b[1].0);
    assert_eq!(b[2].1, "build 2", "{log:?}");
    assert!(b[2].0 >= b[1].0 + 1800 && b[2].0 <= b[1].0 + 1860, "{log:?}");
    // meanwhile the same version was resent every 10 minutes
    let sent_v0: Vec<u32> = log.iter().filter(|(_, w)| w == "send 0").map(|(t, _)| *t).collect();
    assert!(sent_v0.len() >= 3 && sent_v0.windows(2).all(|w| w[1] - w[0] >= 600), "{sent_v0:?}");
    assert!(st.attempt >= 2);
}

#[test]
fn a_claim_whose_broadcasts_all_fail_is_still_bumped() {
    let (_, d) = side_ctx_defaults();
    let (st, ctx) = maker_claiming(SideCtx { target_secs: 600, min_conf: 6, ..d });
    let (_, log) = run(st, ctx, 2400, 30, true);
    let b = builds(&log);
    assert!(b.len() >= 2 && b[1].1 == "build 1" && b[1].0 <= 1860, "{log:?}");
}

#[test]
fn fast_chains_are_bumped_as_before() {
    // Litecoin-like: 150 s blocks, so a bump after 450 s
    let (a, _) = side_ctx_defaults();
    let (st, ctx) = maker_claiming(SideCtx { target_secs: 150, min_conf: 6, ..a });
    let (_, log) = run(st, ctx, 1200, 15, false);
    let b = builds(&log);
    assert!(b[1].1 == "build 1" && (450..=480).contains(&b[1].0), "{log:?}");
}

#[test]
fn a_claim_stuck_in_the_mempool_is_bumped_and_the_bump_is_sent() {
    // The maker's own claim shows in the mempool with the secret, and stays there unconfirmed. Each rebuilt claim
    // must still go out (replacing the stuck one), and the bumps must keep coming, or the claim could sit until T2.
    let (_, d) = side_ctx_defaults();
    let (st, ctx) = maker_claiming(SideCtx { target_secs: 600, min_conf: 6, ..d });
    let (st, log) = run_seen(st, ctx, 6000, 30, false, true);
    assert!(matches!(st.phase, Phase::ClaimingB { .. }), "still claiming: {:?}", st.phase);
    let b = builds(&log);
    assert!(b.len() >= 3 && b[1].1 == "build 1" && b[2].1 == "build 2", "{log:?}");
    let first_send = |v: u8| log.iter().find(|(_, w)| *w == format!("send {v}")).map(|(t, _)| *t);
    let (s1, s2) = (first_send(1).expect("bump 1 is sent"), first_send(2).expect("bump 2 is sent"));
    assert!(s1 <= b[1].0 + 30, "bump 1 is sent at once: {log:?}");
    assert!((s1 + 1800..=s1 + 1860).contains(&b[2].0), "the next bump comes three blocks after bump 1 was sent: {log:?}");
    assert!(s2 <= b[2].0 + 30, "{log:?}");
    // the stuck claim is also rebroadcast while it waits
    let sent_v0 = log.iter().filter(|(_, w)| w == "send 0").count();
    assert!(sent_v0 >= 3, "{log:?}");
}

#[test]
fn a_confirmed_spend_is_never_bumped() {
    let (_, d) = side_ctx_defaults();
    let (st, ctx) = maker_claiming(SideCtx { target_secs: 600, min_conf: 6, ..d });
    let (st, _) = run(st, ctx, 100, 30, false);
    // the claim is in a block now, with the secret showing
    let obs = HtlcObs { txid: [9; 32], vout: 0, value: 5_000, confirmations: 40, spend: Some(SpendObs { secret: Some(SECRET), confirmations: 1 }) };
    let later = StepContext { now: T0 + 130, ..ctx };
    let (st, _) = step(&st, &Event::Observed { a: None, b: Some(obs) }, &later);
    let (_, log) = run(st, later, 4000, 60, false);
    assert!(builds(&log).is_empty(), "nothing is rebuilt once the claim is in a block: {log:?}");
}

#[test]
fn saved_swaps_from_before_the_change_still_load() {
    // a record written without the new field (as every record saved before this change is) reads back
    #[derive(serde::Serialize)]
    struct Old<'a> {
        role: &'a Role,
        proposal: &'a Proposal,
        terms: &'a Option<Terms>,
        phase: &'a Phase,
        a: &'a Option<HtlcObs>,
        b: &'a Option<HtlcObs>,
        reason: &'a Option<String>,
        created_at: u32,
        last_action_at: Option<u32>,
        attempt: u32,
        broadcast_started: bool,
        build_pending: bool,
    }
    let (st, _) = SwapState::new_maker(proposal(), make_terms(), T0);
    let old = Old { role: &st.role, proposal: &st.proposal, terms: &st.terms, phase: &st.phase, a: &st.a, b: &st.b, reason: &st.reason, created_at: st.created_at, last_action_at: None, attempt: 3, broadcast_started: true, build_pending: false };
    let mut bytes = vec![];
    ciborium::into_writer(&old, &mut bytes).unwrap();
    let back: SwapState = ciborium::from_reader(&bytes[..]).unwrap();
    assert_eq!((back.attempt, back.broadcast_started, back.tx_first_sent), (3, true, None));
}

#[test]
fn every_rebuild_pays_at_least_the_minimum_relay_fee_more_than_the_one_before() {
    use dex_swap::exec::bump_fee;
    use dex_types::{CoinId, Network};
    let size = 400;
    for coin in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
        let p = dex_chain::params(coin, Network::Mainnet).unwrap();
        let (rate, min) = (p.default_fee_per_kb.0, p.min_relay_fee_per_kb.0);
        let fees: Vec<u64> = (0..6).map(|a| bump_fee(rate, min, a, size).0).collect();
        // BIP125 rule 4: a replacement pays at least the minimum relay fee for its own size on top of what it replaces
        for w in fees.windows(2) {
            assert!(w[1] >= w[0] + min * size / 1000, "{coin}: {fees:?}");
            assert!(w[1] >= w[0] * 3 / 2, "{coin}: still at least half as much again: {fees:?}");
        }
    }
    // RDD's normal rate is its minimum: half again (60,000) would be refused, so the first rebuild adds a whole minimum
    assert_eq!(bump_fee(100_000, 100_000, 1, size).0, 80_000);
    // where the rate is well above the minimum nothing changes: LTC, 10 times its minimum
    assert_eq!(bump_fee(10_000, 1_000, 1, size).0, 6_000);
}

#[test]
fn a_refund_waits_until_the_chain_time_is_past_the_refund_time() {
    // nodes take a time-locked refund only once the median time is past its lock time (BIP113), not at it
    let terms = make_terms();
    let (a, b) = side_ctx_defaults();
    let (mut st, _) = SwapState::new_maker(proposal(), terms.clone(), T0);
    st.phase = Phase::WaitingToRefundA;
    st.a = Some(HtlcObs { txid: [9; 32], vout: 0, value: proposal().amount_a, confirmations: 40, spend: None });
    let at = |t: u32| StepContext { now: t, a: SideCtx { chain_time: t, ..a }, b: SideCtx { chain_time: t, ..b }, hold_lock: false };
    let (st1, _) = step(&st, &Event::Tick, &at(terms.t1));
    assert_eq!(st1.phase, Phase::WaitingToRefundA, "at exactly the refund time the refund would be refused");
    let (st2, actions) = step(&st, &Event::Tick, &at(terms.t1 + 1));
    assert_eq!(st2.phase, Phase::RefundingA { tx: None });
    let (_, actions) = if actions.is_empty() { step(&st2, &Event::Tick, &at(terms.t1 + 1)) } else { (st2, actions) };
    assert!(actions.iter().any(|x| matches!(x, Action::Build { purpose: BuildPurpose::RefundA, .. })), "{actions:?}");
}

#[test]
fn a_transaction_cut_off_while_being_sent_is_sent_at_once_after_a_restart() {
    let (mut st, _) = SwapState::new_maker(common::proposal(), common::make_terms(), common::T0);
    st.phase = Phase::FundingA { tx: Some(vec![1]) };
    let (a, b) = common::side_ctx_defaults();
    let ctx = StepContext { now: common::T0 + 10, a, b, hold_lock: false };
    let sends = |acts: &[Action]| acts.iter().any(|a| matches!(a, Action::Broadcast { .. }));
    let (saved, acts) = step(&st, &Event::Tick, &ctx);
    assert!(sends(&acts), "the first send");
    // stopped before it was known how the send went
    let mut loaded = saved.clone();
    loaded.after_load();
    assert_eq!(loaded.delivery, Delivery::Maybe);
    assert!(sends(&step(&loaded, &Event::Tick, &ctx).1), "sent again without waiting");
    // known to have been taken by a peer: the usual wait
    let mut taken = saved;
    taken.note_send(Delivery::Yes);
    taken.after_load();
    assert!(!sends(&step(&taken, &Event::Tick, &ctx).1));
}
