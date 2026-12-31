//! The swarm task: owns the libp2p swarm and answers commands from the rest of dexd.

use crate::codec::SwapCodec;
use crate::{NetError, protocol};
use dex_types::Network;
use futures::StreamExt;
use libp2p::core::ConnectedPoint;
use libp2p::kad::{self, store::MemoryStore};
use libp2p::gossipsub::{self, IdentTopic, MessageAcceptance, MessageId};
use libp2p::multiaddr::Protocol;
use libp2p::request_response::{self, OutboundRequestId, ProtocolSupport, ResponseChannel};
use crate::dialgate::{Gate, GateBehaviour};
use crate::dialstats::DialStats;
use crate::publiconly::PublicOnly;
use crate::relayload::{self, RelayLoad};
use crate::reputation::Reputation;
use libp2p::swarm::{ConnectionId, SwarmEvent, dial_opts::DialOpts};
use libp2p::swarm::behaviour::toggle::Toggle;
use crate::portmap::{self, Router, RouterInfo};
use libp2p::autonat::v1 as autonat;
use libp2p::core::transport::ListenerId;
use libp2p::{Multiaddr, PeerId, Swarm, SwarmBuilder, connection_limits, dcutr, identify, mdns, noise, ping, relay, tcp, upnp, yamux};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub struct NetConfig {
    pub network: Network,
    /// Where to listen, e.g. `/ip4/0.0.0.0/tcp/7651`. Port 0 picks a free port.
    pub listen: Vec<Multiaddr>,
    pub key_path: PathBuf,
    /// Peers to try first (full addresses ending in `/p2p/<peer id>`), for example from the config file.
    pub bootstrap: Vec<Multiaddr>,
    /// Where remembered peers are kept between runs (one address per line). `None` keeps them in memory only.
    pub peers_path: Option<PathBuf>,
    /// Find dexd instances on the local network.
    pub mdns: bool,
    /// How many connections to keep up by dialling remembered peers.
    pub target_peers: usize,
    /// Tell the DHT about the peers we meet (which makes it connect to them). Tests that need an exact topology turn it off.
    pub dht: bool,
    /// Open the listening port on the home router automatically (UPnP, NAT-PMP and PCP).
    pub upnp: bool,
    /// Let other peers use this one to reach peers behind NAT (only useful when this one is reachable).
    pub relay_server: bool,
    /// Addresses this dexd is known to be reachable at (for example a port you forwarded by hand), ending in no peer id.
    pub external_addrs: Vec<Multiaddr>,
    /// Where bans are kept between runs. `None` keeps them in memory only.
    pub bans_path: Option<PathBuf>,
    /// Most connections other peers may open to us at once.
    pub max_inbound: usize,
    /// Most connections of any kind (also counts the ones we open). Leave room above `max_inbound` so dexd can
    /// always reach the peer it swaps with.
    pub max_connections: usize,
    /// How old a second connection to a peer must be before it is closed. Whatever it was opened for is long done by then.
    pub extra_after: Duration,
}

impl NetConfig {
    pub fn new(network: Network, listen: Vec<Multiaddr>, key_path: PathBuf) -> NetConfig {
        NetConfig { network, listen, key_path, bootstrap: vec![], peers_path: None, mdns: false, extra_after: Duration::from_secs(60), target_peers: 8, dht: true, upnp: false, relay_server: true, external_addrs: vec![], bans_path: None, max_inbound: DEFAULT_MAX_INBOUND, max_connections: DEFAULT_MAX_CONNECTIONS }
    }
}

pub const DEFAULT_MAX_INBOUND: usize = 128;
pub const DEFAULT_MAX_CONNECTIONS: usize = 160;

/// Most addresses remembered.
const MAX_KNOWN: usize = 1000;
/// Most addresses shared in one peer-exchange answer.
const PEX_SHARE: usize = 20;
const MAINTAIN_EVERY: Duration = Duration::from_secs(3);
/// How long relayed addresses wait for their relay to be connected after the start (see `relay_still_connecting`).
const RELAY_FIRST: Duration = Duration::from_secs(10);
/// An address that never answered for this long, while we were connected to others, is forgotten. A relayed one goes
/// stale much sooner than a direct one.
const FORGET_RELAYED: Duration = Duration::from_secs(24 * 3600);
const FORGET_DIRECT: Duration = Duration::from_secs(7 * 24 * 3600);

/// A message from a peer, already acknowledged to it.
#[derive(Debug)]
pub struct Incoming {
    pub peer: PeerId,
    pub data: Vec<u8>,
}

/// A request on the order-book protocol. The node answers through `reply` (an empty answer is an acknowledgement).
#[derive(Debug)]
pub struct BookRequest {
    pub peer: PeerId,
    pub data: Vec<u8>,
    pub reply: oneshot::Sender<Vec<u8>>,
}

/// What the node decides about a gossiped message. Only accepted messages are passed on to other peers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    /// Not valid: dropped, and the sender is marked down.
    Reject,
    /// Not valid for us but not the sender's fault (for example already known): dropped quietly.
    Ignore,
}

/// A message received on a gossip topic, held back until the node gives a verdict.
#[derive(Debug)]
pub struct GossipIn {
    /// The peer that sent it to us (not necessarily its author).
    pub from: PeerId,
    pub topic: String,
    pub data: Vec<u8>,
    pub verdict: oneshot::Sender<Verdict>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerEvent {
    Connected(PeerId),
    Disconnected(PeerId),
}

#[derive(Clone, Debug)]
pub struct PeerInfo {
    pub peer_id: PeerId,
    pub address: Multiaddr,
    /// True when we dialled it.
    pub outbound: bool,
    /// What it calls itself (`dexd/0.1.28`), known once it has said so; `None` before that.
    pub version: Option<String>,
    /// Open connections to it, relayed ones included.
    pub connections: u32,
}

#[derive(Clone, Debug)]
pub struct NetInfo {
    pub peer_id: PeerId,
    pub listen_addrs: Vec<Multiaddr>,
    pub peers: Vec<PeerInfo>,
    /// Addresses remembered for later connections.
    pub known: Vec<Multiaddr>,
    /// `unknown`, `public` or `private`: whether other peers can connect to us directly.
    pub nat: String,
    /// Addresses others can reach us at that were confirmed or mapped (not just listened on).
    pub external_addrs: Vec<Multiaddr>,
    /// Peers that relay for us.
    pub relays: Vec<PeerId>,
    /// What the home router answered when asked to open our port.
    pub router: RouterInfo,
    /// Banned peers and the seconds left.
    pub bans: Vec<(PeerId, u64)>,
}

/// The derive macro's generated code trips an `unreachable_code` warning because of libp2p's own `Infallible` types,
/// so the struct lives in a module that allows it.
#[allow(unreachable_code)]
mod behaviour {
    use super::{GateBehaviour, MemoryStore, PublicOnly, SwapCodec, autonat, connection_limits, dcutr, gossipsub, identify, kad, mdns, ping, relay, request_response, upnp};
    use libp2p::swarm::NetworkBehaviour;

