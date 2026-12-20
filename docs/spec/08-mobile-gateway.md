# M8 Mobile app and public gateway (`dex-gateway`, `dex-mobile`, `mobile/`)

**Prerequisites:** M4 (`dex-swap`), M5 (`dex-net`), M6 (`swap.*` UX & status strings).
**Goal:** thousands of non-custodial Flutter mobile apps can connect to public, open-source `dex-gateway` instances (or a user's own gateway) to hold coins, place resting maker offers, and complete atomic swaps reliably—while keeping all private keys on the phone and enforcing every safety rule in `CLAUDE.md`.

## Layout (single repository)

- `bins/dex-gateway` — standalone public edge server (no wallet code, no secrets). Tuned for thousands of concurrent HTTPS/WSS clients.
- `crates/dex-mobile` — Rust FFI core wrapping `dex-wallet`, `dex-chain`, `dex-swap`, and `dex-store` with gateway-backed `ChainBackend` and `SwapTransport` implementations. Bound to Flutter via `flutter_rust_bridge`.
- `mobile/` — Flutter app targeting **Android first**, then **iOS**.

## Coins and scope (v1)

- **Coins:** `BTC`, `LTC`, `RDD`, `DIVI` (and `PEC` once its mainnet & light-client wiring land).
- **Roles:** full maker + taker parity with desktop `dexd`:
  - Wallet create/restore (with `since` checkpoint date), backup confirmation, receive addresses, balances, send, transaction history.
  - Markets, live order book, quick swap (`quote` → `start`), live swap timeline.
  - Resting maker offers (held by the gateway while the phone sleeps; wake push on incoming `Propose`).

## Non-negotiable safety rules

1. **Keys never leave the phone.** Seeds, HD keys, wallet passwords, and swap secrets stay inside `crates/dex-mobile` encrypted with OS-backed secure storage (Android Keystore / iOS Keychain) + optional biometric unlock.
2. **Never trust a gateway about money.** The phone syncs lightweight block headers from each coin's checkpoints and requires **Merkle inclusion proofs** from the gateway for every funding, claim, or refund transaction. By default the phone cross-checks headers and tips across **[default]** 2–3 independent gateways (or 1 when the user explicitly selects their own home gateway). If gateways disagree on a tip beyond the safe reorg depth, swaps pause just as in `dex-spv`.
3. **Persist before you act.** `dex-mobile` commits every swap state change and signed transaction to its local `redb` store before broadcasting or relaying a message.
4. **No floats.** All amounts and prices stay `u64`/`u128` inside Rust and `BigInt`/decimal strings across the FFI boundary.
5. **No central server.** `dex-gateway` is open-source and permissionless (like Electrum servers). The app ships with a community gateway list, lets users add/remove gateways, and supports pointing directly at a user's own gateway.

## Part 1: `bins/dex-gateway`

### Chain data backend (Electrum-free)
- `dex-gateway` embeds a **P2P script indexer** reusing `dex-spv` (no Electrum/Fulcrum, no external coin daemons required, works uniformly for BTC, LTC, RDD, DIVI, and PEC).
- Indexes `script_pubkey -> outpoints / spends / tx_location (height, index)` in a local database (redb or similar, starting from a configurable checkpoint or genesis) so thousands of arbitrary mobile wallets can query UTXOs, history, and Merkle proofs in milliseconds.
- Maintains verified headers (including PoS multi-peer quorum for RDD/DIVI) and relays signed transactions to multiple coin peers.

### Public Gateway API (HTTPS + WSS)
All endpoints are stateless or keyed by an ephemeral client session / peer identity—never by a wallet seed.

1. **Market fan-out** (shared `tokio::sync::broadcast` hub fed by one `dex-net` instance):
   - `market.pairs`, `market.book(pair)`, `market.trades`, `market.prices`, `market.net_info`.
   - `market.subscribe` — live deltas for order books and network stats (O(1) fan-out to thousands of sockets).
2. **Chain & proof proxy** (per coin):
   - `chain.tip` — best verified header & chain time.
   - `chain.headers(from_height, count)` — raw 80-byte headers for on-device verification.
   - `chain.utxos(scripts[])` — UTXOs for watched scripts, each accompanied by `{tx_raw, height, tx_index, merkle_branch}`.
   - `chain.spend_of(outpoint)` & `chain.mempool_spends_of(outpoint)` — spending tx (+ Merkle proof if confirmed) so the phone can extract revealed HTLC secrets.
   - `chain.broadcast(tx_raw)` — relays a signed transaction to multiple coin peers.
   - `chain.subscribe(scripts[])` — pushes `NewTip`, `Reorg`, `TxSeen`, `TxConfirmed`, `TxUnconfirmed` events.
3. **Swap & order relay** (bridges mobile clients onto `dex-net` libp2p):
   - `relay.register(mobile_pubkey, sig, push_webhook?)` — authenticates a mobile identity (signed challenge, no accounts or passwords) so the gateway can route incoming swap messages to it.
   - `relay.publish_order(signed_order)` / `relay.cancel_order(signed_cancel)` — re-broadcasts the phone's signed maker offer onto the P2P order book. While the offer is live, the gateway holds the latest signed offer and forwards any incoming taker `Propose` to the phone (sending a wake push if the socket is offline).
   - `relay.send(peer_id, swap_id, cbor_msg)` — forwards standard v1 CBOR swap messages (`Propose`, `Accept`, `Reject`, `Ack`, `FundingNotice`, `Abort`; `docs/protocol.md`).
   - `relay.subscribe` — streams incoming CBOR swap messages for this mobile identity.
   - **Abuse protection:** per-IP and per-identity connection caps, rate limits on `Propose` and order relays, and bounded message queues (`MAX_BODY` / 64 KiB CBOR limit).
4. **Trustless Watchtower & Zero-Knowledge Push**:
   - `watch.register(swap_id, coin_a, outpoint_a, coin_b, outpoint_b, presigned_refund, presigned_claim, secret_hash, push_webhook?)`:
     - Reuses `dex-swap`'s existing `Presigned` structs (`skeleton` + `sig`, where the signature does not cover the unlock script).
     - **Refund protection:** if the swap is not claimed by `t2` (taker) or `t1` (maker), the gateway broadcasts `presigned_refund` strictly to the user's own address.
     - **Claim protection:** if the counterparty reveals `secret` on the other chain while the phone is offline, the gateway verifies `SHA256(secret) == secret_hash`, completes `presigned_claim` with `secret`, and broadcasts it strictly to the user's own address.
     - Clients may register the same watch job with **multiple independent gateways** for redundancy.
   - **Zero-knowledge push webhook:** the phone registers an opaque HTTPS URL (e.g., a UnifiedPush/ntfy endpoint or a stateless APNs/FCM wake bridge). When an incoming `Propose`, counterparty funding, claim, or deadline warning occurs, the gateway sends a minimal `POST` wake ping (`{"event":"wake"}`) with **zero swap amounts, addresses, or identities**. The app wakes up (or prompts the user to tap) and fetches details over its authenticated WSS connection.

## Part 2: `crates/dex-mobile` (Rust FFI Core)

- Implements `GatewayChainBackend: ChainBackend`:
  - Connects to 2–3 configured gateways (or 1 custom home gateway).
  - Maintains local checkpointed header chains in `redb`; verifies every `utxos` / `spend_of` response against local headers using Merkle branches before handing it to `dex-wallet` or `dex-swap`.
  - Pauses swaps (`swaps_paused = true`) if gateways disagree on chain tips beyond reorg tolerance.
- Implements `GatewaySwapTransport: SwapTransport`:
  - Sends/receives v1 CBOR swap messages over the gateway's `relay.*` WebSocket.
  - Automatically registers `Presigned` refund and claim transactions from `dex-swap::exec::Record` with the connected watchtower gateway(s) as soon as funding is signed.
- **Resting maker offers on mobile:**
  - When a maker offer is active and the app is backgrounded, the gateway sends a wake push on incoming `Propose`.
  - The user taps the notification (or an OS background wake fires) to open `dex-mobile`, which verifies the `Propose`, signs `Accept`, and funds `coin_a` once `Ack` arrives.
  - **[default]** Mobile maker proposals allow a slightly longer acceptance window (or clear UI indicator if a taker timed out before the user tapped) without changing the on-wire v1 swap protocol.
- Exposes a clean async FFI surface for Flutter (`flutter_rust_bridge`): wallet lifecycle, balances, receive/send, markets, quote/start swap, maker offer create/cancel, swap list/events, gateway config.

## Part 3: `mobile/` (Flutter App)

- **Target order:** Android first (APK/AAB + `cargo-ndk`), then iOS (`xcframework`), sharing 100% of the Dart UI and Rust core.
- **Security:** OS secure storage for wallet unlock/key wrapping, biometric gate option, screenshot protection on the recovery-words screen, TLS certificate verification (standard CA for public HTTPS gateways + optional SHA-256 cert pinning for self-hosted gateways).
- **Core screens:**
  1. Onboarding: create or restore wallet (with optional `since` date), recovery words + 3-word backup confirmation.
  2. Home / Wallet: balances across BTC, LTC, RDD, DIVI, receive QR, send form with fee preview, transaction history.
  3. Markets & Order Book: pair picker, live book, create/cancel resting maker offers.
  4. Quick Swap & Active Swaps: quote with 60 s countdown & fee warnings, live HTLC timeline using M6's `step_text` / `deadline` model, watchtower protection badge.
  5. Settings: gateway pool management (community gateways + custom home gateway), push webhook setup (UnifiedPush/ntfy/bridge), network & sync health.

## Staged Delivery & Acceptance Tests

### M8.1 — `dex-gateway` core + P2P script indexer
- [ ] Unit: Merkle proof generation and verification; script index handles reorgs cleanly (unconfirmed/reorged outputs removed).
- [ ] Unit: Watchtower completes `Presigned` claim when matching preimage appears on-chain, ignores wrong preimages, and broadcasts `Presigned` refund after timelock.
- [ ] Unit: Rate limits and 64 KiB CBOR cap enforced on `relay.*`; push webhook payload contains no swap metadata.
- [ ] Ignored regtest test: `dex-gateway` indexes regtest `litecoind` + `reddcoind` via P2P, serves verified UTXOs/proofs, and relays a full swap between two nodes.

### M8.2 — `crates/dex-mobile` headless swap & adversarial tests
- [ ] Unit: `GatewayChainBackend` rejects a forged/unproven funding tx and pauses swaps when two gateways disagree on chain tips.
- [ ] Ignored regtest test: full taker swap (`dex-mobile` → `dex-gateway` → maker `dexd`) completes; killing and restarting `dex-mobile` mid-swap still completes.
- [ ] Ignored regtest test: watchtower recovery — `dex-mobile` is killed immediately after funding `coin_b`, maker claims `coin_b`, and `dex-gateway` watchtower completes and broadcasts `dex-mobile`'s pre-signed claim on `coin_a` to the user's address.
- [ ] Ignored regtest test: maker swap from `dex-mobile` — `dex-mobile` publishes an offer via `dex-gateway`, disconnects, receives a wake webhook when a taker proposes, reconnects, and finishes the swap.

### M8.3 — Flutter app (`mobile/`, Android first)
- [ ] `flutter_rust_bridge` bindings build cleanly for Android (`arm64-v8a`, `armeabi-v7a`, `x86_64`) with zero warnings.
- [ ] End-to-end manual walkthrough on an Android device/emulator against regtest `dex-gateway` + `dexd`: create wallet, confirm backup, receive, complete taker swap, complete maker swap, verify watchtower claim while app is force-closed.
- [ ] iOS build & walkthrough (follow-up milestone M8.4 once Android is validated).
