//! Relay rate limiting, size enforcement, and zero-knowledge wake push payloads for `dex-gateway`.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thiserror::Error;

/// Maximum CBOR swap message size allowed on the relay (matches `docs/protocol.md`).
pub const MAX_CBOR_BYTES: usize = 64 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RelayError {
    #[error("swap message exceeds {MAX_CBOR_BYTES} byte limit ({got} bytes)")]
    MessageTooLarge { got: usize },
    #[error("rate limit exceeded for {key}")]
    RateLimited { key: String },
}

/// Sliding-window rate limiter keyed by client identity or IP address.
pub struct RateLimiter {
    window: Duration,
    max_events: usize,
    buckets: HashMap<String, VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new(max_events: usize, window: Duration) -> Self {
        Self { window, max_events, buckets: HashMap::new() }
    }

    /// Records one event for `key` at `now`, returning `Err(RelayError::RateLimited)` if the limit
    /// for the current sliding window would be exceeded.
    pub fn check(&mut self, key: &str, now: Instant) -> Result<(), RelayError> {
        let bucket = self.buckets.entry(key.to_string()).or_default();
        while let Some(front) = bucket.front() {
            if now.duration_since(*front) >= self.window {
                bucket.pop_front();
            } else {
                break;
            }
        }
        if bucket.len() >= self.max_events {
            return Err(RelayError::RateLimited { key: key.to_string() });
        }
        bucket.push_back(now);
        Ok(())
    }
}

/// Enforces the protocol's 64 KiB cap on relayed CBOR swap messages.
pub fn validate_cbor_size(bytes: &[u8]) -> Result<(), RelayError> {
    if bytes.len() > MAX_CBOR_BYTES {
        return Err(RelayError::MessageTooLarge { got: bytes.len() });
    }
    Ok(())
}

/// Zero-knowledge push wake payload. Contains no swap ids, amounts, addresses, or identities.
pub fn wake_payload() -> Value {
    json!({ "event": "wake" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_cbor_size_limit() {
        assert!(validate_cbor_size(&vec![0u8; MAX_CBOR_BYTES]).is_ok());
        assert_eq!(
            validate_cbor_size(&vec![0u8; MAX_CBOR_BYTES + 1]),
            Err(RelayError::MessageTooLarge { got: MAX_CBOR_BYTES + 1 })
        );
    }

    #[test]
    fn sliding_window_rate_limits_and_recovers() {
        let mut rl = RateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(rl.check("peer-a", t0).is_ok());
        assert!(rl.check("peer-a", t0 + Duration::from_secs(10)).is_ok());
        assert!(rl.check("peer-a", t0 + Duration::from_secs(20)).is_err());
        // Different key is unaffected.
        assert!(rl.check("peer-b", t0 + Duration::from_secs(20)).is_ok());
        // After window expires, peer-a can send again.
        assert!(rl.check("peer-a", t0 + Duration::from_secs(61)).is_ok());
    }

    #[test]
    fn wake_payload_has_no_swap_metadata() {
        let p = wake_payload();
        let obj = p.as_object().expect("JSON object");
        assert_eq!(obj.len(), 1);
        assert_eq!(obj.get("event").and_then(Value::as_str), Some("wake"));
    }
}
