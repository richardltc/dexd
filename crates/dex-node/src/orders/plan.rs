//! An offer said the way a person says it: "send this, get that".

use super::quote::parse_side;
use super::{OrderInfo, bad, least_base_for_trade};
use crate::Node;
use dex_net::order::parse_pair;
use dex_types::{Amount, CoinId, DexError, Network, Price, Rounding};
use serde::Serialize;
use std::sync::Arc;

/// What `orders_create` is asked for, and what the smallest part of it comes to.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct OfferPlan {
    pub pair: String,
    pub side: String,
    pub amount: String,
    pub price: String,
    pub min_amount: String,
    /// The least someone may take: what we send for it, and what we get. The whole offer when it cannot be split.
    pub least_give: String,
    pub least_get: String,
    pub can_split: bool,
}

/// `parts`: someone may take a part of it, a tenth at least, or more where network fees would eat a smaller swap. The price
/// has 8 decimals; what does not fit is rounded so that we never get less for our coins than was asked for.
fn plan(network: Network, (give, send): (CoinId, Amount), (get, want): (CoinId, Amount), parts: bool) -> Result<OfferPlan, DexError> {
    let pair = dex_net::order::pair_of(give, get).ok_or_else(|| bad("choose two different coins"))?;
    let (base, quote) = parse_pair(&pair).ok_or_else(|| bad("this pair is not valid"))?;
    let sell = give == base;
    let (amount, other) = if sell { (send, want) } else { (want, send) };
    let ten = |n: u8| 10u128.pow(u32::from(n));
    let too_big = || bad("the amounts are too large");
    let num = u128::from(other.0).checked_mul(ten(8 + base.decimals())).ok_or_else(too_big)?;
    let den = u128::from(amount.0).checked_mul(ten(quote.decimals())).ok_or_else(too_big)?;
    let scaled = if sell { num.div_ceil(den) } else { num / den };
    if scaled == 0 {
        return Err(bad("that rate is too small to offer. Check both amounts"));
    }
    let text = format!("{}.{:08}", scaled / 100_000_000, scaled % 100_000_000);
    let price = Price::from_decimal(&text, u32::from(base.decimals()), u32::from(quote.decimals())).ok_or_else(too_big)?;
    let least = match (dex_chain::params(base, network), dex_chain::params(quote, network)) {
        (Some(pb), Some(pq)) if network != Network::Regtest => least_base_for_trade(pb, pq, &price).ok_or_else(too_big)?.0,
        _ => 1,
    };
    let part = Amount(if parts { (amount.0 / 10).max(least).clamp(1, amount.0) } else { amount.0 });
    let quote_part = price.quote_for_base(part, if sell { Rounding::Up } else { Rounding::Down }).ok_or_else(too_big)?;
    let (least_give, least_get) = if sell { (part.format(base.decimals()), quote_part.format(quote.decimals())) } else { (quote_part.format(quote.decimals()), part.format(base.decimals())) };
    Ok(OfferPlan { pair, side: if sell { "sell" } else { "buy" }.into(), amount: amount.format(base.decimals()), price: text, min_amount: part.format(base.decimals()), least_give, least_get, can_split: part < amount })
}

impl Node {
    /// What an offer to send `give` (such as "10 DIVI") for `get` (such as "1000 RDD") would be. Nothing is published.
    pub fn offer_plan(&self, give: &str, get: &str, parts: bool) -> Result<OfferPlan, DexError> {
        match (parse_side(give, "send")?, parse_side(get, "get")?) {
            ((a, Some(x)), (b, Some(y))) => plan(self.settings.network, (a, x), (b, y), parts),
            _ => Err(bad("give both amounts: for example send \"10 DIVI\" and get \"1000 RDD\"")),
        }
    }

    /// Publishes it, until it is cancelled.
    pub async fn offer_make(self: &Arc<Self>, give: &str, get: &str, parts: bool) -> Result<OrderInfo, DexError> {
        let p = self.offer_plan(give, get, parts)?;
        self.orders_create(p.pair, p.side, p.amount, p.price, Some(p.min_amount), None).await
    }

    /// How many offers of ours other people can take now: as (seen by them, hidden because the wallet is locked).
    pub fn offers_up(&self) -> (usize, usize) {
        let n = self.own_lasting_offers();
        // (a wallet that is busy is not a locked one)
        if self.wallet.try_lock().is_ok_and(|w| w.wallet.is_none()) { (0, n) } else { (n, 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_types::CoinId::{Btc, Divi, Rdd};

    fn of(give: (CoinId, u64), get: (CoinId, u64), parts: bool) -> OfferPlan {
        plan(Network::Mainnet, (give.0, Amount(give.1)), (get.0, Amount(get.1)), parts).unwrap()
    }

    #[test]
    fn both_directions_of_a_pair() {
        let p = of((Divi, 100_000_000_000), (Rdd, 11_000_000_000_000), true);
        assert_eq!((p.pair.as_str(), p.side.as_str(), p.price.as_str()), ("DIVI-RDD", "sell", "110.00000000"));
        assert_eq!(Amount::parse(&p.amount, 8).unwrap(), Amount(100_000_000_000));
        let p = of((Rdd, 11_000_000_000_000), (Divi, 100_000_000_000), true);
        assert_eq!((p.side.as_str(), p.price.as_str()), ("buy", "110.00000000"));
        assert_eq!(Amount::parse(&p.amount, 8).unwrap(), Amount(100_000_000_000));
        assert!(p.can_split);
    }

    #[test]
    fn never_less_for_our_coins_than_was_asked() {
        for (x, y) in [(3u64, 100_000_000u64), (300_000_007, 100_000_001), (700_000_000, 1_000_000_007), (123_456_789_012, 98_765_432_109)] {
            // we send all of `x` at most, and get `y` at least
            if let Ok(p) = plan(Network::Regtest, (Divi, Amount(x)), (Rdd, Amount(y)), false) {
                let price = Price::from_decimal(&p.price, 8, 8).unwrap();
                assert!(price.quote_for_base(Amount(x), Rounding::Up).unwrap().0 >= y, "sell {x} for {y}: {p:?}");
            }
            if let Ok(p) = plan(Network::Regtest, (Rdd, Amount(x)), (Divi, Amount(y)), false) {
                let price = Price::from_decimal(&p.price, 8, 8).unwrap();
                assert!(price.quote_for_base(Amount(y), Rounding::Up).unwrap().0 <= x, "buy {y} for {x}: {p:?}");
            }
        }
    }

    #[test]
    fn a_part_is_never_smaller_than_the_fees_allow_nor_larger_than_the_offer() {
        // far too small to split
        let p = of((Btc, 20_000), (Divi, 1_000_000_000_000), true);
        assert!(!p.can_split && p.min_amount == p.amount, "{p:?}");
        assert!(!of((Divi, 100_000_000_000), (Rdd, 11_000_000_000_000), false).can_split);
        assert!(plan(Network::Mainnet, (Divi, Amount(1)), (Divi, Amount(1)), true).is_err());
        assert!(plan(Network::Mainnet, (Rdd, Amount(1)), (Btc, Amount(u64::MAX)), true).is_err());
    }
}
