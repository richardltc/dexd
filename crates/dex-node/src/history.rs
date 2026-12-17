//! How far back a wallet's history is read: the date a user gives, and plain-English dates and times for messages.

use dex_types::{CoinId, DexError, ErrorCode};

/// What the user asked to read the chain from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    /// Everything, from the genesis block.
    All,
    /// The start of this day (seconds since 1970, UTC).
    Date(u64),
}

const HOW: &str = "write the date as YYYY-MM-DD (for example 2024-05-01) or YYYY-MM, or `all` to read the whole chain";

/// "all", "YYYY-MM-DD" or "YYYY-MM". A date in the future, or before Bitcoin existed (2009), is refused.
pub fn parse_since(text: &str, now: u64) -> Result<Since, DexError> {
    let bad = |why: &str| DexError::new(ErrorCode::InvalidParams, format!("\"{}\" is not a date dexd can use ({why}): {HOW}", text.trim()));
    let t = text.trim();
    if t.eq_ignore_ascii_case("all") {
        return Ok(Since::All);
    }
    let mut parts = t.split('-');
    let (Some(y), Some(m)) = (parts.next(), parts.next()) else { return Err(bad("it needs a year and a month")) };
    let d = parts.next();
    if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.is_some_and(|d| d.len() != 2) {
        return Err(bad("the wrong shape"));
    }
    let num = |s: &str| s.parse::<u32>().map_err(|_| bad("it has something other than digits"));
    let (y, m, d) = (num(y)?, num(m)?, d.map(num).transpose()?.unwrap_or(1));
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(bad("that day does not exist"));
    }
    if y < 2009 {
        return Err(bad("coins did not exist before 2009"));
    }
    let secs = u64::try_from(days_from_civil(i64::from(y), m, d)).unwrap_or(0) * 86_400;
    if secs > now {
        return Err(bad("it is in the future"));
    }
    Ok(Since::Date(secs))
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a calendar date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * i64::from(if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The calendar date of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "May 2024" for a time in seconds since 1970.
pub fn month_year(unix: u64) -> String {
    const NAMES: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let (y, m, _) = civil_from_days((unix / 86_400) as i64);
    format!("{} {y}", NAMES[(m - 1) as usize])
}

/// Blocks a coin's wallet scan reads in a second, measured on mainnet (2026-12, `docs/decisions.md`): a block scan
/// downloads every block, so Bitcoin's big blocks are slow and Reddcoin's small ones fast. Used only to tell the user
/// roughly how long a rescan takes.
pub fn blocks_per_second(coin: CoinId) -> f64 {
    match coin {
        CoinId::Btc => 0.6,
        CoinId::Ltc => 11.7,
        CoinId::Rdd => 33.0,
        CoinId::Divi => 6.6,
        _ => 5.0,
    }
}

/// "a few minutes", "about 3 hours", "about 2 days".
pub fn how_long(blocks: u64, coin: CoinId) -> String {
    let secs = (blocks as f64 / blocks_per_second(coin)).ceil() as u64;
    match secs {
        0..=299 => "a few minutes".into(),
        300..=5_399 => format!("about {} minutes", secs.div_ceil(300) * 5),
        5_400..=129_599 => format!("about {} hours", secs.div_ceil(3_600)),
        _ => format!("about {} days", secs.div_ceil(86_400)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_000_000; // 2026-12-11

    #[test]
    fn dates_are_read_in_three_shapes() {
        assert_eq!(parse_since("all", NOW).unwrap(), Since::All);
        assert_eq!(parse_since(" ALL ", NOW).unwrap(), Since::All);
        assert_eq!(parse_since("2024-05-01", NOW).unwrap(), Since::Date(1_714_521_600));
        assert_eq!(parse_since("2024-05", NOW).unwrap(), Since::Date(1_714_521_600), "a month means its first day");
        assert_eq!(parse_since("2024-02-29", NOW).unwrap(), Since::Date(1_709_164_800), "a leap day");
        assert_eq!(parse_since("1970-01-01", 10).unwrap_err().code, ErrorCode::InvalidParams, "before 2009");
    }

    #[test]
    fn bad_dates_are_refused_with_the_shape_to_use() {
        for bad in ["", "yesterday", "2024", "2024-13-01", "2024-02-30", "2023-02-29", "24-05-01", "2024-5-1", "2024-05-01-02", "2008-12-31", "2027-01-01", "2024/05/01", "-2024-05"] {
            let e = parse_since(bad, NOW).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidParams, "{bad:?}");
            assert!(e.message.contains("YYYY-MM-DD"), "{bad:?}: {}", e.message);
        }
    }

    #[test]
    fn calendar_arithmetic_round_trips() {
        for days in [-1, 0, 59, 60, 365, 11_000, 14_000, 20_000, 30_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(month_year(1_714_521_600), "May 2024");
        assert_eq!(month_year(NOW), "December 2026");
    }

    #[test]
    fn times_are_given_in_the_right_unit() {
        assert_eq!(how_long(1_000, CoinId::Rdd), "a few minutes");
        assert_eq!(how_long(33 * 600, CoinId::Rdd), "about 10 minutes");
        assert_eq!(how_long(33 * 3_600 * 3, CoinId::Rdd), "about 3 hours");
        assert_eq!(how_long(33 * 86_400 * 3, CoinId::Rdd), "about 3 days");
        assert!(how_long(100, CoinId::Btc).contains("minutes"), "{}", how_long(100, CoinId::Btc));
    }
}
