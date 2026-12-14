# M5 Peer network and order book (`dex-net`)

**Prerequisites:** M1, and from M2 `CoinId`, `Amount`, `Price` and `Network` in `dex-types`. It can be built in parallel with M3 and M4: M4's `SwapTransport` trait is the meeting point. Agree that trait's signature before both stages start.
**Goal:** dexd instances find each other quickly with no central server, share an order book, and carry swap messages, including from behind NAT.

## Targets (measured by tests)
- **Warm start** (address book from an earlier run): first dexd peer in < 2 s, order book for the user's pairs in < 2 s after that, on a normal broadband link.
- **Cold start** (new install): the same within < 10 s.
- **Idle cost** with 40 connections: < 2% CPU, < 20 MB extra RSS, < 5 KB/s average bandwidth, excluding order traffic.

## Stack (rust-libp2p; enable only the features used)
TCP + Noise + Yamux; QUIC; Kademlia; gossipsub; request-response (CBOR codec); identify; ping; AutoNAT; relay v2 (client and server); DCUtR; mDNS; UPnP/NAT-PMP (`libp2p-upnp`). Measure and report the binary-size increase.

- **Identity:** an ed25519 keypair in `~/.dexd/<network>/p2p.key` (owner-only, created on first run). It is **not** derived from the wallet, so the network identity cannot be linked to the funds. The `PeerId` is the peer's public identity.
- **Protocol IDs** (network-scoped; `<net>` is `mainnet`, `testnet` or `regtest`):
  - `/dex/<net>/kad/1`, `/dex/<net>/swap/1` (request-response), `/dex/<net>/book/1` (order-book snapshot), `/dex/<net>/pex/1` (peer exchange)
  - gossipsub topics `dex/<net>/orders/1/<PAIR>` (e.g. `dex/mainnet/orders/1/LTC-RDD`)
- **Listening:** `[p2p] listen = ["/ip4/0.0.0.0/tcp/7651", "/ip4/0.0.0.0/udp/7651/quic-v1", "/ip6/::/tcp/7651", "/ip6/::/udp/7651/quic-v1"]` **[default]**, overridable in `dexd.toml`. P2P listens publicly on purpose; RPC stays local.

## Bootstrap: every source in parallel, first success wins
1. **Address book** (redb table `peers`): Bitcoin-addrman-style "new" and "tried" buckets, keyed by netgroup (/16 IPv4, /32 IPv6), each entry with a score, last-success time and failure count. Dial the best 8 "tried" entries first.
2. **Hard-coded seeds** in `crates/dex-net/src/seeds.rs`: multiaddrs with PeerIds, from several operators. **Until the user supplies real seed nodes, this list is empty and documented as a release blocker for M7.**
3. **DNS seeds** (optional, `[p2p] dns_seeds = true` **[default]**): TXT records holding multiaddrs (`dnsaddr` format). The list is empty until the user names hosts. Never required.
4. **mDNS** on the LAN (`[p2p] mdns = true` **[default]**).
5. **Peer exchange:** on each new connection, ask for up to 32 known-good addresses (`/pex/1`), drawn from distinct netgroups and excluding private addresses unless the peer is on the same LAN.

Dialing: happy-eyeballs (dial up to 4 candidates at once; keep the first that succeeds, cancel the rest). Prefer QUIC, then TCP.

## Connection management **[defaults]**
- Target 8 outbound connections (at most 2 per netgroup) and up to 32 inbound. Keep at least 2 outbound connections to long-lived "tried" peers, which resists eclipse attacks.
- Peer scoring: + for valid orders, snapshots and successful swaps; − for invalid or oversized messages, rate-limit breaches and failed swaps. Disconnect below a threshold; ban below a lower one (banned for 24 h, persisted).
- Keep-alive with ping; drop peers that don't answer for 60 s.

## NAT traversal (zero configuration)
- At start, try a UPnP or NAT-PMP port mapping, and remove it on shutdown.
- AutoNAT works out whether we are publicly reachable.
- **Public** nodes act as relay v2 servers, with limits **[default]**: 16 reservations, 128 KiB per circuit, 2 minutes per circuit.
- **Private** nodes reserve a slot on 2 relays and announce the relayed addresses. DCUtR upgrades connections to direct ones by hole punching.
- Report reachability in `net.info`: `public`, `private_relayed` or `unknown`.