    #[derive(NetworkBehaviour)]
    pub struct Behaviour {
        pub limits: connection_limits::Behaviour,
        pub gate: GateBehaviour,
        pub swap: request_response::Behaviour<SwapCodec>,
        pub book: request_response::Behaviour<SwapCodec>,
        pub pex: request_response::Behaviour<SwapCodec>,
        pub mdns: super::Toggle<mdns::tokio::Behaviour>,
        pub kad: super::Toggle<PublicOnly<kad::Behaviour<MemoryStore>>>,
        pub autonat: autonat::Behaviour,
        pub relay: super::Toggle<relay::Behaviour>,
        pub relay_client: relay::client::Behaviour,
        pub dcutr: dcutr::Behaviour,
        pub upnp: super::Toggle<upnp::tokio::Behaviour>,
        pub gossip: gossipsub::Behaviour,
        pub identify: identify::Behaviour,
        pub ping: ping::Behaviour,
    }
}
use behaviour::{Behaviour, BehaviourEvent};

type Reply<T> = oneshot::Sender<Result<T, NetError>>;

enum Cmd {
    Dial { addr: Multiaddr, reply: Reply<PeerId> },
    Send { peer: PeerId, data: Vec<u8>, reply: Reply<()> },
    BookRequest { peer: PeerId, data: Vec<u8>, reply: Reply<Vec<u8>> },
    Subscribe { topic: String, reply: Reply<()> },
    Unsubscribe { topic: String },
    Publish { topic: String, data: Vec<u8>, reply: Reply<()> },
    Info { reply: oneshot::Sender<NetInfo> },
    Remember { addr: Multiaddr },
    DialPeer { peer: PeerId, reply: Reply<()> },
    AddExternal { addr: Multiaddr },
    Protect { peers: HashSet<PeerId> },
    Penalize { peer: PeerId, points: i32 },
    Ban { peer: PeerId, secs: u64 },
    Unban { peer: PeerId, reply: oneshot::Sender<bool> },
    ReserveRelay { addr: Multiaddr, reply: Reply<()> },
    Provide { key: Vec<u8> },
    FindProviders { key: Vec<u8>, found: mpsc::UnboundedSender<PeerId> },
}

/// Results the swarm task is told about by helper tasks.
enum Internal {
    BookReply { channel: ResponseChannel<Vec<u8>>, data: Vec<u8> },
    Verdict { id: MessageId, from: PeerId, verdict: Verdict },
}

/// The channels the node reads from. Each can be taken once.
pub struct Channels {
    pub swap: mpsc::Receiver<Incoming>,
    pub book: mpsc::Receiver<BookRequest>,
    pub gossip: mpsc::Receiver<GossipIn>,
    pub peers: mpsc::Receiver<PeerEvent>,
}

/// A handle to the running peer network. Cheap to share.
pub struct P2p {
    cmd: mpsc::Sender<Cmd>,
    peer_id: PeerId,
    identity: libp2p::identity::Keypair,
    key_path: std::path::PathBuf,
    channels: std::sync::Mutex<Option<Channels>>,
}

const SEND_TIMEOUT: Duration = Duration::from_secs(30);

impl P2p {
    /// Starts listening and the background task. Call inside the Tokio runtime.
    pub fn start(cfg: NetConfig) -> Result<P2p, NetError> {
        let key = crate::load_or_create_key(&cfg.key_path)?;
        let (swap_proto, book_proto, pex_proto, id_proto) = (protocol(cfg.network, "swap"), protocol(cfg.network, "book"), protocol(cfg.network, "pex"), protocol(cfg.network, "id"));
        let kad_proto = protocol(cfg.network, "kad");
        let use_mdns = cfg.mdns;
        let use_dht = cfg.dht;
        let gossip_key = key.clone();
        let identity = key.clone();
        let rr_config = || request_response::Config::default().with_request_timeout(SEND_TIMEOUT);
        let builder = SwarmBuilder::with_existing_identity(key)
            .with_tokio()
            .with_tcp(tcp::Config::default(), noise::Config::new, yamux::Config::default)
            .map_err(|e| NetError::Start(e.to_string()))?
            .with_relay_client(noise::Config::new, yamux::Config::default)
            .map_err(|e| NetError::Start(e.to_string()))?;
        let gossip_cfg = gossipsub::ConfigBuilder::default()
            .validation_mode(gossipsub::ValidationMode::Strict)
            // nothing is passed on until the node has checked it
            .validate_messages()
            .max_transmit_size(32 * 1024)
            .heartbeat_interval(Duration::from_secs(1))
            // the same bytes are the same message, whoever sends them, so they travel the network once
            .message_id_fn(|m| MessageId::from(crate::order::content_hash(&m.data).to_vec()))
            .build()
            .map_err(|e| NetError::Start(format!("gossip settings: {e}")))?;
        let gossip = gossipsub::Behaviour::new(gossipsub::MessageAuthenticity::Signed(gossip_key), gossip_cfg).map_err(|e| NetError::Start(format!("gossip: {e}")))?;
        let mut gossip = Some(gossip);
        let (use_upnp, use_relay) = (cfg.upnp, cfg.relay_server);
        let only_global = cfg.network != Network::Regtest;
        let gate = Gate::new(Instant::now());
        let gate_for_swarm = gate.clone();
        let Ok(builder) = builder.with_behaviour(|key, relay_client| Behaviour {
            gate: GateBehaviour::new(gate_for_swarm),
            limits: connection_limits::Behaviour::new(
                connection_limits::ConnectionLimits::default()
                    .with_max_established_incoming(Some(cfg.max_inbound.clamp(1, u32::MAX as usize) as u32))
                    .with_max_established(Some(cfg.max_connections.clamp(1, u32::MAX as usize) as u32))
                    .with_max_pending_incoming(Some(32))
                    .with_max_established_per_peer(Some(3)),
            ),
            swap: request_response::Behaviour::with_codec(SwapCodec::swap(), [(swap_proto.clone(), ProtocolSupport::Full)], rr_config()),
            book: request_response::Behaviour::with_codec(SwapCodec::book(), [(book_proto.clone(), ProtocolSupport::Full)], rr_config()),
            pex: request_response::Behaviour::with_codec(SwapCodec::book(), [(pex_proto.clone(), ProtocolSupport::Full)], rr_config()),
            mdns: if use_mdns { mdns::tokio::Behaviour::new(mdns::Config::default(), key.public().to_peer_id()).ok() } else { None }.into(),
            kad: if !use_dht { None } else {
                let me = key.public().to_peer_id();
                let mut kc = kad::Config::new(libp2p::StreamProtocol::try_from_owned(kad_proto.clone()).expect("protocol names start with a slash"));
                kc.set_query_timeout(Duration::from_secs(10));
                let mut k = kad::Behaviour::with_config(me, MemoryStore::new(me), kc);
                // until we know whether others can reach us, answer lookups (see `sync_dht_mode`)
                k.set_mode(Some(kad::Mode::Server));
                Some(PublicOnly::new(k, if only_global { |a| usable(a, false) } else { |a| usable(a, true) }))
            }
            .into(),
            autonat: autonat::Behaviour::new(key.public().to_peer_id(), autonat::Config { only_global_ips: only_global, ..Default::default() }),
            relay: if use_relay { Some(relay::Behaviour::new(key.public().to_peer_id(), relay_config())) } else { None }.into(),
            relay_client,
            dcutr: dcutr::Behaviour::new(key.public().to_peer_id()),
            upnp: if use_upnp { Some(upnp::tokio::Behaviour::default()) } else { None }.into(),
            gossip: gossip.take().expect("built once"),
            identify: identify::Behaviour::new(identify::Config::new(id_proto.clone(), key.public()).with_agent_version(format!("dexd/{}", dex_types::VERSION))),
            ping: ping::Behaviour::default(),
        });
        let mut swarm = builder.with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(120))).build();
        // The relay server's own automatic on/off follows the node's external addresses, and libp2p-relay 0.22 then
        // sends its "status changed" message to every connection, relayed ones included, whose handler cannot take it:
        // the process panics ("entered unreachable code"). So the status is set by hand, see `sync_relay_status`.
        if let Some(r) = swarm.behaviour_mut().relay.as_mut() {
            r.set_status(Some(relay::Status::Disable));
        }
        for a in &cfg.listen {
            swarm.listen_on(a.clone()).map_err(|e| NetError::Start(format!("cannot listen on {a}: {e}")))?;
        }
        let peer_id = *swarm.local_peer_id();
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (swap_tx, swap_rx) = mpsc::channel(256);
        let (book_tx, book_rx) = mpsc::channel(64);
        let (gossip_tx, gossip_rx) = mpsc::channel(512);
        let (peer_tx, peer_rx) = mpsc::channel(64);
        let out = Out { swap: swap_tx, book: book_tx, gossip: gossip_tx, peers: peer_tx };
        let mut known = HashMap::new();
        let allow_local = cfg.network == Network::Regtest;
        if let Some(path) = &cfg.peers_path {
            for a in load_peers(path) {
                add_known(&mut known, a, peer_id, allow_local, true);
            }
        }
        let mut seeds = Vec::new();
        let mut pinned = HashSet::new();
        // these were chosen on purpose, so an address of a home network or a VPN is fine here (it is never passed on)
        for a in cfg.bootstrap.iter().cloned() {
            match peer_of(&a) {
                None if usable(&a, true) && seeds.len() < 16 => seeds.push(a),
                None => {}
                Some(p) => {
                    add_known(&mut known, a, peer_id, true, true);
                    pinned.insert(p);
                }
            }
        }
        let mut swarm = swarm;
        for a in &cfg.external_addrs {
            swarm.add_external_address(a.clone());
        }
        // the port to have opened: the first one that listens beyond this computer
        let map_port = cfg.listen.iter().find_map(|a| match (a.iter().next(), a.iter().nth(1)) {
            (Some(Protocol::Ip4(ip)), Some(Protocol::Tcp(p))) if !ip.is_loopback() && p != 0 => Some(p),
            _ => None,
        });
        let disc = Discovery { extra_after: cfg.extra_after, map_port: map_port.filter(|_| cfg.upnp), declared: cfg.external_addrs.clone(), bans_path: cfg.bans_path.clone(), target: cfg.target_peers, peers_path: cfg.peers_path.clone(), allow_local, seeds, pinned };
        tokio::spawn(run(swarm, cmd_rx, out, id_proto, known, disc, gate));
        Ok(P2p { cmd: cmd_tx, peer_id, identity, key_path: cfg.key_path, channels: std::sync::Mutex::new(Some(Channels { swap: swap_rx, book: book_rx, gossip: gossip_rx, peers: peer_rx })) })
    }

    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// The network identity key, used to sign this dexd's orders.
    pub fn identity(&self) -> &libp2p::identity::Keypair {
        &self.identity
    }

    /// The file the identity is kept in.
    pub fn key_path(&self) -> &std::path::Path {
        &self.key_path
    }

    /// The channels of incoming messages. There is only one set: the first caller gets it.
    pub fn take_channels(&self) -> Option<Channels> {
        self.channels.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Connects to a peer given its full address, which must end in `/p2p/<peer id>`.
    pub async fn dial(&self, addr: Multiaddr) -> Result<PeerId, NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::Dial { addr, reply }).await.map_err(|_| NetError::Stopped)?;
        tokio::time::timeout(SEND_TIMEOUT, rx).await.map_err(|_| NetError::Unreachable("timed out".into()))?.map_err(|_| NetError::Stopped)?
    }

    /// Sends a swap message and waits until the peer has acknowledged it. Reconnects to a known peer if the connection
    /// was lost.
    pub async fn send(&self, peer: PeerId, data: Vec<u8>) -> Result<(), NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::Send { peer, data, reply }).await.map_err(|_| NetError::Stopped)?;
        tokio::time::timeout(SEND_TIMEOUT, rx).await.map_err(|_| NetError::NotDelivered("timed out".into()))?.map_err(|_| NetError::Stopped)?
    }

    /// An order-book request to a connected peer; returns its answer.
    pub async fn book_request(&self, peer: PeerId, data: Vec<u8>) -> Result<Vec<u8>, NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::BookRequest { peer, data, reply }).await.map_err(|_| NetError::Stopped)?;
        tokio::time::timeout(SEND_TIMEOUT, rx).await.map_err(|_| NetError::NotDelivered("timed out".into()))?.map_err(|_| NetError::Stopped)?
    }

    /// Joins a gossip topic (messages on it start arriving through `Channels::gossip`).
    pub async fn subscribe(&self, topic: &str) -> Result<(), NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::Subscribe { topic: topic.to_string(), reply }).await.map_err(|_| NetError::Stopped)?;
        rx.await.map_err(|_| NetError::Stopped)?
    }

    pub async fn unsubscribe(&self, topic: &str) {
        let _ = self.cmd.send(Cmd::Unsubscribe { topic: topic.to_string() }).await;
    }

    /// Publishes to a topic. Having no other peer on the topic yet is not an error: the message is simply kept by
    /// nobody, and the caller publishes again later (orders are re-announced every 10 minutes).
    pub async fn publish(&self, topic: &str, data: Vec<u8>) -> Result<(), NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::Publish { topic: topic.to_string(), data, reply }).await.map_err(|_| NetError::Stopped)?;
        rx.await.map_err(|_| NetError::Stopped)?
    }

    /// Remembers where a peer can be reached (an address ending in `/p2p/<peer id>`) without connecting, so a later
    /// `send` can connect by itself. Used when swaps are resumed after a restart.
    pub async fn remember(&self, addr: Multiaddr) {
        let _ = self.cmd.send(Cmd::Remember { addr }).await;
    }

    /// Connects to a peer by id alone, using addresses learned from the network. Fails if none is known or reachable.
    pub async fn dial_peer(&self, peer: PeerId) -> Result<(), NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::DialPeer { peer, reply }).await.map_err(|_| NetError::Stopped)?;
        tokio::time::timeout(SEND_TIMEOUT, rx).await.map_err(|_| NetError::Unreachable("timed out".into()))?.map_err(|_| NetError::Stopped)?
    }

    /// Peers that must never be banned automatically (those we have an unfinished swap with: a ban must not get in
    /// the way of finishing it). Replaces the previous list.
    pub async fn set_protected(&self, peers: Vec<PeerId>) {
        let _ = self.cmd.send(Cmd::Protect { peers: peers.into_iter().collect() }).await;
    }

    /// Counts misbehaviour against a peer. Enough of it gets the peer banned for a while.
    pub async fn penalize(&self, peer: PeerId, points: i32) {
        let _ = self.cmd.send(Cmd::Penalize { peer, points }).await;
    }

    /// Bans a peer for `secs` seconds (at most a day): it is disconnected and refused.
    pub async fn ban(&self, peer: PeerId, secs: u64) {
        let _ = self.cmd.send(Cmd::Ban { peer, secs }).await;
    }

    /// Lifts a ban. Returns whether the peer was banned.
    pub async fn unban(&self, peer: PeerId) -> bool {
        let (reply, rx) = oneshot::channel();
        if self.cmd.send(Cmd::Unban { peer, reply }).await.is_err() {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    /// Declares an address this dexd is reachable at. A dexd with such an address also relays for peers behind NAT.
    pub async fn add_external_address(&self, addr: Multiaddr) {
        let _ = self.cmd.send(Cmd::AddExternal { addr }).await;
    }

    /// Asks a relay (an address ending in `/p2p/<relay id>`) to carry connections to this peer, so peers that cannot
    /// reach it directly can still connect. Normally done automatically when AutoNAT finds that we are not reachable.
    pub async fn reserve_relay(&self, addr: Multiaddr) -> Result<(), NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::ReserveRelay { addr, reply }).await.map_err(|_| NetError::Stopped)?;
        rx.await.map_err(|_| NetError::Stopped)?
    }

    /// Tells the network that this peer offers `key` (for example a trading pair). Repeat now and then to keep it alive.
    pub async fn provide(&self, key: &str) {
        let _ = self.cmd.send(Cmd::Provide { key: key.as_bytes().to_vec() }).await;
    }

    /// Peers that said they offer `key`.
    pub async fn find_providers(&self, key: &str) -> Result<Vec<PeerId>, NetError> {
        let (mut rx, mut all) = (self.providers(key).await?, Vec::new());
        let collect = async { while let Some(p) = rx.recv().await { all.push(p) } };
        tokio::time::timeout(Duration::from_secs(20), collect).await.map_err(|_| NetError::Unreachable("timed out".into()))?;
        Ok(all)
    }

    /// The same, each peer as soon as it is found: a search goes on until every peer asked has answered or timed out, which
    /// takes 10 seconds when some are gone. It also knows their addresses only while it runs, so dial them at once. The
    /// channel closes when the search ends; dropping it does not stop the search.
    pub async fn providers(&self, key: &str) -> Result<mpsc::UnboundedReceiver<PeerId>, NetError> {
        let (found, rx) = mpsc::unbounded_channel();
        self.cmd.send(Cmd::FindProviders { key: key.as_bytes().to_vec(), found }).await.map_err(|_| NetError::Stopped)?;
        Ok(rx)
    }

    pub async fn info(&self) -> Result<NetInfo, NetError> {
        let (reply, rx) = oneshot::channel();
        self.cmd.send(Cmd::Info { reply }).await.map_err(|_| NetError::Stopped)?;
        rx.await.map_err(|_| NetError::Stopped)
    }
}

/// The project's master node (decided 2026-12-10: no DNS seeds at first), with its peer id (its key is
/// `p2p.key` in its data folder, so the id stays the same across restarts and upgrades): dexd checks who answers.
const MASTER_NODE: &str = "/ip4/172.237.100.109/tcp/7651/p2p/12D3KooWCQhL3Mb41r2ezwEgaLh9oPykn2gWzSJ6XUyqgvjSpta7";

/// A public dexd run by another person, who agreed to be listed (2026-12-25): new users can join while the master node
/// is down. It serves mainnet only.
const SECOND_NODE: &str = "/ip4/152.53.111.201/tcp/7651/p2p/12D3KooWMmtCqcTTqc1ZLs9ssHk41kSubL9TUuoFXf8zGp7NvV6N";

/// Seed addresses that come with the program, as full addresses, so that dexd also checks who answers. They are
/// only a way in (they introduce other peers and can relay), never needed once a peer has met others. Any one of them
/// is enough. Add new ones here and nowhere else, run by different people where possible.
pub fn default_seeds(network: Network) -> &'static [&'static str] {
    match network {
        Network::Mainnet => &[MASTER_NODE, SECOND_NODE],
        Network::Testnet => &[MASTER_NODE],
        Network::Regtest => &[],
    }
}

