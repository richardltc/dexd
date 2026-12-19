# Plan: `dexd`, a peer-to-peer atomic-swap DEX daemon in Rust

## Context
The repository started empty. We are building a small, fast, cross-platform Rust daemon (`dexd`). It finds other `dexd` peers on the internet with no central servers, shares an order book with them, and swaps coins with them. Front ends drive it over an RPC interface.

The rule that users can never lose coins is met with **HTLC atomic swaps** (hash- and time-locked contracts). Either both sides are paid, or each side gets its own coins back by refund once a timelock expires.

Decisions so far (user, 2026-12-10):
- First coins: **Litecoin (LTC), Pectara (PEC), ReddCoin (RDD), Divi (DIVI)**.
- Chain access: an **embedded light client** inside dexd. No local full node and no Electrum servers.
- Keys: **dexd's own HD wallet** (one encrypted BIP39 seed; keys derived per coin and per swap).

Related local code to use as a reference (read only, never copy blindly): `../pectara` (Zig, Peercoin-derived; supplies PEC's tx, script and P2P formats) and `../reddcoin` (Bitcoin Core v22 plus PoSV; supplies RDD's formats).

## Risks to settle in Milestone 0 (they affect the "cannot lose coins" promise)
1. **Light clients on Proof-of-Stake chains.** RDD, Divi and later PEC are PoS. A light client cannot fully check PoS headers, because that needs the UTXO set. Mitigations: hard-coded checkpoints; requiring the same chain tip from several unrelated peers; checking merkle inclusion of HTLC transactions; deeper confirmation counts on PoS chains. Keep `ChainBackend` a trait, so a full-node-RPC backend can be added later for users who want full verification.
2. **What light-client service peers offer.** BIP157/158 compact filters are probably available on LTC, maybe on RDD, and unlikely on Divi (a PIVX/Dash-era codebase). The fallback is BIP37 bloom filters, which leak privacy. PEC can add filter serving to pecd itself.
3. **Script support.** Each chain needs CLTV (or CSV), SHA256 and OP_SIZE in standard scripts, and P2SH. Divi's support must be checked. If CLTV is missing there, Divi is dropped from milestone 1.
4. **Transaction formats.** Peercoin-derived chains may have an `nTime` field in the transaction. Divi/PIVX versions differ too. Each coin needs its own serializer.
5. **Liveness.** The user's dexd must come back online before the timelock deadlines (claim before the counterparty's refund window). Mitigations: wide timelock gaps; resuming swaps on startup; refund transactions signed ahead of time and exportable; warnings over RPC. Optional peer watchtowers come later.

## Architecture: Cargo workspace
```
dex/
  Cargo.toml                (workspace; release profile: lto="fat", codegen-units=1, panic="abort", strip, opt-level=3)
  CLAUDE.md, docs/decisions.md, docs/protocol.md, docs/chains/{ltc,rdd,divi,pec}.md
  crates/
    dex-types     ids, amounts (u64 sats, no floats), errors, serde types shared by RPC
    dex-wallet    BIP39/BIP32, per-coin derivation, argon2id + XChaCha20-Poly1305 seed file, zeroize, atomic owner-only writes
    dex-chain     per-coin params (magic, ports, address prefixes, checkpoints), tx serializers (trait CoinTx),
                  HTLC script builder/parser, signing (secp256k1 crate), fee estimation
    dex-spv       light client: header sync + checkpoints, multi-peer tip agreement, BIP157/158 with BIP37 fallback,
                  merkle proofs, tx broadcast; `ChainBackend` trait
    dex-swap      pure, deterministic swap state machine + persistent journal (no I/O inside the state machine)
    dex-net       libp2p: TCP+QUIC, Noise, Yamux, Kademlia DHT, gossipsub (order book), request-response (swap negotiation),
                  identify, AutoNAT + relay + DCUtR (NAT traversal), mDNS (LAN); hard-coded bootstrap peer list + peer exchange
    dex-store     redb (pure Rust, embedded) for swaps, orders, peers, headers
    dex-rpc       JSON-RPC 2.0 (jsonrpsee) over HTTP and WebSocket subscriptions; localhost-only by default; cookie/token auth
  bins/
    dexd          tokio daemon wiring everything together
    dex-cli       thin RPC client
```

### Swap protocol (docs/protocol.md)
- HTLC script (P2SH everywhere, P2WSH where segwit exists):
  `OP_IF OP_SIZE 32 OP_EQUALVERIFY OP_SHA256 <H> OP_EQUALVERIFY <recipient_pk> OP_ELSE <locktime> OP_CHECKLOCKTIMEVERIFY OP_DROP <refunder_pk> OP_ENDIF OP_CHECKSIG`
  (`OP_SIZE 32` blocks the attack where the secret has a different size on each chain.)
