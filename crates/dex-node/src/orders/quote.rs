//! `swap.quote` and `swap.start`: the high-level way to trade. The user says what to give and what to get; dexd picks
//! the best orders in the book (at most three), shows the price, fees and timing, and starts the swaps on request.
//!
//! The planning is pure code (`plan`) so that rounding and multi-order fills can be tested without any network.

use super::*;
use dex_types::Price;

/// Orders one quote may use.
pub const MAX_ORDERS: usize = 3;
/// How long a quote can be started, in seconds.
pub const QUOTE_LIFETIME: u64 = 60;
const MAX_QUOTES: usize = 64;
/// Typical size of a funding transaction and of a claim, for the fee estimates.
pub(super) const FUND_SIZE: u64 = 250;
pub(super) const CLAIM_SIZE: u64 = 400;

/// An order that could fill part of a quote.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub base_amount: u64,
    pub min_base: u64,
    pub price: Price,
}

/// What is fixed in the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Spend at most this much of the coin given.
    Give(u64),
    /// Get at least this much of the coin received.
    Get(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fill {
    pub order: usize,
    pub base: u64,
    pub give: u64,
    pub get: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub fills: Vec<Fill>,
    pub give: u64,
    pub get: u64,
    /// The whole target was reached.
    pub complete: bool,
}

/// Fills a target from `orders`, best price first. `taken` is the side of the orders used: `Sell` when the user gives
/// the quote coin and gets the base coin, `Buy` the other way round. Rounding is always in the user's favour: they pay
/// no more than a fixed `Give`, and receive no less than a fixed `Get`.
pub(crate) fn plan(taken: Side, orders: &[Candidate], target: Target) -> Plan {
    let mut fills: Vec<Fill> = Vec::new();
    let (mut give_total, mut get_total) = (0u64, 0u64);
    let mut remaining = match target {
        Target::Give(x) | Target::Get(x) => x,
    };
    for (i, o) in orders.iter().enumerate() {
        if remaining == 0 || fills.len() >= MAX_ORDERS {
            break;
        }
        let (num, den) = (u128::from(o.price.quote_per_base_num), u128::from(o.price.quote_per_base_den));
        let cap = o.base_amount;
        let up = |b: u64| o.price.quote_for_base(Amount(b), Rounding::Up).map(|a| a.0);
        let down = |b: u64| o.price.quote_for_base(Amount(b), Rounding::Down).map(|a| a.0);
        // how much BASE to take from this order
        let base = match (taken, target) {
            // the user pays QUOTE for BASE
            (Side::Sell, Target::Get(_)) => remaining.min(cap),
            (Side::Sell, Target::Give(_)) => {
                let mut b = u64::try_from((u128::from(remaining) * den / num).min(u128::from(cap))).unwrap_or(0);
                while b > 0 && up(b).is_none_or(|q| q > remaining) {
                    b -= 1;
                }
                b
            }
            // the user pays BASE for QUOTE
            (Side::Buy, Target::Give(_)) => remaining.min(cap),
            (Side::Buy, Target::Get(_)) => {
                let want = (u128::from(remaining) * den).div_ceil(num);
                let mut b = u64::try_from(want.min(u128::from(cap))).unwrap_or(0);
                // rounding down may leave a unit short: take one more if the order has it
                while b > 0 && b < cap && down(b).is_none_or(|q| q < remaining) {
                    b += 1;
                }
                b
            }
        };
        if base == 0 || base < o.min_base || base > cap {
            continue;
        }
        let (give, get) = match taken {
            Side::Sell => (up(base), Some(base)),
            Side::Buy => (Some(base), down(base)),
        };
        let (Some(give), Some(get)) = (give, get) else { continue };
        if give == 0 || get == 0 {
            continue;
        }
        // a fixed Give may never be exceeded, and a fixed Get never be overshot by taking more than needed
        match target {
            Target::Give(_) if give > remaining => continue,
            _ => {}
        }
        remaining = match target {
            Target::Give(_) => remaining - give,
            Target::Get(_) => remaining.saturating_sub(get),
        };
        give_total += give;
        get_total += get;
        fills.push(Fill { order: i, base, give, get });
    }
    // a fixed Give is "complete" once nothing more can be bought with what is left, which only the caller can judge
    let complete = match target {
        Target::Get(_) => remaining == 0,
        Target::Give(_) => !fills.is_empty(),
    };
    Plan { fills, give: give_total, get: get_total, complete }
}

/// The least that must be given for any of `orders` to be taken: many can only be taken whole.
fn least_give(taken: Side, orders: &[Candidate]) -> Option<u64> {
    orders
        .iter()
        .filter_map(|o| match taken {
            Side::Sell => o.price.quote_for_base(Amount(o.min_base), Rounding::Up).map(|a| a.0),
            Side::Buy => Some(o.min_base),
        })
        .min()
}

#[derive(Clone, Debug, Serialize)]
pub struct QuoteFill {
    pub order_id: String,
    pub maker: String,
    /// Who `maker` is to you.
    pub person: Option<crate::Person>,
    /// Plain English, such as "1.5 LTC for 7.5 RDD at 5 RDD per LTC".
    pub summary: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FeeEstimate {
    pub coin: String,
    pub units: u64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Quote {
    pub quote_id: String,
    /// What you give and what you get, as "1.5 LTC".
    pub give: String,
    pub get: String,
    pub give_units: u64,
    pub get_units: u64,
    /// About what arrives in the wallet: `get` less the network fee of collecting it, once for each fill.
    pub receive: String,
    pub receive_units: u64,
    /// Price of the base coin of the pair, in its quote coin, 8 decimals (the same price the order book shows).
    pub price: String,
    pub pair: String,
    pub fills: Vec<QuoteFill>,
    /// Estimates; the real fees depend on the network when the swap runs.
    pub fees: Vec<FeeEstimate>,
    pub estimated_duration_secs: u64,
    pub expires_at: u64,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct StoredQuote {
    give_coin: CoinId,
    get_coin: CoinId,
    give_units: u64,
    get_units: u64,
    expires_at: u64,
    /// `(order id, base units)` of each fill.
    fills: Vec<(OrderId, u64)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StartResult {
    pub swaps: Vec<crate::SwapInfo>,
    /// Set when only some of a quote's swaps could be started.
    pub warnings: Vec<String>,
}

/// "1.5 LTC" or "LTC": the coin and, if given, the amount.
pub(super) fn parse_side(text: &str, what: &str) -> Result<(CoinId, Option<Amount>), DexError> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let coin_of = |t: &str| t.parse::<CoinId>().map_err(|_| DexError::new(ErrorCode::CoinNotSupported, format!("'{t}' is not a coin dexd knows")));
    match parts.as_slice() {
        [c] => Ok((coin_of(c)?, None)),
        [a, c] => {
            let coin = coin_of(c)?;
            let amount = Amount::parse(a, coin.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, e.to_string()))?;
            if amount.0 == 0 {
                return Err(DexError::new(ErrorCode::InvalidAmount, format!("the amount to {what} must be more than zero")));
            }
            Ok((coin, Some(amount)))
        }
        _ => Err(bad(format!("write what to {what} as \"1.5 LTC\" (with an amount) or \"LTC\" (without)"))),
    }
}

impl Node {
    /// The least of the pair's first coin that may be taken of an offer: its own least, or more where network fees would eat
    /// that (see `swaps_take`). `None` when the whole offer is too small to take.
    pub(super) fn least_take(&self, o: &SignedOrder) -> Option<u64> {
        let network = self.settings.network;
        let mut least = o.body.min_base_amount;
        if network != dex_types::Network::Regtest
            && let Some((b, q)) = super::coins_of(o)
            && let (Some(pb), Some(pq)) = (dex_chain::params(b, network), dex_chain::params(q, network))
        {
            least = least.max(super::least_base_for_trade(pb, pq, &price_of(o)?)?.0);
        }
        (least <= o.body.base_amount).then_some(least)
    }

    /// Prices a swap: give one coin, get another, one of the two amounts fixed.
    pub async fn swap_quote(self: &Arc<Self>, give: String, get: String) -> Result<Quote, DexError> {
        self.swap_quote_as(give, get, None, false).await
    }

    /// `swap_quote`, from the offer `only` if one is named, instead of the best ones; with `lock_first`, one that
    /// `swap_start_as` would refuse for its size is refused here already.
    pub async fn swap_quote_as(self: &Arc<Self>, give: String, get: String, only: Option<String>, lock_first: bool) -> Result<Quote, DexError> {
        let ((give_coin, give_amt), (get_coin, get_amt)) = (parse_side(&give, "give")?, parse_side(&get, "get")?);
        let target = match (give_amt, get_amt) {
            (Some(g), None) => Target::Give(g.0),
            (None, Some(g)) => Target::Get(g.0),
            _ => return Err(bad("give an amount for exactly one side: for example give \"1.5 LTC\" and get \"RDD\", or give \"LTC\" and get \"200 RDD\"")),
        };
        if give_coin == get_coin {
            return Err(bad("choose two different coins"));
        }
        for c in [give_coin, get_coin] {
            self.handle(c)?;
        }
        let pair = dex_net::order::pair_of(give_coin, get_coin).ok_or_else(|| bad("choose two different coins"))?;
        let (base, quote_coin) = parse_pair(&pair).ok_or_else(|| bad("this pair is not valid"))?;
        // the user gives the quote coin and gets the base coin: they take sell orders; the other way, buy orders
        let taken = if give_coin == quote_coin { Side::Sell } else { Side::Buy };
        debug_assert!(give_coin == quote_coin || give_coin == base);
        if !lock(&self.orders.watched).contains(&pair) {
            self.watch_pair(&pair).await?;
            // the first look at a pair asks the neighbours for what they know
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        let me = self.p2p.get().map(|p| p.peer_id());
        let mut orders: Vec<SignedOrder> = {
            let own = lock(&self.orders.own);
            lock(&self.orders.book).by_pair(&pair, 1000).into_iter().filter(|o| o.body.side == taken && !own.contains_key(&o.id()) && o.maker_id().ok() != me && o.maker_id().is_ok_and(|m| self.is_wanted(&m))).collect()
        };
        orders.sort_by(by_price);
        if taken == Side::Buy {
            orders.reverse();
        }
        if let Some(id) = only {
            orders.retain(|o| hex::encode(o.id()) == id.trim());
            if orders.is_empty() {
                return Err(DexError::new(ErrorCode::NotEnoughLiquidity, "this offer is no longer there: choose another"));
            }
        }
        // leave out offers that are too small to take at all. `orders` is trimmed first, because a fill names its order
        // by position in this list.
        orders.retain(|o| price_of(o).is_some() && self.least_take(o).is_some());
        let cands: Vec<Candidate> = orders.iter().filter_map(|o| Some(Candidate { base_amount: o.body.base_amount, min_base: self.least_take(o)?, price: price_of(o)? })).collect();
        let planned = plan(taken, &cands, target);
        if planned.fills.is_empty() {
            // with a fixed Give, any offer whose least is reached could be used: so this is too little for all of them
            let least = match target {
                Target::Give(_) => least_give(taken, &cands),
                Target::Get(_) => None,
            };
            return Err(DexError::new(ErrorCode::NotEnoughLiquidity, match least {
                Some(l) => format!("{give} is too little for the offers there are now: the smallest takes {} {give_coin}", Amount(l).format(give_coin.decimals())),
                None => format!("no orders can fill {give} for {get} right now{}", if self.only_saved() { " (only offers from people you saved are used)" } else { "" }),
            }));
        }
        if lock_first {
            self.check_lock_first_size((give_coin, planned.give), (get_coin, planned.get))?;
        }
        let mut warnings = Vec::new();
        if !planned.complete
            && let Target::Get(want) = target
        {
            warnings.push(format!("Only {} of the {} you asked for can be filled right now.", Amount(planned.get).format(get_coin.decimals()), Amount(want).format(get_coin.decimals())));
        }
        if let Target::Give(want) = target
            && planned.give < want
        {
            warnings.push(format!("{} of your {} would be left unused: the best orders cannot take more right now.", Amount(want - planned.give).format(give_coin.decimals()), give_coin));
        }
        // fees: funding the coin given, claiming the coin received, per swap
        let fee_of = |coin: CoinId, size: u64, n: u64| self.fee_per_kb(coin).0.saturating_mul(size).saturating_mul(n) / 1000;
        let n = planned.fills.len() as u64;
        let fees: Vec<FeeEstimate> = [(give_coin, fee_of(give_coin, FUND_SIZE, n)), (get_coin, fee_of(get_coin, CLAIM_SIZE, n))]
            .into_iter()
            .map(|(c, units)| FeeEstimate { coin: c.ticker().into(), units, text: format!("about {} {c}", Amount(units).format(c.decimals())) })
            .collect();
        let receive_units = planned.get.saturating_sub(fees[1].units);
        // fees that would eat a large share of a swap: said plainly, with the numbers (the blocking share is checked when offers are made)
        for (coin, amounts) in [(give_coin, planned.fills.iter().map(|f| f.give).collect::<Vec<_>>()), (get_coin, planned.fills.iter().map(|f| f.get).collect::<Vec<_>>())] {
            let Some(p) = dex_chain::params(coin, self.settings.network) else { continue };
            let rate = self.fee_per_kb(coin);
            let worst = amounts.iter().map(|a| p.fee_share_percent(rate, *a)).max().unwrap_or(0);
            if worst > dex_chain::params::FEE_SHARE_WARN_PERCENT {
                warnings.push(format!(
                    "Network fees on {coin} would be about {}% of this swap (about {} {coin} each way). Fees are the same whatever the size, so a bigger swap makes them a smaller share.",
                    worst.min(999),
                    p.swap_fee(rate).format(coin.decimals())
                ));
            }
        }
        // each swap needs the maker's coin confirmed, then ours, then a last confirmation of the claim
        let secs = |c: CoinId| dex_chain::params(c, self.settings.network).map_or(0, |p| u64::from(p.min_confirmations) * u64::from(p.target_block_secs));
        let block = dex_chain::params(get_coin, self.settings.network).map_or(0, |p| u64::from(p.target_block_secs));
        let estimated_duration_secs = secs(get_coin) + secs(give_coin) + block;
        // advice, not obstacles: they become errors when the swap is started
        if self.wallet_status().await.map(|s| !s.unlocked).unwrap_or(true) {
            warnings.push("Unlock your wallet before starting this swap.".into());
        }
        let spendable = self.wallet_balance(Some(give_coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units));
        if let Some(p) = self.wallet_scan_percent(give_coin) {
            // the balance is incomplete: say so instead of a low-balance warning that may be wrong
            warnings.push(format!("dexd is still reading blocks for your {give_coin} wallet ({p}% done). The swap can be started when that has finished."));
        } else if let Some(have) = spendable
            && have < planned.give.saturating_add(fees[0].units)
        {
            warnings.push(format!("You have {} {give_coin} spendable; this swap needs {} {give_coin} plus fees.", Amount(have).format(give_coin.decimals()), Amount(planned.give).format(give_coin.decimals())));
        }
        for c in self.coins_list().into_iter().filter(|c| c.coin == give_coin.ticker() || c.coin == get_coin.ticker()) {
            if !c.synced && !c.nearly_synced() {
                warnings.push(format!("{} is still syncing ({:.0}%); swaps wait until it has caught up.", c.coin, c.progress * 100.0));
            }
            warnings.extend(c.warnings.iter().cloned());
        }
        let price_dec = |o: &SignedOrder| price_of(o).map(|p| p.to_decimal(u32::from(base.decimals()), u32::from(quote_coin.decimals()))).unwrap_or_default();
        let mut fills = Vec::new();
        let mut stored = Vec::new();
        for f in &planned.fills {
            let order = &orders[f.order];
            fills.push(QuoteFill {
                order_id: hex::encode(order.id()),
                maker: order.maker_id().map(|m| m.to_string()).unwrap_or_default(),
                person: order.maker_id().ok().map(|m| self.person(&m)),
                summary: format!("{} for {} at {} {quote_coin} per {base}", Amount(f.give).format(give_coin.decimals()) + " " + give_coin.ticker(), Amount(f.get).format(get_coin.decimals()) + " " + get_coin.ticker(), price_dec(order)),
            });
            stored.push((order.id(), f.base));
        }
        // the effective price over all fills (BASE priced in QUOTE)
        let (base_units, quote_units) = if taken == Side::Sell { (planned.get, planned.give) } else { (planned.give, planned.get) };
        let effective = Price::new(quote_units.max(1), base_units.max(1)).map(|p| p.to_decimal(u32::from(base.decimals()), u32::from(quote_coin.decimals()))).unwrap_or_default();
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| DexError::internal(format!("no randomness: {e}")))?;
        let quote_id = hex::encode(id);
        let expires_at = unix_now() + QUOTE_LIFETIME;
        {
            let mut q = lock(&self.orders.quotes);
            let now = unix_now();
            q.retain(|_, s| s.expires_at > now);
            if q.len() >= MAX_QUOTES {
                return Err(DexError::new(ErrorCode::SwapNotPossible, "too many quotes are open; wait a minute"));
            }
            q.insert(quote_id.clone(), StoredQuote { give_coin, get_coin, give_units: planned.give, get_units: planned.get, expires_at, fills: stored });
        }
        Ok(Quote {
            quote_id,
            give: format!("{} {give_coin}", Amount(planned.give).format(give_coin.decimals())),
            get: format!("{} {get_coin}", Amount(planned.get).format(get_coin.decimals())),
            give_units: planned.give,
            get_units: planned.get,
            receive: format!("about {} {get_coin}", Amount(receive_units).format(get_coin.decimals())),
            receive_units,
            price: effective,
            pair,
            fills,
            fees,
            estimated_duration_secs,
            expires_at,
            warnings,
        })
    }

    /// Starts the swaps of a quote. Checks first that the wallet is ready and the orders are still there.
    pub async fn swap_start(self: &Arc<Self>, quote_id: String) -> Result<StartResult, DexError> {
        self.swap_start_as(quote_id, false).await
    }

    /// `swap_start`; with `lock_first` we lock our coins before the owners of the offers do (see `lock_first.rs`).
    pub async fn swap_start_as(self: &Arc<Self>, quote_id: String, lock_first: bool) -> Result<StartResult, DexError> {
        let stored = {
            let mut q = lock(&self.orders.quotes);
            // a quote can be started once
            q.remove(quote_id.trim())
        }
        .ok_or_else(|| DexError::new(ErrorCode::QuoteExpired, "this quote is unknown, already used or expired"))?;
        if stored.expires_at <= unix_now() {
            return Err(DexError::new(ErrorCode::QuoteExpired, "this quote has expired"));
        }
        let ws = self.wallet_status().await?;
        if !ws.exists {
            return Err(DexError::new(ErrorCode::WalletNotFound, "there is no wallet yet"));
        }
        if !ws.unlocked {
            return Err(DexError::new(ErrorCode::WalletLocked, "unlock the wallet to start a swap"));
        }
        if !ws.backup_confirmed {
            return Err(DexError::new(ErrorCode::SwapNotPossible, "confirm your recovery-word backup first (wallet.backup_challenge, then wallet.confirm_backup): swapping with an unbacked wallet risks losing coins for good"));
        }
        if lock_first {
            // of all its swaps together, before the first one begins
            self.check_lock_first_size((stored.give_coin, stored.give_units), (stored.get_coin, stored.get_units))?;
        }
        for c in self.coins_list().into_iter().filter(|c| c.coin == stored.give_coin.ticker() || c.coin == stored.get_coin.ticker()) {
            if !c.synced && !c.nearly_synced() {
                return Err(DexError::new(ErrorCode::ChainUnavailable, format!("{} is still syncing ({:.0}%): try again when it has caught up", c.coin, c.progress * 100.0)));
            }
            if c.swaps_paused {
                return Err(DexError::new(ErrorCode::SwapNotPossible, format!("swaps on {} are paused because its peers disagree about the chain", c.coin)));
            }
        }
        self.require_wallet_read(stored.give_coin)?;
        let fee = self.fee_per_kb(stored.give_coin).0.saturating_mul(FUND_SIZE).saturating_mul(stored.fills.len() as u64) / 1000;
        let have = self.wallet_balance(Some(stored.give_coin))?.first().map_or(0, |b| b.confirmed_units);
        if have < stored.give_units.saturating_add(fee) {
            let c = stored.give_coin;
            return Err(DexError::new(ErrorCode::InsufficientFunds, format!("this needs {} {c} plus fees, but {} {c} are spendable", Amount(stored.give_units).format(c.decimals()), Amount(have).format(c.decimals()))));
        }
        // every order must still be there with enough left
        let base_coin = {
            let first = stored.fills.first().map(|f| f.0);
            first.and_then(|id| lock(&self.orders.book).get(&id).cloned()).and_then(|o| coins_of(&o)).map(|(b, _)| b)
        };
        let Some(base_coin) = base_coin else {
            return Err(DexError::new(ErrorCode::QuoteExpired, "the orders of this quote are gone: ask for a new quote"));
        };
        for (id, base) in &stored.fills {
            let still = lock(&self.orders.book).get(id).is_some_and(|o| o.body.base_amount >= *base && o.body.expires_at > unix_now());
            if !still {
                return Err(DexError::new(ErrorCode::QuoteExpired, "an order of this quote was taken or has expired: ask for a new quote"));
            }
        }
        let mut swaps = Vec::new();
        let mut warnings = Vec::new();
        for (n, (id, base)) in stored.fills.iter().enumerate() {
            match self.swaps_take_as(hex::encode(id), Amount(*base).format(base_coin.decimals()), lock_first).await {
                Ok(info) => swaps.push(info),
                Err(e) if n == 0 => return Err(e),
                Err(e) => {
                    warnings.push(format!("Started {n} of {} swaps. The rest could not be started: {} Ask for a new quote to try again for the remainder.", stored.fills.len(), e.message));
                    break;
                }
            }
        }
        Ok(StartResult { swaps, warnings })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(_n: u8, base: u64, min: u64, num: u64, den: u64) -> Candidate {
        Candidate { base_amount: base, min_base: min, price: Price::new(num, den).unwrap() }
    }

    // price 5/1: 1 base unit costs 5 quote units
    #[test]
    fn give_fixed_buys_the_most_without_overspending() {
        let orders = vec![cand(1, 100, 1, 5, 1), cand(2, 100, 1, 6, 1)];
        let p = plan(Side::Sell, &orders, Target::Give(1000));
        // 100 base at 5 = 500, then 500 left at 6 = 83 base (498)
        assert_eq!(p.fills.iter().map(|f| f.base).collect::<Vec<_>>(), vec![100, 83]);
        assert_eq!((p.give, p.get), (998, 183));
        assert!(p.give <= 1000);
    }

    #[test]
    fn get_fixed_never_gets_less() {
        let orders = vec![cand(1, 100, 1, 5, 1), cand(2, 100, 1, 6, 1)];
        let p = plan(Side::Sell, &orders, Target::Get(150));
        assert_eq!((p.get, p.give), (150, 100 * 5 + 50 * 6));
        assert!(p.complete);
    }

    #[test]
    fn fractional_prices_round_in_the_users_favour() {
        // 1 base unit costs 1.5 quote units; the maker's price rounds up when the user pays
        let orders = vec![cand(1, 1000, 1, 3, 2)];
        let p = plan(Side::Sell, &orders, Target::Get(3));
        assert_eq!(p.give, 5, "3 base units cost 4.5, rounded up to 5");
        let p = plan(Side::Sell, &orders, Target::Give(5));
        assert_eq!((p.get, p.give), (3, 5), "5 quote units buy 3 base units (4.5 needed)");
        // selling base to a buyer: the user gets the price rounded down
        let p = plan(Side::Buy, &orders, Target::Give(3));
        assert_eq!((p.give, p.get), (3, 4), "3 base units get 4.5, rounded down to 4");
        // asking for 5 quote units from a buyer needs 4 base units (4*1.5 = 6 >= 5), never 3 (4.5 -> 4 < 5)
        let p = plan(Side::Buy, &orders, Target::Get(5));
        assert_eq!((p.give, p.get), (4, 6));
        assert!(p.get >= 5);
    }

    #[test]
    fn minimums_and_caps_are_respected() {
        // the cheap order only trades at least 50; the rest of the request goes to the next order
        let orders = vec![cand(1, 60, 50, 5, 1), cand(2, 100, 1, 6, 1)];
        let p = plan(Side::Sell, &orders, Target::Get(70));
        assert_eq!(p.fills.iter().map(|f| (f.order, f.base)).collect::<Vec<_>>(), vec![(0, 60), (1, 10)]);
        // a remainder under an order's minimum skips that order
        let p = plan(Side::Sell, &[cand(1, 60, 50, 5, 1)], Target::Get(70));
        assert_eq!(p.get, 60);
        assert!(!p.complete);
        let p = plan(Side::Sell, &[cand(1, 100, 50, 5, 1)], Target::Get(10));
        assert!(p.fills.is_empty(), "10 is under the order's minimum of 50");
    }

    #[test]
    fn the_least_to_give_is_enough_and_one_unit_less_is_not() {
        // whole offers only, one of them at a price that does not divide evenly
        let orders = vec![cand(1, 500, 500, 115, 1), cand(2, 7, 7, 1001, 2)];
        for taken in [Side::Sell, Side::Buy] {
            let least = least_give(taken, &orders).unwrap();
            assert!(!plan(taken, &orders, Target::Give(least)).fills.is_empty());
            assert!(plan(taken, &orders, Target::Give(least - 1)).fills.is_empty());
        }
        assert_eq!(least_give(Side::Sell, &orders), Some(3504));
        assert_eq!(least_give(Side::Sell, &[]), None);
    }

    #[test]
    fn at_most_three_orders_are_used() {
        let orders: Vec<Candidate> = (0..6).map(|n| cand(n, 10, 1, 5, 1)).collect();
        let p = plan(Side::Sell, &orders, Target::Get(60));
        assert_eq!(p.fills.len(), MAX_ORDERS);
        assert_eq!(p.get, 30);
        assert!(!p.complete);
    }

    #[test]
    fn nothing_available_gives_an_empty_plan() {
        assert!(plan(Side::Sell, &[], Target::Get(5)).fills.is_empty());
        assert!(plan(Side::Buy, &[cand(1, 10, 1, 5, 1)], Target::Give(0)).fills.is_empty());
        // a budget too small for one unit
        assert!(plan(Side::Sell, &[cand(1, 10, 1, 5, 1)], Target::Give(4)).fills.is_empty());
    }

    #[test]
    fn money_never_overflows() {
        let orders = vec![cand(1, u64::MAX, 1, u64::MAX, 1)];
        let _ = plan(Side::Sell, &orders, Target::Give(u64::MAX));
        let _ = plan(Side::Buy, &orders, Target::Get(u64::MAX));
        let _ = plan(Side::Sell, &[cand(1, u64::MAX, 1, 1, u64::MAX)], Target::Get(u64::MAX));
    }

    #[test]
    fn a_quote_text_is_parsed() {
        assert_eq!(parse_side("1.5 LTC", "give").unwrap().1, Some(Amount(150_000_000)));
        assert_eq!(parse_side("LTC", "give").unwrap(), (CoinId::Ltc, None));
        assert!(parse_side("", "give").is_err());
        assert!(parse_side("abc LTC", "give").is_err());
        assert!(parse_side("0 LTC", "give").is_err());
        assert!(parse_side("1 XYZ", "give").is_err());
        assert!(parse_side("1 2 LTC", "give").is_err());
    }
}
