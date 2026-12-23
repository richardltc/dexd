//! Minimal C-ABI exports so Flutter (`dart:ffi`) can call `dex-mobile` directly on Android
//! without needing any external codegen step yet.

use std::ffi::{CStr, CString, c_char};
use std::ptr;

use crate::api::{
    BuildPaymentRequest, address_script_hex, build_signed_payment, check_tips_json, core_version,
    derive_change_address, derive_receive_address, encode_qr_rows, generate_wallet_words, supported_coins,
    validate_address, wallet_exists, wallet_save_new, wallet_scripts, wallet_unlock_words,
};

fn into_c_string(s: String) -> *mut c_char {
    CString::new(s).map(CString::into_raw).unwrap_or(ptr::null_mut())
}

/// SAFETY: caller must pass either null or a valid NUL-terminated UTF-8 C string.
unsafe fn from_c_str(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok().map(str::to_owned)
}

#[unsafe(no_mangle)]
pub extern "C" fn dex_core_version() -> *mut c_char {
    into_c_string(core_version())
}

#[unsafe(no_mangle)]
pub extern "C" fn dex_supported_coins_json() -> *mut c_char {
    let json = serde_json::to_string(&supported_coins()).unwrap_or_else(|_| "[]".into());
    into_c_string(json)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_validate_address(
    coin: *const c_char,
    network: *const c_char,
    address: *const c_char,
) -> i32 {
    let (Some(c), Some(n), Some(a)) = (unsafe { from_c_str(coin) }, unsafe { from_c_str(network) }, unsafe { from_c_str(address) }) else {
        return 0;
    };
    if validate_address(c, n, a) { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_check_tips_json(
    tips_json: *const c_char,
    single_home_gateway: i32,
    max_skew: u32,
) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(tips_json) }) else {
        return into_c_string(r#"{"swaps_paused":true,"agreed_height":null,"warning":"Null tip input."}"#.into());
    };
    let res = check_tips_json(raw, single_home_gateway != 0, max_skew);
    let json = serde_json::to_string(&res).unwrap_or_else(|_| r#"{"swaps_paused":true}"#.into());
    into_c_string(json)
}

/// Generates a fresh BIP39 mnemonic (`12` or `24` words). Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn dex_generate_words(word_count: u32) -> *mut c_char {
    match generate_wallet_words(word_count as usize) {
        Ok(words) => into_c_string(words),
        Err(_) => ptr::null_mut(),
    }
}

/// Derives a BIP44 receive address from BIP39 `words`. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_receive_address(
    words: *const c_char,
    coin: *const c_char,
    network: *const c_char,
    index: u32,
) -> *mut c_char {
    let (Some(w), Some(c), Some(n)) = (unsafe { from_c_str(words) }, unsafe { from_c_str(coin) }, unsafe { from_c_str(network) }) else {
        return ptr::null_mut();
    };
    match derive_receive_address(&w, &c, &n, index) {
        Ok(addr) => into_c_string(addr),
        Err(_) => ptr::null_mut(),
    }
}

/// Like `dex_receive_address`, for the change address at `index`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_change_address(
    words: *const c_char,
    coin: *const c_char,
    network: *const c_char,
    index: u32,
) -> *mut c_char {
    let (Some(w), Some(c), Some(n)) = (unsafe { from_c_str(words) }, unsafe { from_c_str(coin) }, unsafe { from_c_str(network) }) else {
        return ptr::null_mut();
    };
    match derive_change_address(&w, &c, &n, index) {
        Ok(addr) => into_c_string(addr),
        Err(_) => ptr::null_mut(),
    }
}

/// Returns `1` if an encrypted wallet file exists at `path`, `0` otherwise.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_wallet_exists(path: *const c_char) -> i32 {
    let Some(p) = (unsafe { from_c_str(path) }) else { return 0 };
    if wallet_exists(&p) { 1 } else { 0 }
}

/// Saves a new encrypted keystore at `path`. Returns `1` on success, `0` on failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_wallet_save_new(
    path: *const c_char,
    words: *const c_char,
    password: *const c_char,
) -> i32 {
    let (Some(p), Some(w), Some(pw)) = (
        unsafe { from_c_str(path) },
        unsafe { from_c_str(words) },
        unsafe { from_c_str(password) },
    ) else {
        return 0;
    };
    if wallet_save_new(&p, &w, &pw).is_ok() { 1 } else { 0 }
}

/// Unlocks the encrypted keystore at `path` and returns its BIP39 words (or null on failure).
/// Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_wallet_unlock_words(
    path: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    let (Some(p), Some(pw)) = (unsafe { from_c_str(path) }, unsafe { from_c_str(password) }) else {
        return ptr::null_mut();
    };
    match wallet_unlock_words(&p, &pw) {
        Ok(words) => into_c_string(words),
        Err(_) => ptr::null_mut(),
    }
}

