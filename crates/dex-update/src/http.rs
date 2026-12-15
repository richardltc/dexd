//! A small HTTPS GET for the update check and the downloads. HTTP/1.1 with `Connection: close`, no compression.
//! It follows at most four redirects, only to https addresses on GitHub's own hosts, and never reads more than the
//! size it was told to expect. Certificates are checked against the public web roots built into dexd. What makes a
//! download trustworthy is the signature checked afterwards, not this connection.

use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::{Fetch, UpdateError};

const MAX_HEAD: usize = 16 * 1024;
const MAX_REDIRECTS: usize = 4;
const READ_IDLE: Duration = Duration::from_secs(30);
const TOTAL: Duration = Duration::from_secs(15 * 60);

/// The real thing: fetches over the internet.
pub struct Https {
    pub user_agent: String,
}

impl Fetch for Https {
    async fn get(&self, url: &str, max: usize, accept: &str) -> Result<Vec<u8>, UpdateError> {
        tokio::time::timeout(TOTAL, get_following(url, max, accept, &self.user_agent)).await.map_err(|_| UpdateError::Network("timed out".into()))?
    }
}

/// Only GitHub (the release pages, the API and the file hosts it redirects downloads to).
pub(crate) fn allowed_host(host: &str) -> bool {
    host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com")
}

/// `https://host/path` into (host, path); anything else is refused.
pub(crate) fn split_url(url: &str) -> Result<(String, String), UpdateError> {
    let rest = url.strip_prefix("https://").ok_or_else(|| UpdateError::Network(format!("not an https address: {url}")))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(['@', ':']) || !allowed_host(host) || path.contains(['\r', '\n', ' ']) {
        return Err(UpdateError::Network(format!("not an address dexd will download from: {host}")));
    }
    Ok((host.to_string(), path.to_string()))
}

async fn get_following(url: &str, max: usize, accept: &str, agent: &str) -> Result<Vec<u8>, UpdateError> {
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let (host, path) = split_url(&url)?;
        match get_once(&host, &path, max, accept, agent).await? {
            Answer::Body(b) => return Ok(b),
            Answer::Redirect(to) => {
                // a relative address stays on the same host
                url = if to.starts_with('/') { format!("https://{host}{to}") } else { to };
            }
        }
    }
    Err(UpdateError::Network("too many redirects".into()))
}

pub(crate) enum Answer {
    Body(Vec<u8>),
    Redirect(String),
}

async fn get_once(host: &str, path: &str, max: usize, accept: &str, agent: &str) -> Result<Answer, UpdateError> {
    let net = |e: String| UpdateError::Network(e);
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| net(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = tokio::time::timeout(Duration::from_secs(20), tokio::net::TcpStream::connect((host, 443)))
        .await
        .map_err(|_| net("cannot connect: timed out".into()))?
        .map_err(|e| net(format!("cannot connect: {e}")))?;
    let name = ServerName::try_from(host.to_string()).map_err(|e| net(e.to_string()))?;
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.map_err(|e| net(format!("TLS: {e}")))?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {agent}\r\nAccept: {accept}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
    tls.write_all(request.as_bytes()).await.map_err(|e| net(e.to_string()))?;
    read_answer(&mut tls, max).await
}

struct Head {
    status: u16,
    location: Option<String>,
    length: Option<u64>,
    chunked: bool,
}

fn parse_head(head: &str) -> Result<Head, UpdateError> {
    let mut lines = head.lines();
    let status = lines.next().unwrap_or("");
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| UpdateError::Network(format!("bad answer: {status}")))?;
    let (mut location, mut length, mut chunked) = (None, None, false);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "location" => location = Some(v.to_string()),
            "content-length" => length = v.parse().ok(),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    Ok(Head { status: code, location, length, chunked })
}

