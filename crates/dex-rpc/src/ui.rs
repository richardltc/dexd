//! The embedded web UI: static files served from `/ui/` on the RPC port.
//!
//! The files hold no secrets, so they are served without the RPC token; everything the page does goes through the
//! token-protected API (the token reaches the page in the URL fragment, which browsers never send to a server).
//! Protections: the `Host` header must name this machine (a page on another site that re-points its name at
//! 127.0.0.1, "DNS rebinding", sends its own name and gets a 403), and a strict Content-Security-Policy allows only
//! this origin's own script and style, no inline code, no framing. Built without the `web-ui` feature, `/ui/` is a 404.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse};
use tower::{BoxError, Layer, Service};

struct Asset {
    path: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

#[cfg(feature = "web-ui")]
const ASSETS: &[Asset] = &[
    Asset { path: "/ui/", content_type: "text/html; charset=utf-8", body: include_bytes!("../ui/index.html") },
    Asset { path: "/ui/app.js", content_type: "text/javascript; charset=utf-8", body: include_bytes!("../ui/app.js") },
    Asset { path: "/ui/style.css", content_type: "text/css; charset=utf-8", body: include_bytes!("../ui/style.css") },
    Asset { path: "/ui/favicon.svg", content_type: "image/svg+xml", body: include_bytes!("../ui/favicon.svg") },
    Asset { path: "/ui/coins/btc.svg", content_type: "image/svg+xml", body: include_bytes!("../ui/coins/btc.svg") },
    Asset { path: "/ui/coins/ltc.svg", content_type: "image/svg+xml", body: include_bytes!("../ui/coins/ltc.svg") },
    Asset { path: "/ui/coins/rdd.svg", content_type: "image/svg+xml", body: include_bytes!("../ui/coins/rdd.svg") },
    Asset { path: "/ui/coins/divi.png", content_type: "image/png", body: include_bytes!("../ui/coins/divi.png") },
];
#[cfg(not(feature = "web-ui"))]
const ASSETS: &[Asset] = &[];

/// Total size of the embedded files, for the size report.
pub fn embedded_bytes() -> usize {
    ASSETS.iter().map(|a| a.body.len()).sum()
}

/// By default the page is served only for pages opened at this machine (`localhost`). For the network listener it
/// is served only for the names the certificate covers (`UiLayer::remote`).
#[derive(Clone, Default)]
pub struct UiLayer {
    hosts: Option<std::sync::Arc<Vec<String>>>,
}

impl UiLayer {
    /// For the HTTPS listener: the page is served only when the `Host` header is one of `names`.
    pub fn remote(names: Vec<String>) -> Self {
        Self { hosts: Some(std::sync::Arc::new(names.into_iter().map(|n| n.to_ascii_lowercase()).collect())) }
    }
}

impl<S> Layer<S> for UiLayer {
    type Service = Ui<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Ui { inner, hosts: self.hosts.clone() }
    }
}

#[derive(Clone)]
pub struct Ui<S> {
    inner: S,
    hosts: Option<std::sync::Arc<Vec<String>>>,
}

/// The name in a `Host` header, lower case, without the port.
fn host_name(host: &str) -> String {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    name.to_ascii_lowercase()
}

/// Is this `Host` header this machine? (`localhost`, `127.0.0.1` or `[::1]`, with any port.)
fn host_is_local(host: &str) -> bool {
    matches!(host_name(host).as_str(), "localhost" | "127.0.0.1" | "::1")
}

/// Is this `Host` header allowed? On the local listener only this machine; on the network listener only the names the
/// certificate covers (a page that re-points its own name at this computer sends its own name and gets a 403).
fn host_allowed(host: &str, hosts: &Option<std::sync::Arc<Vec<String>>>) -> bool {
    match hosts {
        None => host_is_local(host),
        Some(list) => {
            let n = host_name(host);
            !n.is_empty() && list.iter().any(|h| *h == n)
        }
    }
}

fn respond(status: u16, content_type: &str, extra: &[(&str, String)], body: &'static [u8]) -> HttpResponse {
    let mut r = HttpResponse::builder()
        .status(status)
        .header("content-type", content_type)
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("x-frame-options", "DENY");
    for (k, v) in extra {
        r = r.header(*k, v.as_str());
    }
    r.body(HttpBody::from(body.to_vec())).expect("static response is valid")
}

fn serve<B>(req: &HttpRequest<B>, hosts: &Option<std::sync::Arc<Vec<String>>>) -> HttpResponse {
    let host = req.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !host_allowed(host, hosts) {
        return respond(403, "text/plain; charset=utf-8", &[], b"The dexd interface is not served under this name. Use the address dexd printed (for the network listener) or localhost.\n");
    }
    let path = req.uri().path();
    if path == "/ui" {
        return respond(308, "text/plain; charset=utf-8", &[("location", "/ui/".into())], b"");
    }
    let Some(asset) = ASSETS.iter().find(|a| a.path == path) else {
        return respond(404, "text/plain; charset=utf-8", &[], b"Not found.\n");
    };
    // scripts and styles only from this origin; the page may talk to this origin over HTTP and WebSocket and to nothing else
    let scheme = if hosts.is_some() { "wss" } else { "ws" };
    let csp = format!("default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self' {scheme}://{host}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'");
    let body = if *req.method() == "HEAD" { b"" } else { asset.body };
    respond(200, asset.content_type, &[("content-security-policy", csp)], body)
}

impl<S, B> Service<HttpRequest<B>> for Ui<S>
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
        let path = request.uri().path();
        let is_ui = path == "/ui" || path.starts_with("/ui/");
        if is_ui && (*request.method() == "GET" || *request.method() == "HEAD") {
            let response = serve(&request, &self.hosts);
            return Box::pin(async move { Ok(response) });
        }
        let fut = self.inner.call(request);
        Box::pin(async move { fut.await.map_err(Into::into) })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_this_machine_is_a_local_host() {
        for ok in ["localhost", "localhost:7650", "127.0.0.1:7650", "127.0.0.1", "[::1]:7650", "LOCALHOST:1"] {
            assert!(super::host_is_local(ok), "{ok}");
        }
        for bad in ["", "evil.example", "evil.example:7650", "127.0.0.1.evil.example", "localhost.evil.example:7650", "192.168.1.5:7650", "[2001:db8::1]:7650", "0.0.0.0"] {
            assert!(!super::host_is_local(bad), "{bad}");
        }
    }

    #[test]
    fn the_network_listener_serves_only_the_names_its_certificate_covers() {
        let hosts = Some(std::sync::Arc::new(vec!["192.168.1.20".to_string(), "my-pc.local".to_string()]));
        for ok in ["192.168.1.20:7652", "192.168.1.20", "MY-PC.local:7652"] {
            assert!(super::host_allowed(ok, &hosts), "{ok}");
        }
        for bad in ["", "192.168.1.21:7652", "evil.example:7652", "192.168.1.20.evil.example", "localhost:7652", "127.0.0.1"] {
            assert!(!super::host_allowed(bad, &hosts), "{bad}");
        }
        // the local listener is unchanged
        assert!(super::host_allowed("localhost:7650", &None) && !super::host_allowed("192.168.1.20:7650", &None));
    }
}
