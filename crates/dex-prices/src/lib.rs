//! Optional outside price hints.
//!
//! dexd can ask two public price services (CoinGecko and CoinPaprika) what each coin is worth in US dollars, and turn
//! that into a suggested price for a pair, and into the approximate dollar and BTC values shown next to amounts. This is
//! only ever shown to the user (a suggestion beside the price box when nobody else has made an offer, and "about $4"
//! beside an amount). It is never used to work out an amount, to accept an offer or to run a swap, so (unlike amounts)
//! it is read as a decimal number and kept as a scaled integer only to compare and divide.
//!
//! Safety rules: two sources must agree within 15%, else the coin gets no price; one source alone is allowed but is
//! labelled as rough; anything older than 30 minutes is dropped; nothing is sent to the services but the coin names.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

mod http;

/// US dollars are kept times 10^18.
pub const SCALE: u128 = 1_000_000_000_000_000_000;
/// Two sources must be within this many percent of each other.
const AGREE_PERCENT: u128 = 15;
/// A snapshot older than this (seconds) gives no suggestion.
const MAX_AGE: u64 = 30 * 60;
/// A single quote whose own timestamp is older than this (seconds) is ignored.
const QUOTE_MAX_AGE: u64 = 60 * 60;

/// (our symbol, CoinGecko id, CoinPaprika id if it lists the coin)
const COINS: &[(&str, &str, Option<&str>)] = &[
    ("BTC", "bitcoin", Some("btc-bitcoin")),
    ("LTC", "litecoin", Some("ltc-litecoin")),
    ("RDD", "reddcoin", Some("rdd-reddcoin")),
    ("DIVI", "divi", None),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub source: &'static str,
    /// US dollars for one whole coin, times 10^18.
    pub usd: u128,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Unix time the prices were fetched.
    pub fetched_at: u64,
    pub quotes: BTreeMap<String, Vec<Quote>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    /// Two sources, within 15% of each other.
    Agreed,
    /// Only this source had a price.
    Single(&'static str),
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A dollar price from a JSON number: finite, positive, and sensible in size. `None` otherwise.
pub fn usd_from_f64(x: f64) -> Option<u128> {
    if !x.is_finite() || x <= 0.0 || x >= 1e9 {
        return None;
    }
    let v = (x * SCALE as f64).round();
    (v >= 1.0).then_some(v as u128)
}

/// Reads CoinGecko's `simple/price` answer. Prices whose own timestamp is too old are left out.
pub fn parse_coingecko(body: &[u8], now: u64) -> Vec<(String, Quote)> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return vec![] };
    COINS
        .iter()
        .filter_map(|(sym, id, _)| {
            let e = v.get(*id)?;
            let usd = usd_from_f64(e.get("usd")?.as_f64()?)?;
            if let Some(t) = e.get("last_updated_at").and_then(|t| t.as_u64()) {
                if now.saturating_sub(t) > QUOTE_MAX_AGE {
                    return None;
                }
            }
            Some((sym.to_string(), Quote { source: "CoinGecko", usd }))
        })
        .collect()
}

/// Reads CoinPaprika's `tickers/<id>` answer.
pub fn parse_paprika(body: &[u8]) -> Option<Quote> {
    let v = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let usd = usd_from_f64(v.get("quotes")?.get("USD")?.get("price")?.as_f64()?)?;
    Some(Quote { source: "CoinPaprika", usd })
}

/// One price for a coin from what the sources said: the average of two that agree, a single one, or nothing.
pub fn combine(quotes: &[Quote]) -> Option<(u128, Confidence)> {
    match quotes {
        [a] => Some((a.usd, Confidence::Single(a.source))),
        [a, b] => {
            let (lo, hi) = if a.usd < b.usd { (a.usd, b.usd) } else { (b.usd, a.usd) };
            (hi * 100 <= lo * (100 + AGREE_PERCENT)).then_some(((a.usd + b.usd) / 2, Confidence::Agreed))
        }
        _ => None,
    }
}

/// What one whole coin is worth in US dollars (times 10^18), and whether it rests on a single source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoinPrice {
    pub usd: u128,
    pub rough: bool,
}