/// The address without its `/p2p/<peer id>` part.
fn strip_peer(addr: &Multiaddr) -> Multiaddr {
    addr.iter().filter(|p| !matches!(p, Protocol::P2p(_))).collect()
}

/// Reads an address for the config or the RPC: either a full multiaddress (`/ip4/203.0.113.5/tcp/7651`, with or
/// without `/p2p/<peer id>`) or just `ip:port` (`203.0.113.5:7651`, `[2001:db8::1]:7651`).
pub fn parse_address(text: &str) -> Result<Multiaddr, String> {
    let t = text.trim();
    if t.starts_with('/') {
        return t.parse::<Multiaddr>().map_err(|e| format!("{t}: {e}"));
    }
    let sock: std::net::SocketAddr = t.parse().map_err(|_| format!("{t}: write an address as 203.0.113.5:7651 or /ip4/203.0.113.5/tcp/7651"))?;
    let ip = match sock.ip() {
        std::net::IpAddr::V4(a) => Protocol::Ip4(a),
        std::net::IpAddr::V6(a) => Protocol::Ip6(a),
    };
    Ok(Multiaddr::empty().with(ip).with(Protocol::Tcp(sock.port())))
}

/// The address with the peer's id at the end, once: a relayed address of ours already carries it.
pub fn with_peer_id(addr: &Multiaddr, peer: PeerId) -> Multiaddr {
    with_peer(addr, peer)
}

pub(crate) fn peer_of(addr: &Multiaddr) -> Option<PeerId> {
    addr.iter().filter_map(|p| if let Protocol::P2p(id) = p { Some(id) } else { None }).last()
}

struct Out {
    swap: mpsc::Sender<Incoming>,
    book: mpsc::Sender<BookRequest>,
    gossip: mpsc::Sender<GossipIn>,
    peers: mpsc::Sender<PeerEvent>,
}

/// A message waiting for a connection, and where to report how it went.
enum Queued {
    Swap(Vec<u8>, Reply<()>),
    Book(Vec<u8>, Reply<Vec<u8>>),
}

struct State {
    listen: Vec<Multiaddr>,
    /// Connected peers.
    peers: HashMap<PeerId, PeerInfo>,
    /// Addresses we can dial a peer at (from `dial`).
    known: HashMap<PeerId, Multiaddr>,
    dial_waiters: HashMap<PeerId, Vec<Reply<PeerId>>>,
    /// Dials we started to a peer and that have not ended yet. A failure of one must not be reported to a caller while
    /// another may still succeed (see `still_dialing`).
    dialing: HashMap<PeerId, u32>,
    /// Dials to an address given without a peer id: answered with whoever picks up.
    anon_dials: HashMap<ConnectionId, Reply<PeerId>>,
    /// Sends waiting for a connection.
    send_waiters: HashMap<PeerId, Vec<Queued>>,
    inflight: HashMap<OutboundRequestId, Reply<()>>,
    book_inflight: HashMap<OutboundRequestId, Reply<Vec<u8>>>,
    internal: mpsc::Sender<Internal>,
    disc: Discovery,
    /// Failed dials to each peer.
    backoff: HashMap<PeerId, Backoff>,
    /// Since when we have been connected to anyone at all (`None`: to nobody). Failures while alone say nothing about
    /// the other side.
    online_since: Option<Instant>,
    /// Peers we have asked for addresses on this connection.
    pex_asked: HashSet<PeerId>,
    /// The program each connected peer says it is (`dexd/0.1.27`), for the log.
    versions: HashMap<PeerId, String>,
    dirty: bool,
    provided: Provided,
    finding: HashMap<kad::QueryId, (HashSet<PeerId>, mpsc::UnboundedSender<PeerId>)>,
    nat: autonat::NatStatus,
    external: Vec<Multiaddr>,
    /// What the router said to UPnP, and to NAT-PMP or PCP.
    upnp: Router,
    mapped: RouterInfo,
    /// Connected peers that offer relaying.
    relay_capable: HashSet<PeerId>,
    /// Relays we asked to carry connections to us, and the listener that stands for each slot.
    relayed: HashMap<PeerId, ListenerId>,
    /// Relays that refused or dropped us: how often in a row, and when to ask again.
    relay_backoff: HashMap<PeerId, (u32, Instant)>,
    /// Open connections that run through a relay (ours or someone else's).
    relayed_conns: HashSet<ConnectionId>,
    /// Every open connection, oldest first (see `extra_connection`).
    conns: HashMap<PeerId, Vec<Conn>>,
    /// Peers we are directly connected to only because of hole punching: they are behind a NAT, so never relays.
    hole_punched: HashSet<PeerId>,
    /// Whether the relay server part currently advertises itself (see `sync_relay_status`).
    relay_serving: bool,
    rep: Reputation,
    clock: Instant,
    protected: HashSet<PeerId>,
    /// What our relay carries (only used when we act as one).
    relay_load: RelayLoad,
    /// Who makes our outgoing dials (see `dialstats`).
    dials: DialStats,
    /// Holds back dials to peers that could not be reached a moment ago (see `dialgate`).
    gate: Gate,
    /// The bans as last written to disk (peer and times banned), to see when the file needs rewriting.
    saved_bans: Vec<(PeerId, u32)>,
    anon_seeds: Vec<AnonSeed>,
}

/// The limits of the relay we run for others: the library's defaults, with the main ones named (see `relayload`).
fn relay_config() -> relay::Config {
    relay::Config {
        max_circuits: relayload::MAX_CIRCUITS,
        max_circuits_per_peer: relayload::MAX_CIRCUITS_PER_PEER,
        max_reservations: relayload::MAX_RESERVATIONS,
        max_reservations_per_peer: relayload::MAX_RESERVATIONS_PER_PEER,
        max_circuit_duration: Duration::from_secs(relayload::MAX_CIRCUIT_SECS),
        max_circuit_bytes: relayload::MAX_CIRCUIT_BYTES,
        ..relay::Config::default()
    }
}

impl State {
    fn now(&self) -> u64 {
        self.clock.elapsed().as_secs()
    }
}

struct Discovery {
    extra_after: Duration,
    /// The port to ask the router to open.
    map_port: Option<u16>,
    /// Addresses the user declared reachable (config or `add_external_address`).
    declared: Vec<Multiaddr>,
    bans_path: Option<PathBuf>,
    target: usize,
    peers_path: Option<PathBuf>,
    /// Loopback addresses count only on regtest.
    allow_local: bool,
    /// Bootstrap addresses given without a peer id (just an IP and port, as for a seed server). They are dialed
    /// until they answer; the peer id learned on connecting is then remembered like any other peer's.
    seeds: Vec<Multiaddr>,
    /// Peers whose address came from the config or the program: never forgotten or changed on someone's word.
    pinned: HashSet<PeerId>,
}

/// A bootstrap address without a peer id, and when to dial it next.
struct AnonSeed {
    addr: Multiaddr,
    fails: u32,
    next: Instant,
}

/// One open connection to a peer.
#[derive(Clone)]
struct Conn {
    id: ConnectionId,
    dialed: bool,
    relayed: bool,
    since: Instant,
    address: Multiaddr,
}

/// A direct connection to a peer that is one too many, with the one that stays. The usual source is AutoNAT: to tell a peer
/// whether it can be reached, it opens a new connection, and gossip then uses and keeps every connection there is.
///
/// The oldest stays, because a relay slot lives on the connection it was asked for on. The two ends may not agree which is
/// oldest, and must not each close the one the other keeps. So for two connections made from the same end only that end
/// decides, and for two made from different ends only the one with the smaller peer id.
fn extra_connection(conns: &[Conn], smaller: bool, after: Duration, now: Instant) -> Option<(ConnectionId, Conn)> {
    let mut direct = conns.iter().filter(|c| !c.relayed);
    let keep = direct.next()?;
    direct
        .find(|c| now.saturating_duration_since(c.since) >= after && if c.dialed == keep.dialed { c.dialed } else { smaller })
        .map(|c| (c.id, keep.clone()))
}

/// Closes what `extra_connection` finds, one for each peer at a time. Never while a request to that peer is unanswered,
/// and never to the other side of a swap.
fn close_extra(swarm: &mut Swarm<Behaviour>, st: &mut State) {
    let (me, now) = (*swarm.local_peer_id(), Instant::now());
    let extra: Vec<(PeerId, ConnectionId, Conn)> = st
        .conns
        .iter()
        .filter(|(p, _)| !st.protected.contains(p))
        .filter_map(|(p, list)| extra_connection(list, me.to_bytes() < p.to_bytes(), st.disc.extra_after, now).map(|(id, keep)| (*p, id, keep)))
        .collect();
    for (peer, id, keep) in extra {
        let b = swarm.behaviour();
        if st.inflight.keys().any(|r| b.swap.is_pending_outbound(&peer, r)) || st.book_inflight.keys().any(|r| b.book.is_pending_outbound(&peer, r)) {
            continue;
        }
        tracing::debug!("p2p: closing a second connection to {peer}");
        swarm.close_connection(id);
        if let Some(p) = st.peers.get_mut(&peer) {
            (p.address, p.outbound) = (keep.address, keep.dialed);
        }
    }
}

/// Failed dials to one peer: how many in a row, when to try again, and when the first of them was.
#[derive(Clone, Copy)]
struct Backoff {
    fails: u32,
    next: Instant,
    since: Instant,
}

/// Whether to forget an address that has failed since `since`. Only time during which we were connected to someone
/// counts, so a computer that was offline for a week does not lose its list.
fn give_up(addr: &Multiaddr, since: Instant, online_since: Option<Instant>, now: Instant) -> bool {
    let Some(online) = online_since else { return false };
    now.saturating_duration_since(since.max(online)) >= if is_relayed(addr) { FORGET_RELAYED } else { FORGET_DIRECT }
}

/// How long to wait before asking a relay again that refused us `fails` times in a row.
fn relay_wait(fails: u32) -> Duration {
    Duration::from_secs((30u64 << fails.min(7)).min(3600))
}

/// Is this address worth remembering or passing on?
pub(crate) fn usable(addr: &Multiaddr, allow_local: bool) -> bool {
    match addr.iter().next() {
        // addresses that only mean something inside one network are useless to others
        Some(Protocol::Ip4(ip)) => allow_local || !(ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local() || is_shared(ip)),
        Some(Protocol::Ip6(ip)) => allow_local || !(ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80),
        Some(Protocol::Dns(_) | Protocol::Dns4(_) | Protocol::Dns6(_)) => true,
        _ => false,
    }
}

/// 100.64.0.0/10: used inside providers' networks and by VPNs such as Tailscale, never on the open internet.
fn is_shared(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

/// True for an address that goes through a relay (`.../p2p-circuit/...`). It works only while the peer's reservation at
/// the relay does, so one that did not come from a live connection is likely to be stale.
fn is_relayed(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| matches!(p, Protocol::P2pCircuit))
}

/// Just after the start, for a peer reached through a relay: true until we are connected to that relay. A dial before that
/// fails at once, and then counts as the peer being away, so it would not be tried again for a minute or more.
fn relay_still_connecting(addr: &Multiaddr, peers: &HashMap<PeerId, PeerInfo>, running: Duration) -> bool {
    let relay = addr.iter().find_map(|p| if let Protocol::P2p(id) = p { Some(id) } else { None });
    is_relayed(addr) && running < RELAY_FIRST && !relay.is_some_and(|r| peers.contains_key(&r))
}

/// What we tell a peer that asks for peers: those we are connected to first (they are alive), then others we know of.
/// A relayed address of a peer we are not connected to is never passed on: it is most likely stale, and sharing it keeps
/// dead addresses circulating between nodes long after the peers behind them are gone.
fn pex_share(known: &HashMap<PeerId, Multiaddr>, connected: &HashMap<PeerId, PeerInfo>, requester: PeerId, allow_local: bool) -> Vec<String> {
    let mut share: Vec<&Multiaddr> = connected.keys().filter(|p| **p != requester).filter_map(|p| known.get(p)).collect();
    share.extend(known.iter().filter(|(p, a)| **p != requester && !connected.contains_key(*p) && !is_relayed(a)).map(|(_, a)| a));
    share.into_iter().filter(|a| usable(a, allow_local)).take(PEX_SHARE).map(|a| a.to_string()).collect()
}

