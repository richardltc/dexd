//! Runs a real coin daemon (litecoind, reddcoind, divid) on regtest in a scratch folder, with no peers and
//! its own ports, and talks to it over JSON-RPC. Used only by tests; the folder is deleted afterwards.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

pub struct Node {
    child: Child,
    pub rpc_port: u16,
    pub p2p_port: u16,
    dir: PathBuf,
}

impl Node {
    /// Starts `binary` on regtest. RPC listens on `port` and the peer-to-peer port is `port + 1`, both on
    /// 127.0.0.1. `extra` are added to the command line (for example `-disablewallet`, or `-listen=1 -bind=127.0.0.1`
    /// when the test connects to the peer-to-peer port; Bitcoin Core refuses `-bind` together with `-listen=0`).
    pub fn start(binary: &str, tag: &str, port: u16, extra: &[&str]) -> Node {
        let dir = std::env::temp_dir().join(format!("dex-regtest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = Command::new(binary)
            .args(["-regtest", "-dnsseed=0", "-discover=0", "-connect=0", "-server=1", "-txindex=1", "-rpcuser=t", "-rpcpassword=t", "-rpcbind=127.0.0.1", "-rpcallowip=127.0.0.1"])
            .arg(format!("-datadir={}", dir.display()))
            .arg(format!("-port={}", port + 1))
            .arg(format!("-rpcport={port}"))
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start {binary}: {e}"));
        let node = Node { child, rpc_port: port, p2p_port: port + 1, dir };
        for _ in 0..120 {
            if node.try_rpc("getblockcount", json!([])).is_ok() {
                return node;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        panic!("{binary} did not start");
    }

    /// The daemon's data folder (its `regtest/debug.log` is useful when a test fails).
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    pub fn try_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({"jsonrpc": "1.0", "id": 1, "method": method, "params": params}).to_string();
        let mut s = TcpStream::connect(("127.0.0.1", self.rpc_port)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(120))).ok();
        write!(s, "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", b64(b"t:t"), body.len(), body).map_err(|e| e.to_string())?;
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&resp);
        let start = text.find("\r\n\r\n").ok_or("no HTTP body")? + 4;
        let v: Value = serde_json::from_str(&text[start..]).map_err(|e| format!("{e}: {}", &text[start..]))?;
        if !v["error"].is_null() {
            return Err(v["error"]["message"].as_str().unwrap_or("error").to_string());
        }
        Ok(v["result"].clone())
    }

    pub fn rpc(&self, method: &str, params: Value) -> Value {
        self.try_rpc(method, params).unwrap_or_else(|e| panic!("{method}: {e}"))
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.try_rpc("stop", json!([]));
        std::thread::sleep(Duration::from_millis(800));
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
