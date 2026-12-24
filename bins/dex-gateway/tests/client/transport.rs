//! `SwapTransport` implementation for mobile clients relaying v1 CBOR swap messages through
//! one or more `dex-gateway` instances.

use std::sync::Arc;

use async_trait::async_trait;
use dex_swap::SwapMessage;
use dex_swap::exec::SwapTransport;
use dex_swap::msg::encode;

/// Maximum CBOR swap message size allowed on the relay (`docs/protocol.md`).
pub const MAX_CBOR_BYTES: usize = 64 * 1024;

/// Transport boundary for delivering an encoded v1 CBOR swap message to a single gateway relay.
#[async_trait]
pub trait RelaySender: Send + Sync {
    async fn send_cbor(&self, sender: &str, swap_id: &[u8; 32], cbor: &[u8]) -> Result<(), String>;
}

/// `SwapTransport` that encodes `SwapMessage` into v1 CBOR and fans out to configured relays.
pub struct GatewaySwapTransport {
    sender_id: String,
    relays: Vec<Arc<dyn RelaySender>>,
}

impl GatewaySwapTransport {
    pub fn new(sender_id: impl Into<String>, relays: Vec<Arc<dyn RelaySender>>) -> Self {
        Self { sender_id: sender_id.into(), relays }
    }
}

#[async_trait]
impl SwapTransport for GatewaySwapTransport {
    async fn send(&self, swap_id: &[u8; 32], msg: SwapMessage) {
        let Ok(cbor) = encode(&msg) else {
            return;
        };
        if cbor.len() > MAX_CBOR_BYTES {
            return;
        }
        // Best-effort fan-out across all configured gateways (swap safety never relies on messages).
        for relay in &self.relays {
            let _ = relay.send_cbor(&self.sender_id, swap_id, &cbor).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_swap::msg::decode;
    use tokio::sync::Mutex;

    struct RecordingRelay {
        seen: Mutex<Vec<(String, [u8; 32], Vec<u8>)>>,
        fail: bool,
    }

    #[async_trait]
    impl RelaySender for RecordingRelay {
        async fn send_cbor(&self, sender: &str, swap_id: &[u8; 32], cbor: &[u8]) -> Result<(), String> {
            if self.fail {
                return Err("offline".into());
            }
            self.seen.lock().await.push((sender.to_string(), *swap_id, cbor.to_vec()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn encodes_v1_cbor_and_survives_offline_relay() {
        let offline = Arc::new(RecordingRelay { seen: Mutex::new(Vec::new()), fail: true });
        let online = Arc::new(RecordingRelay { seen: Mutex::new(Vec::new()), fail: false });
        let transport = GatewaySwapTransport::new("phone-1", vec![offline, online.clone()]);

        let swap_id = [0xab; 32];
        let msg = SwapMessage::Ack { swap_id };
        transport.send(&swap_id, msg.clone()).await;

        let captured = online.seen.lock().await;
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].0, "phone-1");
        assert_eq!(captured[0].1, swap_id);
        assert_eq!(decode(&captured[0].2).expect("valid v1 CBOR"), msg);
    }
}
