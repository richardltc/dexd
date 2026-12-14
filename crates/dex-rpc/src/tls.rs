//! The certificate for the listener that paired devices connect to over the network.
//!
//! dexd makes its own certificate the first time (self-signed, ECDSA P-256), keeps it in the data folder (owner-only)
//! and makes a new one only when the names or addresses it must cover change, or when it is about to run out. The
//! pairing QR code carries the certificate's SHA-256 fingerprint, so a client that can check it (an app) trusts
//! exactly this certificate. A browser cannot: it shows a warning once, and the person confirms it knowing the
//! fingerprint is the one dexd printed.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use bitcoin::hashes::{Hash, sha256};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const CERT: &str = "remote-cert.der";
const KEY: &str = "remote-key.der";
const META: &str = "remote-meta.json";
/// How long a new certificate lasts. Phones refuse to trust longer-lived ones without asking again.
const VALID_DAYS: i64 = 397;
/// A certificate with less than this left is replaced at the next start.
const RENEW_BEFORE_DAYS: i64 = 30;

pub struct Identity {
    pub config: Arc<rustls::ServerConfig>,
    /// SHA-256 of the certificate, as `AB:CD:...`.
    pub fingerprint: String,
    /// The names and addresses the certificate covers (what a phone may type or scan).
    pub names: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Meta {
    names: Vec<String>,
    created: i64,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The address this computer uses to reach the local network, found without sending anything.
pub fn primary_address() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// What the certificate must cover: this computer's local address, loopback (for testing on this machine), and the
/// names the owner added.
pub fn default_names(extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(ip) = primary_address() {
        names.push(ip.to_string());
    }
    names.push("127.0.0.1".into());
    names.push("localhost".into());
    for e in extra {
        let e = e.trim().to_ascii_lowercase();
        if !e.is_empty() && !names.contains(&e) {
            names.push(e);
        }
    }
    names
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn san(name: &str) -> Result<SanType, String> {
    match name.parse::<IpAddr>() {
        Ok(ip) => Ok(SanType::IpAddress(ip)),
        Err(_) => rcgen::Ia5String::try_from(name.to_string()).map(SanType::DnsName).map_err(|e| format!("{name}: {e}")),
    }
}

fn make(names: &[String]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut params = CertificateParams::default();
    params.subject_alt_names = names.iter().map(|n| san(n)).collect::<Result<_, _>>()?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "dexd");
    params.distinguished_name = dn;
    let start = time::OffsetDateTime::from_unix_timestamp(now() - 3600).map_err(|e| e.to_string())?;
    params.not_before = start;
    params.not_after = start + time::Duration::days(VALID_DAYS);
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok((cert.der().to_vec(), key.serialize_der()))
}

fn identity(cert: Vec<u8>, key: Vec<u8>, names: Vec<String>) -> Result<Identity, String> {
    let fingerprint = sha256::Hash::hash(&cert).to_byte_array().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)))
        .map_err(|e| e.to_string())?;
    // WebSocket upgrades need HTTP/1.1
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Identity { config: Arc::new(config), fingerprint, names })
}

/// Loads the certificate in `dir`, or makes a new one when there is none, it is damaged, or it no longer fits.
pub fn load_or_create(dir: &Path, names: Vec<String>) -> Result<Identity, String> {
    let (cp, kp, mp) = (dir.join(CERT), dir.join(KEY), dir.join(META));
    let kept = (|| -> Option<Identity> {
        let meta: Meta = serde_json::from_slice(&std::fs::read(&mp).ok()?).ok()?;
        let fits = meta.names == names && now() < meta.created + (VALID_DAYS - RENEW_BEFORE_DAYS) * 86_400 && meta.created <= now() + 86_400;
        fits.then_some(())?;
        identity(std::fs::read(&cp).ok()?, std::fs::read(&kp).ok()?, names.clone()).ok()
    })();
    if let Some(id) = kept {
        return Ok(id);
    }
    let (cert, key) = make(&names)?;
    // the key first, the file that says the certificate is current last
    write_private(&kp, &key).map_err(|e| format!("cannot save the certificate key: {e}"))?;
    write_private(&cp, &cert).map_err(|e| format!("cannot save the certificate: {e}"))?;
    let meta = serde_json::to_vec(&Meta { names: names.clone(), created: now() }).expect("meta serialises");
    write_private(&mp, &meta).map_err(|e| format!("cannot save the certificate notes: {e}"))?;
    identity(cert, key, names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_is_made_kept_and_replaced_when_the_names_change() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["192.168.1.20".to_string(), "127.0.0.1".to_string(), "localhost".to_string(), "phone-test.local".to_string()];
        let a = load_or_create(dir.path(), names.clone()).unwrap();
        assert_eq!(a.fingerprint.len(), 32 * 3 - 1);
        // the same names: the same certificate
        let b = load_or_create(dir.path(), names.clone()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        // new names: a new one
        let mut more = names.clone();
        more.push("10.0.0.5".into());
        assert_ne!(load_or_create(dir.path(), more).unwrap().fingerprint, a.fingerprint);
        // a damaged certificate is replaced, not trusted
        let before = load_or_create(dir.path(), names.clone()).unwrap().fingerprint;
        std::fs::write(dir.path().join(CERT), b"garbage").unwrap();
        let after = load_or_create(dir.path(), names.clone()).unwrap();
        assert_ne!(after.fingerprint, before);
        assert_eq!(load_or_create(dir.path(), names).unwrap().fingerprint, after.fingerprint, "and the new one is kept");
    }

    #[cfg(unix)]
    #[test]
    fn the_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        load_or_create(dir.path(), vec!["127.0.0.1".into()]).unwrap();
        for f in [CERT, KEY, META] {
            assert_eq!(std::fs::metadata(dir.path().join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
        }
    }

    #[test]
    fn names_cover_this_computer_and_what_the_owner_adds() {
        let n = default_names(&["Phone-Test.local".into(), " ".into(), "localhost".into()]);
        assert!(n.contains(&"127.0.0.1".to_string()) && n.contains(&"phone-test.local".to_string()));
        assert_eq!(n.iter().filter(|x| *x == "localhost").count(), 1, "no duplicates");
    }
}
