//! Orders and the order book on the node: creating and cancelling our own orders, keeping the book fed from the
//! network (gossip per pair plus a snapshot from peers when a pair is first watched), and starting a swap by taking
//! someone's order.

use crate::swaps::PeerTarget;
use crate::{Node, locked, unix_now};
use dex_net::book::{Inserted, OrderBook, RateLimiter};
use dex_net::order::{Cancel, OrderBody, Side, SignedOrder, parse_pair, topic};
use dex_net::{BookRequest, GossipIn, PeerEvent, PeerId, Verdict};
use dex_swap::Proposal;
use dex_types::{Amount, CoinId, DexError, ErrorCode, Price, Rounding};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

type OrderId = [u8; 32];

const TAG_ORDER: u8 = 1;
const TAG_CANCEL: u8 = 2;
const REQ_SNAPSHOT: u8 = 1;
/// Orders in one snapshot answer.
const SNAPSHOT_LIMIT: usize = 200;
const OWN_ORDERS_KEY: &str = "orders.own";
/// Other people's orders (and the cancellations dexd has heard of), saved so a restart shows them again at once.
const BOOK_KEY: &str = "orders.book.v1";
/// How often the book is saved, if it changed.
const BOOK_SAVE_EVERY: Duration = Duration::from_secs(15);

fn fill_key(swap_id: &[u8; 32]) -> String {
    format!("fill.{}", hex::encode(swap_id))
}
/// How long a signed order lives on the network. Short, so an offer from a dexd that has gone away leaves other
/// people's books quickly; "until cancelled" offers are signed again before they run out.
const DEFAULT_LIFETIME: u64 = 600;
/// An "until cancelled" order is signed again once less than this many seconds remain.
const RENEW_WITHIN: u64 = 240;
/// After an order is signed again, a take that still names the old id is honoured for this long (a taker who pressed the
/// button a moment before the renewal).
const REPLACED_GRACE: Duration = Duration::from_secs(120);
/// Every pair of the coins dexd knows, each in alphabetical order.
pub const PAIRS: [&str; 6] = ["BTC-DIVI", "BTC-LTC", "BTC-RDD", "DIVI-LTC", "DIVI-RDD", "LTC-RDD"];

const REANNOUNCE: Duration = Duration::from_secs(600);