- Steps: the taker takes a signed gossiped order and sends a request-response message to the maker. They exchange pubkeys, amounts, the hash H and the timelocks (initiator T1 ≈ 2× participant T2, with a minimum gap per chain pair). The initiator, who holds the secret, locks first. The participant waits for N confirmations and locks second. The initiator claims, which reveals the secret. The participant reads the secret from the chain and claims. Either side refunds after its timelock.
- **Write-ahead journal**: every state change and every signed transaction is saved with fsync *before* it is broadcast. On startup, unfinished swaps resume, and missing claims or refunds are rebroadcast.
- Orders are signed by the peer's libp2p identity, have a TTL, are rate-limited per peer, and must be re-announced to stay alive. No fees and no central matching.

### RPC surface (first version)
`wallet.create/unlock/lock/balance/newaddress/send`, `coins.list/status`, `orders.create/cancel/list/book`, `swaps.take/list/get/refund_now/export_refund`, `net.peers/info`, plus subscriptions `swaps.events`, `orders.events`. The API is documented in `docs/rpc.md` so anyone can write a front end.

## Fast, efficient peer discovery (core requirement, user 2026-12-10)
Goal: a peer that has run before is connected and holds the order book for its pairs within about 2 seconds. A brand-new peer gets there within about 10 seconds. Neither case may depend on a central server.
- **Several bootstrap sources, tried in parallel** (first success wins; the others fill in):
  1. A **saved address book** from earlier runs (redb). It works like Bitcoin's addrman: "tried" and "new" buckets, grouped by /16 netgroup, which resists eclipse attacks, and good peers are scored. On a normal restart this is the fastest path.
  2. A **hard-coded seed list** of long-lived public dexd peers, run by several different operators, shipped in the binary and refreshed with each release.
  3. **Optional DNS seeds**, as one more input that is never required. A user can turn them off.
  4. **mDNS** to find dexd instances on the same LAN at once.
  5. **Peer exchange**: every connection shares a sample of known-good addresses (libp2p identify plus a small PEX protocol).
- **Find counterparties by trading pair, not by crawling.** Each peer publishes a Kademlia DHT *provider record* under `hash("dex/v1/pair/LTC-RDD")` for the pairs it trades, and looks up that key to dial makers directly. Gossipsub has **one topic per pair**, so a peer only receives orders it cares about, which saves bandwidth and CPU.
- **Instant order book on joining a pair**: request a snapshot from 2–3 peers (request-response, deduplicated by order id and signature) instead of waiting for orders to be re-announced. After that, gossip sends only changes.
- **Low connection overhead**: QUIC first (a 1-RTT handshake, many streams on one connection) with TCP+Noise+Yamux as fallback. Dial several candidates in parallel and drop the slower ones (happy eyeballs). Use connection limits and target counts (e.g. 8 outbound, 32 inbound by default). Keep connections to good peers alive instead of re-dialing.
- **Reachability with zero configuration**: try UPnP/NAT-PMP port mapping automatically. AutoNAT detects whether the peer is publicly reachable. Public peers act as rate-limited circuit relays (v2) by default. DCUtR hole punching then upgrades relayed connections to direct ones. Unreachable peers announce relay addresses in the DHT.
- **Measure it**: e2e tests record *time to first peer* and *time to first order book*, both cold and warm. A network simulation in tests (dozens of in-process dexd nodes on a memory transport) checks that discovery still works with churn and with NAT'd peers.
- Later option: pecd could carry a dexd seed list or a service flag, so the Pectara network helps bootstrap the DEX.

