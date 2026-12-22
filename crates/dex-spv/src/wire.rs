//! The Bitcoin-style peer-to-peer wire format shared by LTC, RDD and DIVI: message framing and the
//! few payloads the light client needs.

use crate::error::SpvError;
use bitcoin::hashes::{Hash, sha256d};
use dex_chain::ChainParams;
use dex_chain::params::Hash32;
use tokio::io::{AsyncRead, AsyncReadExt};

/// Largest payload accepted. Blocks are at most about 4 MB (LTC allows more with witness data).
pub const MAX_PAYLOAD: usize = 8_000_000;
pub const MSG_TX: u32 = 1;
pub const MSG_BLOCK: u32 = 2;
/// A `getdata` type answered with `merkleblock`: the header and a partial merkle tree (BIP37).
pub const MSG_FILTERED_BLOCK: u32 = 3;
/// Service bits (docs/chains/*.md).
pub const NODE_NETWORK: u64 = 1;
pub const NODE_BLOOM: u64 = 1 << 2;
pub const NODE_COMPACT_FILTERS: u64 = 1 << 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub command: String,
    pub payload: Vec<u8>,
}

fn checksum(payload: &[u8]) -> [u8; 4] {
    let h = sha256d::Hash::hash(payload).to_byte_array();
    [h[0], h[1], h[2], h[3]]
}

/// A full message ready to send: magic, 12-byte command, length, checksum, payload.
pub fn frame(magic: [u8; 4], command: &str, payload: &[u8]) -> Vec<u8> {
    assert!(command.len() <= 12 && command.is_ascii(), "bad command name");
    let mut out = Vec::with_capacity(24 + payload.len());
    out.extend_from_slice(&magic);
    let mut cmd = [0u8; 12];
    cmd[..command.len()].copy_from_slice(command.as_bytes());
    out.extend_from_slice(&cmd);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(payload));
    out.extend_from_slice(payload);
    out
}

/// Reads one message, checking magic, size and checksum.
pub async fn read_message<R: AsyncRead + Unpin>(r: &mut R, magic: [u8; 4]) -> Result<Message, SpvError> {
    let mut h = [0u8; 24];
    read_exact(r, &mut h).await?;
    if h[..4] != magic {
        return Err(SpvError::BadMagic);
    }
    let cmd = &h[4..16];
    let end = cmd.iter().position(|&b| b == 0).unwrap_or(12);
    if cmd[end..].iter().any(|&b| b != 0) || !cmd[..end].iter().all(|b| b.is_ascii_graphic()) {
        return Err(SpvError::Malformed("bad command name"));
    }
    let command = String::from_utf8_lossy(&cmd[..end]).into_owned();
    let len = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(SpvError::TooLarge(len));
    }
    let mut payload = vec![0u8; len];
    read_exact(r, &mut payload).await?;
    if checksum(&payload) != h[20..24] {
        return Err(SpvError::BadChecksum);
    }
    Ok(Message { command, payload })
}

async fn read_exact<R: AsyncRead + Unpin>(r: &mut R, buf: &mut [u8]) -> Result<(), SpvError> {
    match r.read_exact(buf).await {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(SpvError::Closed),
        Err(e) => Err(SpvError::Io(e)),
    }
}

