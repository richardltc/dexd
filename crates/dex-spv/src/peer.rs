//! One connection to one peer of a coin's own network.

use crate::error::SpvError;
use crate::header::{Block, BlockHeader, parse_headers};
use crate::filter::FilterHashes;
use crate::wire::{self, Message, MSG_BLOCK, MSG_FILTERED_BLOCK, MSG_TX, NODE_BLOOM, NODE_NETWORK, RemoteVersion};
use dex_chain::params::Hash32;
use dex_chain::{ChainParams, Tx};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

const USER_AGENT: &str = "/dexd:0.1/";

#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub addr: SocketAddr,
    pub version: i32,
    pub services: u64,
    pub user_agent: String,
    pub start_height: i32,
    /// The peer's clock minus ours, in seconds, when it greeted us (positive: its clock is ahead of ours).
    pub time_offset: i64,
}

impl PeerInfo {
    pub fn serves_blocks(&self) -> bool {
        self.services & NODE_NETWORK != 0
    }
    pub fn serves_compact_filters(&self) -> bool {
        self.services & wire::NODE_COMPACT_FILTERS != 0
    }
}

/// `getcfheaders` and `getcfilters` carry the same: filter type 0 (basic), the first height, the last block.
fn filter_request(start: u32, stop: Hash32) -> Vec<u8> {
    let mut p = vec![0u8];
    p.extend_from_slice(&start.to_le_bytes());
    p.extend_from_slice(&stop);
    p
}

pub struct Peer {
    stream: TcpStream,
    params: &'static ChainParams,
    pub info: PeerInfo,
    wait: Duration,
    /// The `getheaders`/`inv`/... messages that arrived while we waited for something else.
    pub inbox: Vec<Message>,
    /// How far this connection has got with asking for blocks without their transactions.
    filter: Filter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    NotSent,
    Loaded,
    /// The peer did not answer a filtered request: ask it for whole blocks.
    Unanswered,
}

/// A whole request (a handshake, headers, a block, a download of blocks) may take this many times the per-message time
/// limit in all. Each message has its own limit, but a peer that keeps sending other messages (pings, announcements)
/// would otherwise keep a request waiting for ever.
const DEADLINE_FACTOR: u32 = 4;
/// The handshake's per-message limit counts at most this much towards its overall deadline (the mempool watcher waits
/// 10 minutes for each message, but must not wait 40 for a greeting).
const HANDSHAKE_STEP_MAX: Duration = Duration::from_secs(20);
/// Most announcements kept for later while waiting for something else; the oldest go first.
const MAX_INBOX: usize = 1000;

impl Peer {
    /// Connects and completes the version handshake. Every step has a timeout.
    pub async fn connect(addr: SocketAddr, params: &'static ChainParams, wait: Duration) -> Result<Peer, SpvError> {
        Peer::connect_with(addr, params, wait, false).await
    }

