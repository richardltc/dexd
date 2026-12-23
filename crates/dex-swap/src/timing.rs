//! Timelocks and deadlines (docs/spec/04-swap-engine.md, "Timelocks and safety margins"). All values are
//! Unix seconds; arithmetic is done in `u64` and clamped, so no input can overflow.

pub const HOUR: u32 = 3600;

fn clamp32(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

/// The least time between the two refund times that dexd, as the maker, proposes. Whoever locks second must claim within
/// it, so it is how long that dexd (and its watchers) can be off without losing coins.
pub const PROPOSED_GAP: u32 = 48 * HOUR;
/// The least gap a taker accepts (what dexd up to 0.2.0 proposes).
pub const LEAST_GAP: u32 = 12 * HOUR;

/// `T2 = t0 + max(12h, 4 × (conf_time(A) + conf_time(B)))` and `T1 = T2 + max(48h, 4 × conf_time(A))`.
/// `conf_time = min_confirmations × target_block_secs`. Returns `(t1, t2)`.
pub fn propose_timelocks(t0: u32, conf_time_a: u32, conf_time_b: u32) -> (u32, u32) {
    let t2 = t0 as u64 + (12 * HOUR as u64).max(4 * (conf_time_a as u64 + conf_time_b as u64));
    let t1 = t2 + (PROPOSED_GAP as u64).max(4 * conf_time_a as u64);
    (clamp32(t1), clamp32(t2))
}

/// The taker may fund HTLC_B only while coin B's time is below this, and only if `t1 - t2 >= 12h`.
/// `None` means the gap is too small: never fund.
pub fn taker_lock_deadline(t1: u32, t2: u32, conf_time_b: u32) -> Option<u32> {
    if (t1 as u64) < t2 as u64 + LEAST_GAP as u64 {
        return None;
    }
    let margin = (6 * HOUR as u64).max(3 * conf_time_b as u64);
    Some(clamp32((t2 as u64).saturating_sub(margin)))
}

/// The maker may claim HTLC_B (revealing the secret) only while coin B's time is below this.
pub fn maker_claim_deadline(t2: u32, conf_time_b: u32) -> u32 {
    let margin = (3 * HOUR as u64).max(3 * conf_time_b as u64);
    clamp32((t2 as u64).saturating_sub(margin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timelocks_follow_the_spec_formulas() {
        // LTC (6 conf x 150 s = 900 s) and RDD (30 x 60 = 1800 s): the fixed times dominate both maxima
        let (t1, t2) = propose_timelocks(1_000_000, 900, 1_800);
        assert_eq!(t2, 1_000_000 + 12 * HOUR);
        assert_eq!(t1, t2 + 48 * HOUR);
        // slow chains: 4 x (a + b) beats 12 h
        let (t1, t2) = propose_timelocks(0, 4 * HOUR, 4 * HOUR);
        assert_eq!(t2, 32 * HOUR);
        assert_eq!(t1, t2 + 48 * HOUR);
        assert_eq!(propose_timelocks(0, 20 * HOUR, HOUR).0, 84 * HOUR + 80 * HOUR, "a very slow coin A widens the gap");
    }

    #[test]
    fn the_gap_between_the_locks_is_always_at_least_two_days() {
        for (a, b) in [(0, 0), (900, 1_800), (1_800, 900), (86_400, 86_400), (u32::MAX / 8, u32::MAX / 8)] {
            let (t1, t2) = propose_timelocks(1_000_000, a, b);
            assert!(t1 as u64 >= t2 as u64 + PROPOSED_GAP as u64 || t1 == u32::MAX, "{a} {b}");
        }
    }

    #[test]
    fn deadlines() {
        let (t1, t2) = propose_timelocks(1_000_000, 900, 1_800);
        assert_eq!(taker_lock_deadline(t1, t2, 1_800), Some(t2 - 6 * HOUR));
        assert_eq!(taker_lock_deadline(t1, t2, 4 * HOUR), Some(t2 - 12 * HOUR), "3 x conf_time wins on slow chains");
        assert_eq!(taker_lock_deadline(t2 + 12 * HOUR - 1, t2, 900), None, "a gap under 12 h is refused");
        assert!(taker_lock_deadline(t2 + 12 * HOUR, t2, 900).is_some());
        assert_eq!(maker_claim_deadline(t2, 1_800), t2 - 3 * HOUR);
        assert!(maker_claim_deadline(t2, 1_800) > taker_lock_deadline(t1, t2, 1_800).unwrap(), "the maker claims later than the taker funds");
        assert_eq!(maker_claim_deadline(10, 900), 0, "never underflows");
    }
}