/// Returns the lowercase hex `script_pubkey` for `address` (or null on failure).
/// Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_address_script_hex(
    coin: *const c_char,
    network: *const c_char,
    address: *const c_char,
) -> *mut c_char {
    let (Some(c), Some(n), Some(a)) = (
        unsafe { from_c_str(coin) },
        unsafe { from_c_str(network) },
        unsafe { from_c_str(address) },
    ) else {
        return ptr::null_mut();
    };
    match address_script_hex(&c, &n, &a) {
        Ok(hex_script) => into_c_string(hex_script),
        Err(_) => ptr::null_mut(),
    }
}

/// Builds and signs a payment from a JSON-encoded `BuildPaymentRequest`.
/// Returns `{"ok": true, ...SignedPaymentResult}` or `{"ok": false, "error": "..."}`.
/// Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_build_signed_payment_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else {
        return into_c_string(r#"{"ok":false,"error":"Null payment request."}"#.into());
    };
    let req: BuildPaymentRequest = match serde_json::from_str(&raw) {
        Ok(r) => r,
        Err(e) => {
            return into_c_string(serde_json::json!({ "ok": false, "error": e.to_string() }).to_string());
        }
    };
    match build_signed_payment(req) {
        Ok(res) => into_c_string(
            serde_json::json!({
                "ok": true,
                "txid": res.txid,
                "tx_raw": res.tx_raw,
                "fee_units": res.fee_units,
                "amount_units": res.amount_units,
                "change_units": res.change_units,
                "vsize": res.vsize,
            })
            .to_string(),
        ),
        Err(err) => into_c_string(serde_json::json!({ "ok": false, "error": err }).to_string()),
    }
}

/// Encodes `text` as a JSON array of `'1'`/`'0'` QR rows (or null on failure).
/// Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_qr_rows_json(text: *const c_char) -> *mut c_char {
    let Some(t) = (unsafe { from_c_str(text) }) else {
        return ptr::null_mut();
    };
    match encode_qr_rows(&t) {
        Ok(rows) => {
            let json = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into());
            into_c_string(json)
        }
        Err(_) => ptr::null_mut(),
    }
}

/// Tells the header check where to keep headers. Returns `1` on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_chains_init(dir: *const c_char, network: *const c_char) -> i32 {
    let (Some(d), Some(n)) = (unsafe { from_c_str(dir) }, unsafe { from_c_str(network) }) else { return 0 };
    i32::from(crate::chains::init(&d, &n).is_ok())
}

/// Stops following the chains until the next check.
#[unsafe(no_mangle)]
pub extern "C" fn dex_chains_stop() {
    crate::chains::stop();
}

/// Checks a gateway's coins (JSON `CheckRequest`) against the phone's own headers. Returns a JSON
/// `CheckResult`, or null on failure. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_check_coins_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let result = serde_json::from_str(&raw).ok().and_then(|req| crate::chains::check(&req).ok());
    match result.and_then(|r| serde_json::to_string(&r).ok()) {
        Some(json) => into_c_string(json),
        None => ptr::null_mut(),
    }
}

/// Reads the chain for the wallet's own coins (JSON `ScanRequest`). Returns a JSON `ScanResult` with what is known so
/// far, or null on failure. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_own_coins_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let result = serde_json::from_str(&raw).ok().and_then(|req| crate::chains::own_coins(&req).ok());
    match result.and_then(|r| serde_json::to_string(&r).ok()) {
        Some(json) => into_c_string(json),
        None => ptr::null_mut(),
    }
}

/// Saves and sends a signed payment (JSON `{coin, tx_raw}`). Returns `{"txid", "peers"}` or `{"error"}`, or null. Waits
/// for the network. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_send_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { return ptr::null_mut() };
    let (Some(coin), Some(tx_raw)) = (v["coin"].as_str(), v["tx_raw"].as_str()) else { return ptr::null_mut() };
    let reply = match crate::chains::send(coin, tx_raw) {
        Ok(r) => serde_json::to_string(&r).ok(),
        Err(e) => Some(serde_json::json!({ "error": e }).to_string()),
    };
    reply.map_or(ptr::null_mut(), into_c_string)
}

/// The payments still waiting to be confirmed (JSON `StateRequest`). Returns a JSON `State`, or null on failure. Caller
/// must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_sent_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let result = serde_json::from_str(&raw).ok().and_then(|req| crate::chains::sent(&req).ok());
    match result.and_then(|r| serde_json::to_string(&r).ok()) {
        Some(json) => into_c_string(json),
        None => ptr::null_mut(),
    }
}

/// Listens, or stops listening, for unconfirmed payments (JSON `{coin, scripts, on}`). Returns a JSON `ListenResult`,
/// or null on failure. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_listen_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { return ptr::null_mut() };
    let Some(coin) = v["coin"].as_str() else { return ptr::null_mut() };
    let scripts: Vec<String> = v["scripts"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
    let result = crate::chains::listen(coin, &scripts, v["on"].as_bool().unwrap_or(false));
    match result.ok().and_then(|r| serde_json::to_string(&r).ok()) {
        Some(json) => into_c_string(json),
        None => ptr::null_mut(),
    }
}