/// The dollar price of one coin from a snapshot. `None` when the snapshot is old, or the coin has no usable price
/// (no quote, or two that disagree by more than 15%).
pub fn coin_price(snap: &Snapshot, coin: &str, now: u64) -> Option<CoinPrice> {
    if now.saturating_sub(snap.fetched_at) > MAX_AGE {
        return None;
    }
    let (usd, conf) = combine(snap.quotes.get(coin)?)?;
    Some(CoinPrice { usd, rough: matches!(conf, Confidence::Single(_)) })
}

/// A suggested price (quote coins per base coin, times 10^8) and a plain-English explanation, from a snapshot. `None`
/// when either coin has no usable price or the snapshot is old.
pub fn pair_price(snap: &Snapshot, base: &str, quote: &str, now: u64) -> Option<(u128, String)> {
    let age = now.saturating_sub(snap.fetched_at);
    if age > MAX_AGE {
        return None;
    }
    let (b, bc) = combine(snap.quotes.get(base)?)?;
    let (q, qc) = combine(snap.quotes.get(quote)?)?;
    let price = b.checked_mul(100_000_000)? / q;
    if price == 0 {
        return None;
    }
    let minutes = age / 60;
    let basis = match (bc, qc) {
        (Confidence::Agreed, Confidence::Agreed) => format!("from outside price services (CoinGecko and CoinPaprika agree), {minutes} min old; not from other dexd users"),
        _ => {
            let mut names: Vec<&str> = [bc, qc].iter().filter_map(|c| if let Confidence::Single(n) = c { Some(*n) } else { None }).collect();
            names.dedup();
            format!("from one outside price service ({}) with no second opinion, so treat it as rough, {minutes} min old; not from other dexd users", names.join(" and "))
        }
    };
    Some((price, basis))
}