/// Reads one answer: a body (status 200) or a redirect. The reader is anything that reads bytes, so tests can feed it.
pub(crate) async fn read_answer<R: AsyncRead + Unpin>(r: &mut R, max: usize) -> Result<Answer, UpdateError> {
    let net = |e: String| UpdateError::Network(e);
    let mut buf: Vec<u8> = Vec::new();
    let split = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(net("the answer's headers are too long".into()));
        }
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout(READ_IDLE, r.read(&mut chunk)).await.map_err(|_| net("timed out".into()))?.map_err(|e| net(e.to_string()))?;
        if n == 0 {
            return Err(net("the connection closed before the answer's headers".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = parse_head(&String::from_utf8_lossy(&buf[..split]))?;
    let leftover = buf[split + 4..].to_vec();
    match head.status {
        301 | 302 | 303 | 307 | 308 => return head.location.map(Answer::Redirect).ok_or_else(|| net("a redirect without an address".into())),
        200 => {}
        s => return Err(net(format!("the server answered {s}"))),
    }
    if head.length.is_some_and(|l| l > max as u64) {
        return Err(net("the download is larger than expected".into()));
    }
    let body = if head.chunked { read_chunked(r, leftover, max).await? } else { read_plain(r, leftover, head.length, max).await? };
    Ok(Answer::Body(body))
}

async fn fill<R: AsyncRead + Unpin>(r: &mut R, buf: &mut Vec<u8>) -> Result<bool, UpdateError> {
    let mut chunk = vec![0u8; 64 * 1024];
    let n = tokio::time::timeout(READ_IDLE, r.read(&mut chunk))
        .await
        .map_err(|_| UpdateError::Network("timed out".into()))?
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    buf.extend_from_slice(&chunk[..n]);
    Ok(n > 0)
}

async fn read_plain<R: AsyncRead + Unpin>(r: &mut R, mut body: Vec<u8>, length: Option<u64>, max: usize) -> Result<Vec<u8>, UpdateError> {
    loop {
        if body.len() > max {
            return Err(UpdateError::Network("the download is larger than expected".into()));
        }
        if length.is_some_and(|l| body.len() as u64 >= l) {
            body.truncate(length.unwrap_or(0) as usize);
            return Ok(body);
        }
        let more = match fill(r, &mut body).await {
            Ok(m) => m,
            // some servers close without a TLS goodbye: fine when the length is known and reached, otherwise cut short
            Err(e) => return Err(e),
        };
        if !more {
            return match length {
                Some(l) if (body.len() as u64) < l => Err(UpdateError::Network("the download was cut short".into())),
                _ => Ok(body),
            };
        }
    }
}

async fn read_chunked<R: AsyncRead + Unpin>(r: &mut R, mut raw: Vec<u8>, max: usize) -> Result<Vec<u8>, UpdateError> {
    let bad = || UpdateError::Network("bad chunked answer".into());
    let mut out = Vec::new();
    loop {
        let eol = loop {
            if let Some(i) = raw.windows(2).position(|w| w == b"\r\n") {
                break i;
            }
            if raw.len() > 1024 || !fill(r, &mut raw).await? {
                return Err(bad());
            }
        };
        let size_text = String::from_utf8_lossy(&raw[..eol]).to_string();
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad())?;
        raw.drain(..eol + 2);
        if size == 0 {
            return Ok(out);
        }
        if out.len() + size > max {
            return Err(UpdateError::Network("the download is larger than expected".into()));
        }
        while raw.len() < size + 2 {
            if !fill(r, &mut raw).await? {
                return Err(bad());
            }
        }
        out.extend_from_slice(&raw[..size]);
        raw.drain(..size + 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answer(bytes: &[u8], max: usize) -> Result<Answer, UpdateError> {
        let mut r = bytes;
        read_answer(&mut r, max).await
    }
    fn body(a: Result<Answer, UpdateError>) -> Vec<u8> {
        match a {
            Ok(Answer::Body(b)) => b,
            Ok(Answer::Redirect(to)) => panic!("redirect to {to}"),
            Err(e) => panic!("error: {e}"),
        }
    }

    #[tokio::test]
    async fn plain_chunked_and_until_close_bodies() {
        assert_eq!(body(answer(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 100).await), b"hello");
        assert_eq!(body(answer(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2\r\nlo\r\n0\r\n\r\n", 100).await), b"hello");
        assert_eq!(body(answer(b"HTTP/1.1 200 OK\r\n\r\nhello", 100).await), b"hello");
    }

    #[tokio::test]
    async fn a_redirect_is_reported_and_other_statuses_are_errors() {
        assert!(matches!(answer(b"HTTP/1.1 302 Found\r\nLocation: https://x.githubusercontent.com/a\r\n\r\n", 10).await, Ok(Answer::Redirect(t)) if t.ends_with("/a")));
        assert!(answer(b"HTTP/1.1 404 Not Found\r\n\r\n", 10).await.is_err());
        assert!(answer(b"HTTP/1.1 302 Found\r\n\r\n", 10).await.is_err(), "a redirect with nowhere to go");
        assert!(answer(b"garbage", 10).await.is_err());
    }

    #[tokio::test]
    async fn too_large_or_cut_short_is_refused() {
        assert!(answer(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\nx", 100).await.is_err(), "declared larger than allowed");
        assert!(answer(b"HTTP/1.1 200 OK\r\n\r\n0123456789ABCDEF", 8).await.is_err(), "no length, but more than allowed");
        assert!(answer(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc", 100).await.is_err(), "cut short");
        assert!(answer(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nshort\r\n", 100).await.is_err());
        assert!(answer(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n", 100).await.is_err());
    }

    #[test]
    fn only_github_over_https_is_allowed() {
        assert!(split_url("https://github.com/o/r/releases/download/v1/x").is_ok());
        assert!(split_url("https://api.github.com/repos/o/r/releases/latest").is_ok());
        assert!(split_url("https://release-assets.githubusercontent.com/a?b=c").is_ok());
        assert!(split_url("http://github.com/x").is_err());
        assert!(split_url("https://evil.example/x").is_err());
        assert!(split_url("https://github.com.evil.example/x").is_err());
        assert!(split_url("https://evilgithubusercontent.com/x").is_err());
        assert!(split_url("https://user@github.com/x").is_err());
        assert!(split_url("https://github.com:8443/x").is_err());
    }
}