/// Adds an address ending in `/p2p/<id>`. `replace` lets it overwrite what we had. Returns whether the table changed.
fn add_known(known: &mut HashMap<PeerId, Multiaddr>, addr: Multiaddr, me: PeerId, allow_local: bool, replace: bool) -> bool {
    let Some(peer) = peer_of(&addr) else { return false };
    if peer == me || !usable(&addr, allow_local) || addr.iter().count() > 12 {
        return false;
    }
    if known.len() >= MAX_KNOWN && !known.contains_key(&peer) {
        return false;
    }
    match known.get(&peer) {
        Some(old) if !replace || *old == addr => false,
        _ => {
            known.insert(peer, addr);
            true
        }
    }
}

/// How likely an address is to work for anyone, lowest first. We keep one address per peer, so the choice matters. An
/// IPv6 address comes last: a computer at home has a public one even when its router lets nobody in, and many networks
/// have no IPv6, while a relayed address works for all.
fn rank(addr: &Multiaddr) -> u8 {
    match addr.iter().next() {
        _ if is_relayed(addr) => 2,
        Some(Protocol::Ip6(_)) => 3,
        Some(Protocol::Ip4(ip)) if ip.is_loopback() => 1,
        _ => 0,
    }
}

/// What to do with a peer's own list of addresses, received over a live connection: the address to change to, or
/// `None` to keep the one we have, because it is the direct one we dialled it at (`working`), is still in the list, or
/// is of a better kind than any in the list.
fn from_peer_itself(old: Option<&Multiaddr>, reported: &[Multiaddr], working: Option<&Multiaddr>) -> Option<Multiaddr> {
    let best = reported.iter().min_by_key(|a| rank(a))?;
    if let Some(old) = old {
        let in_use = working == Some(old) && !is_relayed(old);
        if in_use || rank(old) < rank(best) || (rank(old) == rank(best) && reported.contains(old)) {
            return None;
        }
    }
    Some(best.clone())
}

/// Whether an address heard from someone else may take the place of `old`: only when ours keeps failing, and never one
/// of a worse kind.
fn hearsay_replaces(old: &Multiaddr, new: &Multiaddr, fails: u32) -> bool {
    fails >= 3 && rank(new) <= rank(old)
}

fn load_peers(path: &std::path::Path) -> Vec<Multiaddr> {
    std::fs::read_to_string(path).map(|t| t.lines().filter_map(|l| l.trim().parse().ok()).take(MAX_KNOWN).collect()).unwrap_or_default()
}

fn save_peers(path: &std::path::Path, known: &HashMap<PeerId, Multiaddr>) {
    let mut lines: Vec<String> = known.values().map(|a| a.to_string()).collect();
    lines.sort();
    let tmp = path.with_extension("tmp");
    // best effort: losing this file only costs a slower start
    if std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Reads saved bans: one `peer_id seconds_left strikes` per line, where the time left was worked out when the
/// file was written (see `save_bans_if_changed`). Lines that do not parse are skipped.
fn load_bans(path: &std::path::Path) -> Vec<(PeerId, u64, u32)> {
    let Ok(text) = std::fs::read_to_string(path) else { return vec![] };
    let mut lines = text.lines();
    // first line: when the file was written (Unix seconds), so the time spent offline counts
    let Some(written) = lines.next().and_then(|l| l.trim().parse::<u64>().ok()) else { return vec![] };
    let gone = unix_now().saturating_sub(written);
    lines
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let peer = f.next()?.parse::<PeerId>().ok()?;
            let left = f.next()?.parse::<u64>().ok()?.checked_sub(gone).filter(|n| *n > 0)?;
            let strikes = f.next()?.parse::<u32>().ok()?;
            Some((peer, left, strikes))
        })
        .take(4096)
        .collect()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Writes the bans to disk when they have changed since the last write, so that a restart is not a way around a ban.
fn save_bans_if_changed(st: &mut State) {
    let Some(path) = st.disc.bans_path.clone() else { return };
    let now = st.now();
    let current = st.rep.export(now);
    let mut key: Vec<(PeerId, u32)> = current.iter().map(|(p, _, n)| (*p, *n)).collect();
    key.sort();
    if key == st.saved_bans {
        return;
    }
    let mut text = format!("{}\n", unix_now());
    for (p, left, n) in &current {
        text.push_str(&format!("{p} {left} {n}\n"));
    }
    let tmp = path.with_extension("tmp");
    // best effort, like the peer list: if it fails the next change tries again
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        st.saved_bans = key;
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Tells the DHT where a peer can be reached (does nothing when the DHT is off).
fn kad_add(swarm: &mut Swarm<Behaviour>, peer: &PeerId, addr: Multiaddr) {
    if let Some(k) = swarm.behaviour_mut().kad.as_mut() {
        k.add_address(peer, addr);
    }
}

fn with_peer(addr: &Multiaddr, peer: PeerId) -> Multiaddr {
    if matches!(addr.iter().last(), Some(Protocol::P2p(_))) { addr.clone() } else { addr.clone().with(Protocol::P2p(peer)) }
}

/// Counts misbehaviour; when it adds up to a ban, cuts the connection and keeps the peer out.
fn penalize(swarm: &mut Swarm<Behaviour>, st: &mut State, peer: PeerId, points: i32, why: &str) {
    if st.protected.contains(&peer) {
        tracing::debug!("p2p: {peer} -{points}: {why} (not counted: swap in progress)");
        return;
    }
    let now = st.now();
    if let Some(secs) = st.rep.penalize(peer, points, now) {
        tracing::warn!("p2p: banning {peer} for {secs} s ({why})");
        enforce_ban(swarm, st, peer);
    } else {
        tracing::debug!("p2p: {peer} -{points}: {why}");
    }
}

fn enforce_ban(swarm: &mut Swarm<Behaviour>, st: &mut State, peer: PeerId) {
    swarm.behaviour_mut().gossip.blacklist_peer(&peer);
    let _ = swarm.disconnect_peer_id(peer);
    // nothing else will be sent to or accepted from it: fail what was waiting
    for w in st.dial_waiters.remove(&peer).unwrap_or_default() {
        let _ = w.send(Err(NetError::Unreachable("this peer is banned".into())));
    }
}

fn nat_name(n: &autonat::NatStatus) -> &'static str {
    match n {
        autonat::NatStatus::Unknown => "unknown",
        autonat::NatStatus::Public(_) => "public",
        autonat::NatStatus::Private => "private",
    }
}

/// When we cannot be reached directly, ask up to two connected relays to carry connections to us. The relay client
/// keeps the reservation alive; our relayed address is then announced to peers through identify.
/// Offers this node as a relay only while it has an address others can really reach (not just a relay's circuit
/// address), and only changes that while no connection runs through a relay: libp2p-relay 0.22 notifies every
/// connection of a status change and panics on a relayed one.
fn sync_relay_status(swarm: &mut Swarm<Behaviour>, st: &mut State) {
    let want = st.external.iter().any(|a| !a.iter().any(|p| matches!(p, Protocol::P2pCircuit)));
    if want == st.relay_serving || !st.relayed_conns.is_empty() {
        return;
    }
    if let Some(r) = swarm.behaviour_mut().relay.as_mut() {
        r.set_status(Some(if want { relay::Status::Enable } else { relay::Status::Disable }));
        st.relay_serving = want;
        tracing::debug!("p2p: relay service {}", if want { "on" } else { "off" });
    }
}

/// Whether to take part in the DHT as one of the peers that hold records and answer lookups. A dexd that nobody can
/// reach directly only asks: otherwise everyone's DHT keeps it in its table and goes on dialling it (through a relay, or
/// at a dead address once it is off), and lookups wait for it. Its own offers are still announced and found as before.
fn dht_mode(nat: &autonat::NatStatus, external: &[Multiaddr]) -> kad::Mode {
    if *nat == autonat::NatStatus::Private && external.iter().all(is_relayed) { kad::Mode::Client } else { kad::Mode::Server }
}

fn sync_dht_mode(swarm: &mut Swarm<Behaviour>, st: &State) {
    let mode = dht_mode(&st.nat, &st.external);
    if let Some(k) = swarm.behaviour_mut().kad.as_mut()
        && k.mode() != mode
    {
        tracing::debug!("p2p: DHT {mode}");
        k.set_mode(Some(mode));
    }
}

fn try_reserve(swarm: &mut Swarm<Behaviour>, st: &mut State) {
    if st.nat != autonat::NatStatus::Private || st.relayed.len() >= 2 {
        return;
    }
    let candidates: Vec<(PeerId, Multiaddr)> = st
        .peers
        .values()
        .filter(|p| p.outbound && st.relay_capable.contains(&p.peer_id) && !st.relayed.contains_key(&p.peer_id) && !st.hole_punched.contains(&p.peer_id))
        .filter(|p| st.relay_backoff.get(&p.peer_id).is_none_or(|(_, next)| *next <= Instant::now()))
        .map(|p| (p.peer_id, with_peer(&p.address, p.peer_id)))
        .collect();
    for (peer, addr) in candidates.into_iter().take(2 - st.relayed.len()) {
        match swarm.listen_on(addr.with(Protocol::P2pCircuit)) {
            Ok(id) => {
                tracing::info!("p2p: not directly reachable; asking {peer} to relay for us");
                st.relayed.insert(peer, id);
            }
            Err(e) => tracing::debug!("p2p: cannot use {peer} as relay: {e}"),
        }
    }
}

fn provide(swarm: &mut Swarm<Behaviour>, key: &[u8]) {
    if let Some(k) = swarm.behaviour_mut().kad.as_mut()
        && let Err(e) = k.start_providing(kad::RecordKey::new(&key))
    {
        tracing::debug!("provide: {e}");
    }
}

/// When a new announcement in the DHT is sent again. The message has no answer, and libp2p now and then loses one without
/// noticing (seen on a busy computer); dexd's own next one is ten minutes later.
const PROVIDE_AGAIN: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(40)];
/// A key not announced for this long counts as new.
const PROVIDE_NEW: Duration = Duration::from_secs(1800);

/// What we announce in the DHT: when it was last asked for, since when it is new, and how often it was sent again.
#[derive(Default)]
struct Provided(HashMap<Vec<u8>, (Instant, Instant, usize)>);

impl Provided {
    fn asked(&mut self, key: Vec<u8>, now: Instant) {
        self.0.retain(|_, (last, ..)| now.duration_since(*last) < PROVIDE_NEW);
        self.0.entry(key).or_insert((now, now, 0)).0 = now;
    }

    fn due(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = vec![];
        for (key, (_, first, sent)) in &mut self.0 {
            if PROVIDE_AGAIN.get(*sent).is_some_and(|d| now.duration_since(*first) >= *d) {
                *sent += 1;
                out.push(key.clone());
            }
        }
        out
    }
}

/// Dials remembered peers until enough are connected, backing off from the ones that fail.
fn maintain(swarm: &mut Swarm<Behaviour>, st: &mut State) {
    for p in st.rep.expire(st.now()) {
        swarm.behaviour_mut().gossip.remove_blacklisted_peer(&p);
        tracing::info!("p2p: ban on {p} ended");
    }
    sync_relay_status(swarm, st);
    try_reserve(swarm, st);
    close_extra(swarm, st);
    for key in st.provided.due(Instant::now()) {
        provide(swarm, &key);
    }
    save_bans_if_changed(st);
    if st.dirty {
        if let Some(p) = &st.disc.peers_path {
            save_peers(p, &st.known);
        }
        st.dirty = false;
    }
    if st.peers.len() >= st.disc.target {
        return;
    }
    let now = Instant::now();
    // seeds known only by address: dial those that are due (a seed we are connected to is skipped)
    let connected: Vec<Multiaddr> = st.peers.values().map(|p| strip_peer(&p.address)).collect();
    for seed in st.anon_seeds.iter_mut() {
        if seed.next <= now && !connected.contains(&seed.addr) {
            seed.fails = seed.fails.saturating_add(1);
            seed.next = now + Duration::from_secs((15u64 << seed.fails.min(6)).min(900));
            let opts = DialOpts::unknown_peer_id().address(seed.addr.clone()).build();
            let id = opts.connection_id();
            if swarm.dial(opts).is_ok() {
                st.dials.ours(id, "seed addresses");
            }
        }
    }
    let me = *swarm.local_peer_id();
    let mut candidates: Vec<(u32, bool, PeerId)> = st
        .known
        .keys()
        .filter(|p| **p != me && !st.peers.contains_key(p) && !st.rep.is_banned(p, st.now()))
        .filter(|p| st.backoff.get(p).is_none_or(|b| b.next <= now))
        .filter(|p| !st.known.get(p).is_some_and(|a| relay_still_connecting(a, &st.peers, st.clock.elapsed())))
        .map(|p| (st.backoff.get(p).map_or(0, |b| b.fails), st.known.get(p).is_some_and(is_relayed), *p))
        .collect();
    candidates.sort();
    for (fails, _, peer) in candidates.into_iter().take((st.disc.target - st.peers.len()).min(3)) {
        if let Some(addr) = st.known.get(&peer).cloned() {
            // not tried again until this attempt has had time to finish
            let since = st.backoff.get(&peer).map_or(now, |b| b.since);
            st.backoff.insert(peer, Backoff { fails, next: now + Duration::from_secs(15), since });
            let _ = dial_counted(swarm, st, addr, "saved peers (every 3 s, 3 at a time)", false);
        }
    }
    if let Some(line) = st.dials.take_summary(Instant::now(), st.gate.take_blocked()) {
        tracing::info!("p2p: {line}");
    }
}

