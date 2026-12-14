//! HTTP middleware: every request must carry `Authorization: Bearer <token>`.
//!
//! dexd writes a fresh random token to `rpc.cookie` in its data folder at each start (owner-only), so any local
//! program the user allows to read that file can connect: that is the master token, and it makes the caller
//! `Caller::Local`. A paired device's own token makes the caller `Caller::Device`. The caller is put into the
//! request, and `guard` checks each method against it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse};
use tower::{BoxError, Layer, Service};

use crate::devices::{Caller, Devices};

#[derive(Clone)]
pub struct AuthLayer {
    /// Absent on a listener that must never accept the master token (one that other computers can reach).
    token: Option<Arc<str>>,
    devices: Arc<Devices>,
}

impl AuthLayer {
    pub fn new(token: Option<String>, devices: Arc<Devices>) -> Self {
        Self { token: token.map(Into::into), devices }
    }
}

impl<S> Layer<S> for AuthLayer {
    type Service = Auth<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Auth { inner, token: self.token.clone(), devices: self.devices.clone() }
    }
}

#[derive(Clone)]
pub struct Auth<S> {
    inner: S,
    token: Option<Arc<str>>,
    devices: Arc<Devices>,
}

impl<S, B> Service<HttpRequest<B>> for Auth<S>
where
    S: Service<HttpRequest<B>, Response = HttpResponse>,
    S::Error: Into<BoxError> + 'static,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, BoxError>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: HttpRequest<B>) -> Self::Future {
        let caller = presented(&request).and_then(|(t, via_protocol)| {
            let master = self.token.as_deref().is_some_and(|m| constant_time_eq(t.as_bytes(), m.as_bytes()));
            let caller = if master { Some(Caller::Local) } else { self.devices.lookup(&t) };
            caller.map(|c| (c, t, via_protocol))
        });
        match caller {
            Some((caller, t, via_protocol)) => {
                let mut request = request;
                request.extensions_mut().insert(caller);
                let fut = self.inner.call(request);
                Box::pin(async move {
                    let mut response = fut.await.map_err(Into::into)?;
                    // a browser only accepts the connection if the server picks one of the offered protocols
                    if via_protocol && let Ok(v) = format!("{TOKEN_PROTOCOL}{t}").parse() {
                        response.headers_mut().insert("sec-websocket-protocol", v);
                    }
                    Ok(response)
                })
            }
            None => Box::pin(async { Ok(unauthorized()) }),
        }
    }
}

const TOKEN_PROTOCOL: &str = "dex.token.";

/// The token a request carries, and whether it came as a WebSocket protocol (browsers cannot set headers on a
/// WebSocket). That form is accepted only from a page of dexd's own origin, so another website cannot use it.
fn presented<B>(request: &HttpRequest<B>) -> Option<(String, bool)> {
    let headers = request.headers();
    if let Some(t) = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        return Some((t.trim().to_owned(), false));
    }
    let protocols = headers.get("sec-websocket-protocol")?.to_str().ok()?;
    let token = protocols.split(',').map(str::trim).find_map(|p| p.strip_prefix(TOKEN_PROTOCOL))?;
    let origin = headers.get("origin")?.to_str().ok()?;
    let host = headers.get("host")?.to_str().ok()?;
    let same_origin = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")).is_some_and(|o| o.eq_ignore_ascii_case(host));
    same_origin.then(|| (token.to_owned(), true))
}

fn unauthorized() -> HttpResponse {
    HttpResponse::builder()
        .status(401)
        .header("content-type", "text/plain; charset=utf-8")
        .header("www-authenticate", "Bearer")
        .body(HttpBody::from(
            "Missing or wrong RPC token. Send the contents of rpc.cookie in dexd's data folder as 'Authorization: Bearer <token>'.\n",
        ))
        .expect("static response is valid")
}

/// Compares without leaking, through timing, how much of the token matched.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn constant_time_eq() {
        assert!(super::constant_time_eq(b"abc", b"abc"));
        assert!(!super::constant_time_eq(b"abc", b"abd"));
        assert!(!super::constant_time_eq(b"abc", b"ab"));
    }
}
