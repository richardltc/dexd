//! The shapes the pairing and device methods answer with (the logic is in `dex-rpc`, which owns the connections).

use serde::Serialize;

/// A paired device as shown to its owner. It never holds the device's token.
#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    /// Pass this to `devices.revoke`.
    pub id: String,
    pub name: String,
    /// `view` or `full`.
    pub role: String,
    /// Unix time.
    pub created_at: u64,
    /// Unix time the device last made a request (updated about once a minute).
    pub last_seen: u64,
}

/// A request from a phone that waits for the owner at this computer.
#[derive(Clone, Debug, Serialize)]
pub struct PendingPair {
    /// Pass this to `pair.approve` or `pair.reject`.
    pub id: String,
    /// The name the device gave itself. Check it is the device you are pairing.
    pub name: String,
    pub role: String,
    pub expires_in_secs: u64,
}

/// A one-time pairing code.
#[derive(Clone, Debug, Serialize)]
pub struct PairOffer {
    /// Give this to the device (it is also what the QR code holds). It works once.
    pub code: String,
    pub role: String,
    pub expires_in_secs: u64,
    /// The address to open on the device (a link with the code in it, for a QR code). Only when the network listener is on.
    pub url: Option<String>,
    /// SHA-256 fingerprint of the certificate that address uses, so a client can check it is talking to this dexd.
    pub fingerprint: Option<String>,
    /// The link as a QR code: one string per row, `1` dark and `0` light (no margin). For front ends that draw it.
    pub qr: Option<Vec<String>>,
}