async fn run(mut swarm: Swarm<Behaviour>, mut cmd: mpsc::Receiver<Cmd>, out: Out, id_proto: String, known: HashMap<PeerId, Multiaddr>, mut disc: Discovery, gate: Gate) {
    let (internal_tx, mut internal_rx) = mpsc::channel(256);
    let disc_seeds = std::mem::take(&mut disc.seeds);
    let declared = disc.declared.clone();
    let asked = if disc.map_port.is_some() { Router::Asking } else { Router::Off };
    let mut st = State {
        listen: vec![],
        peers: HashMap::new(),
        // not handed to the DHT: they are dialled directly, and join it when they answer (see `Identify`)
        known,
        dial_waiters: HashMap::new(),
        dialing: HashMap::new(),
        anon_dials: HashMap::new(),
        send_waiters: HashMap::new(),
        inflight: HashMap::new(),
        book_inflight: HashMap::new(),
        internal: internal_tx,
        disc,
        backoff: HashMap::new(),
        online_since: None,
        pex_asked: HashSet::new(),
        versions: HashMap::new(),
        dirty: true,
        provided: Provided::default(),
        finding: HashMap::new(),
        nat: autonat::NatStatus::Unknown,
        external: declared,
        upnp: asked,
        mapped: RouterInfo::new(asked),
        relay_capable: HashSet::new(),
        relayed: HashMap::new(),
        relay_backoff: HashMap::new(),
        relayed_conns: HashSet::new(),
        conns: HashMap::new(),
        hole_punched: HashSet::new(),
        relay_serving: false,
        rep: Reputation::new(),
        clock: Instant::now(),
        protected: HashSet::new(),
        relay_load: RelayLoad::default(),
        dials: DialStats::new(Instant::now()),
        gate,
        saved_bans: vec![],
        anon_seeds: disc_seeds.into_iter().map(|addr| AnonSeed { addr, fails: 0, next: Instant::now() }).collect(),
    };
    if let Some(path) = st.disc.bans_path.clone() {
        let saved = load_bans(&path);
        st.rep.import(&saved, st.now());
        for (peer, ..) in &saved {
            swarm.behaviour_mut().gossip.blacklist_peer(peer);
        }
        st.saved_bans = saved.iter().map(|(p, _, n)| (*p, *n)).collect();
        st.saved_bans.sort();
        if !saved.is_empty() {
            tracing::info!("p2p: {} ban(s) restored from the last run", st.rep.bans(st.now()).len());
        }
    }
    let (router_tx, mut router_rx) = mpsc::unbounded_channel();
    if let Some(port) = st.disc.map_port {
        tokio::spawn(portmap::run(port, router_tx));
    }
    let mut tick = tokio::time::interval(MAINTAIN_EVERY);
    loop {
        tokio::select! {
            c = cmd.recv() => match c {
                None => break,
                Some(c) => on_command(&mut swarm, &mut st, c),
            },
            i = internal_rx.recv() => if let Some(i) = i { on_internal(&mut swarm, &mut st, i) },
            Some(r) = router_rx.recv() => on_router(&mut swarm, &mut st, r),
            _ = tick.tick() => maintain(&mut swarm, &mut st),
            ev = swarm.select_next_some() => on_event(&mut swarm, &mut st, &out, &id_proto, ev),
        }
    }
    save_bans_if_changed(&mut st);
}

/// What to say of the two ways the router was asked.
fn router_info(upnp: Router, mapped: RouterInfo) -> RouterInfo {
    let state = match (upnp, mapped.state) {
        (Router::Opened(a), _) | (_, Router::Opened(a)) => Router::Opened(a),
        // the more telling answer; UPnP may never hear one (see `portmap`)
        (u, Router::NoAnswer) => u,
        (_, m) => m,
    };
    RouterInfo { state, ..mapped }
}

fn tcp_addr(a: std::net::SocketAddrV4) -> Multiaddr {
    Multiaddr::from(*a.ip()).with(Protocol::Tcp(a.port()))
}

/// News about our port on the router (NAT-PMP or PCP).
fn on_router(swarm: &mut Swarm<Behaviour>, st: &mut State, new: RouterInfo) {
    tracing::info!("p2p: the router ({}) says: {:?}", new.gateway.map_or("none found".into(), |g| g.to_string()), new.state);
    drop_mapped(swarm, st);
    st.mapped = new;
    if let Router::Opened(a) = new.state {
        // others are told about the address once a peer has reached us there
        swarm.behaviour_mut().autonat.probe_address(tcp_addr(a));
    }
}

/// The address the router gave us does not work, or no longer: stop telling others about it.
fn drop_mapped(swarm: &mut Swarm<Behaviour>, st: &mut State) {
    if let Router::Opened(a) = st.mapped.state {
        let a = tcp_addr(a);
        if !st.disc.declared.contains(&a) && st.upnp != st.mapped.state && st.external.contains(&a) {
            swarm.remove_external_address(&a);
            st.external.retain(|x| *x != a);
            sync_relay_status(swarm, st);
            sync_dht_mode(swarm, st);
        }
    }
}

fn on_internal(swarm: &mut Swarm<Behaviour>, st: &mut State, i: Internal) {
    match i {
        Internal::BookReply { channel, data } => {
            let _ = swarm.behaviour_mut().book.send_response(channel, data);
        }
        Internal::Verdict { id, from, verdict } => {
            let acceptance = match verdict {
                Verdict::Accept => MessageAcceptance::Accept,
                Verdict::Reject => MessageAcceptance::Reject,
                Verdict::Ignore => MessageAcceptance::Ignore,
            };
            let _ = swarm.behaviour_mut().gossip.report_message_validation_result(&id, &from, acceptance);
            if verdict == Verdict::Reject {
                penalize(swarm, st, from, 20, "sent an invalid message");
            }
        }
    }
}

fn start_send(swarm: &mut Swarm<Behaviour>, st: &mut State, peer: PeerId, q: Queued) {
    match q {
        Queued::Swap(data, reply) => {
            let id = swarm.behaviour_mut().swap.send_request(&peer, data);
            st.inflight.insert(id, reply);
        }
        Queued::Book(data, reply) => {
            let id = swarm.behaviour_mut().book.send_request(&peer, data);
            st.book_inflight.insert(id, reply);
        }
    }
}

/// Dials `addr` and counts the dial against its peer (if the address names one).
fn dial_counted(swarm: &mut Swarm<Behaviour>, st: &mut State, addr: Multiaddr, source: &'static str, asked_for: bool) -> Result<(), libp2p::swarm::DialError> {
    let peer = peer_of(&addr);
    let opts = DialOpts::unknown_peer_id().address(addr).build();
    let id = opts.connection_id();
    if asked_for {
        st.gate.allow_next(id);
    }
    swarm.dial(opts)?;
    st.dials.ours(id, source);
    if let Some(p) = peer {
        *st.dialing.entry(p).or_insert(0) += 1;
    }
    Ok(())
}

/// A dial to `peer` has just failed: true if another dial of ours to it is still running. Then the failure is not
/// reported yet: waiting callers are answered by the dial that is left (success when it connects, the error when the
/// last one fails). Without this, a relayed dial that loses a race with its sibling (dexd's background dialing, or a
/// second request) answered "oneshot canceled" although the peer was about to connect.
fn still_dialing(st: &mut State, peer: &PeerId) -> bool {
    let n = st.dialing.entry(*peer).or_insert(0);
    *n = n.saturating_sub(1);
    *n > 0
}

fn queue_or_send(swarm: &mut Swarm<Behaviour>, st: &mut State, peer: PeerId, q: Queued) {
    if st.peers.contains_key(&peer) {
        start_send(swarm, st, peer, q);
    } else if let Some(addr) = st.known.get(&peer).cloned() {
        st.send_waiters.entry(peer).or_default().push(q);
        let _ = dial_counted(swarm, st, addr, "a message waiting for a peer", true);
    } else {
        let e = NetError::Unreachable("this peer is not connected and its address is not known".into());
        match q {
            Queued::Swap(_, r) => {
                let _ = r.send(Err(e));
            }
            Queued::Book(_, r) => {
                let _ = r.send(Err(e));
            }
        }
    }
}

fn on_command(swarm: &mut Swarm<Behaviour>, st: &mut State, c: Cmd) {
    match c {
        Cmd::Info { reply } => {
            let mut listen = st.listen.clone();
            listen.sort();
            let _ = reply.send(NetInfo { peer_id: *swarm.local_peer_id(), listen_addrs: listen, peers: st.peers.values().map(|p| PeerInfo { version: st.versions.get(&p.peer_id).cloned(), connections: st.conns.get(&p.peer_id).map_or(1, |c| c.len() as u32), ..p.clone() }).collect(), known: st.known.values().cloned().collect(), nat: nat_name(&st.nat).into(), external_addrs: st.external.clone(), relays: st.relayed.keys().cloned().collect(), router: router_info(st.upnp, st.mapped), bans: st.rep.bans(st.now()) });
        }
        Cmd::Remember { addr } => {
            let me = *swarm.local_peer_id();
            st.dirty |= add_known(&mut st.known, addr, me, true, false);
        }
        Cmd::Dial { addr, reply } => {
            let Some(peer) = peer_of(&addr) else {
                // no peer id: connect and learn it from the Noise handshake
                if !usable(&addr, true) || addr.iter().count() > 12 {
                    let _ = reply.send(Err(NetError::BadAddress("the address must start with /ip4, /ip6 or /dns and give a TCP port, for example 203.0.113.5:7651".into())));
                    return;
                }
                if let Some(p) = st.peers.values().find(|p| strip_peer(&p.address) == addr) {
                    let _ = reply.send(Ok(p.peer_id));
                    return;
                }
                let opts = DialOpts::unknown_peer_id().address(addr).build();
                let id = opts.connection_id();
                st.gate.allow_next(id);
                match swarm.dial(opts) {
                    Ok(()) => {
                        st.dials.ours(id, "a request to connect (net.connect)");
                        st.anon_dials.insert(id, reply);
                    }
                    Err(e) => {
                        let _ = reply.send(Err(NetError::Unreachable(e.to_string())));
                    }
                }
                return;
            };
            if st.rep.is_banned(&peer, st.now()) {
                let _ = reply.send(Err(NetError::Unreachable("this peer is banned".into())));
                return;
            }
            if peer == *swarm.local_peer_id() {
                let _ = reply.send(Err(NetError::BadAddress("that is this dexd's own address".into())));
                return;
            }
            let me = *swarm.local_peer_id();
            st.dirty |= add_known(&mut st.known, addr.clone(), me, true, true);
            if st.peers.contains_key(&peer) {
                let _ = reply.send(Ok(peer));
                return;
            }
            st.dial_waiters.entry(peer).or_default().push(reply);
            if let Err(e) = dial_counted(swarm, st, addr, "a request to connect (net.connect)", true) {
                // "already dialing" is fine: the waiter is answered when that dial ends
                tracing::debug!("dial: {e}");
            }
        }
        Cmd::DialPeer { peer, reply } => {
            if st.peers.contains_key(&peer) {
                let _ = reply.send(Ok(()));
                return;
            }
            let (tx, rx) = oneshot::channel();
            st.dial_waiters.entry(peer).or_default().push(tx);
            tokio::spawn(async move {
                let r = match rx.await {
                    Ok(r) => r.map(|_| ()),
                    Err(_) => Err(NetError::Stopped),
                };
                let _ = reply.send(r);
            });
            // the address remembered for it, besides what the DHT knows
            let opts = DialOpts::peer_id(peer).addresses(st.known.get(&peer).cloned().into_iter().collect()).extend_addresses_through_behaviour().build();
            let dial_id = opts.connection_id();
            st.gate.allow_next(dial_id);
            match swarm.dial(opts) {
                Ok(()) => {
                    st.dials.ours(dial_id, "a request to reach a peer (swap or order book)");
                    *st.dialing.entry(peer).or_insert(0) += 1
                }
                // Already connected, or another dial to this peer is running (dexd's own background dialing, or an earlier
                // request): not a failure. The waiter just registered is answered when that connection is up, or with
                // the error if it fails.
                Err(libp2p::swarm::DialError::DialPeerConditionFalse(_)) => tracing::debug!("dial {peer}: already connected or dialing, waiting for it"),
                Err(e) => {
                    tracing::debug!("dial {peer}: {e}");
                    for w in st.dial_waiters.remove(&peer).unwrap_or_default() {
                        let _ = w.send(Err(NetError::Unreachable(e.to_string())));
                    }
                }
            }
        }
        Cmd::AddExternal { addr } => {
            // declared by hand: libp2p reports no event for this, so it is recorded here
            swarm.add_external_address(addr.clone());
            if !st.external.contains(&addr) {
                st.external.push(addr);
            }
            sync_relay_status(swarm, st);
            sync_dht_mode(swarm, st);
        }
        Cmd::Protect { peers } => st.protected = peers,
        Cmd::Penalize { peer, points } => penalize(swarm, st, peer, points, "reported by dexd"),
        Cmd::Ban { peer, secs } => {
            let now = st.now();
            st.rep.ban(peer, secs, now);
            tracing::warn!("p2p: {peer} banned for {} s", secs.min(crate::reputation::MAX_BAN_SECS));
            enforce_ban(swarm, st, peer);
        }
        Cmd::Unban { peer, reply } => {
            let was = st.rep.unban(&peer);
            swarm.behaviour_mut().gossip.remove_blacklisted_peer(&peer);
            let _ = reply.send(was);
        }
        Cmd::ReserveRelay { addr, reply } => {
            let Some(relay) = peer_of(&addr) else {
                let _ = reply.send(Err(NetError::BadAddress("the relay's address must end with /p2p/<peer id>".into())));
                return;
            };
            let r = swarm.listen_on(addr.with(Protocol::P2pCircuit)).map_err(|e| NetError::Unreachable(e.to_string()));
            let _ = reply.send(r.map(|id| {
                st.relayed.insert(relay, id);
            }));
        }
        Cmd::Provide { key } => {
            provide(swarm, &key);
            st.provided.asked(key, Instant::now());
        }
        Cmd::FindProviders { key, found } => {
            if let Some(k) = swarm.behaviour_mut().kad.as_mut() {
                let id = k.get_providers(kad::RecordKey::new(&key));
                st.finding.insert(id, (HashSet::new(), found));
            }
        }
        Cmd::Send { peer, data, reply } => queue_or_send(swarm, st, peer, Queued::Swap(data, reply)),
        Cmd::BookRequest { peer, data, reply } => queue_or_send(swarm, st, peer, Queued::Book(data, reply)),
        Cmd::Subscribe { topic, reply } => {
            let r = swarm.behaviour_mut().gossip.subscribe(&IdentTopic::new(topic)).map(|_| ()).map_err(|e| NetError::Start(format!("cannot join the topic: {e}")));
            let _ = reply.send(r);
        }
        Cmd::Unsubscribe { topic } => {
            swarm.behaviour_mut().gossip.unsubscribe(&IdentTopic::new(topic));
        }
        Cmd::Publish { topic, data, reply } => {
            let r = match swarm.behaviour_mut().gossip.publish(IdentTopic::new(topic), data) {
                Ok(_) => Ok(()),
                // nobody to send it to yet, or already published: not a failure
                Err(gossipsub::PublishError::NoPeersSubscribedToTopic) | Err(gossipsub::PublishError::Duplicate) => Ok(()),
                Err(e) => Err(NetError::NotDelivered(e.to_string())),
            };
            let _ = reply.send(r);
        }
    }
}

