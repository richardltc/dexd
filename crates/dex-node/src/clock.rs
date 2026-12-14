//! Notices a wrong clock on this computer.
//!
//! Every coin peer says what time it is when it greets us. If most of them (at least three different addresses)
//! agree that we are minutes off, offers made here would carry the wrong times: other people would not see them, or
//! would see them expire early. dexd never changes the clock; it tells the owner, and refuses to publish offers while
//! the clock is badly wrong.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::Serialize;

/// From this many seconds off the owner is warned.
pub const WARN_SECS: i64 = 60;
/// From this many seconds off (the order rules allow 5 minutes of difference) offers are not published or renewed.
pub const REFUSE_SECS: i64 = 240;
/// Peers (different addresses) that must have said what time it is before the answer counts.
const MIN_PEERS: usize = 3;

#[derive(Clone, Debug, Serialize)]
pub struct ClockCheck {
    /// Other computers' time minus this computer's, in seconds (positive: this clock is behind). `None` until at
    /// least three peers have said what time it is.
    pub offset_secs: Option<i64>,
    /// How many different peers that is from.
    pub peers: usize,
    /// Plain English, when the difference is big enough to matter.
    pub warning: Option<String>,
}

/// The middle value of the peers' offsets, one per address, or `None` with fewer than three peers.
pub fn median_offset(samples: &[(IpAddr, i64)]) -> Option<(i64, usize)> {
    let one_each: BTreeMap<IpAddr, i64> = samples.iter().copied().collect();
    if one_each.len() < MIN_PEERS {
        return None;
    }
    let mut v: Vec<i64> = one_each.values().copied().collect();
    v.sort_unstable();
    Some((v[v.len() / 2], v.len()))
}

fn how_long(secs: i64) -> String {
    let s = secs.unsigned_abs();
    match s {
        0..=119 => format!("about {s} seconds"),
        120..=7199 => format!("about {} minutes", (s + 30) / 60),
        _ => format!("about {} hours", (s + 1800) / 3600),
    }
}

pub fn check_from(samples: &[(IpAddr, i64)]) -> ClockCheck {
    match median_offset(samples) {
        None => ClockCheck { offset_secs: None, peers: samples.iter().map(|s| s.0).collect::<std::collections::BTreeSet<_>>().len(), warning: None },
        Some((off, n)) => ClockCheck { offset_secs: Some(off), peers: n, warning: warning_for(off) },
    }
}

pub fn warning_for(off: i64) -> Option<String> {
    if off.abs() < WARN_SECS {
        return None;
    }
    let way = if off > 0 { "behind" } else { "ahead" };
    Some(format!(
        "This computer's clock is {} {way} (other computers agree on the time). Other people may not see your offers, and coins can stop syncing if it is far out. Turn on automatic time in your system settings.",
        how_long(off)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, n])
    }

    #[test]
    fn needs_three_different_peers() {
        assert!(median_offset(&[(ip(1), 600), (ip(2), 600)]).is_none());
        assert!(median_offset(&[(ip(1), 600), (ip(1), 600), (ip(1), 600)]).is_none(), "one address is one peer");
        assert_eq!(median_offset(&[(ip(1), 5), (ip(2), 7), (ip(3), 6)]), Some((6, 3)));
    }

    #[test]
    fn a_few_peers_with_bad_clocks_do_not_matter() {
        // two peers claim a day off, three agree with us: the middle is about zero
        let s = [(ip(1), 86_400), (ip(2), -86_400), (ip(3), 1), (ip(4), -2), (ip(5), 0)];
        let c = check_from(&s);
        assert_eq!(c.offset_secs, Some(0));
        assert!(c.warning.is_none());
    }

    #[test]
    fn warns_from_a_minute_and_says_which_way() {
        assert!(warning_for(59).is_none() && warning_for(-59).is_none());
        let behind = warning_for(300).unwrap();
        assert!(behind.contains("about 5 minutes behind"), "{behind}");
        assert!(warning_for(-45 * 60).unwrap().contains("about 45 minutes ahead"));
        assert!(warning_for(3 * 3600).unwrap().contains("about 3 hours behind"));
        assert!(warning_for(90).unwrap().contains("about 90 seconds behind"));
    }
}
