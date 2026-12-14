//! `POST /pair`: where a new device presents its one-time code. This is the only request that is answered without a
//! token (the code is what proves the caller was given it). The body is `{"code": "...", "name": "..."}`. The answer
//! waits until the owner approves the device at this computer (or says no, or two minutes pass), then is
//! `{"token": "...", "role": "view"|"full"}`, or an error `{"error": "..."}` with status 403.
//!
//! Wrong codes are counted across all callers: ten in a minute and every code is refused for the rest of it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Buf;
use http_body_util::BodyExt;
use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse};
use serde::Deserialize;
use tower::{BoxError, Layer, Service};

use crate::devices::{CODE_LIFETIME, Caller, Devices, PairError};

const MAX_BODY: usize = 1024;

#[derive(Clone)]
pub struct PairLayer {
    devices: Arc<Devices>,
}

impl PairLayer {
    pub fn new(devices: Arc<Devices>) -> Self {
        Self { devices }
    }
}

impl<S> Layer<S> for PairLayer {
    type Service = Pair<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Pair { inner, devices: self.devices.clone() }
    }
}

#[derive(Clone)]
pub struct Pair<S> {
    inner: S,
    devices: Arc<Devices>,
}

#[derive(Deserialize)]
struct Body {
    code: String,
    name: String,
}

fn json(status: u16, body: serde_json::Value) -> HttpResponse {
    HttpResponse::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(HttpBody::from(body.to_string()))
        .expect("static response is valid")
}

async fn handle<B>(devices: Arc<Devices>, request: HttpRequest<B>) -> HttpResponse
where
    B: http_body::Body + Send + 'static,
    B::Data: Buf + Send,
    B::Error: Send,
{
    if request.headers().get("content-type").and_then(|v| v.to_str().ok()).is_none_or(|t| !t.starts_with("application/json")) {
        return json(415, serde_json::json!({"error": "send the code and name as JSON"}));
    }
    // read at most MAX_BODY bytes: a longer body is refused as soon as it is seen to be too long
    let mut body = Box::pin(request.into_body());
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else { return json(400, serde_json::json!({"error": "the request could not be read"})) };
        if let Some(data) = frame.data_ref() {
            if bytes.len() + data.remaining() > MAX_BODY {
                return json(413, serde_json::json!({"error": "the request is too large"}));
            }
            bytes.extend_from_slice(data.chunk());
        }
    }
    let Ok(body) = serde_json::from_slice::<Body>(&bytes) else {
        return json(400, serde_json::json!({"error": "expected {\"code\": ..., \"name\": ...}"}));
    };
    let rx = match devices.request(&body.code, &body.name) {
        Ok(rx) => rx,
        Err(e) => return json(403, serde_json::json!({"error": e.to_string()})),
    };
    // dropping this future (the phone hung up) drops `rx`, and the approval then finds nobody to give the token to
    match tokio::time::timeout(CODE_LIFETIME + std::time::Duration::from_secs(5), rx).await {
        Ok(Ok(Ok(token))) => {
            let role = match devices.lookup(&token) {
                Some(Caller::Device { role, .. }) => role.as_str(),
                _ => "view",
            };
            json(200, serde_json::json!({"token": token, "role": role}))
        }
        Ok(Ok(Err(e))) => json(403, serde_json::json!({"error": e.to_string()})),
        _ => json(403, serde_json::json!({"error": PairError::Expired.to_string()})),
    }
}

impl<S, B> Service<HttpRequest<B>> for Pair<S>
where
    S: Service<HttpRequest<B>, Response = HttpResponse>,
    S::Error: Into<BoxError> + 'static,
    S::Future: Send + 'static,
    B: http_body::Body + Send + 'static,
    B::Data: Buf + Send,
    B::Error: Send,
{
    type Response = HttpResponse;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, BoxError>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: HttpRequest<B>) -> Self::Future {
        if request.uri().path() == "/pair" {
            if *request.method() != "POST" {
                return Box::pin(async { Ok(json(405, serde_json::json!({"error": "use POST"}))) });
            }
            let devices = self.devices.clone();
            return Box::pin(async move { Ok(handle(devices, request).await) });
        }
        let fut = self.inner.call(request);
        Box::pin(async move { fut.await.map_err(Into::into) })
    }
}