fn provider_key(network: dex_types::Network, pair: &str) -> String {
    format!("dex/{}/pair/{pair}", network.name())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Own {
    order: SignedOrder,
    /// What can still be taken (BASE smallest units).
    remaining: u64,
    /// What the offer was made for, kept through every signing again and every part-fill, so the person can see how much of
    /// it has been taken. Never less than `remaining`.
    original: u64,
    /// "Until cancelled": dexd signs the order again before it expires, for as long as it runs, the wallet is unlocked and
    /// the coins are there. The network still only ever sees an order that lives ten minutes, so an offer from a dexd that has
    /// gone away disappears from other people's books within ten minutes.
    renew: bool,
}

impl Own {
    /// What it still promises of `coin`: a sell order gives the base coin, a buy order the quote coin.
    fn promises(&self, coin: CoinId) -> Option<u64> {
        let (base, quote) = coins_of(&self.order)?;
        let price = price_of(&self.order)?;
        match self.order.body.side {
            Side::Sell if base == coin => Some(self.remaining),
            Side::Buy if quote == coin => price.quote_for_base(Amount(self.remaining), Rounding::Up).map(|a| a.0),
            _ => None,
        }
    }
}

mod plan;
mod quote;
pub use plan::OfferPlan;
pub use quote::{FeeEstimate, Quote, QuoteFill, StartResult};

#[derive(Default)]
pub struct OrdersHub {
    quotes: Mutex<HashMap<String, quote::StoredQuote>>,
    book: Mutex<OrderBook>,
    own: Mutex<HashMap<OrderId, Own>>,
    watched: Mutex<HashSet<String>>,
    rate: Mutex<RateLimiter>,
    /// Orders that were signed again: old id -> (new id, when). So a take of the old id still finds the order.
    replaced: Mutex<HashMap<OrderId, (OrderId, std::time::Instant)>>,
    /// Held while one of our orders is being replaced (part filled, renewed, restored, cancelled) and while a proposal
    /// is matched against it. An order is taken out before its successor exists, and a proposal arriving just then
    /// would match nothing and be left waiting.
    pub(crate) replacing: tokio::sync::Mutex<()>,
    /// Live notifications for `book.subscribe`.
    pushes: BookPushes,
}

struct BookPushes(tokio::sync::broadcast::Sender<BookPush>);

impl Default for BookPushes {
    fn default() -> Self {
        BookPushes(tokio::sync::broadcast::channel(64).0)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct OrderInfo {
    pub order_id: String,
    pub maker: String,
    /// Who `maker` is to you: their short code, the name you gave them and your swaps with them. `null` on your own order.
    pub person: Option<crate::Person>,
    pub pair: String,
    /// `sell` or `buy`, of the pair's first coin.
    pub side: String,
    /// What can still be taken. For your own order this is what is left after part-fills.
    pub base_amount_units: u64,
    /// What the order was made for. Your own order only is ever less than this after it was part-filled (what is left plus
    /// what swaps have taken and not given back); for anyone else's order, and for your own order saved by an older dexd, it
    /// equals `base_amount_units`.
    pub original_base_amount_units: u64,
    pub min_base_amount_units: u64,
    /// Quote coins per base coin, 8 decimals.
    pub price: String,
    pub expires_at: u64,
    /// Your own order only: it stays until you cancel it (dexd renews it while it runs and the wallet is unlocked). When
    /// false it ends at `expires_at`.
    pub until_cancelled: bool,
    /// Your own order only: other people can see it right now. An "until cancelled" order is not visible while its
    /// wallet is locked or dexd was off for a while: it comes back by itself once the wallet is unlocked.
    pub live: bool,
    pub own: bool,
    /// Plain English.
    pub summary: String,
    /// Another person's order that dexd remembered from before it was restarted and no peer has confirmed since. It may
    /// already be taken or cancelled; taking it fails safely if so. Clears by itself when a peer sends it again.
    pub unconfirmed: bool,
}

/// What `book.subscribe` delivers when something changed.
#[derive(Clone, Debug, Serialize)]
pub struct BookPush {
    /// `book`: the order book of `pair` changed (`book` holds it whole). `own`: your own orders changed (`own` holds them all).
    pub kind: String,
    pub pair: Option<String>,
    pub book: Option<BookView>,
    pub own: Option<Vec<OrderInfo>>,
}

/// One side of an offer as two amounts: what its maker gives and what they want for it, rounded as a swap would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveOffer {
    pub order_id: String,
    pub pair: String,
    pub give: CoinId,
    pub give_units: u64,
    pub get: CoinId,
    pub get_units: u64,
    /// The least of it that can be taken, as the maker's two amounts. The same as the whole when it cannot be split.
    pub least_give_units: u64,
    pub least_get_units: u64,
    pub expires_at: u64,
    /// Who made it.
    pub maker: PeerId,
}

/// `least`: the least of the pair's first coin that may be taken (`Node::least_take`).
fn live_offer(o: &SignedOrder, least: u64, now: u64) -> Option<LiveOffer> {
    if o.body.expires_at <= now {
        return None;
    }
    let (base, quote) = coins_of(o)?;
    let q = |take, r| price_of(o)?.quote_for_base(Amount(take), r).map(|a| a.0);
    let (give, get) = if o.body.side == Side::Sell { (base, quote) } else { (quote, base) };
    let amounts = |take| {
        Some(match o.body.side {
            Side::Sell => (take, q(take, Rounding::Up)?),
            Side::Buy => (q(take, Rounding::Down)?, take),
        })
    };
    let ((give_units, get_units), (least_give_units, least_get_units)) = (amounts(o.body.base_amount)?, amounts(least)?);
    Some(LiveOffer { order_id: hex::encode(o.id()), pair: o.body.pair.clone(), give, give_units, get, get_units, least_give_units, least_get_units, expires_at: o.body.expires_at, maker: o.maker_id().ok()? })
}

#[derive(Clone, Debug, Serialize)]
pub struct BookPair {
    pub pair: String,
    pub orders: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct BookView {
    pub pair: String,
    /// Orders selling the first coin, cheapest first.
    pub asks: Vec<OrderInfo>,
    /// Orders buying the first coin, highest price first.
    pub bids: Vec<OrderInfo>,
    /// A price to start from when making an offer on this pair, worked out from other people's offers (never your own),
    /// as quote coins per base coin. `null` when nobody else has offered anything. It is only a suggestion.
    pub suggested_price: Option<String>,
    /// Where `suggested_price` comes from, in plain English.
    pub suggested_basis: Option<String>,
    /// `offers` (other people's offers on this pair) or `outside` (an outside price service, only when switched on).
    pub suggested_source: Option<String>,
    /// The least of the pair's first coin, in its smallest units, that a trade may have, so that a swap's network fees stay
    /// under a tenth of it (see error 1208). `0` where this is not enforced (regtest). The second coin has its own least
    /// (`least_quote_units`); an offer must meet both, at its price.
    pub least_base_units: u64,
    pub least_quote_units: u64,
    /// How many live offers sell and buy the first coin, yours included. Not limited by `depth`.
    pub ask_count: usize,
    pub bid_count: usize,
    /// How many of those are your own.
    pub yours_ask_count: usize,
    pub yours_bid_count: usize,
    /// What other people (never you) offer in all their live offers on this pair, in smallest units, not limited by
    /// `depth`: the first coin on selling offers (what you could buy), and the second coin on buying offers (what you
    /// could receive for selling the first coin, rounded down as a swap would be).
    pub offered_base_units: u64,
    pub offered_quote_units: u64,
    /// The same two amounts for your own live offers on this pair, so `offered_* + yours_*` is everything on offer.
    pub yours_base_units: u64,
    pub yours_quote_units: u64,
    /// The most of each coin you could still put into a new offer, in smallest units: what the wallet can spend, less what
    /// your other offers already promise, less the network fee of locking the coins for a swap. An offer giving more is
    /// refused (error 1202). `null` while the wallet is locked or its coins are not known yet.
    pub offerable_base_units: Option<u64>,
    pub offerable_quote_units: Option<u64>,
    /// About what the network takes when a swap's coins are collected, in smallest units of each coin. It comes out of what
    /// you get: ask for this much more to have a round amount arrive.
    pub claim_fee_base_units: u64,
    pub claim_fee_quote_units: u64,
    /// How many live offers are left out of everything above but the suggested price, because their makers are not among
    /// the people you saved (see `people.only_saved`).
    pub hidden_count: usize,
}

/// The most a new offer may give of a coin: what is spendable (beside running swaps), less what other offers promise and the fee of locking the
/// coins (the same sum `orders_create` checks).
pub fn offerable_units(spendable: u64, committed: u64, lock_fee: u64) -> u64 {
    spendable.saturating_sub(committed).saturating_sub(lock_fee)
}

/// A starting price from the best other-people's selling and buying prices (both times 10^8): halfway between them when
/// both exist, else the one that exists. `None` when there is neither, or the result would be zero.
pub fn suggest_price(best_ask: Option<u128>, best_bid: Option<u128>) -> Option<(u128, &'static str)> {
    let (v, basis) = match (best_ask, best_bid) {
        (Some(a), Some(b)) => ((a + b) / 2, "halfway between the best buying offer and the best selling offer from other people"),
        (Some(a), None) => (a, "the best selling offer from other people (nobody is buying yet)"),
        (None, Some(b)) => (b, "the best buying offer from other people (nobody is selling yet)"),
        (None, None) => return None,
    };
    (v > 0).then_some((v, basis))
}

fn price_of(o: &SignedOrder) -> Option<Price> {
    Price::new(o.body.price_num, o.body.price_den)
}

fn coins_of(o: &SignedOrder) -> Option<(CoinId, CoinId)> {
    parse_pair(&o.body.pair)
}

fn info_of(o: &SignedOrder, own: bool, remaining: Option<u64>) -> Option<OrderInfo> {
    let (base, quote) = coins_of(o)?;
    let p = price_of(o)?;
    let amount = remaining.unwrap_or(o.body.base_amount);
    let price = p.to_decimal(u32::from(base.decimals()), u32::from(quote.decimals()));
    let fmt = |c: CoinId, u: u64| Amount(u).format(c.decimals());
    let (verb, side) = match o.body.side {
        Side::Sell => ("Selling", "sell"),
        Side::Buy => ("Buying", "buy"),
    };
    Some(OrderInfo {
        order_id: hex::encode(o.id()),
        maker: o.maker_id().map(|m| m.to_string()).unwrap_or_default(),
        person: None,
        pair: o.body.pair.clone(),
        side: side.into(),
        base_amount_units: amount,
        original_base_amount_units: amount,
        min_base_amount_units: o.body.min_base_amount,
        price: price.clone(),
        expires_at: o.body.expires_at,
        until_cancelled: false,
        live: o.body.expires_at > unix_now(),
        own,
        summary: format!("{verb} {} {base} at {price} {quote} each (at least {})", fmt(base, amount), fmt(base, o.body.min_base_amount)),
        unconfirmed: false,
    })
}

/// Orders sorted by price: lower first, compared exactly.
fn by_price(a: &SignedOrder, b: &SignedOrder) -> std::cmp::Ordering {
    let (x, y) = (a.body.price_num as u128 * b.body.price_den as u128, b.body.price_num as u128 * a.body.price_den as u128);
    x.cmp(&y).then_with(|| a.id().cmp(&b.id()))
}

fn parse_order_id(s: &str) -> Result<OrderId, DexError> {
    hex::decode(s.trim()).ok().and_then(|v| OrderId::try_from(v).ok()).ok_or_else(|| DexError::new(ErrorCode::InvalidParams, "order_id must be 64 hex characters"))
}

fn bad(msg: impl Into<String>) -> DexError {
    DexError::new(ErrorCode::InvalidParams, msg)
}

/// The least of the pair's first coin a trade at `price` may have, so that network fees stay under the blocking share on
/// both coins (see `ChainParams::minimum_trade`). `None` if the amount would not fit.
pub(crate) fn least_base_for_trade(pb: &dex_chain::ChainParams, pq: &dex_chain::ChainParams, price: &Price) -> Option<Amount> {
    let from_quote = price.base_for_quote(pq.minimum_trade(), Rounding::Up)?;
    Some(Amount(pb.minimum_trade().0.max(from_quote.0)))
}

impl Node {
    /// What is wrong in the order itself (not a pair we know, or a price that makes no sense). A peer that sends this
    /// is at fault.
    fn orders_check_shape(&self, o: &SignedOrder) -> Result<(CoinId, CoinId, Price), String> {
        let (base, quote) = coins_of(o).ok_or("the pair is not valid")?;
        let (pb, pq) = (dex_chain::params(base, self.settings.network), dex_chain::params(quote, self.settings.network));
        if pb.is_none() || pq.is_none() {
            return Err("a coin of the pair is not supported on this network".into());
        }
        let price = price_of(o).ok_or("the price is not valid")?;
        Ok((base, quote, price))
    }

    /// Dust, and, when `fee_share` is set, the share of the amount that network fees may take. We make offers only with
    /// the fee share kept; offers from others are listed without it (decision 2026-12-17: another dexd version let its
    /// owner make them, so they are shown), and the fee share is held at the moment of taking instead (`swaps_take`).
    fn orders_check_limits(&self, o: &SignedOrder, base: CoinId, quote: CoinId, price: &Price, fee_share: bool) -> Result<(), String> {
        let (Some(pb), Some(pq)) = (dex_chain::params(base, self.settings.network), dex_chain::params(quote, self.settings.network)) else {
            return Err("a coin of the pair is not supported on this network".into());
        };
        if Amount(o.body.min_base_amount) < pb.dust_limit() {
            return Err("the smallest amount is below the dust limit".into());
        }
        match price.quote_for_base(Amount(o.body.min_base_amount), Rounding::Down) {
            Some(q) if q >= pq.dust_limit() => {}
            _ => return Err("the smallest amount is worth less than the dust limit of the other coin".into()),
        }
        // network fees would take too large a share of it (not on regtest, which is for trying things with tiny amounts)
        if fee_share && self.settings.network != dex_types::Network::Regtest {
            match least_base_for_trade(pb, pq, price) {
                Some(least) if o.body.min_base_amount >= least.0 => {}
                _ => return Err("the smallest amount is too small: network fees would take more than a tenth of it".into()),
            }
        }
        Ok(())
    }

    fn orders_check_coins(&self, o: &SignedOrder) -> Result<(CoinId, CoinId), String> {
        let (base, quote, price) = self.orders_check_shape(o)?;
        self.orders_check_limits(o, base, quote, &price, true)?;
        Ok((base, quote))
    }

    /// What an offer from somebody else must pass to be listed: the same as `orders_check_coins` without the share of
    /// the amount that fees may take.
    fn orders_check_listed(&self, o: &SignedOrder) -> Result<(CoinId, CoinId), String> {
        let (base, quote, price) = self.orders_check_shape(o)?;
        self.orders_check_limits(o, base, quote, &price, false)?;
        Ok((base, quote))
    }

    /// Counts misbehaviour against a peer (without waiting for the network task).
    fn penalize_peer(&self, peer: PeerId, points: i32) {
        if let Ok(p2p) = self.p2p() {
            let p2p = p2p.clone();
            tokio::spawn(async move { p2p.penalize(peer, points).await });
        }
    }

    /// Checks an order from the network and puts it in the book.
    fn ingest_order(&self, bytes: &[u8], from: Option<PeerId>, topic_name: Option<&str>) -> Verdict {
        self.ingest_order_counted(bytes, from, topic_name, true)
    }

    /// `counted` is false for orders in a snapshot we asked for: they are capped by the snapshot limit already, and a
    /// peer must not be punished for answering a request.
    fn ingest_order_counted(&self, bytes: &[u8], from: Option<PeerId>, topic_name: Option<&str>, counted: bool) -> Verdict {
        let now = unix_now();
        if counted
            && let Some(p) = from
            && !lock(&self.orders.rate).allow(p, now)
        {
            // too many in a minute is a reason to ignore the rest, and only a reason for a penalty if it goes on
            if lock(&self.orders.rate).penalty_due(p, now) {
                tracing::debug!("orders: {p} sends too many orders; ignoring the rest and taking points off");
                self.penalize_peer(p, 5);
            }
            return Verdict::Ignore;
        }
        let Ok(order) = SignedOrder::from_bytes(bytes) else {
            tracing::debug!("orders: refused an order from {from:?}: it could not be read");
            return Verdict::Reject;
        };
        if let Some(t) = topic_name
            && t != topic(self.settings.network, &order.body.pair)
        {
            tracing::debug!("orders: refused an order from {from:?}: it was sent on the wrong topic");
            return Verdict::Reject;
        }
        let (base, quote, price) = match self.orders_check_shape(&order) {
            Ok(x) => x,
            Err(why) => {
                tracing::debug!("orders: refused an order from {from:?}: {why}");
                return Verdict::Reject;
            }
        };
        // dust: not listed, not passed on, but the sender is not blamed for it
        if let Err(why) = self.orders_check_limits(&order, base, quote, &price, false) {
            tracing::debug!("orders: ignored an order from {from:?}: {why}");
            return Verdict::Ignore;
        }
        match lock(&self.orders.book).insert(order.clone(), now) {
            Ok(Inserted::New) => {
                tracing::debug!("orders: new order {} on {}", hex::encode(&order.id()[..4]), order.body.pair);
                Verdict::Accept
            }
            // renewed: pass it on so far-away peers keep it alive too
            Ok(Inserted::Refreshed) => Verdict::Accept,
            Err(e) if e.is_sender_fault() => {
                tracing::debug!("orders: refused an order from {from:?}: {e}");
                Verdict::Reject
            }
            Err(_) => Verdict::Ignore,
        }
    }

    fn ingest_cancel(&self, bytes: &[u8]) -> Verdict {
        let Ok(c) = Cancel::from_bytes(bytes) else { return Verdict::Reject };
        let r = lock(&self.orders.book).cancel(&c, unix_now());
        match r {
            Ok(_) => Verdict::Accept,
            Err(e) if e.is_sender_fault() => Verdict::Reject,
            Err(_) => Verdict::Ignore,
        }
    }

    pub(crate) fn handle_gossip(&self, g: GossipIn) {
        if g.topic == crate::trades::topic(self.settings.network) {
            let v = self.ingest_trade(&g.data, Some(g.from));
            let _ = g.verdict.send(v);
            return;
        }
        let verdict = match g.data.split_first() {
            Some((&TAG_ORDER, rest)) => self.ingest_order(rest, Some(g.from), Some(&g.topic)),
            Some((&TAG_CANCEL, rest)) => self.ingest_cancel(rest),
            _ => Verdict::Reject,
        };
        let _ = g.verdict.send(verdict);
    }

    /// A peer asks for the orders of a pair.
    pub(crate) fn handle_book_request(&self, r: BookRequest) {
        let answer = match r.data.split_first() {
            Some((&REQ_SNAPSHOT, pair)) => match std::str::from_utf8(pair) {
                Ok(pair) if parse_pair(pair).is_some() => {
                    let mut out = Vec::new();
                    let book = lock(&self.orders.book);
                    // what dexd only remembers from before a restart is not passed on until a peer has confirmed it
                    for o in book.by_pair(pair, SNAPSHOT_LIMIT).into_iter().filter(|o| !book.is_restored(&o.id())) {
                        let b = o.to_bytes();
                        out.extend_from_slice(&(b.len() as u16).to_be_bytes());
                        out.extend_from_slice(&b);
                    }
                    out
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let _ = r.reply.send(answer);
    }

    /// Asks one peer for its orders on `pair` and adds the valid ones to the book.
    async fn pull_snapshot(&self, peer: PeerId, pair: &str) {
        let Ok(p2p) = self.p2p() else { return };
        let mut req = vec![REQ_SNAPSHOT];
        req.extend_from_slice(pair.as_bytes());
        let Ok(data) = p2p.book_request(peer, req).await else { return };
        let (mut rest, mut n) = (&data[..], 0);
        while rest.len() >= 2 && n < SNAPSHOT_LIMIT {
            let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
            let Some(body) = rest.get(2..2 + len) else { break };
            match self.ingest_order_counted(body, Some(peer), None, false) {
                Verdict::Accept => n += 1,
                Verdict::Reject => self.penalize_peer(peer, 10),
                Verdict::Ignore => {}
            }
            rest = &rest[2 + len..];
        }
        tracing::debug!("orders: {n} orders on {pair} from {peer}");
    }

    pub(crate) async fn on_peer_event(self: &Arc<Self>, e: PeerEvent) {
        if let PeerEvent::Connected(peer) = e {
            let pairs: Vec<String> = lock(&self.orders.watched).iter().cloned().collect();
            for pair in pairs {
                let node = self.clone();
                tokio::spawn(async move { node.pull_snapshot(peer, &pair).await });
            }
        }
    }

    /// Loads saved orders and starts the loops that keep the book fresh. Call once, after `start_p2p`.
    pub async fn start_orders(self: &Arc<Self>) {
        let raw = self.store.get_meta(OWN_ORDERS_KEY).ok().flatten();
        // the newest format has a fourth column (what the offer was made for) and a third (until cancelled); older files
        // have three or two. Where the original amount was never saved, it is taken to be what is left.
        let saved: Vec<(Vec<u8>, u64, bool, u64)> = raw
            .as_ref()
            .and_then(|b| ciborium::from_reader::<Vec<(Vec<u8>, u64, bool, u64)>, _>(&b[..]).ok())
            .or_else(|| raw.as_ref().and_then(|b| ciborium::from_reader::<Vec<(Vec<u8>, u64, bool)>, _>(&b[..]).ok()).map(|v| v.into_iter().map(|(b, r, n)| (b, r, n, r)).collect()))
            .or_else(|| raw.as_ref().and_then(|b| ciborium::from_reader::<Vec<(Vec<u8>, u64)>, _>(&b[..]).ok()).map(|v| v.into_iter().map(|(b, r)| (b, r, false, r)).collect()))
            .unwrap_or_default();
        let now = unix_now();
        for (bytes, remaining, renew, original) in saved {
            let original = original.max(remaining);
            let Ok(o) = SignedOrder::from_bytes(&bytes) else { continue };
            if o.check(now).is_ok() && lock(&self.orders.book).insert(o.clone(), now).is_ok() {
                lock(&self.orders.own).insert(o.id(), Own { order: o, remaining, original, renew });
            } else if renew && o.body.expires_at <= now {
                // it ran out while dexd was off: keep it, hidden from others, and sign it again once the wallet is unlocked
                lock(&self.orders.own).insert(o.id(), Own { order: o, remaining, original, renew });
            }
        }
        // swaps that ended while dexd was down still owe their share back to the order book
        if let Ok(rows) = self.store.list_swaps() {
            for (id, bytes) in rows {
                if let Ok(rec) = dex_swap::exec::decode_record(&bytes)
                    && rec.state.phase.is_final()
                {
                    self.release_fill(&id, matches!(rec.state.phase, dex_swap::Phase::Aborted | dex_swap::Phase::Refunded)).await;
                }
            }
        }
        self.load_book();
        let pairs: HashSet<String> = lock(&self.orders.own).values().map(|o| o.order.body.pair.clone()).collect();
        for pair in pairs {
            if let Err(e) = self.watch_pair(&pair).await {
                tracing::warn!("orders: cannot watch {pair}: {}", e.message);
            }
        }
        // save other people's orders now and then (and when dexd is asked to stop), so a restart shows them at once
        let node = Arc::downgrade(self);
        let mut stop = self.shutdown_requested();
        tokio::spawn(async move {
            let mut last: Vec<u8> = Vec::new();
            loop {
                let stopping = tokio::select! {
                    _ = tokio::time::sleep(BOOK_SAVE_EVERY) => false,
                    _ = stop.changed() => true,
                };
                let Some(n) = node.upgrade() else { break };
                n.save_book(&mut last);
                if stopping {
                    break;
                }
            }
        });
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut last_announce = std::time::Instant::now();
            let mut last_discover = std::time::Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(n) = node.upgrade() else { break };
                n.orders_maintain().await;
                if last_announce.elapsed() >= REANNOUNCE {
                    n.announce_own().await;
                    last_announce = std::time::Instant::now();
                }
                if last_discover.elapsed() >= Duration::from_secs(300) {
                    last_discover = std::time::Instant::now();
                    let pairs: Vec<String> = lock(&n.orders.watched).iter().cloned().collect();
                    for pair in pairs {
                        n.discover_pair(&pair).await;
                    }
                }
            }
        });
        // tell subscribers when the book or their own orders change (checked every 2 seconds, and only while someone listens)
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut last: HashMap<String, String> = HashMap::new();
            let mut last_own = String::new();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(n) = node.upgrade() else { break };
                if n.orders.pushes.0.receiver_count() == 0 {
                    last.clear();
                    last_own.clear();
                    continue;
                }
                n.push_book_changes(&mut last, &mut last_own);
            }
        });
        self.announce_own().await;
    }

    /// The saved book: other people's orders, then the cancellations. Your own orders are saved separately.
    fn book_bytes(&self) -> Option<Vec<u8>> {
        let me = self.p2p.get().map(|p| p.peer_id());
        let own: HashSet<OrderId> = lock(&self.orders.own).keys().copied().collect();
        let (orders, cancelled) = lock(&self.orders.book).export();
        let rows: Vec<Vec<u8>> = orders.iter().filter(|o| !own.contains(&o.id()) && !(me.is_some() && o.maker_id().ok() == me)).map(|o| o.to_bytes()).collect();
        let cancelled: Vec<(Vec<u8>, u64)> = cancelled.into_iter().map(|(id, until)| (id.to_vec(), until)).collect();
        let mut bytes = Vec::new();
        ciborium::into_writer(&(rows, cancelled), &mut bytes).ok()?;
        Some(bytes)
    }

    /// Writes the book if it changed since `last`. A failure only costs the quick start after a restart.
    fn save_book(&self, last: &mut Vec<u8>) {
        let Some(bytes) = self.book_bytes() else { return };
        if bytes == *last {
            return;
        }
        match self.store.set_meta(BOOK_KEY, &bytes) {
            Ok(()) => *last = bytes,
            Err(e) => tracing::warn!("orders: cannot save the order book: {}", e.message),
        }
    }

    /// Puts the saved orders back in the book, each through the usual checks (signature, times, coins, limits). An order
    /// that ran out or was cancelled is dropped. What stays is marked "unconfirmed" until a peer sends it again.
    fn load_book(&self) {
        let Some(raw) = self.store.get_meta(BOOK_KEY).ok().flatten() else { return };
        let Ok((rows, cancelled)) = ciborium::from_reader::<(Vec<Vec<u8>>, Vec<(Vec<u8>, u64)>), _>(&raw[..]) else { return };
        let now = unix_now();
        let mut n = 0;
        {
            let mut book = lock(&self.orders.book);
            for (id, until) in cancelled {
                if let Ok(id) = OrderId::try_from(id) {
                    book.restore_cancelled(id, until, now);
                }
            }
        }
        for bytes in rows {
            let Ok(o) = SignedOrder::from_bytes(&bytes) else { continue };
            if self.orders_check_listed(&o).is_err() || lock(&self.orders.own).contains_key(&o.id()) {
                continue;
            }
            if lock(&self.orders.book).restore(o, now) == Ok(true) {
                n += 1;
            }
        }
        if n > 0 {
            tracing::info!("orders: {n} offers from before the restart are shown until peers confirm them");
        }
    }

    /// Compares the book of every known pair, and the user's own orders, with what subscribers were last told.
    fn push_book_changes(&self, last: &mut HashMap<String, String>, last_own: &mut String) {
        let mut pairs: HashSet<String> = self.book_pairs().into_iter().map(|p| p.pair).collect();
        pairs.extend(last.keys().cloned());
        pairs.extend(lock(&self.orders.watched).iter().cloned());
        for pair in pairs {
            let Ok(view) = self.book_get(pair.clone(), None) else { continue };
            let text = serde_json::to_string(&view).unwrap_or_default();
            if last.get(&pair) != Some(&text) {
                // the first time round only fills the memory when there is nothing to show yet
                if last.contains_key(&pair) || !(view.asks.is_empty() && view.bids.is_empty()) {
                    let _ = self.orders.pushes.0.send(BookPush { kind: "book".into(), pair: Some(pair.clone()), book: Some(view), own: None });
                }
                last.insert(pair, text);
            }
        }
        let own = self.orders_list();
        let text = serde_json::to_string(&own).unwrap_or_default();
        if *last_own != text {
            let _ = self.orders.pushes.0.send(BookPush { kind: "own".into(), pair: None, book: None, own: Some(own) });
            *last_own = text;
        }
    }

    /// Live notifications about the order book and your own orders. Each receiver sees what changes after it subscribes.
    pub fn book_pushes(&self) -> tokio::sync::broadcast::Receiver<BookPush> {
        self.orders.pushes.0.subscribe()
    }

    /// Sends a notification as if the book had changed. For tests of the layers above.
    #[doc(hidden)]
    pub fn inject_book_push(&self, push: BookPush) {
        let _ = self.orders.pushes.0.send(push);
    }

    async fn orders_maintain(self: &Arc<Self>) {
        let now = unix_now();
        lock(&self.orders.book).expire(now);
        lock(&self.orders.rate).prune(now);
        self.renew_due(now).await;
        lock(&self.orders.replaced).retain(|_, (_, t)| t.elapsed() < REPLACED_GRACE);
        let expired: Vec<OrderId> = lock(&self.orders.own).iter().filter(|(_, o)| !o.renew && o.order.body.expires_at <= now).map(|(id, _)| *id).collect();
        if !expired.is_empty() {
            for id in expired {
                lock(&self.orders.own).remove(&id);
            }
            let _ = self.save_own();
        }
    }

    /// Right after the wallet is unlocked: signs the hidden "until cancelled" offers again at once, instead of at the next
    /// minute's check. The wallet's coins may not be read yet, so it tries a few times (the regular check carries on after).
    pub(crate) fn renew_after_unlock(self: &Arc<Self>) {
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            for wait in [1u64, 3, 8, 20, 30] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let Some(n) = node.upgrade() else { return };
                let now = unix_now();
                n.renew_due(now).await;
                if !lock(&n.orders.own).values().any(|o| o.renew && o.order.body.expires_at <= now + RENEW_WITHIN) {
                    return;
                }
            }
        });
    }

    /// Whether others can still see one of the offers that stay until we cancel them.
    pub(crate) fn own_offer_is_live(&self, now: u64) -> bool {
        lock(&self.orders.own).values().any(|o| o.renew && o.order.body.expires_at > now)
    }

    /// How many offers of ours stay until we cancel them.
    pub(crate) fn own_lasting_offers(&self) -> usize {
        lock(&self.orders.own).values().filter(|o| o.renew).count()
    }

    /// Signs "until cancelled" orders again when they are close to running out (or already have). Only when the wallet is
    /// unlocked and holds what the order promises (see `covered`): an offer nobody can be paid from is not put back.
    async fn renew_due(self: &Arc<Self>, now: u64) {
        let due: Vec<OrderId> = lock(&self.orders.own).iter().filter(|(_, o)| o.renew && o.order.body.expires_at <= now + RENEW_WITHIN).map(|(id, _)| *id).collect();
        if due.is_empty() || self.wallet.lock().await.wallet.is_none() {
            return;
        }
        if let Err(e) = self.require_clock_ok() {
            tracing::warn!("orders: not renewing offers: {}", e.message);
            return;
        }
        for id in due {
            let _turn = self.orders.replacing.lock().await;
            let Some(own) = lock(&self.orders.own).get(&id).cloned() else { continue };
            let Some((base, quote)) = coins_of(&own.order) else { continue };
            let give_coin = if own.order.body.side == Side::Sell { base } else { quote };
            let have = self.spendable_beside_swaps(give_coin).unwrap_or(0);
            if self.require_wallet_read(give_coin).is_err() || !self.covered(give_coin, have).contains(&id) {
                tracing::warn!("orders: not renewing order {}: the wallet does not (yet) hold enough {give_coin} for it and the offers before it", hex::encode(&id[..4]));
                continue;
            }
            // the loop and the unlock may both get here: whoever takes the order out first renews it
            if lock(&self.orders.own).remove(&id).is_none() {
                continue;
            }
            if let Some(new_id) = self.reissue(own.order.body.clone(), own.remaining, own.original, true, Some(DEFAULT_LIFETIME)).await {
                lock(&self.orders.replaced).insert(id, (new_id, std::time::Instant::now()));
            }
            self.publish_cancel(&own.order.body.pair, id).await;
            tracing::info!("order {} renewed", hex::encode(&id[..4]));
        }
        let _ = self.save_own();
    }

    /// Sends our live orders to the network again (so peers keep them, and new peers learn them).
    async fn announce_own(&self) {
        let Ok(p2p) = self.p2p() else { return };
        let now = unix_now();
        let own: Vec<SignedOrder> = lock(&self.orders.own).values().filter(|o| o.order.body.expires_at > now).map(|o| o.order.clone()).collect();
        let pairs: HashSet<&str> = own.iter().map(|o| o.body.pair.as_str()).collect();
        for pair in pairs {
            p2p.provide(&provider_key(self.settings.network, pair)).await;
        }
        for o in own {
            let mut msg = vec![TAG_ORDER];
            msg.extend_from_slice(&o.to_bytes());
            let _ = p2p.publish(&topic(self.settings.network, &o.body.pair), msg).await;
        }
    }

    fn save_own(&self) -> Result<(), DexError> {
        let rows: Vec<(Vec<u8>, u64, bool, u64)> = lock(&self.orders.own).values().map(|o| (o.order.to_bytes(), o.remaining, o.renew, o.original)).collect();
        let mut bytes = Vec::new();
        ciborium::into_writer(&rows, &mut bytes).map_err(|e| DexError::new(ErrorCode::Storage, format!("cannot encode orders: {e}")))?;
        self.store.set_meta(OWN_ORDERS_KEY, &bytes)
    }

    async fn watch_pair(self: &Arc<Self>, pair: &str) -> Result<(), DexError> {
        if parse_pair(pair).is_none() {
            return Err(bad("pair must be two coins in alphabetical order, such as LTC-RDD"));
        }
        let p2p = self.p2p()?;
        p2p.subscribe(&topic(self.settings.network, pair)).await.map_err(|e| DexError::new(ErrorCode::SwapNotPossible, e.to_string()))?;
        lock(&self.orders.watched).insert(pair.to_string());
        // a snapshot from up to 3 connected peers, so the book is not empty while waiting for re-announcements
        if let Ok(info) = p2p.info().await {
            for p in info.peers.into_iter().take(3) {
                let (node, pair) = (self.clone(), pair.to_string());
                tokio::spawn(async move { node.pull_snapshot(p.peer_id, &pair).await });
            }
        }
        // makers of this pair announce themselves in the DHT: find some and fetch their orders
        let node = self.clone();
        let pair = pair.to_string();
        tokio::spawn(async move { node.discover_pair(&pair).await });
        Ok(())
    }

    /// Watches `pairs` from the start, without anyone asking for it. A dexd that nobody looks at (a server) then has the
    /// offers too: it passes them on, and gives them to a phone the moment it connects. Waits for someone to ask.
    pub async fn follow_offers(self: &Arc<Self>, pairs: &[&str]) {
        let start = std::time::Instant::now();
        while self.net_info().await.is_ok_and(|i| i.peers.is_empty()) {
            // most are connected within a second; one that is offline must not be kept busy
            let wait = if start.elapsed() < Duration::from_secs(10) { Duration::from_millis(100) } else { Duration::from_secs(1) };
            tokio::time::sleep(wait).await;
        }
        for pair in pairs {
            if let Err(e) = self.book_watch(pair.to_string()).await {
                tracing::debug!("cannot watch {pair}: {}", e.message);
            }
        }
    }

    /// Looks up who trades `pair`, connects to up to 5 of them and takes a snapshot of their orders, each as soon as it is
    /// found: those that are gone must not hold up the others.
    pub(crate) async fn discover_pair(self: &Arc<Self>, pair: &str) {
        let Ok(p2p) = self.p2p() else { return };
        let Ok(mut found) = p2p.providers(&provider_key(self.settings.network, pair)).await else { return };
        let mut asking = tokio::task::JoinSet::new();
        while asking.len() < 5
            && let Some(peer) = found.recv().await
        {
            let (node, pair) = (self.clone(), pair.to_string());
            asking.spawn(async move {
                // done at once when we are connected already
                if node.p2p()?.dial_peer(peer).await.is_ok() {
                    node.pull_snapshot(peer, &pair).await;
                }
                Ok::<_, DexError>(())
            });
        }
        asking.join_all().await;
    }

    pub async fn book_watch(self: &Arc<Self>, pair: String) -> Result<String, DexError> {
        self.watch_pair(pair.trim()).await?;
        Ok(format!("Watching {pair}. Its orders now arrive as they are announced."))
    }

    pub async fn book_unwatch(&self, pair: String) -> Result<String, DexError> {
        let pair = pair.trim().to_string();
        if lock(&self.orders.own).values().any(|o| o.order.body.pair == pair) {
            return Err(bad("you have orders on this pair: cancel them first"));
        }
        lock(&self.orders.watched).remove(&pair);
        self.p2p()?.unsubscribe(&topic(self.settings.network, &pair)).await;
        Ok(format!("No longer watching {pair}."))
    }

    /// Every live offer on a pair that can be taken, heard from peers (not ones only remembered from an earlier run), and
    /// wanted (see `people_only_saved`).
    pub fn live_offers(&self, pair: &str) -> Vec<LiveOffer> {
        let book = lock(&self.orders.book);
        let (restored, now) = (book.restored_ids(), unix_now());
        book.by_pair(pair, 1000).iter().filter(|o| !restored.contains(&o.id()) && o.maker_id().is_ok_and(|m| self.is_wanted(&m))).filter_map(|o| live_offer(o, self.least_take(o)?, now)).collect()
    }

    /// How many live offers `live_offers` leaves out, on every pair, because their makers are not saved.
    pub fn hidden_offers(&self) -> usize {
        if !self.only_saved() {
            return 0;
        }
        let me = self.p2p.get().map(|p| p.peer_id());
        let (book, now) = (lock(&self.orders.book), unix_now());
        let hidden = |o: &SignedOrder| o.body.expires_at > now && o.maker_id().is_ok_and(|m| Some(m) != me && !self.is_wanted(&m));
        PAIRS.iter().map(|p| book.by_pair(p, 1000).iter().filter(|o| hidden(o)).count()).sum()
    }

    pub fn book_pairs(&self) -> Vec<BookPair> {
        lock(&self.orders.book).pairs().into_iter().map(|(pair, orders)| BookPair { pair, orders }).collect()
    }

    pub fn book_get(&self, pair: String, depth: Option<usize>) -> Result<BookView, DexError> {
        let pair = pair.trim().to_string();
        parse_pair(&pair).ok_or_else(|| bad("pair must be two coins in alphabetical order, such as LTC-RDD"))?;
        let depth = depth.unwrap_or(20).min(200);
        let me = self.p2p.get().map(|p| p.peer_id());
        let own = lock(&self.orders.own).clone();
        let restored = lock(&self.orders.book).restored_ids();
        let info = |o: &SignedOrder| {
            let rem = own.get(&o.id()).map(|x| x.remaining);
            let mut i = info_of(o, o.maker_id().ok() == me && me.is_some(), rem)?;
            i.until_cancelled = own.get(&o.id()).is_some_and(|x| x.renew);
            i.unconfirmed = restored.contains(&o.id());
            i.person = if i.own { None } else { o.maker_id().ok().map(|m| self.person(&m)) };
            Some(i)
        };
        let mut all = lock(&self.orders.book).by_pair(&pair, 1000);
        all.sort_by(by_price);
        // the suggestion ignores your own offers: they would only echo your own price back
        let (bd, qd) = parse_pair(&pair).map(|(b, q)| (u32::from(b.decimals()), u32::from(q.decimals()))).unwrap_or((8, 8));
        let theirs = |o: &&SignedOrder| !(o.maker_id().ok() == me && me.is_some());
        let scaled = |o: &SignedOrder| price_of(o).map(|p| p.scaled8(bd, qd));
        let best_ask = all.iter().filter(theirs).filter(|o| o.body.side == Side::Sell).find_map(|o| scaled(o));
        let best_bid = all.iter().rev().filter(theirs).filter(|o| o.body.side == Side::Buy).find_map(|o| scaled(o));
        let (suggested_price, suggested_basis, suggested_source) = match suggest_price(best_ask, best_bid) {
            Some((v, why)) => (Some(dex_types::amount::format_scaled8(v)), Some(why.to_string()), Some("offers".to_string())),
            // nobody else has offered: fall back to the outside price services, if the owner switched them on
            None => match parse_pair(&pair).and_then(|(b, q)| self.outside_price(&b.to_string(), &q.to_string())) {
                Some((v, why)) => (Some(dex_types::amount::format_scaled8(v)), Some(why), Some("outside".to_string())),
                None => (None, None, None),
            },
        };
        let (least_base_units, least_quote_units) = parse_pair(&pair).map_or((0, 0), |(b, q)| (self.least_trade(b), self.least_trade(q)));
        // the usual price is what everyone offers; what is listed and counted is only what the user wants to see
        let now = unix_now();
        let live = |v: &[SignedOrder]| v.iter().filter(|o| o.body.expires_at > now).count();
        let before = live(&all);
        all.retain(|o| !theirs(&o) || o.maker_id().is_ok_and(|m| self.is_wanted(&m)));
        let hidden_count = before - live(&all);
        let asks = all.iter().filter(|o| o.body.side == Side::Sell).take(depth).filter_map(info).collect();
        let bids = all.iter().rev().filter(|o| o.body.side == Side::Buy).take(depth).filter_map(info).collect();
        let alive: Vec<&SignedOrder> = all.iter().filter(|o| o.body.expires_at > now).collect();
        let ask_count = alive.iter().filter(|o| o.body.side == Side::Sell).count();
        let bid_count = alive.len() - ask_count;
        let offered_base_units = alive.iter().copied().filter(theirs).filter(|o| o.body.side == Side::Sell).fold(0u64, |t, o| t.saturating_add(o.body.base_amount));
        let offered_quote_units = alive
            .iter()
            .copied()
            .filter(theirs)
            .filter(|o| o.body.side == Side::Buy)
            .filter_map(|o| price_of(o)?.quote_for_base(Amount(o.body.base_amount), Rounding::Down))
            .fold(0u64, |t, a| t.saturating_add(a.0));
        let mine = |o: &&&SignedOrder| !theirs(&&**o);
        let yours_ask_count = alive.iter().filter(mine).filter(|o| o.body.side == Side::Sell).count();
        let yours_bid_count = alive.iter().filter(mine).filter(|o| o.body.side == Side::Buy).count();
        let yours_base_units = alive.iter().filter(mine).filter(|o| o.body.side == Side::Sell).fold(0u64, |t, o| t.saturating_add(o.body.base_amount));
        let yours_quote_units = alive
            .iter()
            .filter(mine)
            .filter(|o| o.body.side == Side::Buy)
            .filter_map(|o| price_of(o)?.quote_for_base(Amount(o.body.base_amount), Rounding::Down))
            .fold(0u64, |t, a| t.saturating_add(a.0));
        let (offerable_base_units, offerable_quote_units) = parse_pair(&pair).map_or((None, None), |(b, q)| (self.offerable(b), self.offerable(q)));
        let (claim_fee_base_units, claim_fee_quote_units) = parse_pair(&pair).map_or((0, 0), |(b, q)| (self.claim_fee(b), self.claim_fee(q)));
        Ok(BookView { pair, asks, bids, suggested_price, suggested_basis, suggested_source, least_base_units, least_quote_units, ask_count, bid_count, yours_ask_count, yours_bid_count, offered_base_units, offered_quote_units, yours_base_units, yours_quote_units, offerable_base_units, offerable_quote_units, claim_fee_base_units, claim_fee_quote_units, hidden_count })
    }

    pub fn orders_list(&self) -> Vec<OrderInfo> {
        let mut v: Vec<(u64, OrderInfo)> = lock(&self.orders.own).values().filter_map(|o| info_of(&o.order, true, Some(o.remaining)).map(|mut i| { i.until_cancelled = o.renew; i.original_base_amount_units = o.original.max(o.remaining); (o.order.body.created_at, i) })).collect();
        v.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        v.into_iter().map(|(_, i)| i).collect()
    }

    /// The most of `coin` a new swap or offer can give (see `offerable_units`), or None while its balance is not known.
    pub fn offerable(&self, coin: CoinId) -> Option<u64> {
        let spendable = self.spendable_beside_swaps(coin).ok()?;
        let lock_fee = self.fee_per_kb(coin).0.saturating_mul(quote::FUND_SIZE) / 1000;
        Some(offerable_units(spendable, self.committed(coin), lock_fee))
    }

    /// What one order commits of each coin (the coin the maker gives), for the balance check.
    pub(crate) fn committed(&self, coin: CoinId) -> u64 {
        lock(&self.orders.own).values().filter_map(|o| o.promises(coin)).fold(0u64, |a, b| a.saturating_add(b))
    }

    /// Which of our offers on `coin` can all be paid from `have` together: as many as possible. Offers with an end time come
    /// first (they are out until then), then the smallest. Of two equal ones the newest stays, so they do not take turns.
    fn covered(&self, coin: CoinId, have: u64) -> HashSet<OrderId> {
        let mut offers: Vec<_> = lock(&self.orders.own).iter().filter_map(|(id, o)| Some((o.renew, o.promises(coin)?, std::cmp::Reverse(o.order.body.created_at), *id))).collect();
        offers.sort_unstable();
        let mut left = have;
        offers.into_iter().map_while(|(_, units, _, id)| { left = left.checked_sub(units)?; Some(id) }).collect()
    }

    /// What a payment would do to our offers on `coin`, and to swaps that still have to lock some of it, in words for the
    /// person about to send it. `spent` leaves the wallet at once; `change` comes back when the payment is in a block.
    pub(crate) fn send_warnings(&self, coin: CoinId, spent: u64, change: u64) -> Vec<String> {
        let Some(b) = self.wallet_balance(Some(coin)).ok().and_then(|mut v| v.pop()) else { return Vec::new() };
        self.warnings_of(coin, b.confirmed_units, self.coins_in_swaps().ok().and_then(|m| m.get(&coin).copied()).unwrap_or_default().to_lock, spent, change)
    }

    fn warnings_of(&self, coin: CoinId, have: u64, to_lock: u64, spent: u64, change: u64) -> Vec<String> {
        let mut out = Vec::new();
        let at_first = have.saturating_sub(spent);
        if to_lock > 0 && have >= to_lock && at_first < to_lock {
            out.push(format!("You agreed to a swap that is about to lock {} {coin}, and this payment may leave too little for it. The swap would then be cancelled. Send this after your {coin} is locked, or send less.", Amount(to_lock).format(coin.decimals())));
        }
        // offers that can be paid now and could not be after the payment
        let now = self.covered(coin, have.saturating_sub(to_lock));
        let lost = |left: u64| {
            let still = self.covered(coin, left.saturating_sub(to_lock));
            now.iter().filter(|id| !still.contains(*id)).count()
        };
        let (brief, lasting) = (lost(at_first), lost(at_first.saturating_add(change)));
        let offers = |n: usize| if n == 1 { "1 of your offers".to_string() } else { format!("{n} of your offers") };
        let (verb, them) = if lasting == 1 { ("needs", "It") } else { ("need", "They") };
        if lasting > 0 {
            out.push(format!("{} {verb} these coins. {them} will be paused until your wallet holds enough {coin} again.", offers(lasting)));
        }
        if brief > lasting {
            let more = if lasting > 0 { format!("{} more", brief - lasting) } else { offers(brief) };
            out.push(format!("{more} may pause for a short time, until this payment is in a block and your change is back."));
        }
        out
    }

    /// Creates, signs and announces an order. The wallet must be unlocked and hold the coins the order gives.
    pub async fn orders_create(self: &Arc<Self>, pair: String, side: String, amount: String, price: String, min_amount: Option<String>, expires_in: Option<u64>) -> Result<OrderInfo, DexError> {
        let pair = pair.trim().to_string();
        let (base, quote) = parse_pair(&pair).ok_or_else(|| bad("pair must be two coins in alphabetical order, such as LTC-RDD"))?;
        let side = match side.trim().to_ascii_lowercase().as_str() {
            "sell" => Side::Sell,
            "buy" => Side::Buy,
            _ => return Err(bad("side must be sell or buy")),
        };
        self.wallet.lock().await.wallet.as_ref().ok_or_else(locked)?;
        // offers carry times: not while this computer's clock is so far out that nobody would see them
        self.require_clock_ok()?;
        for c in [base, quote] {
            self.handle(c)?;
        }
        // an offer promises coins (a sell order the base coin, a buy order the quote coin): not while the balance is incomplete
        self.require_wallet_read(if side == Side::Sell { base } else { quote })?;
        let parse = |s: &str| Amount::parse(s.trim(), base.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, e.to_string()));
        let amount = parse(&amount)?;
        let min = match min_amount {
            Some(m) => parse(&m)?,
            None => amount,
        };
        let price = Price::from_decimal(&price, u32::from(base.decimals()), u32::from(quote.decimals())).ok_or_else(|| DexError::new(ErrorCode::InvalidAmount, "price must be a plain positive decimal such as 50.5"))?;
        // without `expires_in` the offer stays until cancelled: dexd signs it again every few minutes before it runs out (see `renew_due`)
        let renew = expires_in.is_none();
        let lifetime = expires_in.unwrap_or(DEFAULT_LIFETIME).clamp(60, dex_net::order::MAX_LIFETIME);
        let now = unix_now();
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).map_err(|e| DexError::internal(format!("no randomness: {e}")))?;
        let body = OrderBody { maker: vec![], pair: pair.clone(), side, base_amount: amount.0, min_base_amount: min.0, price_num: price.quote_per_base_num, price_den: price.quote_per_base_den, created_at: now, expires_at: now + lifetime, nonce: u64::from_le_bytes(nonce) };
        let order = SignedOrder::sign(self.p2p()?.identity(), body).map_err(|e| DexError::internal(e.to_string()))?;
        order.check(now).map_err(|e| bad(e.to_string()))?;
        // say how much is enough when the smallest part is too small for the fees
        if self.settings.network != dex_types::Network::Regtest
            && let (Some(pb), Some(pq)) = (dex_chain::params(base, self.settings.network), dex_chain::params(quote, self.settings.network))
            && let Some(least) = least_base_for_trade(pb, pq, &price)
            && min.0 < least.0
        {
            let fee = |c: CoinId, p: &dex_chain::ChainParams| format!("{} {c}", p.swap_fee(p.default_fee_per_kb).format(c.decimals()));
            return Err(DexError::new(
                ErrorCode::TradeTooSmall,
                format!(
                    "the smallest part of this offer is too small: network fees for a swap are about {} on {base} and {} on {quote}, more than a tenth of {} {base}. The smallest part must be at least {} {base} (it is {} {base} now). Offer more, or raise the smallest part.",
                    fee(base, pb), fee(quote, pq), min.format(base.decimals()), least.format(base.decimals()), min.format(base.decimals())
                ),
            ));
        }
        self.orders_check_coins(&order).map_err(bad)?;

        // the maker must hold what it offers, on top of what its other orders already promise
        let (give_coin, give) = match side {
            Side::Sell => (base, amount),
            Side::Buy => (quote, price.quote_for_base(amount, Rounding::Up).ok_or_else(|| bad("the amount at this price is too large"))?),
        };
        if self.watch_settings().always {
            let get = match side {
                Side::Sell => (quote, price.quote_for_base(amount, Rounding::Up).ok_or_else(|| bad("the amount at this price is too large"))?.0),
                Side::Buy => (base, amount.0),
            };
            crate::lock_first::check_size(self.settings.network, 0, (give_coin, give.0), get)?;
        }
        let have = self.spendable_beside_swaps(give_coin)?;
        // and the network fee of locking it, or a taker would start a swap that this side then cannot fund
        let lock_fee = self.fee_per_kb(give_coin).0.saturating_mul(quote::FUND_SIZE) / 1000;
        let need = self.committed(give_coin).saturating_add(give.0).saturating_add(lock_fee);
        debug_assert_eq!(have >= need, give.0 <= offerable_units(have, self.committed(give_coin), lock_fee));
        if have < need {
            return Err(DexError::new(ErrorCode::InsufficientFunds, format!("this order needs {} {give_coin} (with your other orders), plus about {} {give_coin} in network fees, but {} {give_coin} are spendable. Offer a little less, so the fee fits", Amount(need - lock_fee).format(give_coin.decimals()), Amount(lock_fee).format(give_coin.decimals()), Amount(have).format(give_coin.decimals()))));
        }

        let id = order.id();
        lock(&self.orders.book).insert(order.clone(), now).map_err(|e| bad(e.to_string()))?;
        lock(&self.orders.own).insert(id, Own { order: order.clone(), remaining: amount.0, original: amount.0, renew });
        self.save_own()?;
        self.watch_pair(&pair).await?;
        self.publish_order(&order).await;
        tracing::info!("order {} created: {}", hex::encode(&id[..4]), info_of(&order, true, None).map(|i| i.summary).unwrap_or_default());
        info_of(&order, true, None).map(|mut i| { i.until_cancelled = renew; i }).ok_or_else(|| DexError::internal("order cannot be shown"))
    }

    async fn publish_order(&self, o: &SignedOrder) {
        let Ok(p2p) = self.p2p() else { return };
        let mut msg = vec![TAG_ORDER];
        msg.extend_from_slice(&o.to_bytes());
        if let Err(e) = p2p.publish(&topic(self.settings.network, &o.body.pair), msg).await {
            tracing::warn!("orders: could not announce an order: {e}");
        }
    }

    async fn publish_cancel(&self, pair: &str, id: OrderId) {
        let (Ok(p2p), Ok(c)) = (self.p2p(), self.p2p().and_then(|p| Cancel::sign(p.identity(), id).map_err(|e| DexError::internal(e.to_string())))) else { return };
        let mut msg = vec![TAG_CANCEL];
        msg.extend_from_slice(&c.to_bytes());
        let _ = lock(&self.orders.book).cancel(&c, unix_now());
        let _ = p2p.publish(&topic(self.settings.network, pair), msg).await;
    }

    pub async fn orders_cancel(&self, order_id: String) -> Result<String, DexError> {
        let id = parse_order_id(&order_id)?;
        let _turn = self.orders.replacing.lock().await;
        let own = lock(&self.orders.own).remove(&id).ok_or_else(|| DexError::new(ErrorCode::SwapNotFound, "you have no order with this id"))?;
        self.save_own()?;
        self.publish_cancel(&own.order.body.pair, id).await;
        Ok("The order was cancelled.".into())
    }

    /// Starts a swap by taking an order. `amount` is in the pair's first coin (BASE) and must be between the order's
    /// minimum and what it offers. The maker is connected to first if needed.
    pub async fn swaps_take(self: &Arc<Self>, order_id: String, amount: String) -> Result<crate::SwapInfo, DexError> {
        self.swaps_take_as(order_id, amount, false).await
    }

    /// `swaps_take`; with `lock_first` we lock our coins before the offer's owner does (see `lock_first.rs`).
    pub async fn swaps_take_as(self: &Arc<Self>, order_id: String, amount: String, lock_first: bool) -> Result<crate::SwapInfo, DexError> {
        let id = parse_order_id(&order_id)?;
        let order = lock(&self.orders.book).get(&id).cloned().ok_or_else(|| DexError::new(ErrorCode::SwapNotFound, "this order is not in the book (it may have expired or been taken)"))?;
        if lock(&self.orders.own).contains_key(&id) {
            return Err(bad("this is your own order"));
        }
        let (base, quote) = coins_of(&order).ok_or_else(|| bad("the order's pair is not valid"))?;
        let price = price_of(&order).ok_or_else(|| bad("the order's price is not valid"))?;
        let take = Amount::parse(amount.trim(), base.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, e.to_string()))?;
        if take.0 < order.body.min_base_amount || take.0 > order.body.base_amount {
            return Err(DexError::new(ErrorCode::InvalidAmount, format!("the amount must be between {} and {} {base}", Amount(order.body.min_base_amount).format(base.decimals()), Amount(order.body.base_amount).format(base.decimals()))));
        }
        // network fees must not take more than a tenth of what is traded (offers are listed whatever their smallest part)
        if self.settings.network != dex_types::Network::Regtest
            && let (Some(pb), Some(pq)) = (dex_chain::params(base, self.settings.network), dex_chain::params(quote, self.settings.network))
            && let Some(least) = least_base_for_trade(pb, pq, &price)
            && take.0 < least.0
        {
            let what = if order.body.base_amount < least.0 {
                format!("This offer is too small to take: it is for {} {base} in all, and network fees would take more than a tenth of anything up to that.", Amount(order.body.base_amount).format(base.decimals()))
            } else {
                format!("Take at least {} {base} of this offer (you asked for {} {base}).", least.format(base.decimals()), take.format(base.decimals()))
            };
            return Err(DexError::new(ErrorCode::TradeTooSmall, format!("Network fees would take more than a tenth of this trade. {what}")));
        }
        let q = |r| price.quote_for_base(take, r).ok_or_else(|| bad("the amount at this price is too large"));
        // The maker gives coin A and the taker gives coin B. Rounding always favours the maker's stated price.
        let (coin_a, coin_b, a, b) = match order.body.side {
            Side::Sell => (base, quote, take, q(Rounding::Up)?),
            Side::Buy => (quote, base, q(Rounding::Down)?, take),
        };
        // the taker will give coin B: do not even call the maker while that wallet is still being read
        self.require_wallet_read(coin_b)?;
        let maker = order.maker_id().map_err(|e| bad(e.to_string()))?;
        // not connected yet: reach the maker with what the network has told us about it
        if let Err(e) = self.p2p()?.dial_peer(maker).await {
            return Err(DexError::new(ErrorCode::SwapNotPossible, format!("cannot reach this order's maker ({e}). Try again in a moment, or connect to it with net.connect")));
        }
        // the taker must hold what it will give
        let give_coin = coin_b;
        let give = b;
        let have = self.spendable_beside_swaps(give_coin)?;
        let lock_fee = self.fund_fee(give_coin);
        if have < give.0.saturating_add(lock_fee) {
            return Err(DexError::new(ErrorCode::InsufficientFunds, format!("this swap needs {} {give_coin} plus network fees, but {} {give_coin} are spendable", give.format(give_coin.decimals()), Amount(have).format(give_coin.decimals()))));
        }
        if lock_first {
            // whoever locks first gives the engine's coin A
            return self.take_locking_first(maker, id, coin_b, coin_a, b, a).await;
        }
        self.propose_inner(coin_a, coin_b, a, b, id, Some(PeerTarget::Connected(maker))).await
    }

    /// The network fee expected for locking coins.
    pub(crate) fn fund_fee(&self, coin: CoinId) -> u64 {
        self.fee_per_kb(coin).0.saturating_mul(quote::FUND_SIZE) / 1000
    }

    /// The least of a coin that a trade may have, so that its network fees stay under a tenth of it. 0 where this is not
    /// enforced (regtest).
    pub fn least_trade(&self, coin: CoinId) -> u64 {
        if self.settings.network == dex_types::Network::Regtest {
            return 0;
        }
        dex_chain::params(coin, self.settings.network).map_or(0, |p| p.minimum_trade().0)
    }

    /// The network fee expected for collecting the coins of a swap. It comes out of what is received.
    pub fn claim_fee(&self, coin: CoinId) -> u64 {
        self.fee_per_kb(coin).0.saturating_mul(quote::CLAIM_SIZE) / 1000
    }

    /// If a proposal fits one of our own orders exactly, accepts it without asking (the order is our standing
    /// consent, limited to its amount and to our balance); the order shrinks by what was taken.
    pub(crate) async fn try_auto_accept(self: &Arc<Self>, p: &Proposal) {
        let _turn = self.orders.replacing.lock().await;
        // a take that names an order which was just signed again goes to the new one
        let mut moved = p.clone();
        moved.order_id = self.current_order_id(p.order_id);
        let p = &moved;
        let Some(taken) = self.reserve_for_proposal(p) else {
            tracing::info!("swap {}: it matches none of our orders exactly; it stays waiting for swaps.accept", hex::encode(&p.swap_id[..4]));
            return;
        };
        match self.swaps_accept(hex::encode(p.swap_id)).await {
            Ok(_) => {
                tracing::info!("swap {}: accepted automatically for order {}", hex::encode(&p.swap_id[..4]), hex::encode(&p.order_id[..4]));
                self.save_fill(&p.swap_id, p.order_id, taken);
                self.after_fill(p.order_id).await;
            }
            Err(e) => {
                tracing::warn!("swap {}: could not accept automatically ({}); it stays waiting for swaps.accept", hex::encode(&p.swap_id[..4]), e.message);
                if let Some(o) = lock(&self.orders.own).get_mut(&p.order_id) {
                    o.remaining = o.remaining.saturating_add(taken);
                }
                if e.code == ErrorCode::WalletLocked {
                    self.missed_take();
                } else if self.watch_settings().always || (self.watch_settings().require && e.code == ErrorCode::SwapNotPossible) {
                    // nobody is there to accept it by hand, or its watchers are missing: let the other side go on at once
                    let _ = self.swaps_reject(hex::encode(p.swap_id)).await;
                }
            }
        }
    }

    /// Remembers what a swap took from an order, so that it goes back on offer if the swap ends without a trade.
    pub(crate) fn save_fill(&self, swap_id: &[u8; 32], order_id: OrderId, taken: u64) {
        let order = lock(&self.orders.own).get(&order_id).map(|o| o.order.to_bytes());
        if let Some(order) = order {
            let mut rec = taken.to_le_bytes().to_vec();
            rec.extend_from_slice(&order);
            if let Err(e) = self.store.set_meta(&fill_key(swap_id), &rec) {
                tracing::warn!("cannot save which order swap {} filled: {e}", hex::encode(&swap_id[..4]));
            }
        }
    }

    /// Undoes `reserve_from_order` and `save_fill` for a swap that did not begin after all.
    pub(crate) fn unreserve(&self, swap_id: &[u8; 32], order_id: OrderId, taken: u64) {
        let _ = self.store.set_meta(&fill_key(swap_id), &[]);
        if let Some(o) = lock(&self.orders.own).get_mut(&order_id) {
            o.remaining = o.remaining.saturating_add(taken);
        }
    }

    /// Whether this is an offer of ours, also by the id it had until just now.
    pub(crate) fn is_own_order(&self, id: OrderId) -> bool {
        let id = self.current_order_id(id);
        lock(&self.orders.own).contains_key(&id)
    }

    /// The id an order has now: itself, or what it was signed again as in the last two minutes.
    pub(crate) fn current_order_id(&self, id: OrderId) -> OrderId {
        // an order signed again twice in two minutes (renewed, or part-filled by two swaps in a row) is followed to its
        // newest id; the answer is only used if that order is still ours
        let replaced = lock(&self.orders.replaced);
        let mut cur = id;
        for _ in 0..16 {
            match replaced.get(&cur) {
                Some((next, t)) if t.elapsed() < REPLACED_GRACE => cur = *next,
                _ => break,
            }
        }
        if cur != id && lock(&self.orders.own).contains_key(&cur) { cur } else { id }
    }

    /// Does the proposal match our order to the unit? If so, takes its amount out of the order and returns it.
    fn reserve_for_proposal(&self, p: &Proposal) -> Option<u64> {
        self.reserve_from_order(p.order_id, (p.coin_a, p.amount_a), (p.coin_b, p.amount_b))
    }

    /// Takes a trade in which we give `gives` and get `gets` out of our order, if it matches it to the unit.
    pub(crate) fn reserve_from_order(&self, order_id: OrderId, gives: (CoinId, u64), gets: (CoinId, u64)) -> Option<u64> {
        let mut own = lock(&self.orders.own);
        let o = own.get_mut(&order_id)?;
        let (base, quote) = coins_of(&o.order)?;
        let price = price_of(&o.order)?;
        let taken = match o.order.body.side {
            Side::Sell => {
                let ok = gives.0 == base && gets.0 == quote && price.quote_for_base(Amount(gives.1), Rounding::Up)?.0 == gets.1;
                ok.then_some(gives.1)?
            }
            Side::Buy => {
                let ok = gives.0 == quote && gets.0 == base && price.quote_for_base(Amount(gets.1), Rounding::Down)?.0 == gives.1;
                ok.then_some(gets.1)?
            }
        };
        if taken < o.order.body.min_base_amount || taken > o.remaining || o.order.body.expires_at <= unix_now() {
            return None;
        }
        o.remaining -= taken;
        Some(taken)
    }

    /// After a fill: re-announce what is left under a new id, or take the order down if too little is left.
    pub(crate) async fn after_fill(self: &Arc<Self>, order_id: OrderId) {
        let Some(own) = lock(&self.orders.own).remove(&order_id) else { return };
        self.publish_cancel(&own.order.body.pair, order_id).await;
        if own.remaining >= own.order.body.min_base_amount
            && let Some(new_id) = self.reissue(own.order.body.clone(), own.remaining, own.original, own.renew, None).await
        {
            // other takers still see the old id for a while: a take that names it must reach the new order
            lock(&self.orders.replaced).insert(order_id, (new_id, std::time::Instant::now()));
        }
        let _ = self.save_own();
    }

    /// Announces an order for `amount` under a new id (the same terms, a fresh nonce). With `lifetime` the order also gets
    /// a new end time that far ahead; without it the end time stays.
    async fn reissue(self: &Arc<Self>, mut body: dex_net::order::OrderBody, amount: u64, original: u64, renew: bool, lifetime: Option<u64>) -> Option<OrderId> {
        body.base_amount = amount;
        let mut nonce = [0u8; 8];
        if getrandom::fill(&mut nonce).is_ok()
            && let Ok(p2p) = self.p2p()
        {
            body.nonce = u64::from_le_bytes(nonce);
            body.created_at = unix_now();
            if let Some(l) = lifetime {
                body.expires_at = body.created_at + l;
            }
            if let Ok(new) = SignedOrder::sign(p2p.identity(), body)
                && lock(&self.orders.book).insert(new.clone(), unix_now()).is_ok()
            {
                lock(&self.orders.own).insert(new.id(), Own { order: new.clone(), remaining: amount, original: original.max(amount), renew });
                self.publish_order(&new).await;
                return Some(new.id());
            }
        }
        None
    }

    /// A swap that took part of one of our orders is over. If it ended without a trade (nothing was ever locked, or
    /// the coins were refunded) the amount it took goes back on offer: into the order that came from the original
    /// one, or into a new order if that is gone, as long as the original has not expired.
    pub(crate) async fn release_fill(self: &Arc<Self>, swap_id: &[u8; 32], restore: bool) {
        let key = fill_key(swap_id);
        let Ok(Some(rec)) = self.store.get_meta(&key) else { return };
        if rec.is_empty() {
            return;
        }
        let _ = self.store.set_meta(&key, &[]);
        if !restore || rec.len() < 8 {
            return;
        }
        let taken = u64::from_le_bytes(rec[..8].try_into().unwrap_or([0; 8]));
        let Ok(original) = SignedOrder::from_bytes(&rec[8..]) else { return };
        let body = &original.body;
        if taken == 0 {
            return;
        }
        let _turn = self.orders.replacing.lock().await;
        // the live order that descends from it: same pair, side and price (an "until cancelled" one counts even while paused)
        let successor = {
            let own = lock(&self.orders.own);
            own.values().find(|o| o.order.body.pair == body.pair && o.order.body.side == body.side && o.order.body.price_num == body.price_num && o.order.body.price_den == body.price_den && (o.order.body.expires_at > unix_now() || o.renew)).cloned()
        };
        // an order that has run out is not put back, unless it is an "until cancelled" one that is still being kept alive
        if body.expires_at <= unix_now() && !successor.as_ref().is_some_and(|s| s.renew) {
            return;
        }
        match successor {
            Some(s) => {
                lock(&self.orders.own).remove(&s.order.id());
                self.publish_cancel(&s.order.body.pair, s.order.id()).await;
                if let Some(new_id) = self.reissue(s.order.body.clone(), s.remaining.saturating_add(taken), s.original, s.renew, None).await {
                    lock(&self.orders.replaced).insert(s.order.id(), (new_id, std::time::Instant::now()));
                }
            }
            None => {
                let mut b = body.clone();
                b.min_base_amount = b.min_base_amount.min(taken);
                self.reissue(b, taken, taken, false, None).await;
            }
        }
        tracing::info!("swap {}: ended without a trade, so {taken} units are on offer again", hex::encode(&swap_id[..4]));
        let _ = self.save_own();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Node, NodeSettings};
    use dex_net::NetConfig;
    use dex_store::Store;
    use dex_types::Network;
    use dex_wallet::{KdfParams, Keystore};

    fn node() -> (Arc<Node>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
        let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
        let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
        let mut net = NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.path().join("p2p.key"));
        net.target_peers = 0;
        node.start_p2p(net).unwrap();
        (node, dir)
    }

    fn order(node: &Arc<Node>, base: u64, nonce: u64, lifetime: u64) -> SignedOrder {
        let now = unix_now();
        let body = OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: base, min_base_amount: 1, price_num: 5, price_den: 1, created_at: now, expires_at: now + lifetime, nonce };
        SignedOrder::sign(node.p2p().unwrap().identity(), body).unwrap()
    }

    fn remaining(node: &Arc<Node>) -> Vec<u64> {
        let mut v: Vec<u64> = lock(&node.orders.own).values().map(|o| o.remaining).collect();
        v.sort();
        v
    }

    fn record_fill(node: &Arc<Node>, swap: [u8; 32], taken: u64, original: &SignedOrder) {
        let mut rec = taken.to_le_bytes().to_vec();
        rec.extend_from_slice(&original.to_bytes());
        node.store.set_meta(&fill_key(&swap), &rec).unwrap();
    }

    #[tokio::test]
    async fn a_live_offer_is_what_a_swap_would_move() {
        let (node, _dir) = node();
        // selling LTC for RDD: the maker gives the LTC and asks the price rounded up
        let mut o = order(&node, 100_000_001, 1, 600);
        o.body.price_num = 1;
        o.body.price_den = 3;
        let sell = live_offer(&o, o.body.min_base_amount, unix_now()).expect("live");
        assert_eq!((sell.give, sell.give_units, sell.get, sell.get_units), (CoinId::Ltc, 100_000_001, CoinId::Rdd, 33_333_334));
        // buying LTC with RDD: the maker gives the price rounded down
        o.body.side = Side::Buy;
        let buy = live_offer(&o, o.body.min_base_amount, unix_now()).expect("live");
        assert_eq!((buy.give, buy.give_units, buy.get, buy.get_units), (CoinId::Rdd, 33_333_333, CoinId::Ltc, 100_000_001));
        assert_eq!(live_offer(&o, o.body.min_base_amount, o.body.expires_at), None, "an offer that has run out is not listed");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn taking_an_offer_is_refused_before_the_maker_is_called_while_the_wallet_is_being_read() {
        use std::collections::HashMap;
        let (node, _dir) = node();
        node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
        node.wallet_restore("a-test-password".into(), "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".into()).await.unwrap();
        // an order from somebody else (not in `own`): a sell of LTC for RDD, so the taker would give RDD
        let o = order(&node, 100_000_000, 1, 3600);
        let id = o.id();
        lock(&node.orders.book).insert(o, unix_now()).unwrap();
        let e = node.swaps_take(hex::encode(id), "1".into()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::WalletScanning, "{}", e.message);
        assert!(e.message.contains("RDD"), "it must be the coin the taker gives: {}", e.message);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn outside_prices_fill_in_only_when_nobody_else_has_offered() {
        use dex_prices::{Quote, SCALE, Snapshot};
        let (node, _dir) = node();
        // nothing switched on: no suggestion at all
        let v = node.book_get("LTC-RDD".into(), None).unwrap();
        assert!(v.suggested_price.is_none() && v.suggested_source.is_none());
        // prices from the outside services: 40 dollars per LTC, 2 per RDD, so 20 RDD for each LTC
        let q = |u: u128| vec![Quote { source: "CoinGecko", usd: u * SCALE }, Quote { source: "CoinPaprika", usd: u * SCALE }];
        *node.prices.lock().unwrap() = Some(Snapshot { fetched_at: unix_now(), quotes: [("LTC".to_string(), q(40)), ("RDD".to_string(), q(2))].into() });
        let v = node.book_get("LTC-RDD".into(), None).unwrap();
        assert_eq!(v.suggested_price.as_deref(), Some("20.00000000"));
        assert_eq!(v.suggested_source.as_deref(), Some("outside"));
        assert!(v.suggested_basis.unwrap().contains("not from other dexd users"));
        // your own offer does not count as someone else's: still the outside price
        lock(&node.orders.book).insert(order(&node, 100_000_000, 1, 3600), unix_now()).unwrap();
        assert_eq!(node.book_get("LTC-RDD".into(), None).unwrap().suggested_source.as_deref(), Some("outside"));
        // an old snapshot is not used
        node.prices.lock().unwrap().as_mut().unwrap().fetched_at = unix_now() - 3600;
        assert!(node.book_get("LTC-RDD".into(), None).unwrap().suggested_price.is_none());
    }

    #[test]
    fn what_can_still_be_offered_is_what_is_spendable_less_other_offers_and_the_lock_fee() {
        assert_eq!(offerable_units(1_000, 300, 20), 680);
        assert_eq!(offerable_units(1_000, 0, 0), 1_000);
        assert_eq!(offerable_units(1_000, 990, 20), 0, "never below zero");
        assert_eq!(offerable_units(0, 0, 20), 0);
        // exactly the sum `orders_create` checks: an offer of the most is accepted, one smaller unit more is refused
        for (have, committed, fee) in [(1_000u64, 300u64, 20u64), (5, 0, 0), (100, 100, 1)] {
            let most = offerable_units(have, committed, fee);
            assert!(have >= committed + most + fee || most == 0);
            assert!(have < committed + most + 1 + fee);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_book_totals_what_other_people_offer_past_the_rows_it_lists() {
        let ((other, _d1), (node, _d2)) = (node(), node());
        let now = unix_now();
        // 25 selling offers of 1 LTC from somebody else: more than the 20 rows a book lists
        for n in 0..25 {
            lock(&node.orders.book).insert(order(&other, 100_000_000, n, 3600), now).unwrap();
        }
        // one buying offer of 2 LTC at 5 RDD each (10 RDD offered), and an offer of your own, which is not counted
        let body = OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Buy, base_amount: 200_000_000, min_base_amount: 1, price_num: 5, price_den: 1, created_at: now, expires_at: now + 3600, nonce: 99 };
        lock(&node.orders.book).insert(SignedOrder::sign(other.p2p().unwrap().identity(), body).unwrap(), now).unwrap();
        lock(&node.orders.book).insert(order(&node, 700_000_000, 100, 3600), now).unwrap();
        let v = node.book_get("LTC-RDD".into(), None).unwrap();
        assert_eq!((v.asks.len(), v.ask_count, v.bid_count), (20, 26, 1), "the counts are not cut at the listed rows, and include yours");
        assert_eq!((v.yours_ask_count, v.yours_bid_count), (1, 0), "your one selling offer is counted as yours");
        assert_eq!(v.offered_base_units, 2_500_000_000, "25 LTC from the other person, not your 7");
        assert_eq!(v.offered_quote_units, 1_000_000_000, "10 RDD for selling 2 LTC");
        assert_eq!((v.yours_base_units, v.yours_quote_units), (700_000_000, 0), "your 7 LTC is counted on its own, so the two add up to everything on offer");
        // no wallet is unlocked here, so nothing is known about what could be offered
        assert_eq!((v.offerable_base_units, v.offerable_quote_units), (None, None));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offers_name_their_makers_and_only_those_of_saved_people_can_be_asked_for() {
        let ((a, _d1), (kay, _d2), (other, _d3)) = (node(), node(), node());
        for (n, maker) in [&kay, &other].into_iter().enumerate() {
            let o = order(maker, 100_000_000 * (n as u64 + 1), 1, 600);
            lock(&a.orders.book).insert(o, unix_now()).unwrap();
        }
        let mine = order(&a, 500_000_000, 1, 600);
        lock(&a.orders.book).insert(mine, unix_now()).unwrap();
        lock(&a.orders.watched).insert("LTC-RDD".into());
        let code = |n: &Arc<Node>| n.people_list().unwrap().code.unwrap();
        a.people_save(&code(&kay), "Kay").unwrap();
        let shown = |v: &BookView| v.asks.iter().map(|o| o.person.as_ref().map(|p| (p.code.clone(), p.name.clone()))).collect::<Vec<_>>();
        let all = a.book_get("LTC-RDD".into(), None).unwrap();
        let mut got = shown(&all);
        got.sort();
        let mut want = vec![None, Some((code(&kay), Some("Kay".to_string()))), Some((code(&other), None))];
        want.sort();
        assert_eq!(got, want);
        assert_eq!((all.ask_count, all.hidden_count, a.live_offers("LTC-RDD").len()), (3, 0, 3));

        a.people_only_saved(true).unwrap();
        let some = a.book_get("LTC-RDD".into(), None).unwrap();
        assert_eq!(shown(&some).into_iter().flatten().collect::<Vec<_>>(), vec![(code(&kay), Some("Kay".to_string()))]);
        assert_eq!((some.ask_count, some.yours_ask_count, some.hidden_count, some.offered_base_units), (2, 1, 1, 100_000_000));
        assert_eq!(some.suggested_price, all.suggested_price, "the usual price is still everyone's");
        assert_eq!(a.hidden_offers(), 1);
        assert!(a.live_offers("LTC-RDD").iter().all(|o| o.maker != other.p2p().unwrap().peer_id()));
        a.people_remove(&code(&kay)).unwrap();
        a.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
        let e = a.swap_quote("RDD".into(), "1 LTC".into()).await.unwrap_err();
        assert!(e.message.contains("people you saved"), "{}", e.message);
        a.people_only_saved(false).unwrap();
        let q = a.swap_quote("RDD".into(), "1 LTC".into()).await.unwrap();
        assert!(q.fills[0].person.as_ref().is_some_and(|p| p.name.is_none() && p.swaps_done == 0));
    }

    fn mainnet_node() -> (Arc<Node>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
        let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
        (Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Mainnet }, keystore, store), dir)
    }

    #[tokio::test]
    async fn a_phone_swap_over_the_limit_is_refused_before_anyone_is_asked() {
        let (n, _d) = mainnet_node();
        let owner = dex_net::PeerId::random();
        let take = |ltc| n.take_locking_first(owner, [1; 32], CoinId::Ltc, CoinId::Rdd, Amount(ltc), Amount(1));
        let e = take(118_000_001).await.unwrap_err();
        assert!(e.message.contains("1.18 LTC"), "{}", e.message);
        // within the limit it goes on to the next step, for which this node has no network
        let e = take(118_000_000).await.unwrap_err();
        assert!(!e.message.contains("1.18 LTC"), "{}", e.message);
    }

    fn with_min(maker: &Arc<Node>, min: u64, nonce: u64) -> SignedOrder {
        let now = unix_now();
        let body = OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: 100_000_000, min_base_amount: min, price_num: 5, price_den: 1, created_at: now, expires_at: now + 600, nonce };
        SignedOrder::sign(maker.p2p().unwrap().identity(), body).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offers_too_small_for_the_network_fees_are_refused_on_mainnet_but_not_on_regtest() {
        let ((maker, _d1), (main, _d2), (reg, _d3)) = (node(), mainnet_node(), node());
        // LTC-RDD at 5 RDD per LTC. Fees: about 0.000115 LTC and 0.00115 RDD a side, so the least is 0.00115 LTC
        // (a tenth of it is the fee) from the LTC side, and 1.15 RDD = 0.23 LTC... checked below from the same figures
        let pb = dex_chain::params(CoinId::Ltc, Network::Mainnet).unwrap();
        let pq = dex_chain::params(CoinId::Rdd, Network::Mainnet).unwrap();
        let price = Price::new(5, 1).unwrap();
        let least = least_base_for_trade(pb, pq, &price).unwrap();
        assert!(least.0 >= pb.minimum_trade().0, "never below the first coin's own least");
        assert!(price.quote_for_base(least, Rounding::Down).unwrap() >= pq.minimum_trade(), "and the other coin's least is met too");
        assert!(price.quote_for_base(Amount(least.0 - 1), Rounding::Down).unwrap() < pq.minimum_trade() || least.0 == pb.minimum_trade().0);

        let small = with_min(&maker, 100_000, 1); // 0.001 LTC
        let just_right = with_min(&maker, least.0, 2);
        let a_bit_less = with_min(&maker, least.0 - 1, 3);
        assert!(main.orders_check_coins(&small).unwrap_err().contains("too small"));
        assert!(main.orders_check_coins(&a_bit_less).is_err());
        assert_eq!(main.orders_check_coins(&just_right), Ok((CoinId::Ltc, CoinId::Rdd)));
        // regtest is for trying things with tiny amounts
        assert!(reg.orders_check_coins(&small).is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_offer_with_a_small_minimum_is_listed_but_cannot_be_taken_below_what_fees_allow() {
        let ((maker, _d1), (main, _d2)) = (node(), mainnet_node());
        // 1 LTC for sale, at least 0.001 LTC: under our fee limit for the smallest part, but a big offer
        let small = with_min(&maker, 100_000, 1);
        assert_eq!(main.ingest_order(&small.to_bytes(), None, None), Verdict::Accept, "listed: another version let its owner make it");
        assert!(main.orders_check_coins(&small).is_err(), "we still do not make offers like it ourselves");
        // taking a sliver is refused, and the message says how much is the least
        let pb = dex_chain::params(CoinId::Ltc, Network::Mainnet).unwrap();
        let pq = dex_chain::params(CoinId::Rdd, Network::Mainnet).unwrap();
        let least = least_base_for_trade(pb, pq, &Price::new(5, 1).unwrap()).unwrap();
        let err = main.swaps_take(hex::encode(small.id()), "0.001".into()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::TradeTooSmall, "{}", err.message);
        assert!(err.message.contains(&least.format(8)), "{}", err.message);
        // an offer too small to take at all is listed too, and says so when somebody tries
        let tiny_body = OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: 200_000, min_base_amount: 150_000, price_num: 5, price_den: 1, created_at: unix_now(), expires_at: unix_now() + 600, nonce: 2 };
        let tiny = SignedOrder::sign(maker.p2p().unwrap().identity(), tiny_body).unwrap();
        assert_eq!(main.ingest_order(&tiny.to_bytes(), None, None), Verdict::Accept);
        let err = main.swaps_take(hex::encode(tiny.id()), "0.002".into()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::TradeTooSmall);
        assert!(err.message.contains("too small to take"), "{}", err.message);
        // an order that is wrong in itself is still the sender's fault
        let now = unix_now();
        let body = OrderBody { maker: vec![], pair: "LTC-LTC".into(), side: Side::Sell, base_amount: 100_000_000, min_base_amount: 10_000_000, price_num: 5, price_den: 1, created_at: now, expires_at: now + 600, nonce: 9 };
        let bad = SignedOrder::sign(maker.p2p().unwrap().identity(), body).unwrap();
        assert_eq!(main.ingest_order(&bad.to_bytes(), None, None), Verdict::Reject);
    }

    /// An order that passes the coin checks (the smallest part is above both coins' dust limits).
    fn real_order(node: &Arc<Node>, nonce: u64) -> SignedOrder {
        let now = unix_now();
        let body = OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: 100_000_000, min_base_amount: 100_000, price_num: 5, price_den: 1, created_at: now, expires_at: now + 600, nonce };
        SignedOrder::sign(node.p2p().unwrap().identity(), body).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn other_peoples_orders_survive_a_restart_marked_until_a_peer_confirms_them() {
        let ((other, _dir2), (node, _dir)) = (node(), node());
        let theirs = real_order(&other, 7);
        let mine = real_order(&node, 8);
        put_own(&node, &mine, false);
        let now = unix_now();
        lock(&node.orders.book).insert(theirs.clone(), now).unwrap();
        lock(&node.orders.book).insert(mine.clone(), now).unwrap();
        let mut last = Vec::new();
        node.save_book(&mut last);
        assert!(!last.is_empty());
        // the restart: the book starts empty, then is loaded from what was saved
        *lock(&node.orders.book) = OrderBook::default();
        node.load_book();
        let v = node.book_get("LTC-RDD".into(), None).unwrap();
        let ids: Vec<&str> = v.asks.iter().map(|o| o.order_id.as_str()).collect();
        assert_eq!(ids, vec![hex::encode(theirs.id())], "only the other person's order comes back (yours load from their own record)");
        assert!(v.asks[0].unconfirmed, "it is marked until a peer sends it again");
        assert!(lock(&node.orders.book).is_restored(&theirs.id()));
        // a peer sends it: the mark goes
        assert_eq!(node.ingest_order(&theirs.to_bytes(), None, None), Verdict::Accept);
        assert!(!node.book_get("LTC-RDD".into(), None).unwrap().asks[0].unconfirmed);
        // saving again with nothing new writes nothing
        let before = last.clone();
        node.save_book(&mut last);
        assert_eq!(last, before);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_peer_is_not_punished_for_a_burst_or_a_snapshot() {
        use dex_net::book::PEER_ORDERS_PER_MINUTE;
        let ((other, _d1), (node, _d2)) = (node(), node());
        let peer = other.p2p().unwrap().identity().public().to_peer_id();
        let now = unix_now();
        // the peer has used up its minute
        for _ in 0..PEER_ORDERS_PER_MINUTE {
            assert!(lock(&node.orders.rate).allow(peer, now));
        }
        let o = real_order(&other, 1);
        // an order that arrives on gossip over the limit is ignored
        assert_eq!(node.ingest_order(&o.to_bytes(), Some(peer), None), Verdict::Ignore);
        // an order in a snapshot we asked for is not counted at all
        assert_eq!(node.ingest_order_counted(&o.to_bytes(), Some(peer), None, false), Verdict::Accept);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_saved_order_that_has_run_out_or_was_cancelled_does_not_come_back() {
        let ((other, _dir2), (node, _dir)) = (node(), node());
        let live = real_order(&other, 1);
        let gone = real_order(&other, 2);
        let now = unix_now();
        {
            let mut b = lock(&node.orders.book);
            b.insert(live.clone(), now).unwrap();
            b.insert(gone.clone(), now).unwrap();
            let c = dex_net::order::Cancel::sign(other.p2p().unwrap().identity(), gone.id()).unwrap();
            b.cancel(&c, now).unwrap();
        }
        let mut last = Vec::new();
        node.save_book(&mut last);
        *lock(&node.orders.book) = OrderBook::default();
        node.load_book();
        let v = node.book_get("LTC-RDD".into(), None).unwrap();
        assert_eq!(v.asks.len(), 1);
        assert_eq!(v.asks[0].order_id, hex::encode(live.id()));
        // the cancellation is remembered too: a late copy of the cancelled order is refused
        assert!(lock(&node.orders.book).insert(gone, now).is_err());
        // garbage in the saved record is ignored
        node.store.set_meta(BOOK_KEY, b"not cbor").unwrap();
        *lock(&node.orders.book) = OrderBook::default();
        node.load_book();
        assert!(node.book_get("LTC-RDD".into(), None).unwrap().asks.is_empty());
    }

    fn put_own(node: &Arc<Node>, o: &SignedOrder, renew: bool) {
        lock(&node.orders.own).insert(o.id(), Own { order: o.clone(), remaining: 10, original: 10, renew });
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn orders_until_cancelled_are_kept_when_they_run_out_and_other_orders_are_dropped() {
        let (node, _dir) = node();
        let (keep, drop) = (order(&node, 100, 1, 3600), order(&node, 100, 2, 3600));
        put_own(&node, &keep, true);
        put_own(&node, &drop, false);
        node.orders_maintain().await; // nothing has run out yet
        assert_eq!(lock(&node.orders.own).len(), 2);
        // wind both orders back to after their end time
        for (id, o) in lock(&node.orders.own).iter_mut() {
            o.order.body.expires_at = unix_now() - 5;
            let _ = id;
        }
        node.orders_maintain().await;
        let own = lock(&node.orders.own);
        assert_eq!(own.len(), 1, "the order with an end time is dropped");
        let kept = own.values().next().unwrap();
        assert!(kept.renew, "the one that stays until cancelled is kept (hidden, waiting for the wallet)");
        let info = info_of(&kept.order, true, Some(kept.remaining)).unwrap();
        assert!(!info.live, "it is not visible to others while it has run out");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_take_while_the_wallet_is_locked_is_told_to_the_owner_but_never_floods() {
        let (node, _dir) = node();
        let said = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = said.clone();
        node.start_reminders(Box::new(move |title, _| s.lock().unwrap().push(title.to_string())));
        let o = order(&node, 100, 1, 600);
        put_own(&node, &o, true);
        let p = |order_id| Proposal {
            swap_id: [1; 32],
            order_id,
            coin_a: CoinId::Ltc,
            coin_b: CoinId::Rdd,
            amount_a: 5,
            amount_b: 25,
            taker_recipient_pk_a: dex_swap::types::Key33([2; 33]),
            taker_refund_pk_b: dex_swap::types::Key33([2; 33]),
        };
        node.try_auto_accept(&p([9; 32])).await;
        assert_eq!(node.missed_takes(), 0, "it is for no offer of ours");
        for _ in 0..3 {
            node.try_auto_accept(&p(o.id())).await;
        }
        assert_eq!((node.missed_takes(), said.lock().unwrap().len()), (3, 1));
        assert_eq!(remaining(&node), vec![10], "the whole amount is still on offer");
        let st = node.wallet_status().await.unwrap();
        assert_eq!((st.offers_hidden, st.missed_takes), (1, 3));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn when_coins_run_short_only_the_offers_they_cannot_cover_wait() {
        let (node, _dir) = node();
        // sell orders on LTC, as (amount, until cancelled, signed at)
        let put = |n: u64, amount: u64, renew: bool, at: u64| {
            let mut o = order(&node, amount, n, 600);
            o.body.created_at = at;
            let id = o.id();
            lock(&node.orders.own).insert(id, Own { order: o, remaining: amount, original: amount, renew });
            id
        };
        let (big, old, new) = (put(1, 50_000, true, 9), put(2, 7_000, true, 5), put(3, 7_000, true, 6));
        let up = |have| node.covered(CoinId::Ltc, have);
        assert_eq!(up(64_000), HashSet::from([big, old, new]));
        assert_eq!(up(63_999), HashSet::from([old, new]), "one coin short: only the big one waits");
        assert_eq!(up(13_999), HashSet::from([new]), "of two equal ones the newest stays");
        assert!(up(6_999).is_empty());
        assert!(node.covered(CoinId::Rdd, u64::MAX).is_empty(), "they give no RDD");
        // one with an end time is out there until then, so its coins are set aside first
        let timed = put(4, 60_000, false, 1);
        assert_eq!(up(67_000), HashSet::from([timed, new]));
        assert!(up(59_999).is_empty());
        lock(&node.orders.own).remove(&timed);

        // the same sums tell someone about to send coins which offers that pauses: the wallet holds 70,000 of the 64,000 promised
        let said = |to_lock, spent, change| node.warnings_of(CoinId::Ltc, 70_000, to_lock, spent, change);
        assert!(said(0, 6_000, 0).is_empty(), "what is available can be sent without a word");
        assert_eq!(said(0, 6_001, 0), ["1 of your offers needs these coins. It will be paused until your wallet holds enough LTC again."]);
        assert_eq!(said(0, 70_000, 0), ["3 of your offers need these coins. They will be paused until your wallet holds enough LTC again."]);
        assert_eq!(said(0, 70_000, 65_000), ["3 of your offers may pause for a short time, until this payment is in a block and your change is back."]);
        assert_eq!(said(0, 70_000, 20_000).len(), 2, "one for good, two for a while");
        assert!(said(0, 70_000, 20_000)[1].starts_with("2 more may pause"));
        let swap = said(5_000, 66_000, 0);
        assert!(swap[0].starts_with("You agreed to a swap that is about to lock 0.00005 LTC"), "{swap:?}");
        assert!(node.warnings_of(CoinId::Rdd, 70_000, 0, 70_000, 0).is_empty(), "offers on another coin do not matter");
        // an offer that waits already is not lost by this payment
        assert!(node.warnings_of(CoinId::Ltc, 14_000, 0, 0, 0).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_locked_wallet_does_not_renew() {
        let (node, _dir) = node();
        let o = order(&node, 100, 1, 200); // less than RENEW_WITHIN left
        put_own(&node, &o, true);
        node.renew_due(unix_now()).await;
        let own = lock(&node.orders.own);
        assert!(own.contains_key(&o.id()), "no wallet is unlocked, so the order is left alone");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn signing_again_gives_a_new_end_time_and_keeps_the_until_cancelled_flag() {
        let (node, _dir) = node();
        let o = order(&node, 100, 1, 600);
        node.reissue(o.body.clone(), 7, 100, true, Some(DEFAULT_LIFETIME)).await;
        let own = lock(&node.orders.own);
        let n = own.values().next().unwrap();
        assert!(n.renew && n.remaining == 7);
        assert!(n.order.body.expires_at >= unix_now() + DEFAULT_LIFETIME - 5, "a fresh ten minutes ahead");
        assert_ne!(n.order.id(), o.id());
        assert_eq!(n.order.body.price_num, o.body.price_num);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn saved_orders_load_in_the_old_two_column_format_and_the_new_one() {
        let (node, _dir) = node();
        let o = order(&node, 100, 1, 3600);
        // old format: (order bytes, remaining)
        let mut old = Vec::new();
        ciborium::into_writer(&vec![(o.to_bytes(), 40u64)], &mut old).unwrap();
        node.store.set_meta(OWN_ORDERS_KEY, &old).unwrap();
        node.start_orders().await;
        {
            let own = lock(&node.orders.own);
            let l = own.values().next().expect("the old file still loads");
            assert!(!l.renew && l.remaining == 40);
        }
        // new format keeps the flag
        lock(&node.orders.own).values_mut().for_each(|o| o.renew = true);
        node.save_own().unwrap();
        let (n2, _d2) = (node.store.get_meta(OWN_ORDERS_KEY).unwrap().unwrap(), ());
        let rows: Vec<(Vec<u8>, u64, bool)> = ciborium::from_reader(&n2[..]).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_take_of_the_old_id_finds_the_renewed_order_for_a_short_while() {
        let (node, _dir) = node();
        let o = order(&node, 100, 1, 200);
        let new_id = node.reissue(o.body.clone(), 100, 100, true, Some(DEFAULT_LIFETIME)).await.unwrap();
        // nothing recorded yet: the old id means itself
        assert_eq!(node.current_order_id(o.id()), o.id());
        lock(&node.orders.replaced).insert(o.id(), (new_id, std::time::Instant::now()));
        assert_eq!(node.current_order_id(o.id()), new_id);
        // too late: the grace is over
        lock(&node.orders.replaced).insert(o.id(), (new_id, std::time::Instant::now() - REPLACED_GRACE - Duration::from_secs(1)));
        assert_eq!(node.current_order_id(o.id()), o.id());
        // and an order that is gone is not pointed at
        lock(&node.orders.replaced).insert(o.id(), (new_id, std::time::Instant::now()));
        lock(&node.orders.own).remove(&new_id);
        assert_eq!(node.current_order_id(o.id()), o.id());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_offers_are_made_while_the_clock_is_badly_wrong() {
        use std::collections::HashMap;
        let (node, _dir) = node();
        node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], 9).into()])]));
        node.wallet_restore("a-test-password".into(), "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".into()).await.unwrap();
        let create = || node.orders_create("LTC-RDD".into(), "sell".into(), "1".into(), "5".into(), None, None);
        for off in [600, -600, 240, -240] {
            node.inject_clock_offset(Some(off));
            let e = create().await.unwrap_err();
            assert_eq!(e.code, ErrorCode::ClockWrong, "{off}: {}", e.message);
            assert!(e.message.contains("clock"), "{}", e.message);
        }
        // a clock that is only a little out, or an unknown one, does not stop it at this check (it fails later for want of coins)
        for off in [Some(239), Some(-239), Some(30), None] {
            node.inject_clock_offset(off);
            assert_ne!(create().await.unwrap_err().code, ErrorCode::ClockWrong, "{off:?}");
        }
        // the owner is told in node.info once it is a minute or more out
        node.inject_clock_offset(Some(-7200));
        let info = node.info();
        assert_eq!(info.clock_offset_secs, Some(-7200));
        assert!(info.clock_warning.unwrap().contains("about 2 hours ahead"));
        node.inject_clock_offset(Some(10));
        assert!(node.info().clock_warning.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_ended_swap_gives_its_amount_back_to_the_order() {
        let (node, _dir) = node();
        let original = order(&node, 10, 1, 3600);
        // the order was taken 4 of 10 by swap 1: what is left (6) was announced under a new id
        let left = order(&node, 6, 2, 3600);
        lock(&node.orders.own).insert(left.id(), Own { order: left, remaining: 6, original: 10, renew: false });
        record_fill(&node, [1; 32], 4, &original);
        node.release_fill(&[1; 32], true).await;
        assert_eq!(remaining(&node), vec![10], "the 4 units are back in the live order");
        assert_eq!(node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).collect::<Vec<_>>(), vec![(10, 10)]);
        // asking again changes nothing: the record is used up
        node.release_fill(&[1; 32], true).await;
        assert_eq!(remaining(&node), vec![10]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_take_of_an_order_signed_again_twice_in_a_row_finds_the_newest() {
        let (node, _dir) = node();
        let o = order(&node, 100, 1, 3600);
        lock(&node.orders.book).insert(o.clone(), unix_now()).unwrap();
        lock(&node.orders.own).insert(o.id(), Own { order: o.clone(), remaining: 100, original: 100, renew: false });
        // two swaps in a row take 10 each: the order is signed again after each, and the taker's book still names the first id
        for _ in 0..2 {
            let id = *lock(&node.orders.own).keys().next().unwrap();
            lock(&node.orders.own).get_mut(&id).unwrap().remaining -= 10;
            node.after_fill(id).await;
        }
        let newest = *lock(&node.orders.own).keys().next().unwrap();
        assert_ne!(newest, o.id());
        assert_eq!(node.current_order_id(o.id()), newest, "two signings later, the first id still leads to the order");
        assert_eq!(node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).collect::<Vec<_>>(), vec![(80, 100)]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_part_filled_order_still_shows_what_it_was_made_for() {
        let (node, _dir) = node();
        let o = order(&node, 10, 1, 3600);
        lock(&node.orders.book).insert(o.clone(), unix_now()).unwrap();
        lock(&node.orders.own).insert(o.id(), Own { order: o.clone(), remaining: 10, original: 10, renew: true });
        // a swap takes 4: what is left (6) is signed again under a new id, and the original amount goes with it
        lock(&node.orders.own).get_mut(&o.id()).unwrap().remaining -= 4;
        node.after_fill(o.id()).await;
        let shown: Vec<(u64, u64)> = node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).collect();
        assert_eq!(shown, vec![(6, 10)]);
        // and signed again for the ten-minute renewal
        let id = *lock(&node.orders.own).keys().next().unwrap();
        let cur = lock(&node.orders.own).get(&id).cloned().unwrap();
        node.reissue(cur.order.body.clone(), cur.remaining, cur.original, true, Some(DEFAULT_LIFETIME)).await;
        assert_eq!(node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).last(), Some((6, 10)));
        // it survives a save and a reload
        node.save_own().unwrap();
        lock(&node.orders.own).clear();
        node.start_orders().await;
        let mut shown: Vec<(u64, u64)> = node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).collect();
        shown.dedup();
        assert_eq!(shown, vec![(6, 10)]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offers_saved_by_an_older_dexd_load_with_nothing_taken() {
        let (node, _dir) = node();
        let o = order(&node, 10, 1, 3600);
        // the third-column format, from before dexd kept what an offer was made for
        let mut bytes = Vec::new();
        ciborium::into_writer(&vec![(o.to_bytes(), 7u64, true)], &mut bytes).unwrap();
        node.store.set_meta(OWN_ORDERS_KEY, &bytes).unwrap();
        node.start_orders().await;
        let shown: Vec<(u64, u64)> = node.orders_list().iter().map(|o| (o.base_amount_units, o.original_base_amount_units)).collect();
        assert_eq!(shown, vec![(7, 7)]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_swap_that_traded_or_an_expired_order_gives_nothing_back() {
        let (node, _dir) = node();
        let original = order(&node, 10, 1, 3600);
        record_fill(&node, [1; 32], 4, &original);
        node.release_fill(&[1; 32], false).await;
        assert!(remaining(&node).is_empty(), "a completed swap restores nothing");
        // an order that has run out is not revived
        let mut old = order(&node, 10, 3, 3600);
        old.body.expires_at = unix_now() - 1;
        record_fill(&node, [2; 32], 4, &old);
        node.release_fill(&[2; 32], true).await;
        assert!(remaining(&node).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn when_the_order_is_gone_a_new_one_is_made_for_the_amount() {
        let (node, _dir) = node();
        let original = order(&node, 10, 1, 3600);
        // the whole order was taken (nothing left), then the swap fell through
        record_fill(&node, [3; 32], 10, &original);
        node.release_fill(&[3; 32], true).await;
        assert_eq!(remaining(&node), vec![10]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn subscribers_hear_about_book_and_own_order_changes_once() {
        let (node, _dir) = node();
        let mut rx = node.book_pushes();
        let (mut last, mut last_own) = (HashMap::new(), String::new());
        // nothing yet: the empty start is remembered, not announced as news (own orders do get their first, empty, list)
        node.push_book_changes(&mut last, &mut last_own);
        let first = rx.try_recv().unwrap();
        assert_eq!((first.kind.as_str(), first.own.map(|o| o.len())), ("own", Some(0)));
        assert!(rx.try_recv().is_err());
        // an order appears in the book and among ours
        let o = order(&node, 10, 1, 3600);
        lock(&node.orders.book).insert(o.clone(), unix_now()).unwrap();
        lock(&node.orders.own).insert(o.id(), Own { order: o.clone(), remaining: 10, original: 10, renew: false });
        node.push_book_changes(&mut last, &mut last_own);
        let (a, b) = (rx.try_recv().unwrap(), rx.try_recv().unwrap());
        let (book, own) = if a.kind == "book" { (a, b) } else { (b, a) };
        assert_eq!(book.pair.as_deref(), Some("LTC-RDD"));
        assert_eq!(book.book.unwrap().asks.len(), 1);
        assert_eq!(own.own.unwrap().len(), 1);
        // asking again with nothing changed says nothing
        node.push_book_changes(&mut last, &mut last_own);
        assert!(rx.try_recv().is_err());
        // the order goes away: the pair is announced empty, so a screen can clear it
        lock(&node.orders.book).remove(&o.id());
        lock(&node.orders.own).remove(&o.id());
        node.push_book_changes(&mut last, &mut last_own);
        let (a, b) = (rx.try_recv().unwrap(), rx.try_recv().unwrap());
        let book = if a.kind == "book" { a } else { b };
        assert!(book.book.unwrap().asks.is_empty());
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::suggest_price;

    #[test]
    fn halfway_between_the_best_two_prices_or_the_one_that_exists() {
        assert_eq!(suggest_price(Some(300_000_000), Some(100_000_000)).unwrap().0, 200_000_000);
        assert_eq!(suggest_price(Some(1), Some(2)).unwrap().0, 1, "cut, not rounded up");
        assert_eq!(suggest_price(Some(250_000_000), None).unwrap().0, 250_000_000);
        assert_eq!(suggest_price(None, Some(70_000_000)).unwrap().0, 70_000_000);
    }

    #[test]
    fn no_offers_or_a_zero_price_gives_no_suggestion() {
        assert!(suggest_price(None, None).is_none());
        assert!(suggest_price(Some(0), None).is_none());
        assert!(suggest_price(Some(0), Some(1)).is_none());
    }
}
