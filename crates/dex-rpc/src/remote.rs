//! The listener that paired devices reach over the network, over HTTPS.
//!
//! It serves the same API and page as the local one, with three differences: connections are encrypted with the
//! certificate from `tls`; the master token (`rpc.cookie`) is never accepted here, only a paired device's own token;
//! and the page is served only to the names and addresses the certificate covers. Off unless the owner turns it on
//! (`[remote] enabled = true` in `dexd.toml`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use jsonrpsee::server::{Server, ServerHandle, serve_with_graceful_shutdown, stop_channel};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::devices::Devices;
use crate::{auth, build_module, guard, pair, tls, ui};
use dex_node::Node;

/// Most phones or tablets connected at once. Each paired device needs a few connections at most.
const MAX_CONNECTIONS: usize = 32;
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Starts the HTTPS listener on `listen`. `public_url` (such as `https://192.168.1.20:7652`) is what pairing codes
/// point devices at.
pub async fn serve_remote(node: Arc<Node>, devices: Arc<Devices>, listen: SocketAddr, identity: &tls::Identity, public_url: String) -> std::io::Result<(ServerHandle, SocketAddr)> {
    let (module, _api) = build_module(node, devices.clone())?;
    devices.set_remote(public_url, identity.fingerprint.clone());
    let middleware = tower::ServiceBuilder::new().layer(pair::PairLayer::new(devices.clone())).layer(ui::UiLayer::remote(identity.names.clone())).layer(auth::AuthLayer::new(None, devices.clone()));
    let svc_builder = Server::builder().set_http_middleware(middleware).set_rpc_middleware(guard::GuardLayer::builder(devices)).to_service_builder();
    let (stop, handle) = stop_channel();
    let listener = TcpListener::bind(listen).await?;
    let local = listener.local_addr()?;
    let acceptor = TlsAcceptor::from(identity.config.clone());
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));

    tokio::spawn(async move {
        loop {
            let (tcp, peer) = tokio::select! {
                got = listener.accept() => match got {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("remote: accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
                _ = stop.clone().shutdown() => break,
            };
            // a full house drops the newcomer at once, before any work is done for it
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                tracing::debug!("remote: too many connections; dropped {peer}");
                continue;
            };
            let (acceptor, svc_builder, module, stop) = (acceptor.clone(), svc_builder.clone(), module.clone(), stop.clone());
            tokio::spawn(async move {
                let _permit = permit;
                let _ = tcp.set_nodelay(true);
                let tls = match tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await {
                    Ok(Ok(t)) => t,
                    // a browser that does not trust the certificate yet ends the handshake itself: nothing to log loudly
                    Ok(Err(e)) => {
                        tracing::debug!("remote: handshake with {peer} failed: {e}");
                        return;
                    }
                    Err(_) => {
                        tracing::debug!("remote: handshake with {peer} timed out");
                        return;
                    }
                };
                let svc = svc_builder.build(module, stop.clone());
                let _ = serve_with_graceful_shutdown(tls, svc, stop.shutdown()).await;
            });
        }
    });
    Ok((handle, local))
}
