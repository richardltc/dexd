//! Lightweight HTTP JSON-RPC client connecting `dex-mobile` to a live `dex-gateway` server.
//!
//! Implements both `GatewayClient` (for `GatewayChainBackend`) and `RelaySender` (for
//! `GatewaySwapTransport`) with zero extra HTTP client dependencies.

use std::net::SocketAddr;

use async_trait::async_trait;
use bitcoin::ScriptBuf;
use dex_chain::params::{Hash32, params};
use dex_chain::{OutPoint, Tx, Txid};
use dex_spv::SpvError;
use dex_spv::header::BlockHeader;
use dex_spv::wire::Cursor;
use dex_types::{CoinId, Network};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::backend::{GatewayClient, GatewayTxProof, GatewayUtxo};
use super::transport::RelaySender;

/// HTTP JSON-RPC client targeting a single `dex-gateway` endpoint.
pub struct HttpGatewayClient {
    name: String,
    addr: SocketAddr,
    network: Network,
}

impl HttpGatewayClient {
    pub fn new(name: impl Into<String>, addr: SocketAddr, network: Network) -> Self {
        Self { name: name.into(), addr, network }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        })
        .to_string();
        let mut stream = TcpStream::connect(self.addr).await.map_err(|e| format!("connect {}: {e}", self.addr))?;
        let req = format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.addr,
            body.len()
        );
        stream.write_all(req.as_bytes()).await.map_err(|e| format!("write: {e}"))?;
        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.map_err(|e| format!("read: {e}"))?;
        let (_, json_body) = resp.split_once("\r\n\r\n").ok_or_else(|| "malformed HTTP response".to_string())?;
        let val: Value = serde_json::from_str(json_body).map_err(|e| format!("invalid JSON: {e}"))?;
        if let Some(err) = val.get("error") {
            return Err(err.to_string());
        }
        val.get("result").cloned().ok_or_else(|| "missing JSON-RPC result".to_string())
    }
}

fn parse_hash32(val: Option<&Value>) -> Result<Hash32, SpvError> {
    let s = val.and_then(Value::as_str).ok_or_else(|| SpvError::Invalid("missing hex hash".into()))?;
    let bytes = hex::decode(s).map_err(|_| SpvError::Invalid("invalid hex hash".into()))?;
    bytes.try_into().map_err(|_| SpvError::Invalid("hash must be 32 bytes".into()))
}

fn parse_proof(val: &Value) -> Result<GatewayTxProof, SpvError> {
    let tx_raw_hex = val.get("tx_raw").and_then(Value::as_str).ok_or_else(|| SpvError::Invalid("missing tx_raw".into()))?;
    let tx_raw = hex::decode(tx_raw_hex).map_err(|_| SpvError::Invalid("invalid tx_raw hex".into()))?;
    let height = val.get("height").and_then(Value::as_u64).ok_or_else(|| SpvError::Invalid("missing height".into()))? as u32;
    let tx_index = val.get("tx_index").and_then(Value::as_u64).ok_or_else(|| SpvError::Invalid("missing tx_index".into()))? as u32;
    let branch_arr = val
        .get("merkle_branch")
        .and_then(Value::as_array)
        .ok_or_else(|| SpvError::Invalid("missing merkle_branch".into()))?;
    let mut merkle_branch = Vec::with_capacity(branch_arr.len());
    for item in branch_arr {
        merkle_branch.push(parse_hash32(Some(item))?);
    }
    Ok(GatewayTxProof { tx_raw, height, tx_index, merkle_branch })
}

#[async_trait]
impl GatewayClient for HttpGatewayClient {
    fn name(&self) -> &str {
        &self.name
    }

    async fn tip(&self, coin: CoinId) -> Result<Option<(u32, BlockHeader)>, SpvError> {
        let p = params(coin, self.network).ok_or_else(|| SpvError::Invalid("unsupported coin".into()))?;
        let res = self.call("chain.tip", json!({ "coin": coin.ticker() })).await.map_err(SpvError::Invalid)?;
        if res.is_null() {
            return Ok(None);
        }
        let height = res.get("height").and_then(Value::as_u64).ok_or_else(|| SpvError::Invalid("missing tip height".into()))? as u32;
        let hdrs = self
            .call("chain.headers", json!({ "coin": coin.ticker(), "from_height": height, "count": 1 }))
            .await
            .map_err(SpvError::Invalid)?;
        let hdr_hex = hdrs
            .get("headers")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .ok_or_else(|| SpvError::Invalid("missing tip header bytes".into()))?;
        let raw = hex::decode(hdr_hex).map_err(|_| SpvError::Invalid("invalid header hex".into()))?;
        let mut cur = Cursor::new(&raw);
        let hdr = BlockHeader::parse(&mut cur, p)?;
        Ok(Some((height, hdr)))
    }

    async fn utxos(&self, coin: CoinId, scripts: &[ScriptBuf]) -> Result<Vec<GatewayUtxo>, SpvError> {
        let script_hex: Vec<String> = scripts.iter().map(|s| hex::encode(s.as_bytes())).collect();
        let res = self
            .call("chain.utxos", json!({ "coin": coin.ticker(), "scripts": script_hex }))
            .await
            .map_err(SpvError::Invalid)?;
        let arr = res.get("utxos").and_then(Value::as_array).ok_or_else(|| SpvError::Invalid("missing utxos array".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let vout = item.get("vout").and_then(Value::as_u64).ok_or_else(|| SpvError::Invalid("missing vout".into()))? as u32;
            let coinbase = item.get("coinbase").and_then(Value::as_bool).unwrap_or(false);
            let proof_val = item.get("proof").ok_or_else(|| SpvError::Invalid("missing proof".into()))?;
            out.push(GatewayUtxo { vout, coinbase, proof: parse_proof(proof_val)? });
        }
        Ok(out)
    }

    async fn spend_of(&self, coin: CoinId, outpoint: &OutPoint) -> Result<Option<GatewayTxProof>, SpvError> {
        let res = self
            .call("chain.spend_of", json!({ "coin": coin.ticker(), "txid": hex::encode(outpoint.txid.0), "vout": outpoint.vout }))
            .await
            .map_err(SpvError::Invalid)?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(Some(parse_proof(&res)?))
    }

    async fn broadcast(&self, coin: CoinId, tx: &Tx) -> Result<Txid, SpvError> {
        let p = params(coin, self.network).ok_or_else(|| SpvError::Invalid("unsupported coin".into()))?;
        let res = self
            .call("chain.broadcast", json!({ "coin": coin.ticker(), "tx_raw": hex::encode(tx.serialize(p)) }))
            .await
            .map_err(SpvError::Invalid)?;
        Ok(Txid(parse_hash32(res.get("txid"))?))
    }
}

#[async_trait]
impl RelaySender for HttpGatewayClient {
    async fn send_cbor(&self, sender: &str, swap_id: &[u8; 32], cbor: &[u8]) -> Result<(), String> {
        self.call(
            "relay.send",
            json!({
                "sender": sender,
                "swap_id": hex::encode(swap_id),
                "cbor_hex": hex::encode(cbor),
            }),
        )
        .await
        .map(|_| ())
    }
}