## Finding counterparties by pair
- Each node calls Kademlia `start_providing(SHA256("dex/<net>/pair/1/<PAIR>"))` for every pair it has orders in, and re-provides every 30 min. When the user looks at a pair, the node runs `get_providers` and dials the makers directly.
- It subscribes to a pair's gossipsub topic only while the user has orders in that pair or is viewing it (a `book.watch` RPC, or a quote). That keeps bandwidth proportional to interest.

## Orders

```
Order (CBOR, version 1) {
  maker: PeerId, pair: "LTC-RDD", side: Sell|Buy (of BASE),
  base_amount: u64, min_base_amount: u64, price: Price,
  created_at: u64, expires_at: u64 (≤ created_at + 24h), nonce: u64,
  signature: ed25519 over the canonical CBOR encoding of all the fields above
}
order_id = SHA256(canonical CBOR of the signed fields)
```
- **Validation** on receipt: correct signature from `maker`; `expires_at` in the future and within 24 h; amounts above dust for both coins; price within u64 bounds; at most **[default]** 50 live orders per maker; size limit. Invalid orders are dropped and the sender's score reduced. They are never re-gossiped.
- **Liveness:** makers re-announce every 10 min. Orders not seen for 30 min, or past `expires_at`, are dropped. A `Cancel { order_id, signature }` removes one at once.
- **Partial fills [default]:** a taker may take any amount ≥ `min_base_amount` and ≤ what remains. The maker then re-announces the order with the reduced amount, under a new nonce (and so a new order_id).
- **Balance check:** before announcing an order, a maker checks it has the confirmed spendable balance to fund it, plus fees. The order book does not prove funds (out of scope); takers learn by the maker locking first.
- **Snapshot on join:** after subscribing to a topic, request `/book/1` snapshots (orders for that pair) from 2–3 peers; merge them, deduplicating by order_id and checking signatures.

## SwapTransport (shared with M4)
```rust
#[async_trait::async_trait]
pub trait SwapTransport: Send + Sync {
    async fn send(&self, peer: PeerId, msg: SwapMessage) -> Result<(), NetError>;  // retries and reconnects within a timeout
    fn incoming(&self) -> tokio::sync::mpsc::Receiver<(PeerId, SwapMessage)>;
}
```
Implemented over `/swap/1` request-response; each message gets an empty ack. An in-memory implementation lives behind a `testing` feature.

## RPC methods (document in docs/rpc.md)
| Method | Params | Result |
|---|---|---|
| `net.info` | – | `{peer_id, reachability, listen_addrs, peers_in, peers_out, bootstrap_state}` |
| `net.peers` | – | connected peers: id, address, direction, latency, score |
| `book.pairs` | – | pairs with orders seen, and order counts |
| `book.get` | `pair, depth?` | bids and asks, aggregated, plus individual orders |
| `book.watch` / `book.unwatch` | `pair` | subscribe to or leave a pair's topic |
| `orders.create` | `pair, side, amount, price, min_amount?, expires_in?` | the order (`price` as a decimal string, converted exactly to a rational) |
| `orders.cancel` | `order_id` | – |
| `orders.list` | – | our own live orders |
| `swaps.take` | `order_id, amount` | the new swap (from here on M4 runs it) |
| subscriptions `orders.events`, `book.events` | | |

## Tests (acceptance)
- [ ] Unit: order signing and verification vectors, canonical CBOR vectors, validation rules, address-book bucket logic, netgroup calculation.
- [ ] **In-process network simulation** (memory transport, 50 nodes): all nodes connect; orders propagate to subscribers of the pair within 2 s (simulated); unsubscribed nodes don't receive them; churn (20% of nodes restart) recovers; 10 nodes behind a simulated NAT reach each other through relays.
- [ ] A real-socket test on localhost: cold and warm start times for 5 dexd processes, reported against the targets.
- [ ] Abuse: an order flood from one peer is rate-limited and the peer banned; oversized messages; invalid signatures; expired orders.
- [ ] M4's end-to-end swap test passes over the real `dex-net` transport (with `SpvBackend` or `MockBackend`).
- [ ] A test proving that a regtest dexd and a mainnet dexd never connect.
