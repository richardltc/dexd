//! Live order-book view backed by `dex_net::book::OrderBook`.
//!
//! Formats signed `dexd` orders into integer-safe `give → get` summaries so the Flutter mobile
//! app never has to translate Buy/Sell jargon or use floating-point math.

use dex_net::book::OrderBook;
use dex_net::order::{Side, SignedOrder};
use serde_json::{Value, json};

/// Formats a `SignedOrder` into an integer-safe JSON object with explicit `give` and `get` sides.
pub fn order_to_json(order: &SignedOrder) -> Value {
    let body = &order.body;
    let (base, quote) = body.pair.split_once('-').unwrap_or((&body.pair, ""));
    let quote_amount = if body.price_den == 0 {
        0u64
    } else {
        u64::try_from((body.base_amount as u128) * (body.price_num as u128) / (body.price_den as u128)).unwrap_or(u64::MAX)
    };
    // What the *maker* offers, expressed directly as `give → get` for a taker scanning offers.
    let (give_coin, give_units, get_coin, get_units) = match body.side {
        Side::Sell => (base, body.base_amount, quote, quote_amount),
        Side::Buy => (quote, quote_amount, base, body.base_amount),
    };
    json!({
        "order_id": hex::encode(order.id()),
        "pair": body.pair,
        "give_coin": give_coin,
        "give_units": give_units.to_string(),
        "get_coin": get_coin,
        "get_units": get_units.to_string(),
        "min_base_units": body.min_base_amount.to_string(),
        "price_num": body.price_num.to_string(),
        "price_den": body.price_den.to_string(),
        "expires_at": body.expires_at,
    })
}

/// Returns all pairs that currently have live offers in `book`.
pub fn pairs_json(book: &OrderBook) -> Value {
    let pairs: Vec<Value> = book
        .pairs()
        .into_iter()
        .map(|(pair, count)| json!({ "pair": pair, "count": count }))
        .collect();
    json!({ "pairs": pairs })
}

/// Returns live offers for `pair`, capped at `limit` (max 100).
pub fn book_json(book: &OrderBook, pair: &str, limit: usize) -> Value {
    let capped = limit.min(100);
    let orders: Vec<Value> = book.by_pair(pair, capped).iter().map(order_to_json).collect();
    json!({ "pair": pair, "orders": orders })
}