/// Counts outgoing dials under whoever made them, and says so in the debug log when one fails (see `dialstats`).
fn note_dial(st: &mut State, ev: &SwarmEvent<BehaviourEvent>) {
    match ev {
        SwarmEvent::Dialing { connection_id, .. } => {
            st.dials.started(*connection_id);
        }
        SwarmEvent::ConnectionEstablished { connection_id, peer_id, endpoint, .. } => {
            st.gate.connected(peer_id);
            if matches!(endpoint, ConnectedPoint::Dialer { .. }) {
                st.dials.connected(connection_id);
            }
        }
        // the gate refused it before it began: not a dial, and not a failure of the peer
        SwarmEvent::OutgoingConnectionError { connection_id, error: libp2p::swarm::DialError::Denied { .. }, .. } => st.dials.denied(connection_id),
        SwarmEvent::OutgoingConnectionError { connection_id, peer_id, error, .. } => {
            let (any_relayed, all_relayed) = match error {
                libp2p::swarm::DialError::Transport(list) => {
                    let relayed = |a: &Multiaddr| a.iter().any(|p| matches!(p, Protocol::P2pCircuit));
                    (list.iter().any(|(a, _)| relayed(a)), !list.is_empty() && list.iter().all(|(a, _)| relayed(a)))
                }
                _ => (false, false),
            };
            // It could not be reached: keep further tries at it spaced out. A failure while we have nobody says more about
            // our own connection than about the peer, and one while we are connected to it is a hole punch that did not
            // work, which has its own few tries.
            let tried = matches!(error, libp2p::swarm::DialError::Transport(list) if !list.is_empty());
            if let Some(p) = peer_id
                && (all_relayed || tried && !st.peers.is_empty() && !st.peers.contains_key(p))
            {
                st.gate.failure(*p, Instant::now());
            }
            let source = st.dials.failed(connection_id, any_relayed);
            let who = peer_id.map_or("an unknown peer".to_string(), |p| p.to_string());
            tracing::debug!("p2p: dial to {who} by {source} failed{}: {error}", if any_relayed { " (through a relay)" } else { "" });
        }
        _ => {}
    }
}