/// A bounds-checked reader over a payload.
pub struct Cursor<'a> {
    b: &'a [u8],
    pub pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Cursor { b, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.b.len() - self.pos
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], SpvError> {
        if n > self.remaining() {
            return Err(SpvError::Malformed("message ends early"));
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, SpvError> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32, SpvError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> Result<i32, SpvError> {
        Ok(self.u32()? as i32)
    }
    pub fn u64(&mut self) -> Result<u64, SpvError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn hash(&mut self) -> Result<Hash32, SpvError> {
        Ok(self.take(32)?.try_into().unwrap())
    }
    /// A canonical varint used as a count: must not claim more items than `min_item_size` allows for the bytes left.
    pub fn count(&mut self, min_item_size: usize) -> Result<usize, SpvError> {
        let n = self.varint()?;
        if n > (self.remaining() / min_item_size.max(1)) as u64 {
            return Err(SpvError::Malformed("a count is larger than the data"));
        }
        Ok(n as usize)
    }
    pub fn varint(&mut self) -> Result<u64, SpvError> {
        let first = self.u8()?;
        let (v, min) = match first {
            0xfd => (u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as u64, 0xfd),
            0xfe => (u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as u64, 0x1_0000),
            0xff => (u64::from_le_bytes(self.take(8)?.try_into().unwrap()), 0x1_0000_0000),
            n => (n as u64, 0),
        };
        if v < min {
            return Err(SpvError::Malformed("non-canonical length"));
        }
        Ok(v)
    }
}

pub fn put_varint(out: &mut Vec<u8>, n: u64) {
    match n {
        0..=0xfc => out.push(n as u8),
        0xfd..=0xffff => {
            out.push(0xfd);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(0xfe);
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        _ => {
            out.push(0xff);
            out.extend_from_slice(&n.to_le_bytes());
        }
    }
}

fn net_addr(out: &mut Vec<u8>) {
    out.extend_from_slice(&0u64.to_le_bytes()); // services
    out.extend_from_slice(&[0u8; 10]);
    out.extend_from_slice(&[0xff, 0xff, 0, 0, 0, 0]); // IPv4-mapped 0.0.0.0
    out.extend_from_slice(&0u16.to_be_bytes());
}

/// Our `version` message: no services offered, nothing about us revealed. `relay` asks the peer to announce the
/// transactions it sees (only the mempool watcher does).
pub fn version_payload(p: &ChainParams, nonce: u64, now: i64, user_agent: &str, relay: bool) -> Vec<u8> {
    let mut o = Vec::with_capacity(100);
    o.extend_from_slice(&(p.protocol_version as i32).to_le_bytes());
    o.extend_from_slice(&0u64.to_le_bytes());
    o.extend_from_slice(&now.to_le_bytes());
    net_addr(&mut o);
    net_addr(&mut o);
    o.extend_from_slice(&nonce.to_le_bytes());
    put_varint(&mut o, user_agent.len() as u64);
    o.extend_from_slice(user_agent.as_bytes());
    o.extend_from_slice(&0i32.to_le_bytes()); // start height
    o.push(u8::from(relay));
    o
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVersion {
    pub version: i32,
    pub services: u64,
    pub user_agent: String,
    pub start_height: i32,
    pub nonce: u64,
    /// The peer's own clock when it sent `version` (Unix seconds).
    pub timestamp: i64,
}

pub fn parse_version(payload: &[u8]) -> Result<RemoteVersion, SpvError> {
    let mut c = Cursor::new(payload);
    let version = c.i32()?;
    let services = c.u64()?;
    let timestamp = i64::from_le_bytes(c.take(8)?.try_into().map_err(|_| SpvError::Malformed("timestamp"))?);
    c.take(26)?; // addr_recv
    c.take(26)?; // addr_from
    let nonce = c.u64()?;
    let n = c.varint()? as usize;
    if n > 256 {
        return Err(SpvError::Malformed("user agent too long"));
    }
    let user_agent = String::from_utf8_lossy(c.take(n)?).into_owned();
    let start_height = c.i32()?;
    Ok(RemoteVersion { version, services, user_agent, start_height, nonce, timestamp })
}

pub fn getheaders_payload(version: u32, locator: &[Hash32], stop: &Hash32) -> Vec<u8> {
    let mut o = Vec::with_capacity(40 + 32 * locator.len());
    o.extend_from_slice(&version.to_le_bytes());
    put_varint(&mut o, locator.len() as u64);
    for h in locator {
        o.extend_from_slice(h);
    }
    o.extend_from_slice(stop);
    o
}

/// A `filterload` payload for a BIP37 filter that matches nothing, so it says nothing about any wallet: one empty
/// byte, one hash function, no tweak, never updated.
pub fn empty_filter_payload() -> Vec<u8> {
    vec![1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
}

pub fn inv_payload(items: &[(u32, Hash32)]) -> Vec<u8> {
    let mut o = Vec::with_capacity(1 + 36 * items.len());
    put_varint(&mut o, items.len() as u64);
    for (t, h) in items {
        o.extend_from_slice(&t.to_le_bytes());
        o.extend_from_slice(h);
    }
    o
}

/// Inventory items; the high flag bits (witness) are cleared so only the base type remains.
pub fn parse_inv(payload: &[u8]) -> Result<Vec<(u32, Hash32)>, SpvError> {
    let mut c = Cursor::new(payload);
    let n = c.count(36)?;
    if n > 50_000 {
        return Err(SpvError::Malformed("too many inventory items"));
    }
    (0..n).map(|_| Ok((c.u32()? & 0x3fff_ffff, c.hash()?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_chain::params;
    use dex_types::{CoinId, Network};

    const MAGIC: [u8; 4] = [0xfa, 0xbf, 0xb5, 0xda];

    #[tokio::test]
    async fn frame_round_trips() {
        let bytes = frame(MAGIC, "ping", &[1, 2, 3, 4, 5, 6, 7, 8]);
        let m = read_message(&mut &bytes[..], MAGIC).await.unwrap();
        assert_eq!(m, Message { command: "ping".into(), payload: vec![1, 2, 3, 4, 5, 6, 7, 8] });
        let empty = frame(MAGIC, "verack", &[]);
        assert_eq!(&empty[20..24], &[0x5d, 0xf6, 0xe0, 0xe2], "checksum of an empty payload is the well-known 5df6e0e2");
        assert_eq!(read_message(&mut &empty[..], MAGIC).await.unwrap().command, "verack");
    }

    #[tokio::test]
    async fn bad_frames_are_refused() {
        let good = frame(MAGIC, "ping", &[0; 8]);
        assert!(matches!(read_message(&mut &good[..], [0, 0, 0, 0]).await, Err(SpvError::BadMagic)));
        let mut bad_sum = good.clone();
        bad_sum[20] ^= 1;
        assert!(matches!(read_message(&mut &bad_sum[..], MAGIC).await, Err(SpvError::BadChecksum)));
        let mut huge = good.clone();
        huge[16..20].copy_from_slice(&(MAX_PAYLOAD as u32 + 1).to_le_bytes());
        assert!(matches!(read_message(&mut &huge[..], MAGIC).await, Err(SpvError::TooLarge(_))));
        assert!(matches!(read_message(&mut &good[..30], MAGIC).await, Err(SpvError::Closed)));
        let mut junk_cmd = good.clone();
        junk_cmd[4] = 0;
        junk_cmd[5] = b'x';
        assert!(matches!(read_message(&mut &junk_cmd[..], MAGIC).await, Err(SpvError::Malformed(_))));
    }

    #[test]
    fn version_round_trips() {
        let p = params(CoinId::Ltc, Network::Regtest).unwrap();
        let v = parse_version(&version_payload(p, 42, 1_700_000_000, "/dexd:0.1/", false)).unwrap();
        assert_eq!(v, RemoteVersion { version: 70017, services: 0, user_agent: "/dexd:0.1/".into(), start_height: 0, nonce: 42, timestamp: 1_700_000_000 });
        assert!(parse_version(&[0u8; 20]).is_err());
    }

    #[test]
    fn varints_are_canonical() {
        for n in [0u64, 0xfc, 0xfd, 0xffff, 0x1_0000, 0xffff_ffff, 0x1_0000_0000, u64::MAX] {
            let mut b = Vec::new();
            put_varint(&mut b, n);
            assert_eq!(Cursor::new(&b).varint().unwrap(), n);
        }
        assert!(Cursor::new(&[0xfd, 0x10, 0x00]).varint().is_err(), "0x10 must use one byte");
        assert!(Cursor::new(&[0xfe, 0xff, 0xff, 0, 0]).varint().is_err());
    }

    #[test]
    fn counts_cannot_exceed_the_data() {
        let mut b = Vec::new();
        put_varint(&mut b, 1_000_000);
        assert!(Cursor::new(&b).count(36).is_err(), "a lying count must not allocate");
        assert!(parse_inv(&b).is_err());
        let inv = inv_payload(&[(MSG_BLOCK, [7; 32]), (MSG_TX | 0x4000_0000, [8; 32])]);
        assert_eq!(parse_inv(&inv).unwrap(), vec![(MSG_BLOCK, [7; 32]), (MSG_TX, [8; 32])]);
    }
}
