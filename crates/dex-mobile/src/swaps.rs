//! Swaps run by the phone itself: dexd's own engine (`dex-node`, `dex-swap`), asked with the same method names, and
//! answering with the same objects, as dexd's JSON-RPC (docs/rpc.md). The phone always locks first
//! (docs/spec/09-phone-swaps.md), so it can be switched off or killed at any moment. Test networks only for now.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dex_node::Node;
use dex_types::{CoinId, DexError, ErrorCode, Network};
use dex_wallet::Wallet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

#[derive(Deserialize)]
struct Request {
    method: String,
    #[serde(default)]
    params: Params,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Params {
    #[serde(deserialize_with = "wiped")]
    words: Zeroizing<String>,
    order_id: String,
    amount: String,
    swap_id: String,
    coin: String,
    give: String,
    get: String,
    quote_id: String,
    backup_confirmed: bool,
}

/// The app has locked its wallet while a swap still needed the keys: locked here as soon as it no longer does.
static LOCK_WANTED: AtomicBool = AtomicBool::new(false);

/// Locks the engine's wallet, now or when no swap needs it any more. Says whether it is locked now.
async fn lock_wallet(node: &Arc<Node>) -> Result<bool, DexError> {
    match node.wallet_lock().await {
        Ok(_) => return Ok(true),
        Err(e) if e.code == ErrorCode::SwapsActive => {}
        Err(e) => return Err(e),
    }
    if !LOCK_WANTED.swap(true, Ordering::SeqCst) {
        let node = Arc::downgrade(node);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Some(n) = node.upgrade() else { break };
                if !LOCK_WANTED.load(Ordering::SeqCst) || n.wallet_lock().await.is_ok() {
                    break;
                }
            }
            LOCK_WANTED.store(false, Ordering::SeqCst);
        });
    }
    Ok(false)
}

/// The words are wiped from memory once used.
fn wiped<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

pub(crate) fn failed(e: &DexError) -> String {
    json!({ "error": { "code": e.code as i32, "message": e.message, "hint": e.hint() } }).to_string()
}

fn value(v: impl Serialize) -> Result<Value, DexError> {
    serde_json::to_value(v).map_err(|e| DexError::internal(e.to_string()))
}

async fn answer(node: Arc<Node>, method: String, p: Params) -> Result<Value, DexError> {
    match method.as_str() {
        // the wallet's words, which the app holds while it is unlocked; an unfinished swap can go on without them
        "wallet.use" => {
            LOCK_WANTED.store(false, Ordering::SeqCst);
            node.wallet_use(Wallet::from_words(&p.words)?, p.backup_confirmed).await?;
            value(node.wallet_status().await?)
        }
        "wallet.balance" => {
            let coin = if p.coin.is_empty() { None } else { Some(p.coin.parse::<CoinId>().map_err(|e| DexError::new(ErrorCode::CoinNotSupported, e.to_string()))?) };
            value(node.wallet_balance(coin)?)
        }
        "wallet.lock" => Ok(json!({ "locked": lock_wallet(&node).await? })),
        // everything the screens show, in one call
        "app.state" => {
            let unlocked = node.wallet_status().await?.unlocked;
            let balances = if unlocked { node.wallet_balance(None)? } else { Vec::new() };
            Ok(json!({ "unlocked": unlocked, "balances": balances, "coins": node.coins_list(), "swaps": node.swaps_list()? }))
        }
        "coins.list" => value(node.coins_list()),
        // never the other way round: a phone that locked second could lose its coins by being off
        "swap.quote" => value(node.swap_quote(p.give, p.get).await?),
        "swap.start" => value(node.swap_start_as(p.quote_id, true).await?),
        "swaps.take" => value(node.swaps_take_as(p.order_id, p.amount, true).await?),
        "swaps.list" => value(node.swaps_list()?),
        "swaps.get" => value(node.swaps_get(p.swap_id)?),
        "swaps.abort" => value(node.swaps_abort(p.swap_id).await?),
        "swaps.refund_now" => value(node.swaps_refund_now(p.swap_id).await?),
        _ => Err(DexError::new(ErrorCode::InvalidParams, format!("there is no method {method}"))),
    }
}

fn run(dir: &Path, network: Network, request: &str) -> Result<Value, DexError> {
    // nothing of the request is repeated in the error: it may hold the words
    let Request { method, params } = serde_json::from_str(request).map_err(|_| DexError::new(ErrorCode::InvalidParams, "the request is not valid"))?;
    if !crate::peers::swaps_allowed(network) {
        return Err(DexError::new(ErrorCode::SwapNotPossible, "swaps from the phone are not switched on yet: they have only been tested with test coins"));
    }
    let (node, on) = crate::peers::node(dir, network).map_err(DexError::internal)?;
    let (tell, told) = std::sync::mpsc::channel();
    on.spawn(async move {
        let _ = tell.send(answer(node, method, params).await);
    });
    // nothing comes if the node is stopped meanwhile
    told.recv().unwrap_or_else(|_| Err(DexError::internal("the app went to the background")))
}

/// Answers a request `{"method": ..., "params": {...}}` with `{"result": ...}` or `{"error": {code, message, hint}}`.
pub(crate) fn call(dir: &Path, network: Network, request: &str) -> String {
    match run(dir, network, request) {
        Ok(v) => json!({ "result": v }).to_string(),
        Err(e) => failed(&e),
    }
}

/// Moves the engine's clocks, for a test that has to pass a refund time.
#[doc(hidden)]
pub fn advance_clocks(dir: &Path, network: Network, secs: u32) -> Result<(), String> {
    crate::peers::node(dir, network)?.0.advance_clocks(secs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainnet_is_refused_and_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for method in ["swaps.take", "wallet.use", "swaps.list"] {
            let v: Value = serde_json::from_str(&call(dir.path(), Network::Mainnet, &json!({ "method": method }).to_string())).unwrap();
            assert_eq!(v["error"]["code"], ErrorCode::SwapNotPossible as i32, "{v}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "no file was made");
    }

    #[test]
    fn a_bad_request_does_not_repeat_the_words() {
        let dir = tempfile::tempdir().unwrap();
        let out = call(dir.path(), Network::Regtest, r#"{"method":"wallet.use","params":{"words":["abandon ability"]}}"#);
        assert!(out.contains("error") && !out.contains("abandon"), "{out}");
    }
}
