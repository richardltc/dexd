//! Fee bumps: a claim or refund that does not confirm is rebuilt with a higher fee, on every coin, whatever its block
//! time. (On a coin with 10-minute blocks the wait is 30 minutes, longer than the 10-minute rebroadcast; the bump
//! must not be postponed by the rebroadcasts, nor by broadcasts that fail.)

mod common;

use common::*;
use dex_swap::*;

fn maker_claiming(b: SideCtx) -> (SwapState, StepContext) {
    let (a, _) = side_ctx_defaults();
    let ctx = StepContext { now: T0, a, b };
    let (mut st, _) = SwapState::new_maker(proposal(), make_terms(), T0);
    st.phase = Phase::ClaimingB { tx: None };
    (st, ctx)
}

/// Ticks every `dt` seconds for `secs`, answering builds at once (as the executor does) and optionally failing every
/// broadcast (the executor then clears `last_action_at`). Returns (seconds since the start, what happened).
fn run(mut st: SwapState, mut ctx: StepContext, secs: u32, dt: u32, broadcasts_fail: bool) -> (SwapState, Vec<(u32, String)>) {
    let mut log = vec![];
    let start = ctx.now;
    while ctx.now - start <= secs {
        let mut events = vec![Event::Tick];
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
