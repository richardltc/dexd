//! Zero-knowledge push webhook registry and wake dispatcher for `dex-gateway`.
//!
//! Mobile clients register an opaque webhook URL (e.g. UnifiedPush/ntfy or a stateless APNs/FCM
//! wake bridge). When an event requires waking the phone (incoming `Propose`, counterparty lock,
//! claim, or deadline warning), the gateway sends only `{"event":"wake"}` — zero swap ids,
//! amounts, addresses, or identities.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::relay::wake_payload;

const MAX_WEBHOOK_LEN: usize = 512;
const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PushError {
    #[error("webhook URL is empty or too long")]
    InvalidUrl,
    #[error("webhook URL must start with https:// (or http://127.0.0.1 for local tests)")]
    InsecureScheme,
}

/// Validates that a webhook URL uses `https://`, or `http://127.0.0.1` / `http://localhost` for
/// local testing.
pub fn validate_webhook_url(url: &str) -> Result<(), PushError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WEBHOOK_LEN {
        return Err(PushError::InvalidUrl);
    }
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
    {
        return Ok(());
    }
    Err(PushError::InsecureScheme)
}

/// Stores opaque push webhook URLs keyed by mobile identity string.
#[derive(Default)]
pub struct PushRegistry {
    webhooks: HashMap<String, String>,
}

impl PushRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, identity: impl Into<String>, webhook_url: &str) -> Result<(), PushError> {
        validate_webhook_url(webhook_url)?;
        self.webhooks.insert(identity.into(), webhook_url.trim().to_string());
        Ok(())
    }

    pub fn remove(&mut self, identity: &str) -> bool {
        self.webhooks.remove(identity).is_some()
    }

    pub fn get(&self, identity: &str) -> Option<&str> {
        self.webhooks.get(identity).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.webhooks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.webhooks.is_empty()
    }
}

/// Sends an opaque `{"event":"wake"}` HTTP POST to a local `http://host:port/path` webhook.
/// (Public `https://` webhooks use TLS via the gateway's outbound HTTP client/proxy.)
pub async fn send_local_wake_http(addr: SocketAddr, path: &str) -> Result<u16, String> {
    let body = wake_payload().to_string();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::time::timeout(PUSH_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| "push connect timeout".to_string())?
        .map_err(|e| format!("push connect error: {e}"))?;
    tokio::time::timeout(PUSH_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "push write timeout".to_string())?
        .map_err(|e| format!("push write error: {e}"))?;
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(PUSH_TIMEOUT, stream.read(&mut buf))
        .await
        .map_err(|_| "push read timeout".to_string())?
        .map_err(|e| format!("push read error: {e}"))?;
    let first_line = String::from_utf8_lossy(&buf[..n]);
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "malformed push HTTP response".to_string())?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn validates_webhook_schemes_and_registers_entries() {
        let mut reg = PushRegistry::new();
        assert!(reg.register("phone-1", "https://ntfy.example.com/opaque-topic").is_ok());
        assert!(reg.register("phone-2", "http://127.0.0.1:9999/wake").is_ok());
        assert_eq!(reg.register("phone-3", "http://evil.example.com/wake"), Err(PushError::InsecureScheme));
        assert_eq!(reg.register("phone-4", ""), Err(PushError::InvalidUrl));
        assert_eq!(reg.len(), 2);
        assert!(reg.remove("phone-1"));
        assert_eq!(reg.len(), 1);
    }

    #[tokio::test]
    async fn sends_opaque_wake_payload_with_no_metadata() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });

        let status = send_local_wake_http(addr, "/wake").await.expect("wake succeeds");
        assert_eq!(status, 200);

        let raw_req = server.await.unwrap();
        let (_, body) = raw_req.split_once("\r\n\r\n").expect("HTTP body");
        assert_eq!(body, r#"{"event":"wake"}"#);
    }
}
