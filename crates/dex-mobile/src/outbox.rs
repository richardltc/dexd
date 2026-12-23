//! Payments the app signed before its wallet became dexd's (up to December 2026). They were kept in a file per coin; they
//! are handed to dexd, which holds their coins back and sends them again until a block has them.

use std::path::Path;

use dex_chain::{ChainParams, Tx};
use serde::Deserialize;

#[derive(Deserialize)]
struct Sent {
    tx_raw: String,
}

/// The payments in the old file, if there is one. One that cannot be read is an error, never "none": its coins could be
/// spent a second time.
pub fn load(dir: &Path, p: &ChainParams) -> Result<Vec<Tx>, String> {
    let why = |e: String| format!("a payment sent earlier cannot be read ({e}), so the wallet is not opened: its coins could be spent twice. Please report this");
    let bytes = match std::fs::read(file(dir, p)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(why(e.to_string())),
    };
    let list: Vec<Sent> = serde_json::from_slice(&bytes).map_err(|e| why(e.to_string()))?;
    list.iter()
        .map(|s| {
            let raw = hex::decode(&s.tx_raw).map_err(|e| why(e.to_string()))?;
            match Tx::parse(&raw, p) {
                Ok((tx, used)) if used == raw.len() => Ok(tx),
                _ => Err(why("it is not a transaction".into())),
            }
        })
        .collect()
}

/// Call once dexd has saved them. The file is kept under another name.
pub fn done(dir: &Path, p: &ChainParams) {
    let path = file(dir, p);
    let _ = std::fs::rename(&path, path.with_extension("moved"));
}

fn file(dir: &Path, p: &ChainParams) -> std::path::PathBuf {
    dir.join(format!("outbox-{}-{}.json", p.coin.ticker(), p.network.name()))
}
