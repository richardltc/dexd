//! The node's network identity: an ed25519 key kept in `p2p.key`, owner-only, created on first run and never
//! overwritten. It is not derived from the wallet.

use crate::NetError;
use libp2p::identity::Keypair;
use std::io::Write;
use std::path::Path;

pub fn load_or_create_key(path: &Path) -> Result<Keypair, NetError> {
    let err = |e: &dyn std::fmt::Display| NetError::Start(format!("identity file {}: {e}", path.display()));
    match std::fs::read(path) {
        Ok(bytes) => Keypair::from_protobuf_encoding(&bytes).map_err(|e| err(&format!("damaged ({e}); move it away to make a new identity"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = Keypair::generate_ed25519();
            let bytes = key.to_protobuf_encoding().map_err(|e| err(&e))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| err(&e))?;
            }
            // written to a temporary file first and linked into place, so an existing key is never replaced
            let tmp = path.with_extension("key.tmp");
            let _ = std::fs::remove_file(&tmp);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            let mut f = opts.open(&tmp).map_err(|e| err(&e))?;
            f.write_all(&bytes).and_then(|_| f.sync_all()).map_err(|e| err(&e))?;
            // Android refuses apps hard links; `rename` is atomic too, and there was no file here a moment ago (one app
            // process is the only writer)
            #[cfg(target_os = "android")]
            std::fs::rename(&tmp, path).map_err(|e| err(&e))?;
            #[cfg(not(target_os = "android"))]
            std::fs::hard_link(&tmp, path).map_err(|e| err(&e))?;
            let _ = std::fs::remove_file(&tmp);
            Ok(key)
        }
        Err(e) => Err(err(&e)),
    }
}