## Ease of use (core requirement, user 2026-12-10)
dexd must be as easy as possible to use, both for end users and for people writing front ends.
- **Zero setup**: one static binary per platform. On first run it creates its data folder (in the OS's standard place, via `directories`), a default config, and the RPC auth token. It needs no node to install and no ports to open: the light client, NAT traversal and built-in bootstrap peers handle that. Every config key has a safe default.
- **Distribution (user, 2026-12-10)**: only a single binary for each platform, with no installers or packages. **Linux first** (x86_64, statically linked against musl), since that is where development happens. The code stays portable (no Linux-only APIs outside `cfg`-gated modules), so macOS and Windows binaries can be added later.
- **Simple wallet onboarding**: `wallet.create` returns the recovery words once, with a plain-English warning, and `wallet.confirm_backup` asks the user to repeat words back. Restoring is a single call. The seed is BIP39/44, so the same words also recover the coins in other standard wallets.
- **High-level RPC that states the user's goal**, not only low-level calls:
  - `swap.quote {give: "LTC 1.5", get: "RDD"}` returns the best price, fees and estimated time.
  - `swap.start {quote_id}` does the whole swap: picks matching orders, negotiates, locks, claims and refunds automatically.
  - Low-level `orders.*` and `swaps.*` calls stay available for advanced front ends.
- **Plain-English status and errors**: each swap reports a step ("Waiting for the other side to lock their coins, 2 of 6 confirmations"), a progress percentage, a deadline ("keep dexd running until 14:00 UTC") and what the user must do, if anything. Errors carry a stable code plus a human message and a suggested fix.
- **Hands-off safety**: swaps resume after a restart; refunds go out automatically; warnings appear before a deadline when dexd would need to stay online.
- **Easy for front-end developers**: an OpenRPC schema (`docs/rpc.json`) generated from code, from which typed clients can be generated, and runnable examples. `dex-cli` doubles as a living example.
- **Reference front end**: a small web UI, embedded in dexd and served only to localhost, behind a cargo feature so a minimal build can leave it out. It covers creating a wallet, viewing balances, quoting and swapping, and following progress. Later milestone; keeps dexd usable without writing a client.

## Milestones
0. **Chain survey and spikes.** For each of LTC/RDD/DIVI/PEC record: script opcodes, P2SH/segwit, tx format, P2P version and service bits (BIP37/157), PoW/PoS header format, network params. Run an HTLC claim and refund by hand on each chain's regtest/testnet. Write `docs/chains/*.md` and settle risks 1–4 in `docs/decisions.md`.
1. **Skeleton.** Workspace, config (TOML), logging (`tracing`, secrets never logged), dex-wallet, dex-store, dex-rpc with `wallet.*`, and dex-cli.
2. **dex-chain.** Serializers, addresses and HTLC scripts for LTC and RDD first (both close to Bitcoin), then Divi, then PEC. Test with known vectors and round trips against regtest nodes.
3. **dex-spv.** Header sync and filters against LTC/RDD regtest peers, then testnet. Multi-peer tip agreement and checkpoints.
4. **dex-swap.** State machine with exhaustive transition tests and crash-recovery tests (kill dexd at every state). End-to-end LTC↔RDD swap on regtest between two local dexd instances; also the refund paths and the counterparty-disappears paths.
5. **dex-net.** Multi-source bootstrap, a saved address book, DHT pair-provider records, per-pair gossip topics with snapshot sync, NAT traversal (UPnP, AutoNAT, relay, DCUtR), and negotiation over libp2p. Test with the in-memory network simulation and with dexd instances behind NAT on different hosts, and meet the discovery-time targets.
6. **Ease-of-use layer.** `swap.quote`/`swap.start`, plain-English status, the OpenRPC schema, and the embedded reference web UI (inside the same single binary).
7. **Hardening and Linux release.** Fuzzing (cargo-fuzz on parsers and the state machine), a static `x86_64-unknown-linux-musl` release binary, binary-size checks, Divi and PEC added once their milestone-0 results allow. Later: aarch64 Linux, then macOS and Windows binaries.
8. **Mobile (open, not decided).** Flutter app running the Rust core on the phone (keys and swaps on the device), with the seed node as relay only. See `docs/decisions.md`, 2026-12-18.

## Project conventions (into CLAUDE.md)
- Protecting funds comes first, as in the pectara principles: no floats for amounts, secrets wiped from memory with zeroize and never logged, wallet files never overwritten, fail safe when input is ambiguous.
- The state machine stays pure; all I/O goes through traits so it can be tested deterministically.
- Pick small dependencies (`default-features = false`); watch binary size and startup time.
- Ease of use is a requirement: each feature needs safe defaults, plain-English messages and a high-level RPC path.
- After approval, save these project principles (funds safety, ease of use, speed and size, no central servers) to memory.
- The folder is not a git repository yet: do not commit, push or publish unless the user asks.

## Verification
- `cargo test --workspace` (unit tests plus state-machine property tests with `proptest`).
- Integration harness (`tests/e2e/`): starts `litecoind`/`reddcoind` in regtest and two `dexd` instances, runs a swap over `dex-cli`, and asserts balances afterwards. It covers: a happy-path swap; the maker going offline after locking (both refund); dexd being killed mid-swap and restarted (the swap resumes); a reorg below the confirmation depth.
- First-run usability test: on a clean Linux VM, copy the single binary over, run `dexd`, then create a wallet and complete a regtest/testnet swap with only `swap.quote` and `swap.start`, without touching any config.
- `cargo build --release --target x86_64-unknown-linux-musl`; check with `ldd` that the binary is static, and record its size and idle RSS.
