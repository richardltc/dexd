//! A minimal blocking JSON-RPC client over plain HTTP/1.1, for dex-cli and tests.
//!
//! It talks only to a local dexd, so it needs no TLS and no HTTP library.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug)]
pub enum ClientError {
    /// dexd is not reachable.
    Connect(std::io::Error),
    /// dexd refused the token.
    Unauthorized,
    /// A JSON-RPC error from dexd.
    Rpc { code: i64, message: String, hint: Option<String> },
    /// Anything else unexpected.
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect(e) => write!(f, "cannot connect to dexd: {e}"),
            ClientError::Unauthorized => write!(f, "dexd refused the RPC token"),
            ClientError::Rpc { code, message, hint } => {
                write!(f, "error {code}: {message}")?;
                if let Some(h) = hint {
                    write!(f, "\nhint: {h}")?;
                }
                Ok(())
            }
            ClientError::Protocol(m) => write!(f, "unexpected reply from dexd: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Calls `method` with `params` (an array or object) and returns its result.
pub fn call(addr: SocketAddr, token: &str, method: &str, params: Value) -> Result<Value, ClientError> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(ClientError::Connect)?;
    // Unlocking runs argon2, and later calls may wait on the network: allow time.
    stream.set_read_timeout(Some(Duration::from_secs(120))).map_err(ClientError::Connect)?;
    let request = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).map_err(ClientError::Connect)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).map_err(ClientError::Connect)?;

    let split = find(&reply, b"\r\n\r\n").ok_or_else(|| ClientError::Protocol("no HTTP header".into()))?;
    let head = String::from_utf8_lossy(&reply[..split]).to_lowercase();
    let mut body = reply[split + 4..].to_vec();
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    if status == 401 {
        return Err(ClientError::Unauthorized);
    }
    if head.contains("transfer-encoding: chunked") {
        body = dechunk(&body).ok_or_else(|| ClientError::Protocol("bad chunked body".into()))?;
    }
    let v: Value = serde_json::from_slice(&body)
        .map_err(|e| ClientError::Protocol(format!("HTTP {status}: {e}: {}", String::from_utf8_lossy(&body))))?;
    if let Some(err) = v.get("error") {
        return Err(ClientError::Rpc {
            code: err["code"].as_i64().unwrap_or(0),
            message: err["message"].as_str().unwrap_or("").to_owned(),
            hint: err["data"]["hint"].as_str().map(str::to_owned),
        });
    }
    v.get("result").cloned().ok_or_else(|| ClientError::Protocol("reply has no result".into()))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find(data, b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&data[..line_end]).ok()?.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}
