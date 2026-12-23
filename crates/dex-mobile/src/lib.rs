//! Rust core for the Flutter mobile app (`docs/spec/08-mobile-gateway.md`).
//!
//! Private keys, signing, and swap state live here on the phone. Gateways are treated as untrusted:
//! every funding/claim transaction must carry a valid Merkle inclusion proof against locally
//! verified block headers, and tips are cross-checked across multiple independent gateways by
//! default (or 1 when the user explicitly selects their own home gateway).

pub mod api;
pub mod backend;
pub mod chains;
pub mod outbox;
pub mod own;
pub mod peers;
pub mod ffi;
pub mod rpc_client;
pub mod swaps;
pub mod transport;
pub mod verify;

pub use api::{
    BuildPaymentRequest, CoinSummary, PaymentUtxoInput, SignedPaymentResult, SwapQuoteSummary,
    TipCheckResult, address_script_hex, build_signed_payment, check_tips_json, compute_quote_units,
    core_version, derive_change_address, derive_receive_address, encode_qr_rows, generate_wallet_words, supported_coins,
    validate_address, wallet_exists, wallet_save_new, wallet_unlock_words,
};

pub use backend::{GatewayChainBackend, GatewayClient, GatewayTxProof, GatewayUtxo};
pub use rpc_client::HttpGatewayClient;
pub use transport::{GatewaySwapTransport, MAX_CBOR_BYTES, RelaySender};
pub use verify::{GatewayTip, ProofError, TipAgreement, VerifiedTx, check_tip_agreement, verify_tx_proof};
