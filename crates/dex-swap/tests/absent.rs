//! What happens when whoever locks first (a phone, in a swap where the taker of an offer locks first) is off at the worst
//! moment, for however long. The other side's dexd stays on. Nobody may lose coins, whatever the moment and the length.

mod common;
use common::*;
use dex_swap::*;

const DAY: u32 = 24 * HOUR;

/// (A went to the second locker, B went to the first locker): both or neither, or coins were lost.
fn traded(w: &World) -> (bool, bool) {
    let claimed = |i: usize| w.chains[i].htlc.as_ref().is_some_and(|h| h.spend.as_ref().is_some_and(|s| s.secret.is_some()));
    (claimed(0), claimed(1))
}

/// Nothing is left behind in a contract.
fn nothing_stuck(w: &World) -> bool {
    w.chains.iter().all(|c| c.htlc.as_ref().is_none_or(|h| h.spend.as_ref().is_some_and(|s| s.conf >= 1)))
}

/// Runs a swap in which the first locker is off from `from` for `off` seconds.
fn with_gap(from: u32, off: u32) -> World {
    let mut w = World::new();
    w.run(from, 60);
    w.maker.online = false;
    w.run(off, 300);
    w.maker.online = true;
    w.run(6 * DAY, 300);
    w
}

#[test]
fn the_first_locker_can_be_off_at_any_moment_for_any_time() {
    let (mut swapped, mut refunded, mut nothing) = (0, 0, 0);
    // a swap takes under 4 hours here; every 4 minutes of it, off for a moment up to three weeks
    for from in (0..5 * HOUR).step_by(240) {
        for off in [600, HOUR, 6 * HOUR, 11 * HOUR, 13 * HOUR, 30 * HOUR, 59 * HOUR, 61 * HOUR, 5 * DAY, 21 * DAY] {
            let w = with_gap(from, off);
            let what = format!("off from {from} s for {off} s: {:?} / {:?}", w.maker.state.phase, w.taker.state.phase);
            assert!(w.both_final(), "{what}");
            assert!(w.maker.state.phase != Phase::Failed && w.taker.state.phase != Phase::Failed, "{what}");
            let t = traded(&w);
            assert!(t == (true, true) || t == (false, false), "one side has both coins: {what}");
            assert!(nothing_stuck(&w), "{what}");
            match (t.0, w.chains[0].htlc.is_some()) {
                (true, _) => swapped += 1,
                (_, true) => refunded += 1,
                _ => nothing += 1,
            }
        }
    }
    assert!(swapped > 50 && refunded > 50 && nothing > 5, "every kind of end was seen: {swapped} swapped, {refunded} refunded, {nothing} never locked");
}

#[test]
fn the_first_locker_never_shows_the_secret_when_it_comes_back_too_late() {
    for from in (0..5 * HOUR).step_by(240) {
        // back between the last moment to claim and the second locker's refund
        let mut w = World::new();
        w.run(from, 60);
        let before = w.maker.broadcasts.iter().any(|(_, raw)| raw[0] == 1);
        w.maker.online = false;
        let t2 = w.maker.state.terms.as_ref().unwrap().t2;
        while w.now < t2 - 2 * HOUR {
            w.tick(300);
        }
        w.maker.online = true;
        w.run(6 * DAY, 300);
        let after = w.maker.broadcasts.iter().any(|(_, raw)| raw[0] == 1);
        assert_eq!(before, after, "the secret came out after the last safe moment (off from {from} s)");
        assert!(w.both_final());
    }
}

/// Runs on until both are done, and checks that nobody lost coins.
fn ends_well(mut w: World, what: &str) -> bool {
    w.maker.online = true;
    w.maker.signal = Signal::Good;
    w.run(7 * DAY, 300);
    let what = format!("{what}: {:?} ({:?}) / {:?} ({:?})", w.maker.state.phase, w.maker.state.reason, w.taker.state.phase, w.taker.state.reason);
    assert!(w.both_final(), "{what}");
    assert!(w.maker.state.phase != Phase::Failed && w.taker.state.phase != Phase::Failed, "{what}");
    let t = traded(&w);
    assert!(t == (true, true) || t == (false, false), "one side has both coins: {what}");
    assert!(nothing_stuck(&w), "{what}");
    t.0
}

#[test]
fn the_first_locker_can_be_without_a_connection_at_any_moment_for_any_time() {
    let (mut swapped, mut not) = (0, 0);
    for from in (0..5 * HOUR).step_by(240) {
        for off in [600, HOUR, 5 * HOUR, 7 * HOUR, 8 * HOUR, 9 * HOUR, 11 * HOUR, 13 * HOUR, 30 * HOUR, 61 * HOUR, 5 * DAY] {
            let mut w = World::new();
            w.run(from, 60);
            w.maker.signal = Signal::None;
            w.run(off, 300);
            if ends_well(w, &format!("no connection from {from} s for {off} s")) { swapped += 1 } else { not += 1 }
        }
    }
    assert!(swapped > 50 && not > 50, "{swapped} {not}");
}

#[test]
fn the_first_locker_can_be_killed_in_the_middle_of_any_send() {
    let (mut swapped, mut not) = (0, 0);
    for from in (0..5 * HOUR).step_by(120) {
        for got_out in [false, true] {
            for off in [60, HOUR, 6 * HOUR, 9 * HOUR, 13 * HOUR, 61 * HOUR, 5 * DAY] {
                let mut w = World::new();
                w.run(from, 60);
                w.maker.signal = Signal::KilledSending { got_out };
                // until it sends something and dies
                for _ in 0..300 {
                    w.tick(60);
                    if !w.maker.online {
                        break;
                    }
                }
                w.run(off, 300);
                if ends_well(w, &format!("killed sending after {from} s, got out: {got_out}, off for {off} s")) { swapped += 1 } else { not += 1 }
            }
        }
    }
    assert!(swapped > 50 && not > 50, "{swapped} {not}");
}
