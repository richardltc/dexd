//! Lightweight bridge mirroring live offers from a co-located `dexd` daemon over local JSON-RPC.
//!
//! Keeps `dex-gateway` non-custodial (it only reads public `book.watch` / `book.pairs` / `book.get`
//! order books) and immediately exposes every offer `dexd` sees in integer-safe `give → get` format.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PAIRS: [&str; 6] = ["BTC-DIVI", "BTC-LTC", "BTC-RDD", "DIVI-LTC", "DIVI-RDD", "LTC-RDD"];

async fn call_dexd(addr: SocketAddr, token: &str, method: &str, params: Value) -> Result<Value, String> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::time::timeout(RPC_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| "dexd connect timeout".to_string())?
        .map_err(|e| format!("dexd connect: {e}"))?;
    tokio::time::timeout(RPC_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "dexd write timeout".to_string())?
        .map_err(|e| format!("dexd write: {e}"))?;
    let mut resp = String::new();
    tokio::time::timeout(RPC_TIMEOUT, stream.read_to_string(&mut resp))
        .await
        .map_err(|_| "dexd read timeout".to_string())?
        .map_err(|e| format!("dexd read: {e}"))?;
    let (_, json_body) = resp.split_once("\r\n\r\n").ok_or_else(|| "malformed dexd HTTP response".to_string())?;
    let val: Value = serde_json::from_str(json_body).map_err(|e| format!("dexd invalid JSON: {e}"))?;
    if let Some(err) = val.get("error") {
        return Err(err.to_string());
    }
    val.get("result").cloned().ok_or_else(|| "missing dexd result".to_string())
}

/// Parses a plain decimal string (up to 8 fractional digits) into integer units scaled by 10^8.
fn parse_decimal_e8(s: &str) -> Option<u128> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (whole, frac) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    let whole_u: u128 = whole.parse().ok()?;
    let mut frac_buf = frac.to_string();
    if frac_buf.len() > 8 {
        frac_buf.truncate(8);
    }
    while frac_buf.len() < 8 {
        frac_buf.push('0');
    }
    let frac_u: u128 = frac_buf.parse().ok()?;
    whole_u.checked_mul(100_000_000)?.checked_add(frac_u)
}

/// Converts a `dexd` `book.get` response (`asks` and `bids`) into integer-safe `give → get` rows.
pub fn parse_book_response(pair: &str, book: &Value) -> Vec<Value> {
    let (base, quote) = pair.split_once('-').unwrap_or((pair, ""));
    let mut out = Vec::new();

    for (key, is_ask) in [("asks", true), ("bids", false)] {
        let Some(rows) = book.get(key).and_then(Value::as_array) else { continue };
        for row in rows {
            let order_id = row.get("order_id").and_then(Value::as_str).unwrap_or("");
            let base_units = row
                .get("base_amount_units")
                .or_else(|| row.get("remaining_base_units"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let quote_units = row
                .get("quote_amount_units")
                .or_else(|| row.get("total_quote_units"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    let price_str = row.get("price").and_then(Value::as_str)?;
                    let price_e8 = parse_decimal_e8(price_str)?;
                    let product = (base_units as u128).checked_mul(price_e8)?;
                    u64::try_from(product / 100_000_000u128).ok()
                })
                .unwrap_or(0);
            let expires_at = row.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
            let (give_coin, give_units, get_coin, get_units) = if is_ask {
                (base, base_units, quote, quote_units)
            } else {
                (quote, quote_units, base, base_units)
            };
            out.push(json!({
                "order_id": order_id,
                "pair": pair,
                "give_coin": give_coin,
                "give_units": give_units.to_string(),
                "get_coin": get_coin,
                "get_units": get_units.to_string(),
                "expires_at": expires_at,
            }));
        }
    }
    out
}

/// Ensures `dexd` is subscribed to the standard mainnet order-book gossip topics.
pub async fn ensure_watching(addr: SocketAddr, cookie_path: &Path) -> Result<(), String> {
    let token = std::fs::read_to_string(cookie_path)
        .map_err(|e| format!("read cookie {}: {e}", cookie_path.display()))?;
    let token = token.trim();
    for pair in DEFAULT_PAIRS {
        let _ = call_dexd(addr, token, "book.watch", json!({ "pair": pair })).await;
    }
    Ok(())
}

/// Reads the bearer token from `cookie_path` and fetches all live offers grouped by pair.
pub async fn fetch_live_books(addr: SocketAddr, cookie_path: &Path) -> Result<BTreeMap<String, Vec<Value>>, String> {
    let token = std::fs::read_to_string(cookie_path)
        .map_err(|e| format!("read cookie {}: {e}", cookie_path.display()))?;
    let token = token.trim();
    let pairs_val = call_dexd(addr, token, "book.pairs", json!({})).await?;
    let mut pairs: Vec<String> = Vec::new();
    if let Some(arr) = pairs_val.as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                pairs.push(s.to_string());
            } else if let Some(s) = item.get("pair").and_then(Value::as_str) {
                pairs.push(s.to_string());
            }
        }
    }

    let mut books = BTreeMap::new();
    for pair in pairs {
        if let Ok(book) = call_dexd(addr, token, "book.get", json!({ "pair": pair, "depth": 50 })).await {
            let rows = parse_book_response(&pair, &book);
            if !rows.is_empty() {
                books.insert(pair, rows);
            }
        }
    }
    Ok(books)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_dexd_price_string_into_exact_integer_quote_units() {
        // Real mainnet LTC-RDD bid observed on rocky1 2026-12-20.
        let sample = json!({
            "pair": "LTC-RDD",
            "asks": [],
            "bids": [{
                "order_id": "b1f2",
                "base_amount_units": 1981633u64,
                "price": "2523172.00000000",
                "expires_at": 1797754853u64
            }]
        });
        let rows = parse_book_response("LTC-RDD", &sample);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["give_coin"], "RDD");
        // 0.01981633 * 2523172 = 50000.00899876 RDD -> 5000000899876 units
        assert_eq!(rows[0]["give_units"], "5000000899876");
        assert_eq!(rows[0]["get_coin"], "LTC");
        assert_eq!(rows[0]["get_units"], "1981633");
    }

    #[test]
    fn parses_dexd_book_get_asks_and_bids_as_give_get() {
        let sample = json!({
            "pair": "LTC-RDD",
            "asks": [{
                "order_id": "aa",
                "base_amount_units": 150000000u64,
                "quote_amount_units": 30000000000u64,
                "expires_at": 1700000600u64
            }],
            "bids": [{
                "order_id": "bb",
                "base_amount_units": 50000000u64,
                "quote_amount_units": 9000000000u64,
                "expires_at": 1700000700u64
            }]
        });
        let rows = parse_book_response("LTC-RDD", &sample);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["give_coin"], "LTC");
        assert_eq!(rows[0]["give_units"], "150000000");
        assert_eq!(rows[0]["get_coin"], "RDD");
        assert_eq!(rows[0]["get_units"], "30000000000");

        assert_eq!(rows[1]["give_coin"], "RDD");
        assert_eq!(rows[1]["give_units"], "9000000000");
        assert_eq!(rows[1]["get_coin"], "LTC");
        assert_eq!(rows[1]["get_units"], "50000000");
    }
}
