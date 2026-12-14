//! Random schedules of parties going offline, coins pausing and messages being lost. Whatever happens, the
//! protocol's safety rules must hold and, once everyone is back, every swap must end.

mod common;

use common::*;
use dex_swap::*;
use proptest::prelude::*;

#[derive(Clone, Debug)]
struct Segment {
    secs: u32,
    maker_online: bool,
    taker_online: bool,
    pause_a: bool,
    pause_b: bool,
    drop_messages: bool,
}

fn segment() -> impl Strategy<Value = Segment> {
    (60u32..36_000, any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(secs, maker_online, taker_online, pause_a, pause_b, drop_messages)| Segment { secs, maker_online, taker_online, pause_a, pause_b, drop_messages })
}

/// No party is offline in two segments in a row, so no outage lasts longer than 10 hours, which is inside the
/// protocol's safety margin (12 hours between the locktimes). Longer outages are the user's own risk.
fn plan() -> impl Strategy<Value = Vec<Segment>> {
    proptest::collection::vec(segment(), 1..10).prop_map(|mut v| {
        for i in 1..v.len() {
            if !v[i - 1].maker_online {
                v[i].maker_online = true;
            }
            if !v[i - 1].taker_online {
                v[i].taker_online = true;
            }
        }
        v
    })
}

fn is_claim(kind: u8) -> bool {
    kind == 1
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    #[test]
    fn safety_and_termination_under_random_failures(plan in plan()) {
        let mut w = World::new();
        for seg in &plan {
            w.maker.online = seg.maker_online;
            w.taker.online = seg.taker_online;
            w.paused = [seg.pause_a, seg.pause_b];
            w.drop_messages = seg.drop_messages;
            w.run(seg.secs, 60);
        }
        // everyone comes back, the network heals, and time passes beyond both locktimes
        w.maker.online = true;
        w.taker.online = true;
        w.paused = [false, false];
        w.drop_messages = false;
        w.run(4 * 24 * 3600, 120);

        let (m, t) = (&w.maker.state, &w.taker.state);
        let terms = make_terms();
        let ct_b = 30 * 60;

        // 1. every swap ends
        prop_assert!(m.phase.is_final(), "maker stuck in {:?}: {:?}", m.phase, m.reason);
        prop_assert!(t.phase.is_final(), "taker stuck in {:?}: {:?}", t.phase, t.reason);

        // 2. the impossible state never happens
        prop_assert!(m.phase != Phase::Failed && t.phase != Phase::Failed, "failed: {:?} {:?}", m.reason, t.reason);

        // 3. the maker never reveals the secret after its deadline, the taker never funds after its own
        let claim_deadline = maker_claim_deadline(terms.t2, ct_b);
        for (side, kind, now, chain_time) in &w.maker.log {
            if *side == Side::B && is_claim(*kind) {
                prop_assert!(now.max(chain_time) < &claim_deadline, "maker claimed too late: {now} {chain_time} >= {claim_deadline}");
            }
        }
        let lock_deadline = taker_lock_deadline(terms.t1, terms.t2, ct_b).unwrap();
        for (side, kind, now, chain_time) in &w.taker.log {
            if *side == Side::B && *kind == 0 {
                prop_assert!(now.max(chain_time) < &lock_deadline, "taker funded too late");
            }
        }

        // 4. the outcomes agree: both got the other's coins, or both got their own back
        let done = |p: &Phase| *p == Phase::Completed;
        let own_back = |p: &Phase| matches!(p, Phase::Refunded | Phase::Aborted);
        prop_assert!((done(&m.phase) && done(&t.phase)) || (own_back(&m.phase) && own_back(&t.phase)),
            "maker {:?} ({:?}) but taker {:?} ({:?})", m.phase, m.reason, t.phase, t.reason);

        // 5. on the chains: a completed swap claimed both HTLCs with the secret; otherwise nothing was claimed
        for c in &w.chains {
            if let Some(s) = c.htlc.as_ref().and_then(|h| h.spend.as_ref()) {
                prop_assert_eq!(s.secret.is_some(), done(&m.phase), "a spend does not match the outcome");
            }
        }
        if done(&m.phase) {
            prop_assert!(w.chains.iter().all(|c| c.htlc.as_ref().is_some_and(|h| h.spend.is_some())));
        } else {
            // anything funded was taken back by its funder
            for c in &w.chains {
                if let Some(h) = &c.htlc {
                    prop_assert!(h.spend.is_some(), "locked coins were left behind");
                }
            }
        }
    }
}
