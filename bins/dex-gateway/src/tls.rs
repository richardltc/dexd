//! HTTPS with the gateway's own certificate, for a gateway reached by its IP address with no domain
//! name. Apps pin the certificate's SHA-256 fingerprint, so it is made once and never replaced by
//! itself: a new one would lock every app out until its owner typed the new fingerprint.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bitcoin::hashes::{Hash, sha256};
use jsonrpsee::server::{Server, ServerHandle, serve_with_graceful_shutdown, stop_channel};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::server::{ClientKeyLayer, GatewayState, build_module};

const CERT: &str = "gateway-cert.der";
const KEY: &str = "gateway-key.der";
const MAX_CONNECTIONS: usize = 1024;
const HANDSHAKE: Duration = Duration::from_secs(10);

pub struct Identity {
    config: Arc<rustls::ServerConfig>,
    /// SHA-256 of the certificate, as `AB:CD:...`.
    pub fingerprint: String,
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    f.write_all(bytes).and_then(|()| f.sync_all()).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Loads the certificate in `dir`, making one the first time. A damaged or half-present one is an
/// error: the owner decides, because replacing it changes the fingerprint.
pub fn load_or_create(dir: &Path) -> Result<Identity, String> {
    let (cert_path, key_path) = (dir.join(CERT), dir.join(KEY));
    if !cert_path.exists() && !key_path.exists() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let made = rcgen::generate_simple_self_signed(vec!["dex-gateway".to_string()]).map_err(|e| e.to_string())?;
        write_private(&key_path, &made.key_pair.serialize_der())?;
        write_private(&cert_path, made.cert.der())?;
    }
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let (cert, key) = (read(&cert_path)?, read(&key_path)?);
    let fingerprint = sha256::Hash::hash(&cert).to_byte_array().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    #[allow(deprecated)] // as dexd: ring, without post-quantum key exchange
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)))
        .map_err(|e| format!("the certificate in {} cannot be used: {e}", dir.display()))?;
    // WebSocket upgrades need HTTP/1.1
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Identity { config: Arc::new(config), fingerprint })
}

/// Like `server::serve`, over TLS.
pub async fn serve(state: Arc<GatewayState>, addr: SocketAddr, identity: &Identity) -> std::io::Result<(ServerHandle, SocketAddr)> {
    let module = build_module(state)?;
    let middleware = tower::ServiceBuilder::new().layer(ClientKeyLayer);
    let services = Server::builder().set_http_middleware(middleware).to_service_builder();
    let (stop, handle) = stop_channel();
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let acceptor = TlsAcceptor::from(identity.config.clone());
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::spawn(async move {
        loop {
            let tcp = tokio::select! {
                got = listener.accept() => match got {
                    Ok((tcp, _)) => tcp,
                    Err(e) => {
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
                _ = stop.clone().shutdown() => break,
            };
            // a full house drops the newcomer before any work is done for it
            let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
            let (acceptor, services, module, stop) = (acceptor.clone(), services.clone(), module.clone(), stop.clone());
            tokio::spawn(async move {
                let _permit = permit;
                let _ = tcp.set_nodelay(true);
                let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await else { return };
                let service = services.build(module, stop.clone());
                let _ = serve_with_graceful_shutdown(tls, service, stop.shutdown()).await;
            });
        }
    });
    Ok((handle, local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_certificate_is_kept_and_answers_over_tls() {
        use dex_types::Network;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path()).unwrap();
        assert_eq!(first.fingerprint.len(), 95);
        let again = load_or_create(dir.path()).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);

        let (handle, addr) = serve(GatewayState::new(Network::Regtest), "127.0.0.1:0".parse().unwrap(), &again).await.unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(std::fs::read(dir.path().join(CERT)).unwrap())).unwrap();
        #[allow(deprecated)]
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(Arc::new(client)).connect("dex-gateway".try_into().unwrap(), tcp).await.unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"gateway.info","params":{}}"#;
        let request = format!("POST / HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        let _ = tls.read_to_end(&mut reply).await;
        assert!(String::from_utf8_lossy(&reply).contains("\"network\":\"regtest\""));
        handle.stop().unwrap();

        std::fs::remove_file(dir.path().join(KEY)).unwrap();
        assert!(load_or_create(dir.path()).is_err(), "half a certificate is not silently replaced");
    }
}