/// Trial: starts the phone's own dexd peer connections if need be and returns a JSON `PeersResult` with the offers heard
/// so far, or null on failure. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn dex_peer_offers_json() -> *mut c_char {
    // a failure is returned as something to show, not thrown away
    let result = crate::chains::peer_offers().unwrap_or_else(crate::peers::PeersResult::failed);
    match serde_json::to_string(&result).ok() {
        Some(json) => into_c_string(json),
        None => ptr::null_mut(),
    }
}

/// Asks something of the phone's own swap engine: JSON `{"method", "params"}` in, `{"result"}` or `{"error": {code,
/// message, hint}}` out (see `swaps::call`). Can wait for the other side, so call it off the screen's thread. Null only
/// for a null request. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_swaps_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    into_c_string(crate::chains::swaps(&raw))
}

/// For builds that use test coins: the nodes to use, as JSON (see `peers::use_test_net_json`). Returns `1` on success. Has
/// no effect on mainnet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_use_test_net(json: *const c_char) -> i32 {
    let Some(raw) = (unsafe { from_c_str(json) }) else { return 0 };
    i32::from(crate::peers::use_test_net_json(&raw).is_ok())
}

/// Called by the app's Android service (`SwapService.kt`): how many swaps have something to do now.
#[unsafe(no_mangle)]
pub extern "C" fn Java_io_dexd_dex_1mobile_SwapService_inProgress(_env: *mut std::ffi::c_void, _this: *mut std::ffi::c_void) -> i32 {
    i32::try_from(crate::peers::swaps_in_progress()).unwrap_or(i32::MAX)
}

/// Called by the app's Android service when Android has restarted it without the app: takes unfinished swaps up again.
/// What it needs comes in environment variables of this process, which saves passing text through Java's interface.
#[unsafe(no_mangle)]
pub extern "C" fn Java_io_dexd_dex_1mobile_SwapService_resume(_env: *mut std::ffi::c_void, _this: *mut std::ffi::c_void) {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if let Err(e) = crate::chains::resume(&var("DEXD_DIR"), &var("DEXD_NETWORK"), &var("DEXD_TEST_NET")) {
        tracing::warn!("cannot take the swaps up again: {e}");
    }
}

/// `{"receive": [script hex], "change": [script hex]}` for a JSON `{words, coin, network,
/// receive, change}`, or null. Caller must free with `dex_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_wallet_scripts_json(req_json: *const c_char) -> *mut c_char {
    let Some(raw) = (unsafe { from_c_str(req_json) }) else { return ptr::null_mut() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { return ptr::null_mut() };
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default();
    let count = |k: &str| v.get(k).and_then(|x| x.as_u64()).and_then(|x| u32::try_from(x).ok()).unwrap_or(0);
    match wallet_scripts(text("words"), text("coin"), text("network"), count("receive"), count("change")) {
        Ok((receive, change)) => into_c_string(serde_json::json!({ "receive": receive, "change": change }).to_string()),
        Err(_) => ptr::null_mut(),
    }
}

/// Allocates a buffer of `len` bytes for Dart to pass UTF-8 strings into `dex_*` calls without
/// requiring an external allocator package. Caller must free with `dex_dealloc`.
#[unsafe(no_mangle)]
pub extern "C" fn dex_alloc(len: usize) -> *mut u8 {
    let mut buf = vec![0u8; len];
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Frees a buffer previously allocated by `dex_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(ptr, len, len) });
    }
}

/// Frees a string previously returned by any `dex_*` FFI function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dex_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_round_trips_version_coins_and_tip_check() {
        unsafe {
            let v_ptr = dex_core_version();
            assert!(!v_ptr.is_null());
            assert!(!CStr::from_ptr(v_ptr).to_str().unwrap().is_empty());
            dex_string_free(v_ptr);

            let c_ptr = dex_supported_coins_json();
            let coins: serde_json::Value = serde_json::from_str(CStr::from_ptr(c_ptr).to_str().unwrap()).unwrap();
            assert_eq!(coins.as_array().unwrap().len(), 4);
            dex_string_free(c_ptr);

            let tips = CString::new(r#"[{"gateway":"gw1","height":10,"hash":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]}]"#).unwrap();
            let res_ptr = dex_check_tips_json(tips.as_ptr(), 1, 2);
            let res: serde_json::Value = serde_json::from_str(CStr::from_ptr(res_ptr).to_str().unwrap()).unwrap();
            assert_eq!(res["swaps_paused"], false);
            dex_string_free(res_ptr);

            let w_ptr = dex_generate_words(12);
            assert!(!w_ptr.is_null());
            let coin = CString::new("LTC").unwrap();
            let net = CString::new("mainnet").unwrap();
            let addr_ptr = dex_receive_address(w_ptr, coin.as_ptr(), net.as_ptr(), 0);
            assert!(!addr_ptr.is_null());
            assert_eq!(dex_validate_address(coin.as_ptr(), net.as_ptr(), addr_ptr), 1);
            dex_string_free(addr_ptr);
            dex_string_free(w_ptr);
        }
    }
}