fn on_event(swarm: &mut Swarm<Behaviour>, st: &mut State, out: &Out, id_proto: &str, ev: SwarmEvent<BehaviourEvent>) {
    note_dial(st, &ev);
    match ev {
        SwarmEvent::NewListenAddr { address, .. } => {
            // a relay slot reports its address again at every renewal
            if !st.listen.contains(&address) {
                tracing::info!("p2p: listening on {address}");
                st.listen.push(address);
            }
        }
        SwarmEvent::ListenerClosed { listener_id, addresses, .. } => {
            st.listen.retain(|a| !addresses.contains(a));
            // a relay refused us or dropped our slot: let `try_reserve` ask again (or ask another), after a pause
            if let Some(relay) = st.relayed.iter().find(|(_, id)| **id == listener_id).map(|(p, _)| *p) {
                st.relayed.remove(&relay);
                let now = Instant::now();
                st.relay_backoff.retain(|_, (_, next)| now.saturating_duration_since(*next) < Duration::from_secs(3600));
                let fails = st.relay_backoff.get(&relay).map_or(0, |b| b.0);
                st.relay_backoff.insert(relay, (fails + 1, now + relay_wait(fails)));
                tracing::info!("p2p: {relay} no longer relays for us; asking again in {} s", relay_wait(fails).as_secs());
            }
        }
        SwarmEvent::ExpiredListenAddr { address, .. } => st.listen.retain(|a| *a != address),
        SwarmEvent::ConnectionEstablished { peer_id, connection_id, .. } if st.rep.is_banned(&peer_id, st.now()) => {
            if let Some(w) = st.anon_dials.remove(&connection_id) {
                let _ = w.send(Err(NetError::Unreachable("this peer is banned".into())));
            }
            let _ = swarm.disconnect_peer_id(peer_id);
        }
        SwarmEvent::ConnectionEstablished { peer_id, endpoint, connection_id, .. } => {
            if endpoint.is_relayed() {
                st.relayed_conns.insert(connection_id);
            }
            let (address, outbound) = match &endpoint {
                ConnectedPoint::Dialer { address, .. } => (address.clone(), true),
                ConnectedPoint::Listener { send_back_addr, .. } => (send_back_addr.clone(), false),
            };
            st.conns.entry(peer_id).or_default().push(Conn { id: connection_id, dialed: outbound, relayed: endpoint.is_relayed(), since: Instant::now(), address: address.clone() });
            // a seed given only as an address now has a peer id: remember it like any other peer
            if outbound {
                let bare = strip_peer(&address);
                if let Some(seed) = st.anon_seeds.iter_mut().find(|s| s.addr == bare) {
                    seed.fails = 0;
                    seed.next = Instant::now() + Duration::from_secs(15);
                    let full = bare.with(Protocol::P2p(peer_id));
                    if add_known(&mut st.known, full.clone(), *swarm.local_peer_id(), st.disc.allow_local, true) {
                        kad_add(swarm, &peer_id, full);
                        st.dirty = true;
                    }
                }
            }
            if let Some(w) = st.anon_dials.remove(&connection_id) {
                // the user dialled an address without a peer id: remember it with the id we found
                let full = with_peer(&strip_peer(&address), peer_id);
                if add_known(&mut st.known, full.clone(), *swarm.local_peer_id(), true, true) {
                    kad_add(swarm, &peer_id, full);
                    st.dirty = true;
                }
                let _ = w.send(Ok(peer_id));
            }
            let is_new = st.peers.insert(peer_id, PeerInfo { peer_id, address, outbound, version: None, connections: 1 }).is_none();
            st.backoff.remove(&peer_id);
            st.online_since.get_or_insert_with(Instant::now);
            if is_new {
                tracing::info!("p2p: connected to {peer_id}");
                if st.pex_asked.insert(peer_id) {
                    swarm.behaviour_mut().pex.send_request(&peer_id, Vec::new());
                }
                let _ = out.peers.try_send(PeerEvent::Connected(peer_id));
            }
            st.dialing.remove(&peer_id);
            for w in st.dial_waiters.remove(&peer_id).unwrap_or_default() {
                let _ = w.send(Ok(peer_id));
            }
            for q in st.send_waiters.remove(&peer_id).unwrap_or_default() {
                start_send(swarm, st, peer_id, q);
            }
        }
        SwarmEvent::ConnectionClosed { peer_id, num_established, connection_id, endpoint, cause } => {
            let was_relayed = st.relayed_conns.remove(&connection_id);
            if let Some(list) = st.conns.get_mut(&peer_id) {
                list.retain(|c| c.id != connection_id);
                if list.is_empty() {
                    st.conns.remove(&peer_id);
                }
            }
            // why it ended: no cause means we closed it on purpose (a limit, or nothing needed it any more)
            let how = format!(
                "{}{}, {}",
                if endpoint.is_dialer() { "we dialled" } else { "they dialled" },
                if was_relayed { " through a relay" } else { "" },
                cause.map_or("closed by us".to_string(), |c| c.to_string())
            );
            if num_established == 0 && st.peers.remove(&peer_id).is_some() {
                let version = st.versions.remove(&peer_id).map_or(String::new(), |v| format!(" [{v}]"));
                tracing::info!("p2p: disconnected from {peer_id}{version} ({how})");
                st.pex_asked.remove(&peer_id);
                st.relay_capable.remove(&peer_id);
                st.relayed.remove(&peer_id);
                st.hole_punched.remove(&peer_id);
                if st.peers.is_empty() {
                    st.online_since = None;
                }
                let _ = out.peers.try_send(PeerEvent::Disconnected(peer_id));
            }
        }
        SwarmEvent::OutgoingConnectionError { connection_id, error, .. } if st.anon_dials.contains_key(&connection_id) => {
            if let Some(w) = st.anon_dials.remove(&connection_id) {
                let _ = w.send(Err(NetError::Unreachable(error.to_string())));
            }
        }
        SwarmEvent::OutgoingConnectionError { peer_id: Some(peer), .. } if st.peers.contains_key(&peer) => {
            // One of several dials to the same peer failed (dexd's own background dialing can race a requested dial,
            // and a relayed dial is cancelled when a sibling wins), but the peer is connected: the request succeeded,
            // and there is no reason to answer with an error or to back off from a peer we are talking to.
            for w in st.dial_waiters.remove(&peer).unwrap_or_default() {
                let _ = w.send(Ok(peer));
            }
        }
        SwarmEvent::OutgoingConnectionError { peer_id: Some(peer), .. } if still_dialing(st, &peer) => {}
        // Held back by the gate, not tried: no failure of the peer. Counting it would put off our own next try each time
        // the DHT asks, and a peer that is back would never be found. (With someone waiting, they get the error below.)
        SwarmEvent::OutgoingConnectionError { peer_id: Some(peer), error: libp2p::swarm::DialError::Denied { .. }, .. } if !st.dial_waiters.contains_key(&peer) && !st.send_waiters.contains_key(&peer) => {}
        SwarmEvent::OutgoingConnectionError { peer_id: Some(peer), error, .. } => {
            let now = Instant::now();
            let (fails, since) = st.backoff.get(&peer).map_or((1, now), |b| (b.fails + 1, b.since));
            let wait = 30u64.saturating_mul(1 << fails.min(7)).min(3600);
            if !st.disc.pinned.contains(&peer) && st.known.get(&peer).is_some_and(|a| give_up(a, since, st.online_since, now)) {
                tracing::debug!("p2p: forgetting {peer}: it has not answered for a long time");
                st.known.remove(&peer);
                st.backoff.remove(&peer);
                if let Some(k) = swarm.behaviour_mut().kad.as_mut() {
                    k.remove_peer(&peer);
                }
                st.dirty = true;
            } else {
                st.backoff.insert(peer, Backoff { fails, next: now + Duration::from_secs(wait), since });
            }
            let e = NetError::Unreachable(error.to_string());
            for w in st.dial_waiters.remove(&peer).unwrap_or_default() {
                let _ = w.send(Err(e.clone()));
            }
            for q in st.send_waiters.remove(&peer).unwrap_or_default() {
                match q {
                    Queued::Swap(_, r) => {
                        let _ = r.send(Err(e.clone()));
                    }
                    Queued::Book(_, r) => {
                        let _ = r.send(Err(e.clone()));
                    }
                }
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received { peer_id, info, .. })) => {
            if info.protocol_version != id_proto {
                // a dexd of another network: never keep it
                tracing::warn!("p2p: {peer_id} is on another network ({}); disconnecting", info.protocol_version);
                let _ = swarm.disconnect_peer_id(peer_id);
            } else {
                // the version is only known now, not when the connection opened; say it once per connection
                if st.versions.get(&peer_id) != Some(&info.agent_version) {
                    tracing::info!("p2p: {peer_id} is {}", info.agent_version);
                    st.versions.insert(peer_id, info.agent_version.clone());
                }
                if info.protocols.contains(&relay::HOP_PROTOCOL_NAME) {
                    st.relay_capable.insert(peer_id);
                    try_reserve(swarm, st);
                } else {
                    st.relay_capable.remove(&peer_id);
                }
                // the address the peer says it listens on, for later reconnection and for sharing
                let me = *swarm.local_peer_id();
                for a in info.listen_addrs.iter().filter(|a| usable(a, st.disc.allow_local)) {
                    kad_add(swarm, &peer_id, a.clone());
                }
                let reported: Vec<Multiaddr> = info.listen_addrs.iter().filter(|a| usable(a, st.disc.allow_local)).map(|a| with_peer(a, peer_id)).filter(|a| peer_of(a) == Some(peer_id)).collect();
                let working = st.peers.get(&peer_id).filter(|p| p.outbound).map(|p| with_peer(&p.address, peer_id));
                if !(st.disc.pinned.contains(&peer_id) && st.known.contains_key(&peer_id))
                    && let Some(a) = from_peer_itself(st.known.get(&peer_id), &reported, working.as_ref())
                {
                    st.dirty |= add_known(&mut st.known, a, me, st.disc.allow_local, true);
                }
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Pex(request_response::Event::Message { peer, message, .. })) => match message {
            request_response::Message::Request { channel, .. } => {
                let text = pex_share(&st.known, &st.peers, peer, st.disc.allow_local);
                let _ = swarm.behaviour_mut().pex.send_response(channel, text.join("\n").into_bytes());
            }
            request_response::Message::Response { response, .. } => {
                let me = *swarm.local_peer_id();
                let text = String::from_utf8_lossy(&response);
                for a in text.lines().take(PEX_SHARE).filter_map(|l| l.trim().parse::<Multiaddr>().ok()) {
                    // a relayed address from a stranger is not put in the DHT: the DHT dials its whole table on a timer
                    if let Some(p) = peer_of(&a)
                        && !is_relayed(&a)
                    {
                        kad_add(swarm, &p, a.clone());
                    }
                    let replace = peer_of(&a).is_some_and(|p| {
                        let fails = st.backoff.get(&p).map_or(0, |b| b.fails);
                        !st.disc.pinned.contains(&p) && !st.peers.contains_key(&p) && st.known.get(&p).is_some_and(|old| hearsay_replaces(old, &a, fails))
                    });
                    st.dirty |= add_known(&mut st.known, a, me, st.disc.allow_local, replace);
                }
            }
        },
        SwarmEvent::Behaviour(BehaviourEvent::Kad(kad::Event::OutboundQueryProgressed { id, result, .. })) => {
            match result {
                kad::QueryResult::GetProviders(Ok(kad::GetProvidersOk::FoundProviders { providers, .. })) => {
                    if let Some((set, found)) = st.finding.get_mut(&id) {
                        for p in providers {
                            if p != *swarm.local_peer_id() && set.insert(p) {
                                let _ = found.send(p);
                            }
                        }
                    }
                }
                // finished, or timed out: this closes the channel
                kad::QueryResult::GetProviders(_) => {
                    st.finding.remove(&id);
                }
                _ => {}
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Autonat(autonat::Event::StatusChanged { old, new })) => {
            tracing::info!("p2p: reachability {} -> {}", nat_name(&old), nat_name(&new));
            st.nat = new;
            if st.nat == autonat::NatStatus::Private {
                drop_mapped(swarm, st);
            }
            sync_dht_mode(swarm, st);
            try_reserve(swarm, st);
        }
        SwarmEvent::ExternalAddrConfirmed { address } => {
            tracing::info!("p2p: reachable at {address}");
            if !st.external.contains(&address) {
                st.external.push(address);
            }
            sync_relay_status(swarm, st);
            sync_dht_mode(swarm, st);
        }
        SwarmEvent::ExternalAddrExpired { address } => {
            st.external.retain(|a| *a != address);
            sync_relay_status(swarm, st);
            sync_dht_mode(swarm, st);
        }
        SwarmEvent::Behaviour(BehaviourEvent::Upnp(e)) => match e {
            upnp::Event::NewExternalAddr { external_addr, .. } => {
                tracing::info!("p2p: router opened the port: {external_addr}");
                st.upnp = match (external_addr.iter().next(), external_addr.iter().nth(1)) {
                    (Some(Protocol::Ip4(ip)), Some(Protocol::Tcp(p))) => Router::Opened(std::net::SocketAddrV4::new(ip, p)),
                    _ => Router::NoAnswer,
                };
            }
            upnp::Event::GatewayNotFound => {
                tracing::debug!("p2p: no UPnP router found");
                st.upnp = Router::NoAnswer;
            }
            upnp::Event::NonRoutableGateway => {
                tracing::info!("p2p: the router has no public address (UPnP not useful)");
                st.upnp = Router::NotPublic(None);
            }
            upnp::Event::ExpiredExternalAddr { .. } => st.upnp = Router::NoAnswer,
        },
        SwarmEvent::Behaviour(BehaviourEvent::Relay(e)) => relay_event(st, e),
        SwarmEvent::Behaviour(BehaviourEvent::RelayClient(relay::client::Event::ReservationReqAccepted { relay_peer_id, renewal, .. })) => {
            if st.relay_backoff.remove(&relay_peer_id).is_some() || !renewal {
                tracing::info!("p2p: {relay_peer_id} now relays for us");
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Dcutr(e)) => match e.result {
            Ok(_) => {
                tracing::info!("p2p: direct connection to {} made through hole punching", e.remote_peer_id);
                st.hole_punched.insert(e.remote_peer_id);
            }
            Err(err) => tracing::debug!("p2p: hole punching to {} failed: {err}", e.remote_peer_id),
        },
        SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Discovered(list))) => {
            let me = *swarm.local_peer_id();
            for (peer, addr) in list {
                kad_add(swarm, &peer, addr.clone());
                st.dirty |= add_known(&mut st.known, with_peer(&addr, peer), me, true, false);
            }
            maintain(swarm, st);
        }
        SwarmEvent::Behaviour(BehaviourEvent::Swap(request_response::Event::Message { peer, message, .. })) => match message {
            request_response::Message::Request { request, channel, .. } => {
                // acknowledge only what we could pass on, so a full queue makes the sender retry later
                if out.swap.try_send(Incoming { peer, data: request }).is_ok() {
                    let _ = swarm.behaviour_mut().swap.send_response(channel, Vec::new());
                } else {
                    tracing::warn!("p2p: incoming queue is full; not acknowledging a message from {peer}");
                }
            }
            request_response::Message::Response { request_id, .. } => {
                if let Some(r) = st.inflight.remove(&request_id) {
                    let _ = r.send(Ok(()));
                }
            }
        },
        SwarmEvent::Behaviour(BehaviourEvent::Swap(request_response::Event::OutboundFailure { request_id, error, .. })) => {
            if let Some(r) = st.inflight.remove(&request_id) {
                let _ = r.send(Err(NetError::NotDelivered(error.to_string())));
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Book(request_response::Event::Message { peer, message, .. })) => match message {
            request_response::Message::Request { request, channel, .. } => {
                let (reply, rx) = oneshot::channel();
                if out.book.try_send(BookRequest { peer, data: request, reply }).is_ok() {
                    let internal = st.internal.clone();
                    tokio::spawn(async move {
                        // no answer from the node (it dropped the request) means an empty one
                        let data = rx.await.unwrap_or_default();
                        let _ = internal.send(Internal::BookReply { channel, data }).await;
                    });
                } else {
                    tracing::warn!("p2p: order-book queue is full; ignoring a request from {peer}");
                }
            }
            request_response::Message::Response { request_id, response } => {
                if let Some(r) = st.book_inflight.remove(&request_id) {
                    let _ = r.send(Ok(response));
                }
            }
        },
        SwarmEvent::Behaviour(BehaviourEvent::Book(request_response::Event::OutboundFailure { request_id, error, .. })) => {
            if let Some(r) = st.book_inflight.remove(&request_id) {
                let _ = r.send(Err(NetError::NotDelivered(error.to_string())));
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Gossip(gossipsub::Event::Message { propagation_source, message_id, message })) => {
            let (verdict, rx) = oneshot::channel();
            let g = GossipIn { from: propagation_source, topic: message.topic.to_string(), data: message.data, verdict };
            if out.gossip.try_send(g).is_ok() {
                let internal = st.internal.clone();
                tokio::spawn(async move {
                    // if the node gives no answer, the message is not passed on
                    let v = rx.await.unwrap_or(Verdict::Ignore);
                    let _ = internal.send(Internal::Verdict { id: message_id, from: propagation_source, verdict: v }).await;
                });
            } else {
                // too busy to check it: do not pass it on
                let _ = swarm.behaviour_mut().gossip.report_message_validation_result(&message_id, &propagation_source, MessageAcceptance::Ignore);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod seed_tests {
    use super::*;

    #[test]
    fn the_shipped_seeds_are_valid_and_name_their_peer() {
        for n in [Network::Mainnet, Network::Testnet] {
            assert!(!default_seeds(n).is_empty());
            for s in default_seeds(n) {
                let a = parse_address(s).unwrap();
                assert!(a.iter().any(|p| matches!(p, Protocol::P2p(_))), "{s} should pin its peer id");
            }
        }
        assert!(default_seeds(Network::Regtest).is_empty());
    }
}

/// Logs what our relay does for others, with the load, so a refusal can be traced to the limit behind it.
fn relay_event(st: &mut State, e: relay::Event) {
    let now = Instant::now();
    match e {
        relay::Event::ReservationReqAccepted { src_peer_id, renewed } => {
            st.relay_load.reserved(src_peer_id);
            if !renewed {
                tracing::info!("relay: {src_peer_id} now uses us as its relay ({} of {} peers)", st.relay_load.reservations(), relayload::MAX_RESERVATIONS);
            }
        }
        relay::Event::ReservationClosed { src_peer_id } | relay::Event::ReservationTimedOut { src_peer_id } => {
            st.relay_load.unreserved(&src_peer_id);
        }
        relay::Event::ReservationReqDenied { src_peer_id, status } => {
            let why = st.relay_load.why_reservation_denied(&src_peer_id);
            tracing::warn!("relay: refused {src_peer_id} a place ({status:?}): {why}");
        }
        relay::Event::CircuitReqAccepted { src_peer_id, dst_peer_id } => {
            st.relay_load.opened(src_peer_id, dst_peer_id, now);
            tracing::info!("relay: link {src_peer_id} to {dst_peer_id} opened ({})", st.relay_load.summary());
        }
        relay::Event::CircuitReqDenied { src_peer_id, dst_peer_id, status } => {
            let why = st.relay_load.why_circuit_denied(&src_peer_id, &dst_peer_id);
            tracing::warn!("relay: refused a link {src_peer_id} to {dst_peer_id} ({status:?}): {why}");
        }
        relay::Event::CircuitClosed { src_peer_id, dst_peer_id, error } => {
            let lived = st.relay_load.closed(&src_peer_id, &dst_peer_id, now);
            let cut = lived.is_some_and(RelayLoad::was_cut_by_limit);
            if cut {
                st.relay_load.closed_by_limit += 1;
            }
            let how = match (&error, cut) {
                (_, true) => "cut at the time limit".to_string(),
                (Some(err), _) => format!("ended with an error: {err} (a size limit looks like this)"),
                (None, _) => "ended normally".to_string(),
            };
            let secs = lived.map_or(0, |d| d.as_secs());
            tracing::info!("relay: link {src_peer_id} to {dst_peer_id} closed after {secs} s, {how} ({})", st.relay_load.summary());
        }
        _ => {}
    }
}

#[cfg(test)]
mod pex_tests {
    use super::*;

    fn direct(p: PeerId, n: u8) -> Multiaddr {
        format!("/ip4/8.8.8.{n}/tcp/7651/p2p/{p}").parse().unwrap()
    }
    fn relayed(p: PeerId, relay: PeerId) -> Multiaddr {
        format!("/ip4/8.8.4.4/tcp/7651/p2p/{relay}/p2p-circuit/p2p/{p}").parse().unwrap()
    }

    #[test]
    fn a_relayed_address_is_recognised() {
        let (a, r) = (PeerId::random(), PeerId::random());
        assert!(is_relayed(&relayed(a, r)));
        assert!(!is_relayed(&direct(a, 1)));
    }

    #[test]
    fn peer_exchange_never_passes_on_a_relayed_address_of_a_peer_we_are_not_connected_to() {
        let (asker, alive_direct, alive_relayed, gone_direct, gone_relayed, relay) =
            (PeerId::random(), PeerId::random(), PeerId::random(), PeerId::random(), PeerId::random(), PeerId::random());
        let mut known = HashMap::new();
        known.insert(alive_direct, direct(alive_direct, 1));
        known.insert(alive_relayed, relayed(alive_relayed, relay));
        known.insert(gone_direct, direct(gone_direct, 2));
        known.insert(gone_relayed, relayed(gone_relayed, relay));
        known.insert(asker, direct(asker, 3));
        let mut connected = HashMap::new();
        for p in [alive_direct, alive_relayed, asker] {
            connected.insert(p, PeerInfo { peer_id: p, address: known[&p].clone(), outbound: true, version: None, connections: 1 });
        }
        let shared = pex_share(&known, &connected, asker, false);
        let has = |a: &Multiaddr| shared.contains(&a.to_string());
        assert!(has(&known[&alive_direct]), "a connected peer is shared");
        assert!(has(&known[&alive_relayed]), "a relayed address of a peer we are talking to is alive");
        assert!(has(&known[&gone_direct]), "a direct address we are not connected to may still be worth a try");
        assert!(!has(&known[&gone_relayed]), "a relayed address of an absent peer is most likely stale");
        assert!(!has(&known[&asker]), "not the asker itself");
    }

    #[test]
    fn addresses_inside_a_vpn_or_a_providers_network_are_not_shared() {
        let ok = |a: &str| usable(&a.parse().unwrap(), false);
        assert!(!ok("/ip4/100.64.0.1/tcp/1") && !ok("/ip4/100.122.70.26/tcp/7651") && !ok("/ip4/100.127.255.255/tcp/1"));
        assert!(ok("/ip4/100.63.255.255/tcp/1") && ok("/ip4/100.128.0.0/tcp/1"));
        assert!(usable(&"/ip4/100.122.70.26/tcp/7651".parse().unwrap(), true), "the user may still choose one");
    }

    #[test]
    fn a_peers_own_word_updates_a_stale_address_but_not_a_working_one() {
        let (p, r1, r2) = (PeerId::random(), PeerId::random(), PeerId::random());
        let (d1, d2, c1, c2) = (direct(p, 1), direct(p, 2), relayed(p, r1), relayed(p, r2));
        let f = |old: Option<&Multiaddr>, list: &[&Multiaddr], working: Option<&Multiaddr>| from_peer_itself(old, &list.iter().map(|a| (*a).clone()).collect::<Vec<_>>(), working);
        assert_eq!(f(None, &[&c1, &d1], None), Some(d1.clone()), "a direct one is best");
        assert_eq!(f(Some(&c1), &[&c2], None), Some(c2.clone()), "it moved to another relay");
        assert_eq!(f(Some(&c1), &[&c2, &c1], None), None, "still right: no change, whatever the order");
        assert_eq!(f(Some(&c1), &[&c1, &d1], None), Some(d1.clone()), "it became directly reachable");
        assert_eq!(f(Some(&d1), &[&d2], None), Some(d2.clone()), "its address changed");
        assert_eq!(f(Some(&d1), &[&d2], Some(&d1)), None, "we are talking to it there right now");
        assert_eq!(f(Some(&d1), &[&c1], None), None, "a relayed address never takes the place of a direct one");
        assert_eq!(f(Some(&d1), &[], None), None);
    }

    #[test]
    fn an_ipv6_address_never_takes_the_place_of_one_that_works_for_everyone() {
        let (p, r) = (PeerId::random(), PeerId::random());
        let v6: Multiaddr = format!("/ip6/2606:4700::1/tcp/7651/p2p/{p}").parse().unwrap();
        let (d, c) = (direct(p, 1), relayed(p, r));
        assert_eq!(from_peer_itself(None, &[v6.clone(), c.clone()], None), Some(c.clone()));
        assert_eq!(from_peer_itself(None, &[v6.clone(), d.clone()], None), Some(d.clone()));
        assert_eq!(from_peer_itself(Some(&c), &[v6.clone()], None), None);
        assert_eq!(from_peer_itself(None, &[v6.clone()], None), Some(v6.clone()), "better than nothing");
        assert_eq!(from_peer_itself(Some(&v6), &[v6.clone(), c.clone()], None), Some(c.clone()));
        assert_eq!(from_peer_itself(Some(&v6), &[v6.clone(), c.clone()], Some(&v6)), None, "it works for us right now");
        assert!(!hearsay_replaces(&c, &v6, 100) && hearsay_replaces(&v6, &c, 3));
    }

    #[test]
    fn hearsay_only_replaces_an_address_that_keeps_failing() {
        let (p, r1, r2) = (PeerId::random(), PeerId::random(), PeerId::random());
        assert!(!hearsay_replaces(&relayed(p, r1), &relayed(p, r2), 2));
        assert!(hearsay_replaces(&relayed(p, r1), &relayed(p, r2), 3));
        assert!(!hearsay_replaces(&direct(p, 1), &relayed(p, r2), 100));
    }

    #[test]
    fn dead_addresses_are_forgotten_only_after_a_long_time_online() {
        let (p, r) = (PeerId::random(), PeerId::random());
        let (t0, h) = (Instant::now(), |n: u64| Duration::from_secs(n * 3600));
        assert!(!give_up(&relayed(p, r), t0, Some(t0), t0 + h(23)));
        assert!(give_up(&relayed(p, r), t0, Some(t0), t0 + h(24)));
        assert!(!give_up(&direct(p, 1), t0, Some(t0), t0 + h(100)));
        assert!(give_up(&direct(p, 1), t0, Some(t0), t0 + h(168)));
        assert!(!give_up(&relayed(p, r), t0, None, t0 + h(1000)), "we were the ones offline");
        assert!(!give_up(&relayed(p, r), t0, Some(t0 + h(990)), t0 + h(1000)), "we have only just come back");
    }

    #[test]
    fn a_new_announcement_is_sent_again_twice_and_a_repeated_one_is_not() {
        let (mut p, t) = (Provided::default(), Instant::now());
        let at = |s: u64| t + Duration::from_secs(s);
        p.asked(b"a".to_vec(), t);
        assert!(p.due(at(5)).is_empty());
        assert_eq!(p.due(at(11)), vec![b"a".to_vec()]);
        assert!(p.due(at(14)).is_empty());
        assert_eq!(p.due(at(41)).len(), 1);
        p.asked(b"a".to_vec(), at(600));
        assert!(p.due(at(700)).is_empty(), "the usual announcement every ten minutes");
        p.asked(b"a".to_vec(), at(3000));
        assert_eq!(p.due(at(3011)).len(), 1, "offered again after a break");
    }

    #[test]
    fn a_relayed_address_waits_for_its_relay_at_the_start() {
        let (relay, p) = (PeerId::random(), PeerId::random());
        let (direct, via) = (direct(p, 1), relayed(p, relay));
        let on = |id| HashMap::from([(id, PeerInfo { peer_id: id, address: direct.clone(), outbound: true, version: None, connections: 1 })]);
        let s = Duration::from_secs;
        assert!(relay_still_connecting(&via, &HashMap::new(), s(0)));
        assert!(relay_still_connecting(&via, &on(PeerId::random()), s(9)), "connected to someone else");
        assert!(!relay_still_connecting(&via, &on(relay), s(0)));
        assert!(!relay_still_connecting(&via, &HashMap::new(), s(10)), "tried all the same when the relay does not come");
        assert!(!relay_still_connecting(&direct, &HashMap::new(), s(0)));
    }

    #[test]
    fn only_a_peer_that_nobody_can_reach_leaves_the_dht_to_others() {
        use autonat::NatStatus::{Private, Public, Unknown};
        let p = PeerId::random();
        let (d, c) = (direct(p, 1), relayed(p, PeerId::random()));
        assert_eq!(dht_mode(&Unknown, &[]), kad::Mode::Server, "a network of one's own has nobody to ask");
        assert_eq!(dht_mode(&Private, &[]), kad::Mode::Client);
        assert_eq!(dht_mode(&Private, &[c.clone()]), kad::Mode::Client, "a relayed address is not being reachable");
        assert_eq!(dht_mode(&Private, &[c, d.clone()]), kad::Mode::Server, "the owner says it is reachable");
        assert_eq!(dht_mode(&Public(d), &[]), kad::Mode::Server);
    }

    #[test]
    fn a_relay_that_refuses_is_asked_less_and_less_often() {
        assert_eq!([0, 1, 2, 6, 7, 1000].map(|n| relay_wait(n).as_secs()), [30, 60, 120, 1920, 3600, 3600]);
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    fn conn(n: usize, dialed: bool, relayed: bool, since: Instant) -> Conn {
        Conn { id: ConnectionId::new_unchecked(n), dialed, relayed, since, address: "/ip4/127.0.0.1/tcp/1".parse().unwrap() }
    }

    fn extra(list: &[Conn], smaller: bool, now: Instant) -> Option<ConnectionId> {
        extra_connection(list, smaller, Duration::from_secs(60), now).map(|(id, _)| id)
    }

    #[test]
    fn only_a_direct_connection_beside_an_older_direct_one_is_closed_and_only_later() {
        let t = Instant::now();
        let later = t + Duration::from_secs(60);
        let id = ConnectionId::new_unchecked;
        assert_eq!(extra(&[], true, later), None);
        assert_eq!(extra(&[conn(1, true, false, t)], true, later), None, "the only one stays");
        assert_eq!(extra(&[conn(1, true, true, t), conn(2, true, false, t)], true, later), None, "a relayed one does not count");
        let two = [conn(1, true, false, t), conn(2, true, false, t)];
        assert_eq!(extra(&two, true, t + Duration::from_secs(59)), None, "not yet");
        assert_eq!(extra(&two, true, later), Some(id(2)));
    }

    /// Whatever each end thinks is the oldest, they never close both.
    #[test]
    fn the_two_ends_never_close_every_connection() {
        let t = Instant::now();
        let later = t + Duration::from_secs(60);
        // every mix of who dialled, for two and three connections, and every order the other end may have seen them in
        for n in 2..=3usize {
            for who in 0..1u32 << n {
                let ours: Vec<Conn> = (0..n).map(|i| conn(i, who >> i & 1 == 1, false, t)).collect();
                let mut orders = vec![vec![]];
                for _ in 0..n {
                    orders = orders.into_iter().flat_map(|o: Vec<usize>| (0..n).filter(|i| !o.contains(i)).map(|i| [o.clone(), vec![i]].concat()).collect::<Vec<_>>()).collect();
                }
                for order in orders {
                    let theirs: Vec<Conn> = order.iter().map(|i| conn(*i, !ours[*i].dialed, false, t)).collect();
                    let (mut a, mut b) = (ours.clone(), theirs);
                    loop {
                        // both decide at the same moment, before hearing of the other's choice
                        let (x, y) = (extra(&a, true, later), extra(&b, false, later));
                        if x.is_none() && y.is_none() {
                            break;
                        }
                        a.retain(|c| Some(c.id) != x && Some(c.id) != y);
                        b.retain(|c| Some(c.id) != x && Some(c.id) != y);
                    }
                    assert_eq!((a.len(), b.len()), (1, 1), "dialled {who:b}, seen as {order:?}");
                }
            }
        }
    }
}