    /// Like `connect`; with `relay` the peer also announces the transactions it sees.
    pub async fn connect_with(addr: SocketAddr, params: &'static ChainParams, wait: Duration, relay: bool) -> Result<Peer, SpvError> {
        let stream = timeout(wait, TcpStream::connect(addr)).await.map_err(|_| SpvError::Timeout("connecting"))??;
        stream.set_nodelay(true).ok();
        let mut peer = Peer {
            stream,
            params,
            info: PeerInfo { addr, version: 0, services: 0, user_agent: String::new(), start_height: 0, time_offset: 0 },
            wait,
            inbox: Vec::new(),
            filter: Filter::NotSent,
        };
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).map_err(|e| SpvError::Handshake(format!("no OS randomness: {e}")))?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let our_nonce = u64::from_le_bytes(nonce);
        peer.send("version", &wire::version_payload(params, our_nonce, now, USER_AGENT, relay)).await?;
        let limit = wait.min(HANDSHAKE_STEP_MAX).saturating_mul(DEADLINE_FACTOR);
        let v = timeout(limit, peer.handshake(our_nonce)).await.map_err(|_| SpvError::Timeout("handshake (the peer kept the connection busy but did not greet us)"))??;
        let seen = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        peer.info = PeerInfo { addr, version: v.version, services: v.services, user_agent: v.user_agent, start_height: v.start_height, time_offset: v.timestamp.saturating_sub(seen) };
        Ok(peer)
    }

    /// Changes the time limit for each message from now on.
    pub fn set_wait(&mut self, wait: Duration) {
        self.wait = wait;
    }

    /// Waits for the peer's `version` and `verack`, answering its `version` and pings.
    async fn handshake(&mut self, our_nonce: u64) -> Result<RemoteVersion, SpvError> {
        let peer = self;
        let (mut remote, mut got_verack): (Option<RemoteVersion>, bool) = (None, false);
        while remote.is_none() || !got_verack {
            let m = peer.read("handshake").await?;
            match m.command.as_str() {
                "version" => {
                    let v = wire::parse_version(&m.payload)?;
                    if v.nonce == our_nonce {
                        return Err(SpvError::Handshake("connected to ourselves".into()));
                    }
                    peer.send("verack", &[]).await?;
                    remote = Some(v);
                }
                "verack" => got_verack = true,
                "ping" => peer.send("pong", &m.payload).await?,
                // feature announcements (wtxidrelay, sendaddrv2, sendheaders, feefilter, ...) are optional: ignore them
                _ => {}
            }
        }
        Ok(remote.expect("set above"))
    }

    pub async fn send(&mut self, command: &str, payload: &[u8]) -> Result<(), SpvError> {
        tracing::trace!(peer = %self.info.addr, "-> {command} ({} bytes)", payload.len());
        let bytes = wire::frame(self.params.magic, command, payload);
        timeout(self.wait, self.stream.write_all(&bytes)).await.map_err(|_| SpvError::Timeout("sending"))??;
        Ok(())
    }

    async fn read(&mut self, what: &'static str) -> Result<Message, SpvError> {
        let m = timeout(self.wait, wire::read_message(&mut self.stream, self.params.magic)).await.map_err(|_| SpvError::Timeout(what))??;
        tracing::trace!(peer = %self.info.addr, "<- {} ({} bytes)", m.command, m.payload.len());
        Ok(m)
    }

    /// Next message of interest: answers `ping` itself and skips chatter we never use.
    async fn next(&mut self, what: &'static str) -> Result<Message, SpvError> {
        loop {
            let m = self.read(what).await?;
            match m.command.as_str() {
                "ping" => self.send("pong", &m.payload).await?,
                "addr" | "addrv2" | "feefilter" | "sendheaders" | "sendcmpct" | "alert" | "pong" | "reject" | "getaddr" => {}
                _ => return Ok(m),
            }
        }
    }

    /// The next message that matters, waiting at most the connection's time limit.
    /// Keeps a message for `receive` later, dropping the oldest once `MAX_INBOX` are waiting.
    fn keep(&mut self, m: Message) {
        if self.inbox.len() >= MAX_INBOX {
            self.inbox.remove(0);
        }
        self.inbox.push(m);
    }

    pub async fn receive(&mut self) -> Result<Message, SpvError> {
        if !self.inbox.is_empty() {
            return Ok(self.inbox.remove(0));
        }
        self.next("a message").await
    }

    /// Asks for transactions by id.
    pub async fn request_txs(&mut self, ids: &[Hash32]) -> Result<(), SpvError> {
        let items: Vec<(u32, Hash32)> = ids.iter().map(|id| (MSG_TX, *id)).collect();
        self.send("getdata", &wire::inv_payload(&items)).await
    }

    /// The filter hashes of the blocks from `start` to `stop` (BIP157 basic filters).
    pub async fn get_filter_hashes(&mut self, start: u32, stop: Hash32, count: usize) -> Result<FilterHashes, SpvError> {
        let limit = self.wait.saturating_mul(DEADLINE_FACTOR);
        timeout(limit, self.get_filter_hashes_inner(start, stop, count)).await.map_err(|_| SpvError::Timeout("filter headers"))?
    }

    async fn get_filter_hashes_inner(&mut self, start: u32, stop: Hash32, count: usize) -> Result<FilterHashes, SpvError> {
        self.send("getcfheaders", &filter_request(start, stop)).await?;
        loop {
            let m = self.next("filter headers").await?;
            match m.command.as_str() {
                "cfheaders" => {
                    let mut c = wire::Cursor::new(&m.payload);
                    if c.u8()? != 0 || c.hash()? != stop {
                        continue; // an answer to an earlier, abandoned request
                    }
                    let previous_header = c.hash()?;
                    let n = c.count(32)?;
                    if n != count {
                        return Err(SpvError::Invalid("the peer sent the wrong number of filter headers".into()));
                    }
                    let hashes = (0..n).map(|_| c.hash()).collect::<Result<_, _>>()?;
                    return Ok(FilterHashes { previous_header, hashes });
                }
                "inv" => self.keep(m),
                _ => {}
            }
        }
    }

    /// The filters of `blocks`, which start at height `start`, in their order.
    pub async fn get_filters(&mut self, start: u32, blocks: &[Hash32]) -> Result<Vec<Vec<u8>>, SpvError> {
        let limit = self.wait.saturating_mul(DEADLINE_FACTOR);
        timeout(limit, self.get_filters_inner(start, blocks)).await.map_err(|_| SpvError::Timeout("filters"))?
    }

    async fn get_filters_inner(&mut self, start: u32, blocks: &[Hash32]) -> Result<Vec<Vec<u8>>, SpvError> {
        let Some(stop) = blocks.last() else { return Ok(Vec::new()) };
        self.send("getcfilters", &filter_request(start, *stop)).await?;
        let index: std::collections::HashMap<&Hash32, usize> = blocks.iter().enumerate().map(|(i, h)| (h, i)).collect();
        let mut got: Vec<Option<Vec<u8>>> = vec![None; blocks.len()];
        let mut left = blocks.len();
        while left > 0 {
            let m = self.next("filters").await?;
            match m.command.as_str() {
                "cfilter" => {
                    let mut c = wire::Cursor::new(&m.payload);
                    let kind = c.u8()?;
                    let Some(&i) = index.get(&c.hash()?) else { continue };
                    let n = c.count(1)?;
                    if kind == 0 && got[i].replace(c.take(n)?.to_vec()).is_none() {
                        left -= 1;
                    }
                }
                "inv" => self.keep(m),
                _ => {}
            }
        }
        Ok(got.into_iter().flatten().collect())
    }

    /// Headers following the first locator hash the peer knows (at most 2000).
    pub async fn get_headers(&mut self, locator: &[Hash32]) -> Result<Vec<BlockHeader>, SpvError> {
        let limit = self.wait.saturating_mul(DEADLINE_FACTOR);
        timeout(limit, self.get_headers_inner(locator)).await.map_err(|_| SpvError::Timeout("headers (the peer kept the connection busy but did not send them)"))?
    }

    async fn get_headers_inner(&mut self, locator: &[Hash32]) -> Result<Vec<BlockHeader>, SpvError> {
        if self.params.header_format == dex_chain::HeaderFormat::DiviAccumulator {
            return self.get_headers_via_blocks(locator).await;
        }
        self.send("getheaders", &wire::getheaders_payload(self.params.protocol_version, locator, &[0u8; 32])).await?;
        loop {
            let m = self.next("headers").await?;
            if m.command == "headers" {
                return parse_headers(&m.payload, self.params);
            }
            if m.command == "inv" {
                self.keep(m); // block announcements; handled by the caller later
            }
        }
    }

    /// Divi peers ignore `getheaders` (docs/chains/divi.md) and answer `getblocks` with an `inv` of block hashes.
    /// We then fetch those blocks' headers (at most 500 per round, as the peers send).
    async fn get_headers_via_blocks(&mut self, locator: &[Hash32]) -> Result<Vec<BlockHeader>, SpvError> {
        self.send("getblocks", &wire::getheaders_payload(self.params.protocol_version, locator, &[0u8; 32])).await?;
        // Peers also push single-hash `inv`s announcing new blocks, so the reply is the first `inv` with two or
        // more blocks. At the tip there is no such reply: after a short wait we fall back to the announcements.
        let saved = self.wait;
        self.wait = Duration::from_secs(5);
        let mut singles: Vec<Hash32> = Vec::new();
        // On a chain with frequent blocks the announcements never pause for the 5 s wait to run out, so the reply
        // would never end. Once some have arrived, stop after a short time whatever else comes in.
        let started = std::time::Instant::now();
        let result = loop {
            if !singles.is_empty() && started.elapsed() >= Duration::from_secs(2) {
                break Ok(std::mem::take(&mut singles));
            }
            match self.next("inv of blocks").await {
                Ok(m) if m.command == "inv" => {
                    let blocks: Vec<Hash32> = match wire::parse_inv(&m.payload) {
                        Ok(items) => items.into_iter().filter(|(t, _)| *t == MSG_BLOCK).map(|(_, h)| h).collect(),
                        Err(e) => break Err(e),
                    };
                    if blocks.len() >= 2 {
                        break Ok(blocks);
                    }
                    for h in blocks {
                        if !singles.contains(&h) {
                            singles.push(h);
                        }
                    }
                }
                Ok(_) => {}
                Err(SpvError::Timeout(_)) => break Ok(std::mem::take(&mut singles)),
                Err(e) => break Err(e),
            }
        };
        self.wait = saved;
        let mut hashes = result?;
        // a peer may announce one block twice: ask for it once (otherwise we would wait for a second copy)
        let mut seen = std::collections::HashSet::new();
        hashes.retain(|h| seen.insert(*h));
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = self.headers_of(&hashes).await?;
        let headers = hashes
            .iter()
            .map(|h| found.remove(h).ok_or_else(|| SpvError::Invalid("the same block was asked for twice".into())))
            .collect::<Result<Vec<BlockHeader>, SpvError>>()?;
        // an announcement of a block far ahead of us does not connect to what we have: ignore it
        match headers.first() {
            Some(first) if locator.contains(&first.prev) => Ok(headers),
            _ => Ok(Vec::new()),
        }
    }

    /// The headers of these blocks. A peer that serves bloom filters sends each as a `merkleblock`, which is the
    /// header and a hash or two; others, or one that does not answer, send whole blocks.
    async fn headers_of(&mut self, hashes: &[Hash32]) -> Result<HashMap<Hash32, BlockHeader>, SpvError> {
        if self.info.services & NODE_BLOOM != 0 && self.filter != Filter::Unanswered {
            if self.filter == Filter::NotSent {
                self.send("filterload", &wire::empty_filter_payload()).await?;
                self.filter = Filter::Loaded;
            }
            match self.collect_headers(hashes, MSG_FILTERED_BLOCK, "merkleblock").await {
                Err(SpvError::Timeout(_)) => self.filter = Filter::Unanswered,
                other => return other,
            }
        }
        self.collect_headers(hashes, MSG_BLOCK, "block").await
    }

    /// Asks for all the blocks at once, as `kind`, then collects the `reply` messages as they arrive.
    async fn collect_headers(&mut self, hashes: &[Hash32], kind: u32, reply: &'static str) -> Result<HashMap<Hash32, BlockHeader>, SpvError> {
        let items: Vec<(u32, Hash32)> = hashes.iter().map(|h| (kind, *h)).collect();
        self.send("getdata", &wire::inv_payload(&items)).await?;
        let mut found = HashMap::with_capacity(hashes.len());
        while found.len() < hashes.len() {
            let m = self.next(reply).await?;
            match m.command.as_str() {
                c if c == reply => {
                    // the header is all that is wanted, and its hash shows it is the block asked for
                    let header = if kind == MSG_BLOCK {
                        Block::parse(&m.payload, self.params)?.header
                    } else {
                        BlockHeader::parse(&mut wire::Cursor::new(&m.payload), self.params)?
                    };
                    let h = header.hash();
                    if !hashes.contains(&h) {
                        return Err(SpvError::Invalid("the peer sent a block we did not ask for".into()));
                    }
                    found.insert(h, header);
                }
                "notfound" => return Err(SpvError::Invalid("the peer does not have a block it announced".into())),
                "inv" => self.keep(m),
                _ => {}
            }
        }
        Ok(found)
    }

    /// Asks for the headers after our genesis block and checks the peer is on this coin's chain. LTC and RDD share
    /// their mainnet magic bytes (and regtest magic), so only the genesis block tells their peers apart.
    /// Returns the first batch of headers (possibly empty on a chain that has only its genesis block).
    pub async fn verify_chain(&mut self) -> Result<Vec<BlockHeader>, SpvError> {
        let genesis = self.params.genesis_hash;
        let headers = self.get_headers(&[genesis]).await?;
        match headers.first() {
            Some(first) if first.prev != genesis => Err(SpvError::Invalid("this peer follows a different chain (its first block does not build on our genesis block)".into())),
            _ => Ok(headers),
        }
    }

    /// Downloads one block and checks its merkle root. The block must have the hash asked for.
    pub async fn get_block(&mut self, hash: Hash32) -> Result<Block, SpvError> {
        let limit = self.wait.saturating_mul(DEADLINE_FACTOR);
        timeout(limit, self.get_block_inner(hash)).await.map_err(|_| SpvError::Timeout("a block (the peer kept the connection busy but did not send it)"))?
    }

    async fn get_block_inner(&mut self, hash: Hash32) -> Result<Block, SpvError> {
        self.send("getdata", &wire::inv_payload(&[(MSG_BLOCK, hash)])).await?;
        loop {
            let m = self.next("block").await?;
            match m.command.as_str() {
                "block" => {
                    let block = Block::parse(&m.payload, self.params)?;
                    if block.header.hash() != hash {
                        return Err(SpvError::Invalid("the peer sent a different block than the one asked for".into()));
                    }
                    return Ok(block);
                }
                "notfound" => return Err(SpvError::Invalid("the peer does not have that block".into())),
                "inv" => self.keep(m),
                _ => {}
            }
        }
    }

    /// Downloads several blocks with one request and checks each one's merkle root. Returns them in the order of
    /// `hashes`. Fails if the peer sends a block that was not asked for, does not have one, or is too slow.
    ///
    /// The time limit on each message starts again whenever the peer sends anything (peers keep announcing new
    /// transactions), so a peer that takes the request and never sends the blocks could otherwise keep this waiting
    /// for ever. The whole download therefore has its own limit.
    pub async fn get_blocks(&mut self, hashes: &[Hash32]) -> Result<Vec<Block>, SpvError> {
        let limit = self.wait.saturating_mul(DEADLINE_FACTOR);
        timeout(limit, self.get_blocks_inner(hashes)).await.map_err(|_| SpvError::Timeout("blocks (the peer kept the connection busy but did not send them)"))?
    }

    async fn get_blocks_inner(&mut self, hashes: &[Hash32]) -> Result<Vec<Block>, SpvError> {
        let items: Vec<(u32, Hash32)> = hashes.iter().map(|h| (MSG_BLOCK, *h)).collect();
        self.send("getdata", &wire::inv_payload(&items)).await?;
        let mut got: std::collections::HashMap<Hash32, Block> = std::collections::HashMap::new();
        while got.len() < hashes.len() {
            let m = self.next("block").await?;
            match m.command.as_str() {
                "block" => {
                    let block = Block::parse(&m.payload, self.params)?;
                    let hash = block.header.hash();
                    if !hashes.contains(&hash) {
                        return Err(SpvError::Invalid("the peer sent a block that was not asked for".into()));
                    }
                    got.insert(hash, block);
                }
                "notfound" => return Err(SpvError::Invalid("the peer does not have that block".into())),
                "inv" => self.keep(m),
                _ => {}
            }
        }
        hashes.iter().map(|h| got.remove(h).ok_or_else(|| SpvError::Invalid("the peer did not send every block".into()))).collect()
    }

    /// Announces a transaction and sends it when the peer asks for it. Returns once the peer has requested it
    /// (a peer that already has it, or rejects it, never asks).
    pub async fn announce_tx(&mut self, tx: &Tx) -> Result<(), SpvError> {
        self.announce_tx_noting(tx, &std::sync::atomic::AtomicBool::new(false)).await
    }

    /// `announce_tx`, setting `handed_over` just before the transaction itself is sent. While it is unset the peer has
    /// seen only the transaction's id, whatever went wrong.
    pub(crate) async fn announce_tx_noting(&mut self, tx: &Tx, handed_over: &std::sync::atomic::AtomicBool) -> Result<(), SpvError> {
        let id = tx.txid(self.params).0;
        self.send("inv", &wire::inv_payload(&[(MSG_TX, id)])).await?;
        loop {
            let m = self.next("getdata for the transaction").await?;
            if m.command == "getdata" {
                let wanted = wire::parse_inv(&m.payload)?;
                if wanted.iter().any(|(t, h)| *t == MSG_TX && *h == id) {
                    handed_over.store(true, std::sync::atomic::Ordering::SeqCst);
                    self.send("tx", &tx.serialize(self.params)).await?;
                    // Peers handle messages in order, so a `pong` proves the transaction was processed. Closing the
                    // connection straight away can make a peer drop messages it has received but not yet handled.
                    let nonce = id[..8].to_vec();
                    self.send("ping", &nonce).await?;
                    loop {
                        let m = self.read("pong after the transaction").await?;
                        if m.command == "pong" && m.payload == nonce {
                            return Ok(());
                        }
                        if m.command == "ping" {
                            self.send("pong", &m.payload).await?;
                        }
                    }
                }
            }
        }
    }
}