/// Fetches prices for `coins` (our symbols, such as `RDD`) from both services. A service that fails is skipped.
pub async fn refresh(coins: &[String]) -> Snapshot {
    let now = unix_now();
    let wanted: Vec<_> = COINS.iter().filter(|(s, _, _)| coins.iter().any(|c| c == s)).collect();
    let mut snap = Snapshot { fetched_at: now, quotes: BTreeMap::new() };
    if wanted.is_empty() {
        return snap;
    }
    let ids: Vec<&str> = wanted.iter().map(|(_, id, _)| *id).collect();
    let path = format!("/api/v3/simple/price?ids={}&vs_currencies=usd&include_last_updated_at=true", ids.join(","));
    match http::get("api.coingecko.com", &path).await {
        Ok(body) => {
            for (sym, q) in parse_coingecko(&body, now) {
                snap.quotes.entry(sym).or_default().push(q);
            }
        }
        Err(e) => tracing::debug!("price hint: CoinGecko: {e}"),
    }
    for (sym, _, paprika) in &wanted {
        let Some(id) = paprika else { continue };
        match http::get("api.coinpaprika.com", &format!("/v1/tickers/{id}?quotes=USD")).await {
            Ok(body) => {
                if let Some(q) = parse_paprika(&body) {
                    snap.quotes.entry(sym.to_string()).or_default().push(q);
                }
            }
            Err(e) => tracing::debug!("price hint: CoinPaprika: {e}"),
        }
    }
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coin_price_is_dropped_when_old_or_when_the_sources_disagree() {
        let mut s = Snapshot { fetched_at: 1000, quotes: BTreeMap::new() };
        s.quotes.insert("A".into(), vec![Quote { source: "x", usd: 100 * SCALE }]);
        s.quotes.insert("B".into(), vec![Quote { source: "x", usd: 100 * SCALE }, Quote { source: "y", usd: 110 * SCALE }]);
        s.quotes.insert("C".into(), vec![Quote { source: "x", usd: 100 * SCALE }, Quote { source: "y", usd: 140 * SCALE }]);
        assert_eq!(coin_price(&s, "A", 1010), Some(CoinPrice { usd: 100 * SCALE, rough: true }));
        assert_eq!(coin_price(&s, "B", 1010), Some(CoinPrice { usd: 105 * SCALE, rough: false }));
        assert_eq!(coin_price(&s, "C", 1010), None, "two services 40% apart: no price");
        assert_eq!(coin_price(&s, "Z", 1010), None);
        assert_eq!(coin_price(&s, "A", 1000 + MAX_AGE + 1), None, "too old");
    }

    const GECKO: &str = r#"{"bitcoin":{"usd":47476,"last_updated_at":1797056060},"litecoin":{"usd":38.38,"last_updated_at":1797056060},"reddcoin":{"usd":1.752e-05,"last_updated_at":1797056060},"divi":{"usd":0.00204883,"last_updated_at":1797056060}}"#;
    const PAPRIKA: &str = r#"{"id":"rdd-reddcoin","quotes":{"USD":{"price":1.7524821562477232e-05,"volume_24h":4798.4}}}"#;
    const NOW: u64 = 1_797_056_100;

    fn snap_from(g: &str, rdd_paprika: Option<&str>) -> Snapshot {
        let mut s = Snapshot { fetched_at: NOW, quotes: BTreeMap::new() };
        for (c, q) in parse_coingecko(g.as_bytes(), NOW) {
            s.quotes.entry(c).or_default().push(q);
        }
        if let Some(p) = rdd_paprika {
            s.quotes.get_mut("RDD").unwrap().push(parse_paprika(p.as_bytes()).unwrap());
        }
        s
    }

    #[test]
    fn reads_both_services() {
        let g = parse_coingecko(GECKO.as_bytes(), NOW);
        assert_eq!(g.len(), 4);
        assert!(parse_paprika(PAPRIKA.as_bytes()).is_some());
        assert!(parse_paprika(br#"{"error":"id not found"}"#).is_none());
        assert!(parse_coingecko(b"<html>", NOW).is_empty());
    }

    #[test]
    fn rubbish_and_old_prices_are_ignored() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e12] {
            assert!(usd_from_f64(bad).is_none(), "{bad}");
        }
        let old = r#"{"divi":{"usd":0.002,"last_updated_at":1}}"#;
        assert!(parse_coingecko(old.as_bytes(), NOW).is_empty());
    }

    #[test]
    fn two_sources_must_agree() {
        let q = |s, usd| Quote { source: s, usd };
        let one = SCALE;
        assert_eq!(combine(&[q("A", one), q("B", one + one / 10)]).map(|c| c.1), Some(Confidence::Agreed));
        assert!(combine(&[q("A", one), q("B", one * 2)]).is_none(), "a 100% gap is refused");
        assert!(combine(&[q("A", one), q("B", one + one * 16 / 100)]).is_none(), "16% is over the limit");
        assert_eq!(combine(&[q("A", one)]).map(|c| c.1), Some(Confidence::Single("A")));
        assert!(combine(&[]).is_none());
    }

    #[test]
    fn divi_for_rdd_is_about_117() {
        let s = snap_from(GECKO, Some(PAPRIKA));
        let (price, basis) = pair_price(&s, "DIVI", "RDD", NOW).unwrap();
        // 0.00204883 / 0.00001752... about 116.9 RDD for each DIVI
        assert!((116_0000_0000..118_0000_0000).contains(&price), "{price}");
        assert!(basis.contains("one outside price service (CoinGecko)"), "DIVI has one source: {basis}");
        // pairs where both coins have two agreeing sources say so
        let s2 = {
            let mut s = snap_from(GECKO, Some(PAPRIKA));
            s.quotes.get_mut("LTC").unwrap().push(Quote { source: "CoinPaprika", usd: 38_40 * SCALE / 100 });
            s
        };
        let (_, b2) = pair_price(&s2, "LTC", "RDD", NOW).unwrap();
        assert!(b2.contains("agree"), "{b2}");
    }

    #[test]
    fn old_snapshots_and_unknown_coins_give_nothing() {
        let s = snap_from(GECKO, None);
        assert!(pair_price(&s, "DIVI", "RDD", NOW + 31 * 60).is_none());
        assert!(pair_price(&s, "DIVI", "PEC", NOW).is_none());
        assert!(pair_price(&s, "DIVI", "RDD", NOW + 29 * 60).is_some());
    }
}
