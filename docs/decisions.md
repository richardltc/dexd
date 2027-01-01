# Decisions

| Date | Decision |
|---|---|
| 2026-12-10 | dexd is written in Rust, driven only by JSON-RPC; all functionality is peer-to-peer with no central servers. |
| 2026-12-10 | Swaps are HTLC atomic swaps, so a failed swap always refunds both sides. |
| 2026-12-10 | First coins: Litecoin, Pectara, ReddCoin, Divi (subject to the Milestone 0 chain survey). |
| 2026-12-10 | Chain access is an embedded light client inside dexd (no local full node, no Electrum servers). |
| 2026-12-10 | Keys come from dexd's own BIP39/BIP44 HD wallet, one encrypted recovery phrase. |
| 2026-12-10 | Distribution is one single binary per platform, Linux (x86_64) first; no installers. |
| 2026-12-10 | The default data folder is `~/.dexd` on every platform (`--datadir` overrides it). |
| 2026-12-10 | Ease of use and efficient peer discovery are core requirements (see plan.md). |

## Implementation choices made in Milestone 1 (open to change)

- Wallet file `wallet.dexw`: argon2id (64 MiB, 3 passes) + XChaCha20-Poly1305, header authenticated; passwords NFKD-normalised, minimum 8 characters.
- No BIP39 passphrase ("25th word"), so the words alone restore the coins in any standard wallet.
- RPC on 127.0.0.1:7650 by default; non-loopback addresses refused unless `allow_remote = true`. P2P port 7651 reserved.
- RPC auth: a fresh random bearer token in `rpc.cookie` (owner-only) at each start.
- The wallet stays unlocked until `wallet.lock`, an optional timeout, or shutdown, because swaps must be able to sign refunds unattended.

## Open questions

- PEC's BIP44 coin type (not yet registered in SLIP-44).
- Results of the Milestone 0 chain survey: light-client support (BIP157/BIP37) and CLTV on each chain, especially Divi.

## M0 chain survey findings (2026-12-10)

Evidence is in `docs/chains/*.md` and `tools/spikes/results/*.json`. These are facts found, not decisions.

- **PEC has no P2SH.** Native SegWit outputs only, so its HTLC is a P2WSH (BIP143). The spec now has a per-chain HTLC wrapper (shared.md).
- **PEC has 6 decimals**; the others have 8.
- **RDD transactions carry an `nTime` that the signature does not cover**, so txids can change. HTLCs are tracked by outpoint and script.
- **RDD has no segwit and no CSV** on mainnet; CLTV is expected active since height 5 558 400 (to confirm live).
- **Divi's CLTV is consensus** only since a fork at 2023-08-23; Divi has had no release since July 2023.
- **Live light-client services (30 peers probed each):** LTC 25 serve compact filters, 1 serves bloom; RDD 0 and 0 (of 18 that answered); DIVI 0 filters, 14 of 14 bloom; PEC: none implemented.
- **LTC and RDD share the mainnet magic** `fbc0b6db`.

### Decided by the user (2026-12-10)
- **All four coins are in scope** for the first release: LTC, RDD, DIVI, PEC. Build order: LTC, RDD, DIVI, PEC, each added only after its HTLC regtest spike passes.
- **No BIP37 bloom filters.** Divi is followed by full-block scan (from the wallet birthday), like RDD.
- **The user provides the daemon binaries** for the HTLC regtest spikes (`LITECOIND`, `REDDCOIND`, `DIVID`, `PECD`).

- **Restore without a birthday starts from the newest hard-coded checkpoint**, never from genesis. The wallet warns that older coins are not counted (`history_complete: false`) and `wallet.rescan` can go back further.

- **RDD and PEC (and DIVI) are followed by block scan now, and switch to compact filters automatically** when enough peers serve them. Block scan reads headers from a checkpoint and blocks only from the wallet's birthday.

- **Light-client trust model, as proposed in docs/spec/03-light-client.md:** LTC is verified by proof of work. RDD and DIVI (proof of stake) and PEC (RandomX, too heavy to verify in the light client) rely on hard-coded checkpoints plus agreement of at least 3 peers from distinct netgroups, with new swaps paused on a coin whose peers disagree.
- **Swap confirmations:** LTC 6, RDD 30, DIVI 30, PEC 30 (RDD and DIVI lowered to 10 on 2026-12-11, see below). These go into each coin's `min_confirmations` in the chain params.

### DIVI coin type (decided by the user, 2026-12-10)
DIVI uses the registered SLIP-44 coin type **301**. (Risk noted: Divi's own desktop wallet might derive keys differently, so a seed restored in dexd may not match it. dexd's wallet is its own.)

### SLIP-44 coin types (checked against the registry on 2026-12-10)
Source: https://github.com/satoshilabs/slips/blob/master/slip-0044.md

| Coin | Registry | Notes |
|---|---|---|
| LTC | **2** | matches |
| RDD | **4** | matches ReddCoin's own docs |
| DIVI | **301** ("Divi Project") | Divi's code sets 119 (`EXT_COIN_TYPE`, chainparams.cpp:241), which is **PIVX's** number (registry line 119 = PIVX), inherited from its PIVX base. Nothing else in the Divi source uses that constant, so there is no wallet in this code that derives keys with 119. |
| PEC | **none** | the ticker "PEC" is **already registered to Phoenix (991)**. Pectara has no entry. |

### HTLC regtest spike results (2026-12-10)
All four chains pass the HTLC claim and refund spikes (details in `docs/chains/*.md`, vectors in `tools/spikes/<coin>/vectors.json`): LTC 18/18 (litecoind v0.21.5.5), RDD 20/20 (reddcoind v4.22.9.5), DIVI 19/19 (divid v3.0.0), PEC 18/18 (pecd from `../pectara`).
- The shared.md redeem script works unchanged on all four, including `OP_SIZE 32` and CLTV with timestamp locktimes. CLTV is enforced at block level on LTC, RDD and DIVI (checked with `generateblock`). Not checked at block level on PEC (no such RPC).
- Wrappers: **P2SH on LTC, RDD, DIVI; P2WSH (BIP143) on PEC.** PEC also accepts P2SH today, contrary to its "native SegWit only" intent, but dexd should use P2WSH.
- Locktime clock: median time past on LTC, RDD, PEC; DIVI shows tip-time behaviour (treat as MTP to be safe).
- RDD's `nTime` is not signed: txids are malleable (confirmed with the node). Track by outpoint and script.
- PEC amounts have **6 decimals**; the other three have 8.
- Not tested anywhere: dust limits and minimum relay fees (read them from the code in M2), RDD's allowed `nTime` range.
- Daemon versions tested are the ones in `~/.boxwallet`, not always the surveyed checkouts. The spikes should be rerun against the exact versions dexd targets.

### Mainnet checkpoint candidates (fetched 2026-12-10)
Found over P2P with `tools/spikes/fetch_checkpoints.py` (no explorer needed): peers announce the tip, the tool walks back 200 (LTC) or 1,000 (RDD, DIVI) blocks, reads the height from the coinbase (BIP34), then asks every connected peer, one per /16 netgroup, which block follows it (`getblocks`). The hash is accepted only if peers return the same successor.

| Coin | Height | Block hash | Block time (UTC unix) | Peers agreeing |
|---|---|---|---|---|
| LTC | 3227350 | `3d75d757792588f5d78fa707a726fe08367e28148e89387fc62eba00089207c2` | 1796872393 | 6 of 12, 6 netgroups; **also matches litecoinspace.org** |
| RDD | 6731500 | `03e92fcbce6e0a2bd907627602e8b388eba937b8879365212955f6a42d01b215` | 1796842988 | 7 of 12, 7 netgroups |
| DIVI | 4340412 | `53ed912889032e6e516db365169c46c0f383a14b3b57d2319993fe8aad2b6528` | 1796844923 | 12 of 12, 12 netgroups |

- These are **candidates, not shipped values**. Before a release, refresh them and check each hash with at least one independent source (a block explorer or the user's own full node). Only LTC has been checked that way, against one explorer.
- Peers that did not agree mostly did not answer (older or limited nodes); none returned a different successor.
- PEC has no mainnet yet, so no checkpoint.
- Divi headers are 112 bytes (a 32-byte accumulator checkpoint when the version is above 3), so the header parser for DIVI must handle both sizes.
- Raw per-coin results: `tools/spikes/results/<coin>-checkpoints.json`.

### M2 choices made while building the chain layer (2026-12-10; open to change)
- **Default fee rates** (used until the light client estimates fees in M3): LTC 10,000 per kB (10x the 1,000 minimum), RDD 100,000 per kB (the minimum). Not from a chain file.
- **Dust limit** is derived with Bitcoin Core's rule from the dust relay fee: 5,460 for LTC, 546 for RDD. Not yet tested against a node.
- **Change rule:** change below the dust limit is added to the fee, so the overpayment is below the dust limit plus the cost of one change output (slightly looser than "never more than the dust limit" in the spec, because adding a change output also costs fee).
- **Fee safety:** payments and HTLC spends are refused when the fee is over 10% of the amount, unless the caller passes `allow_high_fee`.
- **LTC addresses:** P2SH addresses are written with prefix 50 (mainnet) or 58 (testnet, regtest), and the older 5 and 196 are still accepted when reading. Confirmed against litecoind.
- **Checkpoints** in the chain parameters are the candidates from the table above, not release values.
- **Enabled coins:** `params()` returns nothing for PEC until its code and tests exist.
- **DIVI network table corrected:** the first survey had testnet and regtest mixed up. Source and daemon agree on: testnet magic `dfa08d78`, port 51474, genesis `00000f43…`; regtest magic `a1cf7eac`, port 51476, genesis `0000000b…` (docs/chains/divi.md). DIVI dust is 5,460 and the minimum relay fee 10,000 per kB, both from the source.
- **Swap keys** for a swap use `m/44'/coin'/1'/0/swap_index` as in shared.md; the swap secret is `HMAC-SHA256(swap key, "dex/swap-secret/v1" || swap_id)`, checked against an independent Python implementation.

### Still open
1. **PEC coin type (deferred by the user, 2026-12-10):** development uses coin type 1 until pectara requests a SLIP-44 entry. `PEC` collides with Phoenix's registry symbol, so a different symbol is probably needed. Revisit before any PEC mainnet release.

## 2026-12-10: wallet scan (M3)

- **Block scan reads blocks up to the verified height only**, one at a time from any connected peer; each block's merkle root is checked against the header at that height on our best chain. On proof-of-stake coins the wallet therefore never counts coins from a block that fewer than 3 distinct-netgroup peers have delivered.
- **Coinbase and coinstake outputs are flagged and count as spendable after the chain's own maturity** (`coinbase_maturity` in the chain params, 2026-12-10): LTC 100, RDD 30 (testnet 50, regtest 60, from reddcoin's chainparams.cpp). DIVI was set to a conservative 100 at first; see the DIVI entry below (settled).
- **Addresses are watched from unlock only**, because only the unlocked wallet can derive them (the keystore holds no public keys). Until the first unlock after a start, `wallet.balance` returns "wallet locked". OPEN: store the extended public keys so tracking can start without the password.
- **Gap limit 20** past the last address handed out, fixed. OPEN: extend it when funds arrive on the last watched address.
- **The scan starts at the chain's newest checkpoint** (genesis on regtest). A wallet restored on mainnet reports `history_complete: false`. `wallet.rescan` is not built yet.
- **Mempool is not watched**: `unconfirmed` is always zero.

- **Broadcast waits for a `pong`.** After sending a transaction dexd pings the peer and waits for the answer before closing, because peers can drop messages they have received but not yet handled when the connection closes (found with litecoind: the transaction was never seen).
- **`wallet.send` uses the coin's default fee rate** (`default_fee_per_kb`, a proposal, not from the chain) unless `fee_per_kb` is given. OPEN: the `[fees]` factor in `dexd.toml` and `feefilter` handling from the M3 spec.
- **CLI keeps `amount`, `fee_per_kb`, `address`, `coin`, `password` and `words` as text**, so a decimal amount never passes through a floating-point number.

## 2026-12-10: swap engine (M4)

Choices made while building it. All can be changed; none was blocking.
- **Maker = initiator** (the spec's proposed default): the maker holds the secret, locks coin A first (refund time T1) and claims coin B last. The taker locks coin B (refund time T2) and claims coin A after the secret appears on chain.
- **Timelocks** follow the spec: `T2 = t0 + max(12h, 4 x (confA + confB))`, `T1 = T2 + max(12h, 4 x confA)`, where `conf = min_confirmations x block time`. The taker refuses terms with `T1 - T2 < 12h`, a refund time more than max(24h, 2x the expected) away, or confirmation counts below its own minimum. The taker funds only before `T2 - max(6h, 3 x confB)`; the maker claims only before `T2 - max(3h, 3 x confB)`; when it is too late the maker does not reveal the secret and refunds instead.
- **Both parties act on the later of their own clock and the chain's median time**, so a wrong local clock cannot make them act early.
- **A swap that has not locked anything is dropped after 1 hour without an answer.** A funding that never appears is given up 24h after its refund time.
- **Fees of claims and refunds** use the coin's default rate (at least its minimum relay fee) on a 400-byte estimate; a spend that does not confirm within 3 block times is rebuilt with a 50% higher fee (up to 8 times).
- **A proposal received from another party is never accepted automatically.** It waits for `swaps.accept` (until the order book exists in M5). The order id is zero until then.
- **While a swap is unfinished** `wallet.lock` is refused (error 1300) and the unlock timeout waits, because claims and refunds need the keys.
- **Messages** are CBOR in an envelope `[version, message]`, protocol version 1, at most 64 KiB, byte strings for 32-byte values. Until the peer network exists (M5) they wait in an outbox (`swaps.outbox`) and arrive through `swaps.receive`.
- **Regtest values:** RDD regtest uses 6 confirmations (mainnet stays 30) because its regtest can mine proof-of-work only to about height 89, so 30 could never be reached.
- **Known limit:** the light client does not watch mempools, so a counterparty's claim is seen one confirmation after it is mined, which makes the taker's claim slightly later than strictly needed. Safe, because the gap between the locktimes is at least 12 hours.
- **Not done yet:** (done later the same day, see the export entry below.)

## 2026-12-10: peer network, first step (M5)

- **Built with rust-libp2p 0.57, only what this step needs:** TCP, Noise, Yamux, request-response (own length-prefixed codec), identify, ping. Kademlia, gossipsub, QUIC, mDNS, AutoNAT, relay, DCUtR and UPnP come with the later M5 steps; none of them changes how swap messages travel.
- **Identity:** an ed25519 key in `<datadir>/p2p.key` (owner-only, created on first run, never overwritten; a damaged one is reported, not replaced). Not derived from the wallet.
- **Networks never mix:** protocol names carry the network (`/dex/<net>/swap/1`, `/dex/<net>/id/1`), and a peer whose identify says another network is disconnected. Tested with a regtest and a mainnet node.
- **A swap's messages are accepted only from that swap's own counterparty** (the peer that proposed, or the peer the proposal was sent to). The counterparty is saved with the swap and survives a restart.
- **Delivery:** a message counts as delivered when the peer acknowledges it. Sending retries in the background (every 5 s for 2 minutes) so a slow or absent peer never blocks the swap; the machine never depends on delivery, because the chain is the authority and an unanswered handshake ends in 1 hour with nothing locked.
- **Listening:** `[p2p] listen = ["/ip4/0.0.0.0/tcp/7651"]`, public on purpose (RPC stays local); `--p2p-listen` overrides it for a second dexd on one machine. `[p2p] enabled = false` runs without the network.
- **Proposals are still never accepted automatically**, even from a connected peer: they wait for `swaps.accept` (listed by `swaps.proposals`) until orders exist.
- **Bug found and fixed (found by the first swap over the network):** adding a swap's contract script to the light client made it forget everything it had read, so the wallet looked empty until the chain was re-read, and a swap could then abort for lack of funds. Contract scripts are now added without a rescan (they cannot have been paid before the swap started); new wallet addresses still rescan.
- **Not built yet:** discovery (address book, seeds, DNS seeds, mDNS, peer exchange), the order book, QUIC, NAT traversal, peer scoring and bans, `net.peers` and the pair providers. A peer must be given by its full address.

## 2026-12-10 — M5 step 2: order book
- Orders are CBOR, signed with the maker's libp2p ed25519 identity; order id = SHA-256 of the unsigned body. Gossipsub per pair (`dex/<net>/orders/1/<PAIR>`) with held-back forwarding until the node validates; snapshots over `/dex/<net>/book/1`.
- Limits: 50 orders per maker, 20,000 total, 60 orders/min per peer, 30 min unseen drops, 24 h max life. Cancels are remembered so late re-announcements cannot revive orders.
- Taking requires a direct connection to the maker for now (discovery/DHT comes later). Not yet covered by a real-daemon test.

## 2026-12-10 — M5 step 3: peer discovery (first part)
- Sources so far: `[p2p] bootstrap` addresses, the remembered-peers file `peers.txt` (written in the data folder, up to 1000), peer exchange (`/dex/<net>/pex/1`, 20 addresses, asked once per connection), addresses peers report through identify, and mDNS (on by default, `mdns = false` to turn off).
- dexd keeps `target_peers` (default 8) connections by dialling remembered peers, at most 3 at a time, backing off 60 s up to 1 h after failures. Loopback addresses are only kept on regtest.
- Seeds, DNS seeds, Kademlia pair providers, NAT traversal, QUIC and peer scoring are still to do. Seeds stay empty until the user supplies them.

## 2026-12-10 — M5 step 4: finding makers by pair
- Kademlia (`/dex/<net>/kad/1`, in-memory store, always server mode until AutoNAT exists) holds provider records under the key `dex/<net>/pair/<PAIR>`. A dexd with live orders on a pair provides it and renews every 10 minutes. Watching a pair looks up providers (again every 5 minutes), connects to up to 3 and takes a snapshot of their orders.
- `swaps.take` now connects to the maker by peer id when needed. Tested with a real LTC/RDD swap where the maker and taker knew only a common seed.

## 2026-12-10 — M5 step 5: NAT traversal
- AutoNAT (v1) works out whether other peers can connect to us (`net.info` shows `reachability`: unknown, public or private). When it says private, dexd asks up to two connected peers that offer relaying to carry connections to it (circuit relay v2); the relayed address is then shared through identify, peer exchange and the DHT. DCUtR tries to turn a relayed connection into a direct one.
- A dexd relays for others only once it has a confirmed external address (libp2p rule): from AutoNAT, UPnP, or `[p2p] external`. Relay limits are libp2p's defaults (short, small connections), enough for swap messages and the upgrade to a direct connection.
- UPnP port mapping is on by default (`[p2p] upnp`), off on regtest. Private and loopback addresses are not remembered or shared on mainnet/testnet (mDNS is the exception, for the local network).
- Tested: reaching a peer only through a relay (localhost). Not tested: real UPnP routers, AutoNAT probes (they need public addresses) and hole punching. These need a real network with at least one machine behind a NAT; to be tried when you have two networks available.

## 2026-12-10 — M5 step 6: peer reputation and bans
- Each peer has a score (zero or below). Invalid gossip costs 20, an invalid order in a snapshot 10, too many orders per minute 5. One point is earned back every 30 s. At -100 the peer is banned: disconnected, blacklisted in gossip, not dialled, refused on reconnect. First ban 1 h, doubling with each repeat up to 24 h.
- A peer we have an unfinished swap with is never banned automatically (a ban must not get in the way of finishing a swap; the chain rules protect the funds either way). Manual `net.ban` still applies.
- Connection limits: 128 inbound, 32 half-open inbound, 3 per peer. Bans are kept in memory only, so a restart clears them.

## 2026-12-10 — M5 step 7: 50-peer simulation
- `crates/dex-net/tests/sim.rs` (run with `--ignored`, about 35 s): 50 peer networks in one process on real localhost sockets, 3 linked seeds, 10 peers that only dial out (as if behind NAT), every other peer told about one seed only.
- Measured: all 50 had 3+ peers within 2 s (median 0.9 s); an announcement reached 47 of 50 within 0.2 s with no duplicate deliveries (the 3 missing are the remaining peers not yet in the gossip mesh at that moment); after 10 peers left it reached 39 of 40; a new peer had its first peer in about 25 ms and its first order-book answer in about 25 ms; a restart from the remembered peers had 3 peers in about 25 ms. Localhost has no latency, so real-network times will be longer: the spec targets (2 s warm, 10 s cold) still need checking on real hosts.
- Peers hold more connections than `target_peers` (median 28): that setting only controls when dexd dials by itself; inbound connections and the DHT add more, up to the 128 inbound limit. To be tuned if it proves costly.

## 2026-12-10 — Restart safety
- The header chain is saved per coin (`headers-<COIN>-<network>.bin` in the data folder, written when the tip moved, checked every 20 s). On start every saved header is checked again like one from a peer; a file for another checkpoint or a damaged one is ignored or cut at the damage.
- Bug found and fixed by a real-daemon restart test: a swap resumed after a restart did not see its own funding or the counterparty's claim, because the light client did not read already-scanned blocks again for the contract. Adding a contract now reads blocks again from the swap's start height (`watch_contract`).
- After a restart the wallet is locked, and claims and refunds need its keys. Swaps now say "Unlock your wallet now" in `user_action`, and dexd logs a warning every minute while unfinished swaps wait for the unlock.
- (Settled below, 2026-12-10: pre-signed claims and refunds.) Was: should an unattended restart (power cut, reboot) be able to finish swaps without the password? Option A (current): no, the user must unlock; the timelocks keep refunds possible later, but a taker who is away past the maker's refund time can lose the claim. Option B: store each swap's keys unencrypted in the database while it runs (finishes unattended, but secrets sit on disk). Option C: pre-sign refunds at lock time (refund works unattended; claims still need the unlock). Not decided; no change made.

## 2026-12-10 — wallet.rescan and gap extension
- After each unlock or restore, and on `wallet.rescan`, dexd waits until a coin's chain has been read, moves the receive and change counters past the last address that received coins, watches 20 addresses beyond, and reads again until nothing new turns up (BIP44 gap limit 20). Coins further than 20 unused addresses past the last used one are not found; the counters still move forward only, so an address is never handed out twice.
- Tested on a real litecoind with coins on receive addresses 5, 22, 41, 60 and change addresses 15, 30. One unexplained failure out of 13 runs (a daemon port possibly still held by the run before); not reproduced.

## 2026-12-10 — Mempool watching
- Each coin has a mempool watcher: a connection of its own to one peer that asks for transaction relay, fetches announced transactions (at most 1500 per 10 s) and keeps those that spend a watched output. A spend is recognised either by a known output or by the redeem script in the input matching a watched contract. Entries leave when mined or after a day. Nothing else of the mempool is kept.
- What a swap does with it: only a claim of coin B that shows the secret is acted on before it is mined, so the taker can claim coin A at once. Every other unconfirmed spend is ignored until it is mined, because it can still be replaced or dropped and the swap states that react to spends are final. In the real LTC/RDD swap the taker claimed about 15 seconds before the maker's claim was mined.
- Not done: unconfirmed funding is not shown, and spends are only seen if a connected peer relays transactions (best effort; the block scan is the fallback).

## 2026-12-10 — Pre-signed claims and refunds (user chose option C: "nobody must lose funds")
- Why it works for claims too: a signature on an HTLC spend covers the redeem script and the outputs, not the unlock script, so the claim can be signed before the secret is known and the secret put in later. `dex_chain::htlc::presign_spend` signs, `complete_presigned` finishes (and first checks the signature against the contract's key, the secret against its hash, and that the saved spend has the expected form). A test shows the finished spend equals a one-go build byte for byte on LTC, RDD and DIVI.
- When: the refund of our own funding is signed when the funding transaction is built, before it is broadcast. The claim of the other side's coins is signed once their funding is seen. Both are stored in the swap record (`presigned`, saved with the state, before any broadcast).
- Use: only when the wallet is locked (key access returns `WalletLocked`); with the wallet unlocked spends are built fresh as before, including fee bumps. A locked wallet cannot bump fees, so the pre-signed fee is fixed at 2.25x (claim) and 3.4x (refund) the normal rate, within the 10% cap.
- Secret on disk: the maker's secret comes from the recovery words and cannot be re-derived while locked, so the maker's pre-signed claim of coin B stores it. It is useless to anyone else (the payout address is signed into the spend, and the taker's coins need the taker's key) and the maker reveals it at the claim anyway. The journal still never holds it.
- User-visible: a swap with both spends signed ahead says so and no longer asks for an unlock; `wallet.lock` is allowed while only such swaps run (`SwapsActive` otherwise); the 60-second log warning counts only swaps that still need the wallet.
- Limit: signing happens on a tick after the counterparty's funding is seen. If dexd is stopped and the wallet locked before that tick, the swap behaves as before (waits for an unlock). A hardware or power failure still needs dexd to be started again before the timelocks run out; no wallet password is needed then.
- Tested: executor tests with wallets that lock mid-swap (both complete; a locked maker is refunded when the taker vanishes) and a real LTC/RDD swap in which the taker restarts and never unlocks.

## 2026-12-10 — Adversarial swap-message tests
- `crates/dex-swap/tests/adversarial.rs`: random and damaged bytes, nesting bombs and absurd lengths never panic the decoder; the taker refuses 17 kinds of bad terms (bad keys, block-height locktimes, gaps under 12 h, far-future refund times, bad confirmation counts, too late) without building anything; messages for another swap, out of turn, repeated, or after coins are locked change nothing; an underfunded or unconfirmed contract, or a wrong secret on the chain, never makes the taker lock or claim.
- `crates/dex-node/tests/proposals.rs` (no daemons needed): bad proposals from strangers never reach the user; the waiting list is capped at 64; garbage and messages for unknown swaps are refused.
- Two gaps found and fixed: a proposal with an invalid public key was queued (now refused on receipt), and one peer could fill the whole proposal list (now at most 8 per peer; this limit has no automated test because it needs a real peer id).

## 2026-12-10 — Order quantity comes back when a swap ends without a trade
- When dexd accepts a proposal for one of its own orders, it saves what the swap took and the order it came from (`fill.<swap id>` in the database). When the swap ends `Aborted` or `Refunded` (nothing traded), that amount goes back on offer: added to the live order that descends from the original (same pair, side and price; re-announced under a new id), or, if none is left, a new order for just that amount. Nothing is revived once the original order has expired. A completed swap restores nothing. `Failed` swaps restore nothing either, because coins may be at stake.
- Swaps that ended while dexd was down are settled at the next start (`start_orders`).
- Tested with unit tests in `crates/dex-node/src/orders.rs`; not covered by a real two-node run.

## 2026-12-10 — DIVI coinbase maturity per network (settled)
- Read from Divi's `chainparams.cpp` (master): mainnet `nMaturity = 20` (:184), testnet 1 (:400), regtest 20 (:479, matching the 20 measured on a real `divid` regtest). The `CBetaParams` network (maturity 1) is not one dexd uses. Consensus use: `COINBASE_MATURITY()` returns it and the mempool rejects a spend of a coinbase or coinstake with `tip + 1 - height < maturity`, which equals our rule `confirmations >= maturity` (confirmations count the output's own block).
- Before this, DIVI used 100 on every network, which held back coins that were already spendable.

## 2026-12-10 — swaps.export, swaps.events and the JSON second copy
- After every save, each swap is also written as `<datadir>/swaps/<swap_id>.json` (written to a temporary file, synced, renamed; mode 0600). It holds terms, contract scripts, refund times, funding outputs and, when signed ahead, our own refund transaction, so a user can broadcast it by hand with any tool after the refund time even if dexd and its database are gone. It never holds a secret or a key; the maker's pre-signed claim (which contains the secret) is deliberately left out and only reported as `claim_signed_ahead`. A failed write is logged and does not stop the swap: the database is the truth.
- `swaps.export` returns the same JSON. `swaps.events {swap_id, after}` returns the journal (`seq`, `entry`) after a sequence number, for polling. Entries have no timestamps (the journal does not store any).
- Not done: a push subscription for events (needs the WebSocket front end, M6), and the T-2h / T-30min deadline warnings in the spec, which should come with it.

## 2026-12-10 — No DNS seeds at first; a master node by IP address (user)
- There will be no DNS seeds to start. Instead there will be one master node with a fixed IP address, used as the way in. It fits the existing bootstrap design (one source among several, never required).
- `[p2p] bootstrap` now accepts a plain `ip:port` (and `[ipv6]:port`) besides full multiaddresses. A seed given without a peer id is dialed again and again with growing pauses (15 s doubling, at most 15 min) until it answers; the peer id learned on connecting is remembered in `peers.txt` and in the DHT like any other peer, and the seed is skipped while connected. `dex_net::parse_address` does the reading.
- `dex_net::default_seeds(network)` is the place for addresses that ship inside the binary; empty until the master node's IP is known. `[p2p] default_seeds = true` (the default) uses them. The full form with `/p2p/<peer id>` is preferred there so dexd checks who answers; a bare IP only trusts whoever is at that address (a seed can introduce peers but cannot touch funds).
- `docs/master-node.md` says how to run the master node (fixed IP, `external` set so it can relay, key backup).
- OPEN: the master node's IP address and port (to be filled into `default_seeds`), and whether `net.connect` should also take a bare `ip:port` (it still needs `/p2p/<peer id>`).

## 2026-12-10 — Master node address and M6 high-level calls, part 1
- The master node is `172.237.100.109:7651` (user; port 7651 suggested by me because it is dexd's default and free on the machine checked). It ships in `dex_net::default_seeds` for mainnet and testnet as a bare `ip:port`; pin its `/p2p/<peer id>` there once its identity key is fixed.
- `swap.quote`, `swap.start`, `swap.status` and the `dex-cli` shortcuts `quote`, `swap`, `balance`, `receive` are done (spec 06, first part). The planner (`crates/dex-node/src/orders/quote.rs`) is pure code with unit tests for rounding in the user's favour, minimums, caps, the 3-order limit and overflow. A real LTC/RDD swap ran from order to completion through `swap.quote` and `swap.start` only.
- New error codes 1304 `QuoteExpired` and 1305 `NotEnoughLiquidity`.
- Choices made: a quote is single-use and lasts 60 s; at most 64 quotes are open; a quote on a fixed `get` that the book cannot fully fill still returns what it can, with a warning (a fixed `give` just spends less); fees are estimates from the coin's default fee rate (250 bytes to fund, 400 to claim).
- Left in M6: the OpenRPC document and its coverage test, the structured `deadline` object and the T-2h / T-30min warnings (need the push subscription), examples in `docs/examples/`, WebSocket subscriptions, and the embedded web UI with `dex-cli ui`.

## 2026-12-10 — WebSocket subscriptions, deadline warnings, OpenRPC and examples (M6, part 2)
- `swaps.subscribe` pushes swap steps and the T-2h / T-30min warnings. Notifications are produced by the 5-second swap round from the journal, so latency is up to 5 s; nothing is replayed from before the start. Slow connections get a `missed` notice instead of blocking dexd. The polling call `swaps.events` stays. (The spec named the subscription `swaps.events`; that name was already the polling call, so the subscription is `swaps.subscribe`.)
- The warning fires once per level per run: after a restart inside the window it fires again. A swap deadline is the one in `SwapInfo.deadline`.
- WebSocket token: header, or protocol `dex.token.<token>` from the same origin only (spec 06). Tested with a raw handshake (101 and echoed protocol; wrong or missing origin and wrong token get 401) and a real WebSocket client.
- `docs/rpc.json` is generated (`tools/gen_openrpc.py`, no dependencies beyond Python 3) and checked by `crates/dex-rpc/tests/openrpc.rs`. The check covers method names, dangling schema references, summaries and a few error codes; it cannot see changed parameter names, so regenerate after any API edit.
- Examples in `docs/examples/` were syntax-checked and run against a dexd with no coins (they stop with the right plain-English error); the full run against a regtest pair is the existing ignored end-to-end test, which uses the same calls.
- Not done in M6 yet: the embedded web UI and `dex-cli ui`, and `orders.events` / book subscriptions.

## 2026-12-10 — Embedded web UI (M6, part 3)
- Plain HTML/CSS/JS in `crates/dex-rpc/ui/`, embedded with `include_bytes!` behind the `web-ui` feature (default on), served at `/ui/` by a layer in front of the token check. No framework, no build step, no external resources (spec 06 size budget: well under 300 KB).
- Security: `Host` check (403 for other names), strict CSP, `nosniff`, `no-store`, no framing, GET/HEAD only. The token travels in the URL fragment and lives in sessionStorage. Everything built with `createElement` and `textContent`, never `innerHTML`.
- Screens: welcome (create or restore), recovery words, backup check, unlock, swap (typed amount on either side, live quote with a 60 s countdown, start), swap progress (WebSocket plus 5 s polling), wallet (receive, send with a dry-run preview first), history, settings (read-only). `dex-cli ui` opens it.
- Chosen behaviours: the backup check fetches a new challenge after a wrong answer (the server allows one attempt per challenge); navigation is hidden and hash changes are ignored while the recovery words are on screen; the wallet page updates numbers in place so an open address or half-typed payment is never wiped; swaps show three states (In progress, Completed, Ended without a trade) and the plain-English status sentence.
- Tested: serving rules by integration test (`crates/dex-rpc/tests/ui.rs`); the whole create, backup, lock and unlock flow in headless Chromium against a real dexd; the wallet, swap, progress, history and settings pages in Chromium against canned responses shaped like the documented types (including hostile text in a swap's reason, shown as plain text). Later the same day, with real litecoind and reddcoind (`crates/dex-rpc/tests/ui_live.rs`, ignored, sets up a funded maker and a locked taker): in Chromium a returning user was refused a wrong password, unlocked, got a quote (5 RDD for 1 LTC), started it, and watched the swap go 20% to 100% and show Completed with 16 steps; wallet and history updated; the browser's own WebSocket handshake (token as protocol, origin sent by the browser) opened and subscribed. NOT yet tested: a screen reader, narrow phone screens, refund paths in the UI, and a second browser engine.
- Not done: `orders.events` / book view and order creation (maker side) in the UI; the UI only takes existing offers.

## 2026-12-10 — Offers in the UI and `book.subscribe` (M6, part 4)
- New `book.subscribe(pair?)`: `kind: "book"` (a pair's whole book, top 20 per side) and `kind: "own"` (all your own orders). Implemented by a 2-second check that compares the serialized view with what subscribers were last told and sends only on change, and only while someone is subscribed. I chose this over hooking every place the book changes (gossip, snapshots, expiry, fills, cancels): it cannot miss a change source, and costs nothing when nobody listens. Cost: up to 2 s delay and the whole book per message, which is small at 20 per side. When a pair empties, an empty book is sent so a screen can clear it.
- The Offers page's form uses the API's own wording (pair in alphabetical order, Sell or Buy of the first coin, price in the second coin per first coin), so no price inversion is done in the browser; the preview total uses exact integer arithmetic, and the server's summary is what is shown after publishing. The page watches the chosen pair automatically.
- Tested: a unit test of the change detection, a WebSocket test of the pair filter, and in Chromium against real litecoind/reddcoind (taker and maker nodes): preview, publish, own list, the book showing the maker's offer and the user's own, the maker's bids seen over the network, a live update on an open page (no reload) when the maker published, and cancel. NOT tested in the browser: the over-balance error on the form (the same error box is used and tested elsewhere), taking an offer by hand (the Swap page does it by quote).

## 2026-12-10 — Release builds (build.sh)
- One script builds static Linux (x86_64-unknown-linux-musl) and Windows (x86_64-pc-windows-gnu) programs, using zig as the C compiler and linker through wrappers in `tools/zig/`, so the build needs only rustup and zig. `cargo-zigbuild` would have done the same; installing it was not done, and the wrappers are small.
- The version in `[workspace.package]` goes up by 0.0.1 on every run, before the build, and is restored if the build fails. Tests run first by default.
- Checked by the script: Linux programs static and reporting the new version; Windows programs import only DLLs that ship with Windows. The Linux `dexd` was also run by hand (node.info, wallet creation). The Windows programs were NOT run: no Windows machine or wine here. Known Windows gap: no owner-only file permissions (see docs/building.md).
- First run: 0.1.0 to 0.1.1. dexd is 13.4 MB (Linux) and 11.9 MB (Windows); dex-cli about 0.9 MB.

## 2026-12-11: Windows owner-only data folder; master node runs as a service
- On Windows, `create_private_dir` now replaces the new folder's access list with full control for the current user only (via `icacls` and `whoami`, both built into Windows). Files made inside inherit it, so the wallet, `p2p.key`, `rpc.cookie` and refund files are private. If this fails, the folder is removed and dexd refuses to start. An existing folder is left as the user set it up. Not yet run on a real Windows machine.
- The master node (172.237.100.109) now runs dexd 0.1.1 as a systemd user service (`~/.config/systemd/user/dexd.service`, linger on, restarts on failure). The 0.1.0 binary is kept as `~/dex/dexd.0.1.0`. Port 7651 is still blocked by the firewall.

## 2026-12-11: Hardening, first part (M7)
- **Bans survive restarts.** Active bans (peer, time left, times banned) are written to `bans.txt` in the data folder whenever they change, and read back at start; time spent offline counts. Lengths are capped at the normal maximum (a day), unreadable lines are skipped. A ban on a peer we have an unfinished swap with is still never applied automatically (unchanged).
- **Connection caps.** `[p2p] max_inbound` (default 128) and `max_connections` (default 160, all connections including ours). The gap leaves room for dexd's own dials, so it can always reach a swap partner. dexd refuses to start if `max_connections` is below `max_inbound` or `target_peers`.
- **`net.connect` takes `ip:port`.** No peer id needed; the id is learned from the encrypted handshake and remembered (`peers.txt`). Giving `/p2p/<id>` still checks who answers. A banned peer found this way is dropped at once.
- **Robustness tests instead of cargo-fuzz.** There is no nightly Rust here, which cargo-fuzz needs, so `crates/*/tests/robust.rs` feed thousands of damaged variants of real inputs (transactions, HTLC scripts, addresses, headers, blocks, wire payloads and frames, orders, cancellations, swap messages) plus random bytes to every parser that sees untrusted data. They run with `cargo test` and are deterministic. Real fuzzing with coverage guidance remains worth doing when a nightly toolchain is available.
- Still open in M7: capping memory per peer for swap/book requests beyond the codec limits, a long fuzzing run, and a review of every `unwrap`/`expect`/index on untrusted data.
- The master node now runs 0.1.2 (hardening part one); 0.1.1 kept as `~/dex/dexd.0.1.1`.

## 2026-12-11: Relay verified against the real master node (through an SSH tunnel)
- `cargo run -p dex-net --example relay_check -- <relay address>/p2p/<id> [network]` starts two throw-away peers (no wallet, no coins, no coin networks), connects both to a relay, has the relay reserve a slot for one, connects the other through the circuit and sends an acknowledged message.
- Run against 172.237.100.109 (dexd 0.1.2, mainnet) with its port reached through `ssh -L`: both peers connected in 125 ms, the reservation was confirmed in 0.2 s, the relayed connection took 77 ms, the message was delivered and acknowledged. The server kept nothing (`peers.txt` stayed empty).
- Not shown by this test: automatic detection that a peer is unreachable (AutoNAT cannot probe through a tunnel and ignores loopback addresses on mainnet), and real hole punching between two machines behind different NATs. Both need port 7651 open from outside (or a second machine behind a real NAT).

## 2026-12-11: Bitcoin (BTC) added
- `CoinId::Btc`, ticker `BTC`, 8 decimals, BIP44 coin type 0. Mainnet and regtest parameters in `dex-chain` (`docs/chains/btc.md` says how each value was checked). **No testnet**: dexd skips BTC on testnet with a warning.
- `PowAlgo::Sha256d` selects Bitcoin's proof-of-work and retarget rules (2015-gap window, no overflow shift); Scrypt keeps Litecoin's. Verified with Bitcoin Core's own test cases and a full header sync from genesis against live peers.
- Checkpoint 979450 (CANDIDATE, as for the other coins): 11 of 12 peers in 11 netgroups, plus two block explorers.
- **BTC is not in the default `enabled` list.** Fixed swap fees are unsafe on Bitcoin (see btc.md), and "users can never lose coins" comes first. To use it: add `"BTC"` to `[coins] enabled`. Proposal for the next step: fee bumping by replacement, then switch it on by default.
- New `[coins.fee_per_kb]` setting (whole coins per kB, per coin): used for swaps and for sends with no fee given; refused outside 1x to 1000x the relay minimum. `Node::fee_per_kb` is now the one place that decides the rate.
- Confirmations for a swap step on BTC: 6 (PROPOSED, same as LTC). Default fee: 20 sat/vB (DEFAULT).
- Tools: `crates/dex-spv/examples/header_sync.rs` (full header sync check), `block_check.rs` (parse real blocks), `tools/spikes/probe_peers.py` knows `btc`.
- Regtest against a real Bitcoin Core v32.1.0 then passed: HTLC fund, claim and refund; the light client; and complete BTC to LTC and LTC to BTC swaps (`docs/chains/btc.md`). The binary was fetched from bitcoincore.org into a scratch folder for the tests only, after checking its SHA-256 and 8 builder signatures with keys from the `guix.sigs` repository.
- Still needed for BTC: fee bumping.

## 2026-12-11: Fee bumping
- **What it does.** A claim or refund that has not been mined three block intervals after it was first sent is rebuilt with a 50% higher fee (`fee_for`: base x 1.5^attempt, at most 8 steps), saved, and broadcast. It spends the same contract output, so it replaces the earlier version; only one of them can ever be mined, and both pay the same recipient, so a bump can never cost more than its fee.
- **Bug fixed on the way.** The bump clock used `last_action_at`, which every rebroadcast restarts. On a coin with 10-minute blocks (wait 30 min) the 10-minute rebroadcast meant the bump never came; the same happened when broadcasts kept failing. The machine now times the bump from the first send of each version (`tx_first_sent`, saved with the swap; older saved swaps load with it empty). `crates/dex-swap/tests/bump.rs` covers Bitcoin-speed and Litecoin-speed blocks, failing broadcasts, confirmed spends and old records; with the old rule restored two of those tests fail.
- **Replaceable spends.** Claims and refunds now use sequence 0xFFFFFFFD (BIP125 opt-in; still not final, so refund locktimes work). Recorded vectors keep the old bytes (`SpendOptions::rbf` is off by default in the library; the executor turns it on).
- **Limits.** The first version keeps the 10%-of-amount fee limit. Bumped versions may go past it, but never above half of what the contract holds. The signed-ahead spends (used when the wallet is locked) keep their fixed fee (2.25x claim, 3.4x refund of the base rate): they cannot be raised without the key.
- **Checked on real nodes** (`crates/dex-wallet/tests/regtest.rs`): Bitcoin Core 32.1, ReddCoin Core 4.22 and Litecoin Core 0.21.5 accept the higher-fee replacement, drop the original from the mempool, and refuse a replacement that pays less. Full BTC/LTC swaps still pass.
- **Litecoin caveat (found by that test).** Litecoin Core 0.21 ships with `-mempoolreplacement=0`. Nodes left on that default refuse the replacement ("txn-mempool-conflict"), so on Litecoin a bump only helps where nodes (or the miner) take replacements. Litecoin fees are small and its blocks fast, so this is a limit, not a blocker; the original keeps being relayed meanwhile. The test runs the node with replacement switched on.
- **Still open.** BTC stays off by default until the user decides: bumping starts at 20 sat/vB and climbs 1.5x every 30 minutes (about 100 sat/vB after 2 hours, 500 after 4), which is bounded but not a fee estimate. Also untested: a real fee spike, and anchoring bumps to a live fee estimate.

## 2026-12-11: BTC on by default (user decision)
- The user chose fixed default fees plus bumping for Bitcoin, the same as the other coins; no live fee reading for now. `[coins] enabled` now defaults to BTC, LTC, RDD, DIVI. A `dexd.toml` written by an earlier version keeps its old list: add `"BTC"` by hand. On a busy day set a higher rate with `[coins.fee_per_kb]`. This replaces "BTC is not in the default enabled list" in the Bitcoin entry above.
- Still open: reading fee levels (needs a design that avoids central services), and the BTC default start rate of 20 sat/vB.


## 2026-12-11: Master node opened and pinned as the built-in seed (0.1.4)
- Port 7651 is open to the internet (a typo in the firewall rule, 17651, delayed it). Checked from outside with `relay_check` (no tunnel): both peers connected in 68 ms, the relay reserved a slot in 0.2 s, and a message passed B to relay to A. A fresh dexd with an empty config reached the server by itself.
- `MASTER_NODE` in `dex-net` now carries the peer id (`/p2p/12D3KooWCQhL3Mb41r2ezwEgaLh9oPykn2gWzSJ6XUyqgvjSpta7`), so dexd checks who answers; a test requires every shipped seed to name its peer. The id comes from `p2p.key` on the server: keep that file when moving the node.
- Deployed: the master node runs 0.1.4 (relay and seed only, `enabled = []`, no coin chains). 0.1.3 and older are kept as `~/dex/dexd.0.1.x`.

## 2026-12-11: First real-NAT test (0.1.4 against the live master node)
- **Setup:** a dexd on a home network (a private address behind a router), UPnP off, built-in seed only, no other config. A second dexd on the same machine, with no seed.
- **AutoNAT works on a real NAT:** 25 s after start dexd logged `reachability unknown -> private`, asked the master node to relay for it, got a reservation, and listened at `/ip4/172.237.100.109/tcp/7651/p2p/<master>/p2p-circuit/p2p/<self>` with no configuration.
- **Relayed connection works:** the second dexd, given that circuit address, connected to the first through the master node in about 0.1 s.
- **Bug found and fixed:** `net.connect` to that circuit address answered `error 1303 ... oneshot canceled` although the connection came up. dexd's own background dialing and the requested dial race; the loser is cancelled, and its failure was reported to the caller (and put the peer in backoff) even though the peer was connected. An outgoing-dial failure for a peer that is already connected is now treated as success (no error, no backoff). Fixed in 0.1.5, which now runs on the master node (0.1.4 kept as `~/dex/dexd.0.1.4`).
- **Not tested:** hole punching (DCUtR). It needs two machines behind two different NATs; here both peers shared one NAT and the second listened only on loopback, so there was nothing to punch. UPnP was switched off to avoid changing the router; it is untested on a real router. IPv6 untested.

## 2026-12-11: Dial race fixed properly; `dex-cli check`; unwrap review (release 0.1.7)
- **The 0.1.5 dial fix was only half of it.** It covered a failed dial that arrives after the peer is connected. The new test `two_dials_at_once_through_a_relay_both_succeed` (two dials at once to one relayed address, the same race as dexd's 3-second background dialing against `net.connect`) failed every time with it, with the real error `oneshot canceled`: the failure of one dial reached the waiting caller while a sibling dial was still running. dexd now counts its own running dials per peer (`dialing`, `dial_counted`, `still_dialing`) and reports a failure only when the last one has failed; a connection clears the count. Both orders are covered; the test fails without the new logic and passed 6 of 6 runs with it. The 0.1.5 build on the master node has the half fix: harmless there (it does no `net.connect`), but 0.1.6 should replace it.
- **`dex-cli check`** (no dexd needed): data folder permissions (Unix mode, or the Windows access list via `icacls`, flagging Everyone / Users / Authenticated Users), token file present, dexd answering, wallet, peers, reachability, coin sync. It never prints the token or any key. Exit code 1 when a problem is found. `docs/windows-test.md` is the sheet for the Windows tester. The Windows-only code compiles; it has not run on Windows.
- **Unwrap/expect/index review of the non-test code of net, spv, swap, chain, node, rpc and dexd** (26 `unwrap`/`expect`/`panic` sites): every one is guarded by a bounds-checked `take`, a startup-only call, a constant, or an earlier emptiness check. Network-announced counts are capped (`count()`, `n.min(1024)`, 8 MB payload limit, 2000 headers, 64 KB / 512 KB request and response frames) and the order-snapshot parser slices with `get`. One site depended on runtime state (`peer.rs`: a duplicate block hash could have reached an `expect`): it now returns an error. Not covered: arithmetic overflow (release builds wrap), and per-peer memory beyond the frame limits (still open).

## 2026-12-11: First test with a friend's Windows dexd: hole punching works; a crash found and fixed (0.1.8)
- **Setup:** a friend ran dexd (Windows, a home network in another place: LAN 192.168.2.x, a different public address from mine) with the default config. All four coins synced within about 11 s; it found no UPnP router, decided `private` after 25 s and took a relay slot on the master node, as designed.
- **Hole punching works between two real NATs on different networks.** My dexd learned of the friend's circuit address from the network, connected through the master node, and `dcutr` made a direct connection about 0.1 s later ("direct connection ... made through hole punching"), twice in a row. dexd uses no TCP port reuse setting of its own; libp2p's hole-punch dial does what is needed.
- **Crash found (all builds up to 0.1.7):** about 25 s later, when AutoNAT said `private` and the first relay reservation succeeded, dexd panicked in libp2p ("entered unreachable code", `handler/either.rs`). Cause, read from libp2p-relay 0.22 source: its relay *server* switches itself on and off with the node's external addresses, and on a switch it sends "status changed" to every connection it has seen, including relayed ones, whose handler is a dummy that cannot take it. Any dexd that holds a relayed connection when its first external address appears dies, and with `panic = "abort"` the whole daemon goes. (My solo NAT test missed it: there the relayed connection came after the reservation.) The master node is exposed to the same bug whenever its external addresses change while a relayed connection exists.
- **Fix:** dexd sets the relay server's status itself (`sync_relay_status`): off at start; on only while it has an external address that is not a relay's circuit address (confirmed by AutoNAT, mapped by UPnP, or declared by hand), and a change is made only when no relayed connection is open (`relayed_conns`). A node reachable only through a relay no longer advertises relay service, so private peers stop being chosen as relays. A peer reached only by hole punching is never chosen as our relay (`hole_punched`). Manually declared addresses (`[p2p] external`, `net.add_external`) are now recorded by dexd (libp2p emits no event for them).
- **Tests:** `getting_a_relay_reservation_while_holding_a_relayed_connection_does_not_crash` (fails with the exact libp2p panic when the old automatic behaviour is put back, passes with the fix) and the dial-race tests. After the fix the same real run: hole punch in 0.1 s, `private` at 25 s, reservation on the master node only, no crash, still running after 60 s.
- **Friend's build:** the Windows dexd in the test was an older build (0.1.7 or earlier) and has the crash; it advertises relay service while private. It should be replaced by 0.1.8.

## 2026-12-11: Fee-spike swap test on real Bitcoin Core
- `crates/dex-node/tests/swap_fee_spike.rs` (ignored; needs BITCOIND and LITECOIND): a full swap, Bitcoin locked first and Litecoin second. From the moment the taker starts claiming its Bitcoin, the test mines Bitcoin blocks with `generateblock` holding only transactions that pay at least 50 sat/vB (a fee market that rose), and moves the taker's swap clock forward 5 minutes per second (`Node::advance_swap_clock`, a Rust-only test hook; dexd never calls it).
- **Result:** dexd sent three versions of the claim, 25.6, 38.5 and 57.7 sat/vB (the first is above the nominal 20 because the size estimate is above the real size); the first two sat in the mempool unmined, each was replaced by the next, the third was mined, the swap completed on both sides, the replaced versions were gone, and the taker received 99,982,000 of 100,000,000 satoshis (18,000 fee, far under the half-of-contract cap).
- **The test catches the original bug:** with the old bump clock (restarted by every rebroadcast) the claim stayed at 25.7 sat/vB for the whole run and the swap never finished: the maker had its Litecoin and the taker's Bitcoin claim never confirmed. That is the loss scenario the bumping exists to prevent.
- Not covered: a spike that outlasts all bumps (attempt 8 pays 25.6x the base, capped at half the contract), a spike on the refund path, and bumping while the wallet is locked (the signed-ahead spend keeps its fixed fee; a spike then needs the user to unlock the wallet).


## 2026-12-11: Wallet scan progress, on the console and in the web page
- **Why:** a user saw "up to date" on each coin card and, in the same card, "Still reading the chain for older coins…", while the console said every coin was `synced`. Both were true: the console reports the header sync; the wallet scan (whole blocks, looking for the wallet's addresses, once after the first unlock or a restore) is separate and logged nothing.
- **What now:** `SyncStatus` has `scan_from` and `scan_active`; `wallet.balance` returns `scan_from` (additive; `docs/rpc.md`). The console prints `COIN: reading N blocks for your wallet` when a scan starts (more than 20 blocks behind), a progress line every 10 s (`... | 1,324 of 2,451 (54%)`), and `COIN: wallet scan finished after N s: your balance is complete`. A scan a few blocks behind the tip is normal and silent. The web page shows `Reading blocks for your wallet: 1,820 of 2,540 (72%)` per coin. Pure function `ScanLog::step` is unit-tested.
- **Measured on mainnet with a new wallet** (checkpoint to tip): LTC 807 blocks in 69 s, RDD 2,451 in 74 s, DIVI 2,573 in about 6.5 min (still running when the test was stopped), BTC about 0.6 blocks/s (237 blocks, several minutes: Bitcoin's blocks are about 1.5 MB). A restore without a creation date scans from the same checkpoints.
- **Not done:** the wallet page still lets the user try to send during a scan (it warns that the balance may be incomplete); sending is not blocked.

## 2026-12-11: The wallet page looks every 2 seconds while something is syncing
- The wallet page used to refresh every 10 s, so scan progress and balances lagged dexd by up to 10 s. It now checks every 2 s while any coin is still syncing or the wallet scan is running, and every 10 s otherwise; one request at a time. Swap progress and the order book were already pushed over the WebSocket; chain sync, scan progress and balances are still polled (a subscription for them is a possible later change).

## 2026-12-11: "up to date" only when the wallet has been read too
- The coin cards and the Settings table said "up to date" as soon as the headers were current, while the wallet scan was still reading blocks. A coin now shows `syncing N%` while headers are behind, `reading blocks N%` while the wallet scan runs, and `up to date` only when both are done (`coinState` in the page script; its six cases were run with node). The console and `coins.list` still say `synced` for the header state alone, which is what they measure.
- Still open: `swap.start` checks that coins are synced, not that the wallet scan is finished; an incomplete balance during a scan could show as "not enough funds". Worth a warning or a wait in `swap.quote`.

## 2026-12-11: The wallet scan is saved and restored across restarts
- **Why:** headers were already cached, but the wallet scan (which blocks were read, the coins and history found) lived in memory only, so every restart read every block from the checkpoint again (LTC about 70 s, RDD about 75 s, DIVI about 6.5 min, BTC several minutes).
- **What is saved:** per coin, `ScanState::snapshot` (origin height, watched scripts, the hashes of the newest 500 blocks read, coins, history, spends with their transactions, paid scripts). It is stored in the redb `meta` table under `scan.v1.<COIN>.<network>`, written at most every 10 s and only when something changed (`ScanState::generation`), and only while the wallet is unlocked.
- **Security:** the file lists addresses, balances and history, so it is **encrypted and authenticated** with XChaCha20-Poly1305 under a key = HMAC-SHA256(recovery seed, "dexd/local-seal/v1" + label) (`Wallet::seal_local`/`open_local`). The key is never stored and exists only while the wallet is unlocked. Without the seed nobody can read it, and nobody can write one dexd accepts (so no forged "the counterparty locked their coins" for the swap engine); a flipped bit, another wallet, another coin/network all fail to open and are ignored. A replayed older file is harmless: its blocks are checked against the chain and reading carries on from there.
- **When it is used (`ScanState::restore`, all or nothing, changes nothing on refusal):** it watched every script the wallet watches now (else a new address could have been paid in blocks it read); it started reading no later than this dexd would; it is internally consistent (consecutive blocks, nothing refers to unread blocks, transactions parse with no extra bytes, counts bounded); and its newest blocks are on the best chain — blocks a reorg removed while dexd was off are undone, and if none match it is discarded. A reorg deeper than the 500 kept hashes starts the scan over (`tail_floor`). On any refusal the blocks are read again, as before, and the console says why.
- **Tests:** unit (exact round trip and identical continuation; every refusal; every truncation; 3,000 random corruptions never panic; reorg while off; deeper-than-tail reorg; generation changes), sealing (every flipped byte refused, wrong wallet, wrong label), and `crates/dex-node/tests/scan_restart.rs` against a real litecoind (restart with the peer gone: balance, history and scanned height come back from disk). Mutations (no superset check, no origin check, no chain check, no tail guard) each make a test fail. The count-bound check is belt and braces: without it the loop still stops at the first missing item.
- **Also:** the scan report on the console now stays quiet while the header sync is not `synced` (peers coming and going made the verified height jump and printed a false "finished").
- **Not done:** a swap contract added in the last 10 s before a crash is not in the saved scan, so that restart reads everything again (slow, never wrong). Saving is not done at shutdown (at most 10 s of reading is lost).

## 2026-12-11: First Windows `dex-cli check` result (a tester, release 0.1.8)
- `dex-cli.exe --datadir C:\dextest\data check` on Windows (x86_64): all checks passed. The `icacls` folder check found one account (`LAPTOP-…\kay_p`, full control), the token file exists, dexd answered on 127.0.0.1:7650, no wallet yet, 1 peer connected 10 s after start, reachability still `unknown` that early. BTC and LTC `synced`; RDD and DIVI `syncing` with height equal to the peers' height: expected, these chains need peers from 3 network groups before blocks count as verified and RDD had 2.
- Still unverified on Windows: wallet create/unlock, the web UI step (`dex-cli ui` via `cmd /C start`), a swap.

## 2026-12-11: Live events for the web UI (`events.subscribe`)
- **Why:** the page polled on timers, so scan progress, balances and sync state lagged dexd by up to 10 s. Swap progress and the order book were already pushed.
- **Design:** a "something changed" push, not a state stream. Each subscriber gets `hello` (all topics, also after a reconnect) and then `changed` with topic names (`wallet`, `coins`, `network`, `history`, `swaps`); the page calls the usual RPC for what it shows. dexd finds changes by hashing what each topic's methods return, twice a second, per subscriber, and only while someone is subscribed (`Node::change_marks`, `ChangeTracker`): no hooks in every place that mutates state, so a new source of change cannot be forgotten, and bursts are coalesced by construction. Cost per tick is a few small serialisations.
- **Page:** one socket kept across views (`feed` in app.js), reconnecting with 1 s to 10 s backoff; views register with `onChange(topics, fn)` (cleared on page change; the header's wallet-state refresh is kept); a view's redraw is `serial` (one at a time, once more if asked meanwhile). Polling stays as a slow safety net (30 s while the socket is up, the old 2 s/10 s without it).
- **Tested:** tracker unit tests; an RPC test (hello with all topics, silence while idle, `wallet` after a wallet is created and not `coins`/`network`, a second subscriber gets its own hello, wrong token refused); the page's socket logic run in node against a fake WebSocket (token as sub-protocol, topic dispatch, one failing view does not stop others, kept vs cleared handlers, reconnect and capped backoff, slow poll while connected, `serial` coalescing); and a node client against a real dexd (hello at once; unlock gives `wallet,history` in under a second; while scanning `wallet` about once a second). Not run in a real browser.
- **Auth note:** a WebSocket from a page needs the same `Origin` as the host for the `dex.token.` sub-protocol (a feature: other sites cannot use it); non-browser clients use the `Authorization` header.
- **Not done:** orders (`book.subscribe` already pushes them), swap-needs-your-attention notices, per-topic payloads.

## 2026-12-11: Progress rings on the coin badges
- Each coin's state pill (wallet cards and the Settings table) now starts with a small SVG ring: amber and filling while headers are syncing or the wallet is reading blocks (the arc is the same percentage as the words); a quarter arc that turns slowly while there is nothing to measure yet (connecting); green, full, with a tick once both are done. The words stay (the ring is `aria-hidden`), colours come from CSS variables for light and dark (`--ring-busy`, `--ring-done`), the turning and the pop on completion only run when the system allows motion, and nothing is inline (the rings are built with DOM calls, so the strict Content-Security-Policy is unaffected).
- Checked: the ring and badge logic in node (arc lengths, clamping, NaN, done), and rendered in headless Chromium in light and dark. Not seen on a live page yet. Not in a release: 0.1.9 does not have it.
- Fix (same day): the "up to date" badge blinked every few seconds. Cause: every redraw (live notices about peers, heights or balances arrive every few seconds) rebuilt the pill, which replayed the completion pop animation. Now the wallet card only replaces its pill when the words change, and the pop plays only on the busy-to-done transition (class `pop`), never in the Settings table.
- Wallet cards no longer repeat the scan in words ("Reading blocks for your wallet: N of M" and "Still reading blocks: the balance may be incomplete."): the pill with the ring already says it. Its hover text keeps the numbers and the "balance may be incomplete" note. Other warnings (such as older coins missing after a restore) still show. The console and the `warnings` field of `wallet.balance` are unchanged.
- The wallet card said "ready to use" under the balance even while the coin was still syncing or the wallet was being read. It now says "ready to use" only when the pill says "up to date", and "found so far" otherwise. Sending is still possible during a scan (a payment can only spend coins the scan has found, and the network rejects one that was already spent); whether to block it, and whether `swap.quote` should wait for the scan, is open.
- **Sending is switched off while the wallet is being read.** `wallet.send` (also as a dry run) now fails with the new error `1207 WalletScanning` ("still reading blocks for your wallet (N% done), so your balance is not complete yet") while that coin's scan is behind, and the wallet card's Send button is disabled (with a hover note) until it catches up. Checked in `crates/dex-node/tests/send_scanning.rs` (fails with the check removed) and the real-litecoind send test still passes. Not covered: `swap.quote`/`swap.start` do not check the scan yet; coins whose headers are still syncing but whose scan is level are not blocked.
  - Correction found by the mutation run: the server already refused payments during a scan (inside `build_payment_tx`, as `ChainUnavailable`, "still reading … blocks for your wallet"), so no payment could be built from a partial balance before today either. What is new: the specific code `1207` with the percentage, the refusal before any other work, and the disabled Send button (the page used to let people fill in the form and then fail).
- **Swaps and offers wait for the wallet scan too** (same day): `require_wallet_read(coin)` (error 1207) is now also checked in `orders_create` (the coin the offer promises: base for sell, quote for buy), `swaps_take` and `swap_start` (the coin the user gives), in addition to `wallet.send`. `swap_quote` does not fail: while the scan is behind it replaces the low-balance warning, which would be wrong, with "still reading blocks for your COIN wallet (N% done). The swap can be started when that has finished." Tested: shared check and progress, offers refused on both sides (`send_scanning.rs`); the real-node swap tests were re-run for regressions. Not covered by a test of their own: the `swap_start` and `swaps_take` refusals (they need a quote or an order in the book, which need the peer network); a maker's incoming-proposal path is protected only by the payment builder's existing check.

## 2026-12-11: phones control a dexd running elsewhere (option 1)

- **Decision:** the phone is a remote control for a dexd that runs on a desktop or an always-on machine. dexd does not run on the phone for now. The phone connects through the same JSON-RPC and `events.subscribe` as the web UI.
- **Why:** swaps have deadlines, so dexd must stay online. Android kills background apps unless a foreground service keeps them alive, and iOS does not allow a background daemon. A remote control works on both and needs the least new code.
- **Order of work:** (1) pairing and per-device tokens in dexd, designed for any client (a QR code can carry the address and a one-time code); (2) make the web UI work on a phone, installable as a PWA; (3) a Flutter app later, only if push notifications or biometric approval prove worth a second UI.
- **Today:** RPC listens on 127.0.0.1 only and refuses other addresses unless `allow_remote = true`; the master token is `rpc.cookie`. An SSH tunnel to the desktop works in principle but is untested, and is not pairing.
- **Open questions for the pairing proposal:** view-only and spending-limit tokens; whether remote sends need the wallet password each time; HTTPS or VPN requirement for remote access; how a paired device is listed and revoked.
- **Not decided:** an Android app with dexd inside, and a native mobile app using the Rust core as a library. Both are possible later.

- **Pairing proposal written** (2026-12-11): `docs/pairing-proposal.md`. Nothing decided or built. Open: transport (VPN, pinned self-signed HTTPS), roles (View default), password on every remote send, spending limits.

## 2026-12-11: pairing choices (answers to `docs/pairing-proposal.md`)
- **Transport:** dexd's own HTTPS with a certificate pinned at pairing (QR carries the fingerprint). VPN support is set aside for now, not rejected. Plain HTTP stays loopback-only. Still unverified: whether iOS Safari and Android Chrome accept this well enough to install the UI as a PWA; test it first on a real phone.
- **Roles:** the user wants a paired phone to be able to have **full control**. Full means everything except what is never allowed remotely (creating or restoring a wallet, showing recovery words, managing paired devices, shutdown). View and Trade stay available as lower roles.
- **Password:** every send from a paired device needs the wallet password, typed on the phone, even if the wallet is already unlocked on the desktop.
- **Spending limits:** agreed that a paired device cannot spend until a limit is set.
- **Unclear, to confirm before building:** "full control" and "no spending until a limit is set" pull in different directions. Recorded reading: Full is the highest role a user may choose, not the silent default; a new device starts with the role picked at pairing, and spending needs a limit set (which for Full may be "no limit", chosen explicitly).
- **Answer to the Full-versus-limit question** (2026-12-11): "1 full node" taken as "Full, no limit": a Full device may spend with no limit, chosen explicitly at pairing; the password is still required on every remote send. Please correct this if it was meant differently.
- Draft role table added to the proposal (section 11); a phone-test page for the pinned certificate is in `tools/phone-cert-test/` (throwaway, not part of dexd).

## 2026-12-11: small hardening while the user was away (not in a release yet)
- **Crash note:** dexd now writes `crash.log` in its data folder when it panics (time, version, thread, source line, message cut to 1000 characters; no backtrace, no wallet or swap data; owner-only; old notes dropped past 64 KB so a crash loop cannot fill the disk). Release builds abort on a panic, so before this a crash left nothing behind. Tested in `bins/dexd/src/crash.rs`. Not seen with a real crash.
- **Proposals expire:** a swap proposal from another peer that nobody accepts or rejects is now forgotten after 1 hour. Before, they stayed until restart, so 8 peers (8 each) could fill the 64 waiting slots for good and shut every other proposal out. Tested, and the test fails with the expiry removed. A maker still sees `swaps.proposals` empty after an hour; the taker's own side times out through its normal swap rules.
- **Other per-peer limits checked, no change needed:** message sizes (64 KB swap messages, 512 KB responses, 1 KB orders, 32 KB gossip), connections (128 incoming, 160 total, 3 per peer, 32 pending), 50 orders per maker and 20,000 in total, 8 waiting proposals per peer and 64 in total.
- **Taking an offer** now checks the wallet scan before it calls the maker (it used to call first). New test in `orders.rs` (fails with the check removed). `swap_start` is still untested for this: its earlier "chain still syncing" check comes first, and getting past it needs real synced nodes.

## 2026-12-11: DIVI <-> RDD swaps tested on real nodes; a DIVI sync stall fixed
- **First full swaps with DIVI.** `crates/dex-node/tests/swap_divi.rs` runs complete swaps between two dexd nodes on real `divid` and `reddcoind` (regtest), in both directions (RDD for DIVI, DIVI for RDD). Both pass: both sides paid, balances checked. DIVI had passed only the HTLC-level test before. Run with `DIVID=... REDDCOIND=... cargo test -p dex-node --test swap_divi -- --ignored --nocapture --test-threads=1`. Still not run: BTC or LTC with DIVI, anything with DIVI on testnet or mainnet, anything on Windows.
- **Bug found by it, fixed (`crates/dex-spv/src/peer.rs`):** DIVI peers do not answer `getheaders`, so dexd asks for `getblocks` and, at the tip, waits for single-block announcements, ending the wait after 5 s of quiet. When blocks arrived more often than every 5 s the wait never ended and dexd's DIVI chain stopped moving (in the test it stuck at block 64 while the node went on to 149, and the swap stalled with the taker's coins never confirming). The wait now also ends 2 s after the first announcement. On the real DIVI chain (about one block a minute) this would have shown up only rarely, but it was a stall nobody would have seen coming. Checked by the swap tests above (the first run stalled, the second did not), the DIVI peer test and the DIVI wallet scan test. No separate unit test: it needs a fast-mining DIVI node, which the swap test provides.
- Test harness notes: DIVI regtest mines with `setgenerate N` into divid's own wallet, which then sends to dexd's address; RDD regtest can mine only up to about height 89, so the test mines RDD sparingly during the swap.

## 2026-12-11: swap confirmations for RDD and DIVI lowered from 30 to 10
- **Decision (user):** 30 confirmations (about 30 minutes) was too long to wait. RDD and DIVI now need 10 (about 10 minutes at 60 s blocks). LTC stays 6. PEC stays 30 (not in use yet). Changed in `crates/dex-chain/src/params.rs` and `docs/chains/rdd.md` and `divi.md`. RDD regtest was already 6.
- **What the number protects against:** a coin's lock being undone by a chain reorganisation after the other side has acted. If the maker reveals the secret by claiming the taker's coins and that lock then vanishes in a reorg, the maker's own coins can still be claimed with the secret. Ten blocks is a shallower margin than thirty on two proof-of-stake chains whose headers a light client cannot fully verify (dexd relies on checkpoints and agreement of peers in different networks). The risk is real but small on chains with honest stake distribution; I could not measure it here.
- **Side effects, all by design in the existing code:**
  - Swaps in progress keep the confirmation counts they started with.
  - A dexd that still uses 30 refuses a proposal asking for 10 ("confirmation counts below its own minimum"), so both sides need the new version. The master node and the tester's Windows copy are older until a new release.
  - The deep-disagreement pause (`swaps_paused`) uses the same number as its depth, so it now triggers when peers disagree 10 blocks deep instead of 30: more sensitive, so safer.
  - Timelocks are computed from the confirmation time; the 12-hour floors dominate, so they barely change.
- Tests: the workspace tests pass. The real-node DIVI and RDD swap tests use regtest values, so they do not exercise 10 as such.

- **Checklist for the first real DIVI <-> RDD swap** written: `docs/two-machine-test.md` (2026-12-11). Not yet followed by anyone. Commands taken from `dex-cli --help` and `docs/rpc.md`; not run against a mainnet dexd.

- **UI guide written** (`docs/ui-guide.md`, 2026-12-11) from the page's code; not checked against a live page.

## 2026-12-11: pairing, stage A built (devices, roles, revoke; no remote listener yet)
Follows `docs/pairing-proposal.md` and the choices of the same day. What exists now, all on the local listener:
- **Paired devices** (`crates/dex-rpc/src/devices.rs`): each has its own random 256-bit token, stored only as a SHA-256 hash with a name, a role and a last-seen time in the database (key `devices.v1`); they survive restarts; at most 16. A one-time code (128 bits, two minutes, one use, at most three open) is made by `pair.start`; the phone sends it to `POST /pair` (no token) and waits; the owner approves at this computer (`pair.approve`, or `dex-cli pair`) and only then does the phone get its token. Ten wrong codes in a minute stop all pairing for the rest of it. A phone that gives up leaves no device behind.
- **Roles:** `view` (default) and `full`. `trade` exists in the code but cannot be chosen (it needs the spending limits not built yet). Each method's need is listed in `devices::classified`; anything unlisted is local-only, and a test (`every_served_method_has_been_classified`) fails when a new method has no entry. Never open to a device: `wallet.create`, `wallet.restore`, `wallet.backup_challenge`, `wallet.confirm_backup`, `node.stop`, `pair.*`, `devices.*`. Checked per call, per call inside a batch, and per notification (`guard.rs`), as error 1400. A call with no login at all is refused.
- **Revoking** (`devices.revoke`, `dex-cli unpair`): the token stops working at once; calls on an open connection are refused; open subscriptions (`events`, `swaps`, `book`) stop within a second.
- **Password on every real send from a device** (decided earlier): `wallet.send` gets an optional `password`; a device without the right one gets 1004 before anything else. Local programs do not need it. A dry run needs none.
- **New error codes** (added, nothing renumbered): 1400 `NotAllowed`, 1401 `PairingFailed`. `dex-cli`: `pair [view|full]`, `devices`, `unpair <id>`. Documented in `docs/rpc.md`; `docs/rpc.json` regenerated (55 methods, 28 error codes).
- **Tested:** unit tests of the pairing logic, and `crates/dex-rpc/tests/pairing.rs` (6 tests: roles, batches, revoke on an open connection, one-use codes, password on send, all methods classified). Mutation checks: with the guard removed 3 tests fail; with the subscription cut removed the revoke test fails. Also run by hand against a real `dexd` and `dex-cli pair` with `curl` as the phone.
- **Not built yet:** a listener other computers can reach (HTTPS with a pinned certificate), the page's use over it, the pairing page and QR code, a phone layout, spending limits (`trade`), expiry of device tokens, a per-device password-guess limit (each try costs one wallet unlock, so a thief with a stolen full-role phone can guess passwords slowly; the 16-device and revoke controls are the only brake). Nothing here is reachable from another computer: the master token is still local only, and the local listener refuses other addresses unless `allow_remote` is set (do not set it).

## 2026-12-11: Mobile pairing, stage B (HTTPS listener) built

- `[remote]` in dexd.toml (`enabled = false` by default, `listen = "0.0.0.0:7652"`, `names = []`). When on, dexd serves its web page, `POST /pair` and the JSON-RPC/WebSocket API over TLS (rustls, ring) with a self-signed ECDSA certificate (397 days, regenerated when the names change or it nears expiry; files `remote-cert.der`, `remote-key.der`, `remote-meta.json`, owner-only).
- The master token (`rpc.cookie`) is never accepted on this listener; only device tokens. The page is served only under a `Host` the certificate covers; the CSP allows only `wss://`. Max 32 connections, 10 s handshake limit.
- `pair.start` now returns `url` (with `#pair=<code>`) and `fingerprint` when the listener is on; `dex-cli pair` prints a QR code, the address and the fingerprint.
- Web UI: pairing page (name, waits for approval), device token in localStorage (master token stays in sessionStorage), password field in Send for paired devices, "This device" card in Settings, phone layout (max-width 640px). A paired device cannot create or restore a wallet.
- Not yet verified: a real phone's behaviour with the self-signed certificate (`tools/phone-cert-test`), the UI in a real mobile browser, Windows build with TLS, size cost of the TLS dependencies.
- The web UI (Settings → Paired devices) does the whole pairing on the computer: pick a role, scan the QR code, approve the named device, list and remove devices. `pair.start` returns `qr` for this.

## 2026-12-11: Suggested price when making an offer

- Source: other people's offers only (option 1). `book.get` returns `suggested_price`/`suggested_basis`: halfway between the best selling and best buying offer, or the one side that exists, or none. Own offers are ignored. No outside price feed (it would send the user's IP to a third party); an opt-in feed stays a possible later option.
- The Offers form fills the price box with it only while the person has not typed a price, shows where it came from, and offers a "Use this price" button. It never publishes anything by itself.
- The form warns when the typed price is more than 10% from the suggestion (10% is my proposed default; the user agreed to option 1 but was not asked again about the figure: change it if wanted).
- Not covered yet: no suggestion from completed swaps (could be faked).

## 2026-12-12: Outside price hints for empty books (opt-in)

- Decision (user): option 1 with CoinGecko and CoinPaprika, and where only one lists a coin (DIVI is not on CoinPaprika) use CoinGecko alone, labelled as rough.
- `[prices] enabled = false` by default. When on, dexd asks api.coingecko.com (one request) and api.coinpaprika.com (one per coin it lists) every 10 minutes for US dollar prices of the coins it follows. Those sites see the computer's internet address and the coin names; nothing about the wallet, offers or amounts.
- Used only when nobody else has offered on the pair, and never to accept an offer, work out an amount or run a swap. Other people's offers always win.
- Rules (crates/dex-prices): two sources must be within 15% or the coin gets no price; a single source is allowed but labelled; a quote older than 1 hour, or a snapshot older than 30 minutes, is dropped; a price that is not finite, not positive or absurd is dropped. Prices are read as numbers and kept as scaled integers (US dollars times 10^18) only for comparing and dividing; this is a hint, not an amount.
- Own HTTPS GET (rustls, public web roots from `webpki-roots`): no redirects, no compression, 256 KB and 20 s limits.
- Measured 2026-12-12: BTC, LTC and RDD agree between the two services to about 0.05%; DIVI only on CoinGecko. RDD trades about $4,800 a day and DIVI about $26,000, so prices are rough.
- `book.get` gains `suggested_source` (`offers` or `outside`). The UI adds "Small coins trade very little" for outside prices and mentions `[prices]` when there is no suggestion.

## 2026-12-12: Offer form order and price display

- The offer form asks for the pair first, then Sell/Buy, amount and price (user request).
- Suggested prices are tidied for reading (user request: whole numbers for low-value coins): 100 or more is a whole number, 1 to 100 has two decimals, below 1 keeps four significant digits so a small price never shows as 0. Only the suggestion is rounded. The order book, "Your offers" and the market line show the exact price with trailing zeros dropped, because rounding a price people trade at could hide a real difference.

## 2026-12-12: Offers stay open until cancelled

- User request: offers should by default stay open indefinitely (no auto-cancel). The form has no end time any more.
- How: the network rule stays (a signed order lives at most 24 hours; dexd now uses 10 minutes, see below), because offers from a dexd that has gone away must leave other people's books soon. Instead dexd signs an "until cancelled" order again (new id, same terms, fresh hour) once under 4 minutes remain, while it runs, the wallet is unlocked, the wallet is fully read and it still holds what all open offers promise on that coin. Otherwise it does not renew and logs why.
- If the offer ran out (dexd was off, wallet locked), it is kept, hidden from others (`live: false`, shown as "Paused: unlock your wallet"), and republished once the conditions hold. It is never published without the coins being there.
- `orders.create` without `expires_in` means until cancelled; with `expires_in` the old fixed end applies. `OrderInfo` gains `until_cancelled` and `live`. The saved file gains a third column (old files still load).
- Not tested: a real renewal with funds (needs a funded wallet; the pieces are tested separately).

## 2026-12-12: Offers live 10 minutes on the network

- Question: should an offer stay visible when its dexd is offline? No: a swap needs both dexd instances online, so such an offer cannot be taken. Decision (user): a signed offer lives 10 minutes (was 1 hour) so a dexd that has gone away leaves other people's books within 10 minutes and the book feels fresh. 5 minutes was considered and set aside for now (more races at renewal, and clock differences between computers would matter more).
- dexd signs an "until cancelled" offer again once under 4 minutes remain, so about every 6 minutes. A take that names the previous id is still honoured for 2 minutes after a renewal (`replaced` map), so a taker who pressed the button just before a renewal is not refused.
- Open: check how dexd copes with a computer clock that is a few minutes wrong (offers carry timestamps; the allowed future skew is 5 minutes).

## 2026-12-12: Clock check

- Finding: dexd had no clock check. With offers living 10 minutes, a clock behind by 10 minutes or ahead by more than 5 makes offers invisible to others without any message (offers carry created/expires times; the order rules allow 5 minutes of future skew). A clock more than 2 hours behind also makes the light client reject new blocks. The swap engine itself was already safe (timelocks start from the later of the local clock and each chain's time).
- Decision (user: "yes please"): measure the difference from the time every coin peer sends in its handshake (`version` message; it was being thrown away). The median over at least three different addresses counts. From 60 s the owner is warned (node.info `clock_warning`, banner on every page, row in Settings, shown to the user in plain English). From 240 s `orders.create` is refused (new error 1600 `ClockWrong`) and "until cancelled" offers are not renewed. dexd never changes the clock.
- Measured on this machine, 2026-12-12: 23 peers, median 0 s.
- Not covered: a clock that is wrong in a way the peers cannot see (nothing to compare with when fewer than three coin peers are connected); coin sync with a clock more than 2 hours behind still fails as before, but is now explained by the warning.

## 2026-12-12: Coin badges in the web page

- User request: coin logos so coins are easy to spot. Done as simple round badges drawn in the page (colour and the coin's first letter), not the official logos: the official artwork is the projects' trademarked branding and the page may load nothing from outside, so using it means adding the files ourselves. The ticker is always written next to the badge, so colour is never the only clue. If you want the official logos, supply the image files (SVG preferred) and we can serve them from dexd (`img-src 'self'` already allows it).
- Shown on: wallet cards, the Swap page's coin choices, the Offers form labels, the order book titles and market line, Settings, History and swap progress. Not in native drop-down lists (they cannot show pictures).

## 2026-12-12 (later): real logos for BTC, LTC and RDD

- User asked for the SVG files. Found in the `cryptocurrency-icons` collection (CC0 1.0): BTC, LTC and RDD (`crates/dex-rpc/ui/coins/`, with a README saying where they came from). Each file was read in full (shapes only, no scripts or links) and a test checks that the served files stay free of script, event handlers and outside links.
- DIVI and PEC: not in that collection. The Divi desktop wallet's repository (GPL-2.0) has "SVG" files that are really PNG pictures wrapped in SVG, so they are not real vector logos and carry a GPL licence; not used. DIVI keeps the drawn purple badge. To add a real DIVI logo, supply an SVG and see `ui/coins/README.md`.
- The logos belong to their projects and are shown only to identify each coin.

## 2026-12-12 (later still): RDD logo corrected

- The RDD icon from the CC0 collection was not the right logo (user). Replaced with ReddCoin's official pinwheel from brand.reddcoin.com (`ReddCoin-Pinwheel-CLR-256.svg`, 4 KB, eight paths). The brand site allows community use of the official logo provided nothing is presented as officially produced or endorsed by ReddCoin. dexd uses it only to identify the coin. BTC and LTC still come from the CC0 collection; DIVI and PEC still use the drawn badge.

## 2026-12-12 (and later): DIVI logo

- User pointed to diviproject.org. The site has no SVG logo (only PNGs, mostly wordmarks on transparent backgrounds that do not show). Its favicon is the Divi "D" mark, so `divi.png` is that favicon resized to 64 pixels (4 KB). It is a raster picture, not a vector, but sharp at the sizes used (20-28 px, also on high-density screens). No brand-use terms were found on the site, so the right to show it is not confirmed: if the Divi project says otherwise, remove the file and DIVI falls back to the drawn badge. A real SVG, if the project has one, can replace it (see `ui/coins/README.md`).

## 2026-12-12 (later): PEC re-checked against pectara v0.6.5

- The HTLC spike passes 17/17 on a fresh pecd build. pectara now refuses P2SH in consensus and has the raw-transaction, regtest and error-code features we asked for (`docs/chains/pec.md`, "Re-run against pectara v0.6.5"). pecd needs no more work before dexd adds PEC. Remaining gaps are on the chain's side (mainnet not launched, no compact filters) and are not blockers for regtest and testnet.
- Next: PEC chain parameters, a P2WSH HTLC with BIP143 signing and the light client, against local regtest and testnet first. Mainnet comes after PEC launches. Development uses BIP44 coin type 1 until the user chooses a number.

## 2026-12-12 (later): RDD chain split, and what dexd does about it

- **Cause (read from `../reddcoin`, commits 841a9bea1, 83e66682b, 0ff9ed634, 2026-12-07/08):** proof-of-stake blocks could carry a coinbase that pays a value (a way to create coins). Block 6,728,799 did. Reddcoin Core 4.22.9.6 enforces the rule, rejects that block and everything built on it, and keeps two earlier blocks (6,725,272 and 6,727,354) valid. Nodes at 4.22.9.5 or older still follow the bad block.
- **Measured on the live network (22 peers, 2026-12-12):** every 4.22.9.6 peer was on the chain without block 6,728,799 (about 6,734,930); every 4.22.9.5 or older peer was on the chain with it (about 6,735,057, slightly longer). dexd followed the longer one, and its checkpoint (6,731,500, taken 2026-12-11 from peers that were then mostly old) was on it too. Nothing warned, because the conflict check only fires for a rival chain at least as long as ours.
- **Why a light client cannot see this alone:** it does not validate stake or coinbase values, and "longest chain" picks the wrong one while old nodes outnumber new ones.
- **Changes (dexd 0.1.17):** (1) `ChainParams::invalid_blocks`: a header with a listed hash is refused, so nothing built on it can connect (RDD lists 6,728,799). (2) `ChainParams::min_peer_software`: RDD peers must report `Reddoshi:4.22.9.6` or newer (compared part by part; `4.22.9` counts as `4.22.9.0`); older peers are turned away and counted. (3) With fewer than 3 qualifying peers RDD shows "Waiting for up-to-date peers" and new swaps are paused. (4) New RDD checkpoint at 6,728,501 (`c77f19bc...6782`), below the split so every peer agrees on it: 24 of 24 peers (10 old, 14 new software) in 24 netgroups. The saved header file is for the old checkpoint, so it is ignored and rebuilt; a saved wallet scan that does not fit the chain is also discarded and re-read.
- **Not done:** the RDD rule must be revisited when most nodes run 4.22.9.6 or later (the filter then costs nothing), and a new minimum version is a one-line change in `params.rs` if Reddcoin Core releases another consensus fix. Swaps already in progress that locked RDD on the bad chain are not changed by this (see the report to the user).

## 2026-12-12 (later): PEC chain layer (dex-chain), testnet and regtest only

- **Added in `dex-chain`:** PEC testnet and regtest parameters from pectara's `docs/chain-params.json` (magic, ports, HRP `tpec`/`rpec`, genesis hashes, the testnet checkpoint at height 4,000); `segwit_only` (no Base58 addresses either way); `Address::P2wsh` (written, never accepted as a payment destination); BIP143 signing (`Tx::segwit_v0_sighash`, checked against BIP143's official native P2WPKH vector); `Tx::vsize` (fees are charged on virtual size); signing of P2WPKH wallet coins in `build_payment`; and the HTLC as a P2WSH output (`htlc::script_pubkey`, claim witness `<sig> <secret> 01 <script>`, refund witness `<sig> <empty> <script>`, selector exactly 01 or empty because MINIMALIF is consensus).
- **Evidence:** the claim and the refund that pecd 0.6.5 accepted and mined on regtest are rebuilt byte for byte from their keys and amounts (`tests/pec.rs`, vectors in `tests/vectors/pec.json`, the spike's 2026-12-12 run).
- **API changes (all callers updated):** `extract_secret` and `complete_presigned` take the chain parameters; `complete_presigned` also takes the amount of the output being spent, because a segwit signature commits to it (the saved pre-signed spend now records it, `value`, 0 for records saved before PEC); the swap executor uses `htlc::script_pubkey(p, &h)` instead of the P2SH script.
- **Still not done for PEC:** `params(Pec, Mainnet)` is `None` (mainnet has not launched); wallet keys (BIP84 P2WPKH derivation and the coin type: testnet uses 1, mainnet needs the user's choice); the light client (116-byte header, `addrv2`, no compact filters so block scan, checkpoints plus peer agreement because RandomX cannot be checked, witness data in blocks); swap and node wiring; a regtest test with a real `pecd`. Magic bytes are taken in the byte order of the JSON hex string and must be confirmed by a live handshake before the light client is built.
- **Defaults chosen, not verified with the PEC project:** dust limit 546 base units (pecd has no dust rule), default fee 10 base units per vbyte, 30 confirmations (6 on regtest).

## 2026-12-12 — Offers show the total you receive
- User asked for the total coins received when making an offer, not only the price for each.
- The Offers page now says "If someone takes all of it: you give X and you receive Y" (in bold). "Your offers" has a "You get" column (selling: the second coin, buying: the first coin). The order book has a "Worth" column (amount × price in the second coin).
- Totals are rounded down to 8 decimals and shown as "about" in the form. UI only (`ui/app.js`); no RPC or amounts logic changed.

## 2026-12-12 — Two swap-start fixes found in testing
- **"DIVI is still syncing (100%)"** appeared and swaps were refused for a few seconds after every new block: the coin briefly shows "syncing" while the verified height catches up one block (the log shows this every minute or so on DIVI). A coin within 2 blocks of the best peer (`CoinStatus::nearly_synced`) no longer blocks a quote warning or `swaps.start`. Three or more blocks behind still waits. Confirmations are counted from the verified height, so this does not weaken any check.
- **Maker could not fund a swap** (taker saw "the maker cancelled: could not fund the swap: not enough funds: 1000000000 available, 1000001900 needed"). The maker's order was for exactly its whole balance; `orders.create` checked the amount but not the network fee of locking it. It now also requires one funding fee on top (same estimate the quote uses), and `swaps.take` checks the taker's fee too. The error says to offer a little less. The swap itself was safe: it ended before any coins were locked.
- Not changed: "dexd did not accept this page's access token" is expected after dexd restarts (a new token each start); `dex-cli ui` opens the page again.

## 2026-12-12 — Swap page shows both sides' locks and confirmations
- User asked for more swap detail so both people get a good experience. `SwapInfo` (`swaps.get`, `swaps.list`, `swaps.events`) gains `sides`: for coin A and coin B, who locks it (`you`/`them`), its state (`waiting`/`locked`/`spent`), confirmations seen, confirmations required, and the lock transaction id. Additive: nothing was removed or renamed.
- The swap page draws one card per side with a progress bar ("3 of 10 confirmations"). Values are what this dexd last saw on its own light client, so the two people's screens can differ by a block or so. A lock for less than the agreed amount shows as "waiting", the same rule the swap engine uses.
- Not yet shown: the refund time of each side and the claim steps in words. Candidates for a later pass.

## 2026-12-12 — Swap steps, and History as cards
- `SwapInfo` gains `steps` (`text`, `state` done/current/todo): five stages for the maker, six for the taker, worded as milestones ("Their RDD is locked"). A refund gets its own ending ("Time limit reached", "Your DIVI is back with you"); a swap that ended before any coins were locked has none. The swap page shows them as circles (green tick when done, blue ring for the current one, grey for the rest) in place of the percentage bar, which stays as a fallback when `steps` is empty. `progress_percent` is unchanged for other front ends.
- History is a list of cards, one per swap (pair, state, status), not a table: the table was cramped on a phone. The whole card opens the swap.
- Looked at in a headless browser at 390 px wide (dark and light) and at desktop width, with swaps faked in the page; not yet on a phone.
- Same day, after the user asked for each confirmation to be visible: the two lock steps carry their confirmations (`confirmations`, `required` on the step, only once the lock is on the chain) and the page draws one dot per confirmation, filled as they arrive, with "7 of 10 confirmations". The lock cards underneath keep the transaction id and no longer repeat the bar. 0.1.19 was built but never handed out or installed; this goes into 0.1.20.


## 2026-12-13: Verified trade feed (stage 1: the check)

- **Decided with the user:** dexd will show a live feed of finished swaps on the network, and every entry must be **verified on-chain by the receiver**. A message that merely says "a swap happened" is never shown, because any peer can send one. No random delay before announcing (the confirmations wait is delay enough). Entries are kept on disk, so they survive a restart, and re-checked at startup.
- **What a report is** (`dex_swap::trade`): for each coin the contract's funding transaction and the claim that spent it, each with a merkle branch and block height. Nothing in it is signed or trusted. The receiver reads the amounts from the funding outputs and the time from the block headers, so the sender cannot choose them.
- **What the receiver checks:** every transaction is in the block it names (merkle branch against the receiver's own header chain), the claim spends the contract output, the contract is one dexd makes (strict template) and its script hash matches the output, the claim reveals the secret, the secret hash is the same on both chains, A's refund time is at least 12 h after B's, both claims are at least 6 blocks deep. A report that cannot be checked yet (a header not synced) is `Unknown`, not refused. A 64-byte-or-smaller transaction is refused (a known way to pass two joined hashes of the tree off as a transaction).
- **Cost:** a report is about 3 to 4 KB; checking it is a few hundred hashes. No block is downloaded by the receiver.
- **Known limit:** a person can swap with themselves between two wallets. That is a real swap on the chains and cannot be told apart from any other; it costs them fees. Defences still to build: minimum size, one entry per secret hash, per-peer rate limits.
- **Not built in stage 1:** see stage 2 below.

## 2026-12-14: Verified trade feed (stage 2: announcing, gossip, saving, RPC)

- **Announcing:** when a swap of ours completes it is queued. Every 30 s the queue is tried: both claims must be 6 blocks deep on our own chain, then the funding and claim blocks (up to four) are fetched from connected peers of the light client (`SyncHandle::fetch_block`, checked against our header hash and merkle root), the report is built and checked by our own `verify`, shown in our feed, and (unless switched off) published on `dex/<network>/trades/1`. A swap is tried for up to 12 h, then given up. Done swaps are remembered (`trades.announced`, last 500) so a restart does not announce twice; swaps that finished while dexd was off are queued at start (created within 3 days).
- **Receiving:** the gossip verdict is `Accept` only for a report that checks out and is new. `Ignore` (not passed on, sender not blamed): our headers cannot say yet, already known, either amount under 10000 smallest units (provisional; the real cost to a spammer is fees on two chains), older than 7 days, over the rate limit (30 per peer, 120 in all per 10 minutes). `Reject`: malformed or does not check out.
- **Saving:** the list (up to 1000 trades, 90 days) is saved as a summary every 30 s when it changed (`trades.feed`). Not re-verified at start: it sits in the same database as the swaps and keys, so anyone who can change it already controls the wallet; re-checking would also need both chains synced before the History page could show anything. This differs from what was first planned.
- **Old versions:** gossip only reaches peers that joined a topic, and an older dexd never joins this one, so it sees none of the traffic and nobody is penalised.
- **Switch:** `trades.announce enabled` (saved in `trades.announce`, on by default). Own swaps always show in own feed.
- **Not built:** the History panel (next).

## 2026-12-14 — Offers come back the moment the wallet is unlocked
- After a restart, an "until cancelled" offer is hidden ("Paused: unlock your wallet") and was only signed again by the once-a-minute check, so it still said "paused" for up to a minute after the wallet was unlocked. Unlocking now starts a short retry (after 1, 3, 8, 20 and 30 s, stopping as soon as nothing is waiting) that signs the offers again; the coins may not be read yet right after an unlock, so one try is not enough. The regular check carries on as before.
- The same offer cannot be signed twice if the retry and the regular check meet: whoever takes it out of the list first renews it. The rules for renewing (wallet unlocked, clock right, wallet holds what all offers promise) are unchanged.
- Not yet seen working on a real unlock: tests pass, but nothing in them unlocks a wallet that holds coins.

## 2026-12-14 — Approximate dollar and BTC values (opt-in)
- Asked by a tester: show what amounts are worth in dollars and BTC. The outside price services were already built (`[prices]`, used only for a suggested price); this shows their numbers too.
- **Still off by default**, because the two sites see the computer's address. A Settings toggle (`prices.enable`) switches it on and off, saved in the database (`prices.enabled`); a saved choice beats `[prices]` in dexd.toml, which stays the default for those who never use the toggle. Switching off drops the saved prices at once.
- `prices.get` gives dollars per whole coin times 10^18 as an integer text, and whether a coin rests on one service only (`rough`). The page works out values with BigInt integers: `units * price / 10^decimals`; BTC is the dollar value divided by BTC's price. Shown as "about $4.20 · 0.000041 BTC" (with "(rough)" when any price used had one source), or "less than $0.01"; the hover text says it is an estimate and how old it is. A coin without a usable price shows nothing.
- Shown on wallet balances, the offer form's total, the order book's amount column and the recent-swaps list. Not shown on "Your offers" or the swap page (candidates for later).
- Display only: no price ever feeds an amount, an offer's price, a swap decision or the network. Offers and trade reports stay in coin amounts.
- Not yet looked at in a browser; the arithmetic was run in Node on sample prices and the RPC against the live services.

## 2026-12-14: faster wallet scan

- A wallet scan read one block per network round trip from one peer (about 10 blocks a second on RDD), so re-reading RDD's 9,700-block window took about 16 minutes. This happens whenever a newly used address must be watched: the saved scan cannot vouch for blocks it read before that address was watched.
- The scan now keeps up to 4 connections to different peers, asks each for 8 blocks in one `getdata`, and applies the blocks in height order. Nothing about checking changed: each block must have the hash of our header at that height and a matching merkle root, and is dropped if the chain moved while it travelled. A peer that fails is dropped and its blocks are asked for again from another.
- Tested against real LTC, RDD, DIVI and BTC regtest nodes (scan with a reorg, and the new `get_blocks`). The speed-up on mainnet is not measured yet.

## 2026-12-14: other people's offers survive a restart

- The book of other people's offers was only in memory, so after a restart it stayed empty until peers answered or makers re-announced (up to about 10 minutes if the peers had restarted too). Measured on a fresh node it was quick when peers had the offers, but there was no way to show anything otherwise.
- dexd now saves the book (other people's offers and the cancellations it knows) every 15 seconds if it changed, and when asked to stop, under `orders.book.v1`. At start each saved offer goes through the same checks as one from the network (signature, times, coins and dust limits, limits per maker, cancellations); your own offers are saved separately and left out.
- Offers last at most ten minutes, so a reload only helps over a short restart, and what comes back is never older than that. A reloaded offer is `unconfirmed` (shown with a "saved" tag) and is not given to other peers in snapshots until a peer has sent it again, so a stale offer does not spread. A take of a stale offer fails safely, as before.
- New field `unconfirmed` on book rows (added, nothing renamed).

## 2026-12-15: One Markets page instead of Swap and Offers (branch `markets-page`)
- A tester's design: the Swap page "makes no sense as it is", so it and the Offers page become one **Markets** page: coin buttons, then that coin's pair buttons, a header with best buy, best sell, spread and offer count, the order book, a Make-an-offer panel and a markets overview. Pressing Buy or Sell on a book row opens a pop-up with everything filled in. **My Offers** stays for cancelling and for swaps in progress.
- The Swap page's quote-and-pick-the-best-offers flow (`swap.quote`, `swap.start`) is no longer in the page. The RPC methods stay.
- The mock-up's price chart is drawn from the verified trade feed (`trades.recent`), one dot per finished swap; there is no depth view yet.
- Built on a separate branch while the look is polished; not in a release yet.

## 2026-12-15: `build.sh` publishes the GitHub release
- After a good build (tests passed, both platforms checked) `build.sh` commits the version bump, pushes `main` and publishes release `v<version>` on `richardltc/dexd` with both platforms' programs, `SHA256SUMS` and `BUILD-INFO.txt`. It always asks first (`--yes` skips the question, `--no-upload` builds only, `--dry-run` shows the plan). It refuses unless the tree is clean, the branch is `main` and the tests ran. The commit author is the generic "dexd authors"; the token is passed by environment, never on a command line.
- The branch `markets-page` (one Markets page with a price chart) was merged into `main` the same day.

## 2026-12-15: Updating dexd from its own releases
- **What:** dexd looks at GitHub's latest release (45 s after start, then every 12 h, mainnet only, `[update] check`, on by default) and offers to install a newer one: a blue bar on the web page, the Settings page, `dex-cli update`, and `update.status` / `update.check` / `update.install`. It asks first; it never installs by itself.
- **Trust:** TLS to GitHub is not enough for a program that holds coins. `build.sh` signs `SHA256SUMS` with an ed25519 release key kept off the repository (`SHA256SUMS.sig`); dexd has the public key built in (`crates/dex-update/src/key.rs`) and installs nothing without a valid signature, a matching checksum, a strictly newer version and a new program that starts and reports that version. A dexd built with no key in that list says an update exists but refuses to install. Downloads only from GitHub hosts over https. Keys are only ever added.
- **Safety:** never while a swap is running (1702); the old program is kept (`dexd.previous`); dexd is never restarted by the updater, so nothing in flight is interrupted, and the wallet is unlocked again on the next start. Linux x86_64 and Windows x86_64 only.
- **Open:** the first release that contains this (and the release key) must be installed by hand; releases before it cannot update themselves. If the release key is lost, installed copies cannot be updated by a new key: they need a release signed by the old key that adds the new one, or a hand install. The repository is named `dexd` for now; if it moves, the constant `REPO` in `dex-update` and the key must be changed in a release signed with the old setup first.
- New error codes 1700, 1701, 1702.

## 2026-12-15: macOS builds, by GitHub Actions (Intel and Apple Silicon)
- **Why not from this Linux machine:** a dependency (`if-watch`, for network interfaces) needs Apple's CoreFoundation and SystemConfiguration libraries, which come only with Apple's SDK; zig does not bundle them, and copying Apple's SDK to a non-Apple computer is against its licence.
- **How:** `.github/workflows/macos.yml` (manual start only, read-only permissions, no secrets) builds `x86_64-apple-darwin` and `aarch64-apple-darwin` on a GitHub macOS runner from an exact commit, ad-hoc signs them (an Apple Silicon Mac will not start an unsigned program) and keeps them as an artifact. For a release `build.sh` pushes the release commit, starts the workflow, waits, downloads the programs, adds them to `SHA256SUMS` and signs that with the release key on this computer. The signing key never leaves this computer. `--no-mac` leaves macOS out.
- **Trust:** the macOS programs are built on GitHub's machines, so they are trusted as far as that build is; the signature says "the maintainer released these exact files", not "built on the maintainer's computer". `BUILD-INFO.txt` names the workflow run.
- **Not done:** Apple notarisation (needs a paid Apple Developer account), so a browser download is blocked at first (right-click Open, or `xattr -d com.apple.quarantine`). The release notes say so. No macOS program has been run on a real Mac yet; the Intel one is only run on the runner if Rosetta is there.
- The updater knows the macOS file names (`macos-aarch64`, `macos-x86_64`).

## 2026-12-16: dexd opens its web page at start
- **What:** when dexd is started from a terminal on a desktop, it opens the web page in the default browser (the same address `dex-cli ui` opens, token in the fragment), so a normal user never needs `dex-cli`. On by default; `--no-browser` or `[ui] open_browser = false` turns it off.
- **Only when someone is there:** needs a terminal on stdin and stderr, a display on Linux (not over ssh), and an RPC address on this computer. A service, a startup script or a server never opens one, so a crash loop cannot open a tab each time.
- **Tested:** with a real terminal (pty) and a stand-in `xdg-open`: opens with a terminal, not without, not with `--no-browser`. Not tried on a real Mac or Windows desktop.

## 2026-12-16: a wallet scan that stops moving is cut short and reported
- **Why:** the live LTC scan once stood still at 3230502 while the chain moved on (cause not seen). One way it can happen: the 20 s limit on each message restarted whenever a peer sent anything, and real peers keep announcing transactions, so a peer that took a request for blocks and never sent them could keep the scan waiting for ever (the scan waits for every peer it asked).
- **Fix:** `Peer::get_blocks` now has its own limit for the whole download (4 times the per-message limit, 80 s); the scan then drops that peer and asks another. A test with a fake peer that sends only transaction announcements hangs on the old code and gives up after the limit on the new.
- **Warning:** if the wallet scan is behind the verified tip and has not moved for 3 minutes, dexd logs a warning once and shows "Reading blocks for your wallet has stopped moving ..." on the Wallet page and in `coins.list`; it clears when the scan moves again. Not shown while peers are still being found, or when the scan is level with the chain.
- **Not known:** whether this was the cause of the stall seen live. The debug log shows no stall since the restart.

## 2026-12-16: the least a trade may be (network fees)
- **Why:** every swap pays about the same network fees however big it is (locking about 250 bytes, claiming or refunding about 400 bytes at 2.25 times the normal rate: 1,150 bytes in all, per side, on each coin). Before this the only floor was the dust limit, so a swap of a few pounds of BTC could lose most of itself to fees.
- **Rule (user, 2026-12-16: "warn from 5%, block at 10%"):** the smallest part of an offer must be at least ten times a swap's fee on each coin of the pair, so fees are 10% of it or less (`ChainParams::minimum_trade`). `swap.quote` warns when fees would be more than 5% of a swap, on either coin. The percentages are `FEE_SHARE_WARN_PERCENT` and `FEE_SHARE_BLOCK_PERCENT` in `dex-chain`.
- **Same on every dexd:** the block uses each coin's built-in default fee rate, never a user's own setting, so all dexd agree which offers are valid. Offers below it from other peers are ignored when they arrive, and saved ones below it are not loaded. The warning uses the user's own fee rate.
- **Least amounts at the default rates:** BTC 0.0023, LTC 0.00115, RDD 0.0115, DIVI 0.00115 (and the other coin of a pair must meet its own, converted at the offer's price). New error 1208 `TradeTooSmall` says how much is the least.
- **Not applied on regtest**, which is for trying things with tiny amounts.
- **Shown before you press:** `book.get` carries `least_base_units` and `least_quote_units`; the Make an offer form shows the least at the typed price, and warns when the amount or smallest part is below it.
- **Open:** offers from other people made before this that are below it are not loaded after an update.

## 2026-12-17: offers from others are listed whatever their smallest part; the fee block is held when taking

- **Decision (user, 2026-12-17: "we should allow orders that are smaller, as they were able to add them on their version of dexd"):** an offer from another dexd is listed (and passed on) even when its smallest part is below the fee limit of 2026-12-16 (fees at most a tenth). Another version let its owner make it, and hiding it left it silently missing from the book.
- **What stays:** dust limits still apply to listing. We still refuse to *make* such an offer ourselves (`orders.create`, error 1208). The block at ten percent now applies where the money moves: `swaps.take` refuses an amount below the least (error 1208, the message says the least, or that the offer is too small to take at all), and `swap.quote` plans only with amounts at or above it and leaves out offers that cannot be taken. So no swap is made where fees take more than a tenth.
- **Why this changed:** a peer that sent such an offer used to be penalised for it ("invalid") and then banned, and its other offers vanished with it. Observed 2026-12-17 with two live peers: an offer of the kind was refused on arrival, 20 points each, hour-long bans.
- **Also changed the same day (same cause, rate limit):** a peer going over the order rate limit loses points once a minute, not once per surplus order; orders in a snapshot we asked for are not counted; the limit is 3000 a minute (a neighbour forwards everyone's offers on a pair, so a busy market is N/8 a minute through one neighbour).
- **Not done:** the book's total limit (20,000 offers on a node) can still be filled by many identities; see the plan for a cost to placing an offer.


## 2026-12-17: a restored wallet can be read from the day it was first used

- **Problem (reported by a user, 2026-12-17):** a wallet restored from recovery words has no creation date, so dexd read the chain only from each coin's newest checkpoint (BTC 979,450, LTC 3,227,350, RDD 6,728,501, DIVI 4,340,412) and warned "older coins will not appear until you rescan from an earlier date". But there was no way to rescan from an earlier date: `wallet.rescan` read from the same checkpoint, the Wallet page had no button, and the warning never went away. Coins received before that block were invisible, and nothing said how to get them back.
- **Decision (user, 2026-12-17: yes to the fix):** (1) each coin keeps a list of checkpoints about every three months back to the first block (BTC 76, LTC 63, RDD 52, DIVI 34 entries, the newest of each being the old default); (2) `wallet.restore` and `wallet.rescan` take `since` (`YYYY-MM-DD`, `YYYY-MM` or `all`): the light client starts at the newest checkpoint at or before that day, downloads the headers from there and reads the blocks from there; (3) the Wallet page asks for the day when restoring and shows a Rescan box under the warning; (4) the warning says which month the reading starts from, and goes away once the wallet is read from a day it was asked to cover. The default is unchanged (newest checkpoint, quick, with the warning), because reading everything takes hours or days.
- **How the date becomes a block:** the tip height known now, minus the span in blocks at the coin's target block time, moved back a further twentieth of the span and a day. Block times wander, so the start errs towards reading too much, never too little (`ChainParams::height_before_date`). The user's day is saved as a height (`scan.want.<COIN>`) so a later release with more checkpoints still picks the right one, and it is used again after a restart.
- **Where the checkpoints came from:** `tools/spikes/walk_headers.py` walks each chain's headers from the genesis block over P2P (Divi peers ignore `getheaders`, so `getblocks`; RDD proof-of-stake headers carry an extra zero signature length), keeps the hash at every multiple of 12,960 (BTC), 51,840 (LTC) or 129,600 (RDD, DIVI) blocks, and asks other peers, one per /16 network, whether they know each hash. Kept only if at least 5 peers in distinct networks do (11 of 12 for most). RDD peers older than 4.22.9.6 were skipped, as they follow the chain with the bad block 6,728,799. Heights were checked by reading a block per coin and comparing its BIP34 height (BTC 388,800 and 972,000; LTC 2,073,600 and 3,214,080; RDD 6,480,000 and 6,609,600). `tools/spikes/apply_old_checkpoints.py` writes them into `params.rs`. They only allow reading from an earlier date; the newest one is still where dexd starts.
- **How long reading takes** (blocks a second, measured on mainnet 2026-12-11: RDD 33, LTC 11.7, DIVI 6.6, BTC 0.6): a year of Divi is about a day. The answer to `wallet.rescan since=...` states the estimate. Nothing was done to make the block scan itself faster (it reads from one peer at a time); that is the next lever if people need long histories.
- **Safety:** moving the start is refused while a swap runs (error 1300). A bad date is refused before anything is written (a restore leaves no wallet file). Spending stays blocked while the wallet is being read, as for every rescan (error 1207).
- **Not done:** the newest RDD checkpoint was not moved to 6,730,000 (the one in Reddcoin 4.22.9.8). It would have hidden coins received between 2026-12-08 and 12-09 on wallets restored without a date; now that dates are supported it is safe to do at the next release.

## 2026-12-18: on proof-of-stake coins the best chain is the one most peers serve, not the longest

- **Problem (from a code review, 2026-12-18):** RDD and DIVI headers cannot be checked for stake, so the light client took the longest branch as best. Headers cost nothing to make, so one peer could send a longer invented branch, even one forking at the checkpoint, and it became best at once. The honest peers' tips then left the best chain, so `verified_height` fell to the fork point. The wallet scan undid every block above it, and could read nothing more because no honest peer has the invented blocks. The "peers disagree" pause did not fire, because the honest chain was the shorter one. The header cache saved the invented branch, so it survived a restart.
- **Decision (user, 2026-12-18: yes to the fix):** on proof-of-stake coins, the best chain is the branch the most network groups agree with. A group agrees when the newest block it delivered is on the same line as the branch's tip (an ancestor or a descendant). Ties go to the branch we are on, then to the higher block, and the tip never moves back along its own line. Length is still used while adding headers, but the choice by agreement is made under the same lock, so the scan and the cache never see a branch length alone chose (`HeaderChain::select_by_support`, run on every batch of headers and every status refresh). A deep reorg is followed once more groups serve it than serve ours.
- **Dropping the peer:** a peer that serves a fork deeper than the confirmation depth, backed by no other group, while our chain has a quorum (3 groups) is disconnected.
- **Unchanged:** proof-of-work coins (BTC, LTC) still follow the most work. "Verified" still needs 3 groups in distinct networks. A deep rival as long as ours still pauses new swaps while its peer stays connected.
- **Not done:** the invented headers stay in memory (not in the cache) until restart. A peer that extends the agreed tip with invented blocks is followed until the real next block reaches two groups. Those blocks are never verified, so the scan does not read them.

## 2026-12-18: where a swap's claim and refund pay

- **Problem (from a code review, 2026-12-18):** every claim and refund, in every swap, paid the next receive address without moving the counter on. That was also the next address the Wallet page would hand out. Swaps were linked to each other on the chain, and to whoever was later given that address.
- **Decision (user, 2026-12-18: yes to the fix):** a refund pays back to its funding's own change address (already used, and already linked to that swap on the chain). If the funding had no change, it gets a fresh address. A claim gets a fresh address of its own. A fresh address is handed out like the Wallet page's: the counter is moved on and saved before it is used, and the gap after it is watched. The choice is saved in the swap record (`payout`), so rebuilds, fee bumps, spends signed ahead and restarts all pay the same address.
- **Why not a fresh address for the refund too:** in every successful swap the refund address goes unused. A run of more than 20 (the gap) unused addresses would hide later coins from a wallet restored from its recovery words. A claim's address is taken only once the other side's coins are locked, so it is almost always paid.
- **Also:** the receive counter is moved on under one lock, so a swap and the Wallet page never get the same address. The gap extension at start only ever moves the counter forward, and if it cannot save, it logs the error and stops (it used to ignore it).

## 2026-12-18: a mobile app (Flutter) is feasible, but only with keys and swaps on the phone (open question, not decided)

- **Question (user, 2026-12-18):** could a Flutter mobile app use a seed node to get full functionality, sharing the node's Rust code?
- **Assessment:** feasible. Nothing is built and the user has not chosen a design yet.
- **Ruled out:** a thin client of a remote dexd that holds the wallet. That is custodial, so it breaks "users can never lose coins" and "no central servers".
- **Proposed design:** run the Rust core inside the app. Keys, signing and the swap state machine stay on the phone. `dex-types`, `dex-chain`, `dex-wallet`, `dex-swap` and `dex-store` are portable; `dex-spv` is already a light client. Flutter calls a small `dex-core` facade (no daemon concerns, the same operations as `dex-rpc`) through `flutter_rust_bridge`. The seed node is optional, non-custodial infrastructure: libp2p circuit relay (NAT and mobile networks), bootstrap peer, possible header and order-book cache. Users may point at any seed or run their own.
- **Hard part, the mobile OS:** a claim must happen before the counterparty's timelock expires, and iOS kills background processes. Options: longer timelocks for mobile swaps; push notifications to wake the app; an optional watchtower that is given a pre-signed claim or refund transaction and can only broadcast it (it holds no keys). Late refunds are safe, so the risk is on the claim side. Also: throttle SPV sync and libp2p keepalives when idle, mobile build targets and binary size, App Store rules for crypto and atomic swaps.
- **Suggested order:** (1) split a `dex-core` facade crate; (2) prove it on Android; (3) a minimal Flutter app (wallet, markets, one swap); (4) relay and push support on the seed node; (5) iOS last.
- **Cheaper interim:** phone pairing, where the phone drives a dexd the user runs (non-custodial, no mobile port, not standalone).
- **Open:** whether to build it, whether mobile swaps get their own timelock margins, whether to build a watchtower. Record the choice here.

## 2026-12-18: report: dexd had to be killed when upgrading (fixed with a Restart button and a shutdown watchdog; the hang itself was never reproduced)

- **Report (user, 2026-12-18):** Tamas had to kill the dexd process when upgrading.
- **What was checked:** dexd stops on SIGTERM, Ctrl+C or `node.stop` (`bins/dexd/src/main.rs`): it stops the RPC servers, waits for them (`handle.stopped()`), then drops the runtime. `update.install` never restarts dexd (`crates/dex-node/src/update.rs`): it says "Restart dexd to use it" and leaves the stopping to the user. Tried on 2026-12-18 with the release build on mainnet: an idle node, a node with an open WebSocket connection, and a node with a new wallet, each stopped by SIGTERM and by `node.stop`. All exited in about half a second.
- **Platform:** Linux (user, 2026-12-18), the same as the tests, so Windows is ruled out.
- **Not covered by those tests:** an active swap or wallet scan, an unlocked wallet with paired devices, `[remote]` HTTPS on, or a service manager that sends a different signal. Which of these Tamas used is not known.
- **With the web UI open (user, 2026-12-18: he ran dexd and the web UI):** tested again with what the page does: a WebSocket with `events.subscribe` (token as a protocol, same-origin `Origin`) and an HTTP keep-alive connection to `/ui/`. SIGTERM stopped dexd in half a second and the server closed the WebSocket. Not reproduced.
- **Likely explanation:** the web UI has no way to stop or restart dexd. After `update.install` (the Install button) it says "Restart dexd to use it" and nothing more; `node.stop` is only reachable with `dex-cli`. Someone running dexd in a terminal tab and using the browser has to find that terminal or kill the process.
- **Possible causes of a true hang:** `handle.stopped()` waits for open client connections with no time limit, and the runtime drop waits for any running blocking task (wallet unlock or save, argon2), also without a limit. Either could hold the process after "shutdown signal received".
- **Proposed (not done):** a shutdown watchdog: after the signal, if dexd has not exited within about 10 seconds, log what it is waiting for and exit anyway. That is safe because every swap state change is saved before it is broadcast. Also a Restart dexd button next to the update notice: `update.restart` stops dexd and starts the installed program in its place (re-exec of the same arguments), so the user does not stop it by hand. The wallet needs unlocking again afterwards, as the notice already says.
- **Needed from Tamas:** how dexd was started (terminal, service, script), how he stopped it (Ctrl+C, `node.stop`, kill), the last lines of the log after "shutdown signal received", and whether a swap was running.
- **Decision (user, 2026-12-18: yes to both):** (1) `update.restart` and a "Restart dexd now" button next to the update notice (also offered at the end of `dex-cli update`). It is allowed only after `update.install` (1701 otherwise) and not while a swap is running (1702, nothing is stopped), and is master-token only. dexd stops as usual, then on Unix replaces itself with the installed program using the arguments it was started with (same process id, so a service manager sees no restart; the data folder lock closes on exec). Elsewhere it starts a new process and ends. The program path and arguments are taken at start, because after an update Linux reports the running program's path as "... (deleted)". Afterwards the wallet is locked and the RPC token is new, so the page says to open it again; dexd opens the page itself when started from a terminal on a desktop. (2) A shutdown watchdog: a plain thread, started when a stop is requested (signal or `node.stop` or restart); 10 seconds later, if dexd is still running, it logs what it was waiting for (RPC connections, or background tasks) and exits with status 1 (or starts the new program, if a restart was asked for). Swap state is saved before every step, so nothing is lost.
- **Tested 2026-12-18 (Linux, debug build, with test-only hooks that were removed afterwards):** a restart kept the process id, made a new token and started a new dexd; with a forced hang, SIGTERM ended dexd after the grace period with status 1, and a restart request still started the new program. Unit test: a restart is refused with nothing installed or with a swap running, and a refused one stops nothing.
- **Not tested:** a real update download (the release key and a newer release are needed), Windows and macOS (the code paths exist, `cfg`-guarded).


## 2026-12-19: mobile app and public gateway architecture (`dex-gateway`, `dex-mobile`, `mobile/`)

- **Decision (user, 2026-12-19):** build a non-custodial Flutter mobile app backed by open-source, public `dex-gateway` servers so thousands of mobile users can trade without turning into a custodial service or relying on a single central server. Spec: `docs/spec/08-mobile-gateway.md`.
- **Trading roles:** full maker + taker parity with desktop `dexd` (send/receive, quick swaps, order book, and resting maker offers). When a resting maker offer receives a `Propose` while the phone is asleep/backgrounded, the gateway holds the offer and sends a wake push so the user taps to open the app (or a background wake responds) to sign `Accept` and fund.
- **Gateway packaging and chain data:** dedicated `bins/dex-gateway` binary (no wallet code on public edge servers), using a built-in P2P script indexer reusing `dex-spv` — zero Electrum/Fulcrum dependency and no external coin daemons required, working uniformly across BTC, LTC, RDD, DIVI, and PEC.
- **On-device verification:** `crates/dex-mobile` keeps private keys, signing, and `dex-swap`'s state machine on the phone (via `flutter_rust_bridge`), syncs checkpointed block headers on-device, verifies Merkle inclusion proofs for every swap/wallet transaction, and cross-checks headers across 2–3 independent gateways by default (or 1 when the user chooses their own home gateway).
- **Offline / sleep protection:** trustless watchtower on `dex-gateway` supporting **both** pre-signed refunds and pre-signed claims (reusing `dex-swap`'s existing `Presigned` structs, paying strictly to the user's own address), paired with a generic zero-knowledge push webhook (UnifiedPush/ntfy or stateless APNs/FCM wake bridge; gateways POST an opaque wake ping carrying no swap metadata).
- **Platforms, coins, and repo layout:** Android first (then iOS); BTC, LTC, RDD, DIVI (plus PEC when ready); single repository with `bins/dex-gateway` and `crates/dex-mobile` in the Rust workspace and the Flutter app in `mobile/`.

## 2026-12-21: mobile app safety fixes from a review

- **Problem (review, 2026-12-21):** (1) the app signed with coin values the gateway reported. Its addresses are P2PKH, whose signature does not cover the value spent, so an understated value was paid to miners as fee. (2) Change went to a change address the app never looked at, so the balance seemed to drop. (3) Screens claimed Merkle verification, watchtower protection, pre-signed swaps and a multi-gateway quorum that the app does not have. (4) Plain `http://` gateways were accepted.
- **Decision (user, 2026-12-21: yes to the fixes):** `dex-mobile` takes each coin's value and script from the full previous transaction, after checking it hashes to the outpoint's txid. The app watches and can spend the first 20 change addresses. The false claims are removed, as is the "single home gateway" switch, which did nothing. The app connects only over HTTPS, or HTTP to the phone itself. Self-signed gateway certificates are not supported (the spec's certificate pinning is not built).
- **Still open:** balances, history and offers are still taken on the gateway's word (no header sync or Merkle checks in the app, so a gateway can show coins that do not exist or hide ones that do). The release APK is signed with the debug key. No screenshot protection on recovery words. Gateway: unauthenticated watch and push registration, no overall limits, `relay.send` drops messages, watchtower jobs marked done before broadcast, `--dexd-cookie` gives it a dexd's master token.

## 2026-12-21: the mobile app checks coins against headers from each coin's own network

- **Decision (user, 2026-12-21: "go with 1", stop trusting the gateway; must stay fast and light on resources):** the phone runs `dex-spv` for headers only and takes them from each coin's peer-to-peer network, not from gateways, so no gateway can fake them. This replaces the M8 spec's cross-check of headers across 2-3 gateways. A coin counts as confirmed, and can be spent, only when the gateway's Merkle proof matches the phone's header. Code: `crates/dex-mobile/src/chains.rs`.
- **Kept light:** a coin is followed only once the wallet holds some of it; no blocks are read (DIVI is the exception, see 2026-12-22); 5 peers, 2 threads; headers are saved between runs; checking runs off the UI thread; after 2 minutes in the background every connection stops, and nothing is polled while there; coins proven 6+ deep (the coin's own minimum) stay checked while headers load again.
- **Limit:** headers are read at most 8 checkpoints (about 2 years) back, because the height comes from the gateway. Older coins show as not checked and are spent from desktop dexd.
- **Measured (desktop, mainnet, from empty):** all four coins synced in 1-25 s each, peak 33 MB of memory, about 2 s of CPU. From saved headers, 1.5-22 s. Phones will be slower. LTC's saved headers are verified again (scrypt) on each start, which grows until a release adds a newer checkpoint.
- **Gateway change this needed:** `dex-gateway` kept proofs only in memory, for the newest blocks since its last start, so older coins had none. It now stores the proof of every transaction with an unspent output in `index.redb`. A gateway indexed before this has no proofs for coins already indexed: delete its `index.redb` and let it sync again.
- **Still trusted to the gateway:** that the list of coins is complete, that they are unspent, history, and offers. Not built: more than one gateway, certificate pinning.

## 2026-12-21: a gateway reached by IP address serves HTTPS with a pinned certificate

- **Decision (user, 2026-12-21: stay with the IP address, standalone, no Caddy; then "option 1"):** `dex-gateway --tls` makes a certificate once, keeps it in the data folder and logs its SHA-256 fingerprint. It is never replaced by itself. The app has a "Certificate fingerprint" setting; with it set, only that certificate is accepted. The app checks the server's own certificate after the TLS handshake and before sending anything (not through Dart's bad-certificate callback, which can be shown a different certificate of the chain). Without a fingerprint the usual certificate authorities apply.

## 2026-12-22: DIVI headers come as filtered blocks

- **Decision (user, 2026-12-22):** Divi peers answer `getheaders` with block ids only, so dexd read whole blocks to get the headers. It now loads a BIP37 filter that matches nothing (it says nothing about any wallet) and asks for filtered blocks: each reply is the header and a small proof. Whole blocks are still used for peers without `NODE_BLOOM`, or that do not answer. Code: `crates/dex-spv/src/peer.rs`.
- **Measured (desktop, mainnet, 5 peers, about 18,300 blocks from the newest checkpoint):** data received fell from 20-27 MB to about 10-12 MB. Time until balances could be checked stayed about the same (13-24 s before).
- **Open:** all 5 peers read the same headers. One reader at a time brought it to 3.9 MB but took 21-32 s to finish, so it was not kept.

## 2026-12-22: the gateway takes replaced blocks back out

- **Seen:** the public gateway stopped at RDD 6,749,006 and DIVI 4,358,342 for six hours (and later LTC at 3,234,297), logging nothing. The live peers no longer had its newest block. It read from whichever peer answered first and had no way back.
- **Decision (user, 2026-12-22: "focus on the better design goal of what dex-spv already does"):** the gateway no longer follows chains itself. `dex-spv` decides which blocks are real, by the same rules as in dexd, and the gateway indexes the verified ones (`bins/dex-gateway/src/sync.rs`). When a block it indexed is replaced it takes it back out; `index.redb` keeps what each of the last 1,000 blocks changed. A peer named with `--peer` is trusted alone. Headers are saved in the data folder. A chain with no new block for 45 minutes is logged as an error. (A first fix, a simple two-peer vote of the gateway's own, was replaced the same day.)
- **Also fixed:** spends of coins indexed before a restart, or more than about 80 blocks earlier, were never recorded, so they stayed in balances. An index built before this is wrong and has no undo records: move `index.redb` aside and let it sync again.
- **Checked:** replaced blocks and a spend after a restart on regtest `litecoind` and `divid` (`tests/regtest_reorg.rs`). On mainnet, from empty, LTC, RDD and DIVI reached their tips in about 22 minutes (desktop, about 470 MB resident, 2.3 GB index), including a restart on the way.

## 2026-12-22 Swap safety fixes

- **A contract is judged by every payment to it, spent or not.** dexd used to watch whichever payment to a contract was unspent. A taker whose dexd was off while its funding was claimed never found the claim, so never learned the secret and lost its coins; a maker could also hide its claim by sending pennies to the same contract. Now a spend that reveals the secret counts, whichever payment it spends; otherwise a payment of at least the agreed amount is preferred over a smaller one.
- **"Our funding never appeared" is concluded only after the blocks have been read.** After days off it could be concluded before the light client had caught up.
- **A maker does not lock coins once the taker could no longer answer** (wallet locked or dexd off for hours); the swap is cancelled instead.
- **A proposal is matched only while our order is not being replaced.** A part-filled order is taken down before its successor is signed; a take arriving in between matched nothing and stayed waiting, so of several quick takes one could be left hanging.
- **Swaps are stepped side by side.** Sending a transaction can wait many seconds for a peer to ask for it, and one swap after another meant one could hold up the rest. Real nodes do not ask for a transaction they already have, so an unanswered re-send of one that was accepted no longer retries every few seconds.
- **Coins in a swap contract are not counted as the wallet's.** They are followed like the wallet's own, and were added to the balance, shown as received and offered to payments, which cannot sign them.
- **dexd starts the coin chains before it takes any command.** A wallet unlocked in between was never watched and showed nothing until a restart.
- **Accepting or taking waits for a wallet that is busy**, instead of failing. A proposal that was not accepted stayed waiting until accepted by hand.


## 2026-12-22: compact filters for BTC and LTC (branch `compact-filters`)

- **Measured (mainnet, one week of blocks):** reading whole blocks costs about 93 MB a day for BTC, 42 MB for LTC, 0.65 MB for RDD and 0.63 MB for DIVI. Basic filters (BIP158) cost about 2.5 MB a day for BTC and 1.3 MB for LTC. No RDD or DIVI peer serves them.
- **Decision (user, 2026-12-22: "yes", on a branch after releasing 0.2.0):** `dex-spv` uses compact filters where peers serve them, so only blocks that may touch a watched script are downloaded. This serves dexd now and the phone later.
- **A filter can lie by leaving something out** (it is not committed in the block). So filters are believed only when every peer asked gives the same filter headers and at least two, in different network groups, answered (one when the configured quorum is 1, as on regtest); each filter must hash to what they agreed. Otherwise the blocks are read.
- **Blocks that could hold a swap contract are always read whole**, from the lowest height a watched contract could have been paid. Missing the other side's claim could lose coins, so peers' word is not taken for it. When a swap ends completed, refunded or aborted, its contracts are released and filters are used again; they stay watched, so a late payment is still seen. After a failed swap they are kept until dexd restarts.
- **Code:** `crates/dex-spv/src/filter.rs`, `sync.rs` (`read_by_filters`), `scan.rs` (`contract_floor`), `peer.rs`. Real-node check: `tests/filters.rs` (bitcoind and litecoind).
- **Finding filter peers (same day):** most Bitcoin nodes do not serve filters, and the peers met by chance were rarely enough, so whole blocks were still read. The scan now asks the DNS seeds' `x49.` names (nodes with the filter service bit) until it holds two. Checked on mainnet: BTC, 144 blocks, 3 downloaded, about 2.5 s (20 to 60 s before); LTC, 570 blocks, 4 downloaded, about 2 s.

## 2026-12-23: the phone reads each chain for its own coins

- **The app no longer relies on the gateway to list the wallet's coins.** For all four coins the phone reads the chain itself (compact filters for BTC and LTC where peers serve them, whole blocks otherwise). Once read, its list of confirmed coins is the one used, and the app says when the gateway left a coin out or listed a spent one. Unconfirmed payments still come from the gateway. The gateway itself is unchanged.
- **Where reading starts.** A new wallet: today. A restored one: the app asks roughly when it was first used. With no date: for each coin, a day before the oldest coin the gateway reports, and the app says that anything older is not looked for. Reading goes back at most 8 checkpoints (about two years).
- **20 unused receive addresses** are watched beyond the newest one given out.
- **Cost.** RDD and DIVI peers serve no filters, so their blocks are downloaded whole (about 0.65 MB a day each). They are asked for 128 at a time per peer (8 before; BTC and LTC stay at 8), so the wait for the network is not paid for every few blocks. One run from a computer, four days of blocks: RDD 60 s before, 8.5 s after; DIVI 54 s before, 5.3 s after, not counting headers.
- **A locked wallet shows the last balances** (user, 2026-12-23, over showing "Locked"), each marked with when it was seen. Anyone holding the unlocked phone can see them. They are kept in the app's private no-backup folder, only figures whose coins were all checked, and are cleared when a wallet is created or restored. Nothing spends from them.

## 2026-12-23: the aim is to retire the gateway (trial started)

- **Decision (user, 2026-12-23):** work towards retiring `dex-gateway`, sharing the existing Rust code as much as possible: the phone runs dexd's own core and is a dexd peer. The gateway stays in use until each of its jobs has a tested replacement. The one new part dexd needs is watching a phone's pre-signed claim and refund (off unless switched on; not built). This replaces the gateway design of 2026-12-19 once done.
- **Trial (built, no coins move):** `crates/dex-mobile/src/peers.rs` runs `dex-node`'s peer network and order book in the app; the Activity tab lists the offers heard. 4 outbound peers, no relaying for others, no chains or wallet.
- **Measured (computer, mainnet, 6 minutes):** 21 offers within 3 s from 2 peers; about 12 MB of memory in a test process; about 210 KB of traffic on the open connections (roughly 2 MB an hour). The app's library grew from 1.8 to 9.2 MB and the APK from 19.6 to 27.0 MB.
- **Offers moved off the gateway (same day):** the app's offers, the network card and "You get" figures now come from the peer network; the app no longer asks the gateway for offers. Peers start when the app opens and stop two minutes after it goes to the background. Leaving dexd's price and update code out of the phone build was tried and saved only 6 KB (the release build already drops it), so it was not kept.
- **The phone sends its own payments (user, 2026-12-23):** straight to each coin's peers, not through the gateway. The signed transaction is saved first (`crates/dex-mobile/src/outbox.rs`), sent again every 10 minutes while the app is open until it has the coin's usual confirmations, and the coins it spends are held back meanwhile. After 3 days with none of those coins listed, or 14 days, it is let go.
- **Fault found and fixed the same day:** the phone's chain scan wrote txids in display order while the gateway and the payment builder use wire order, so scanned coins did not match and could not be spent (nothing was signed). The scan tests now spend each coin they find.
- **Fees (user, 2026-12-23: "yes"):** the phone pays dexd's standard rate per coin, not the least the network relays (BTC 20 sat/vB, was 1; LTC ten times what it was; RDD and DIVI unchanged).
- **The phone lists its own transactions (2026-12-23):** confirmed ones come from the blocks it reads, its own unconfirmed sends from the saved payments. The gateway still adds incoming payments not yet in a block, and anything older than the reading. **Open:** seeing those incoming payments without a gateway means fetching much of each coin's mempool (the reason the mempool watcher is off on phones).
- **Incoming payments before a block (user, 2026-12-23: "watch only while the Receive screen is open"):** `SyncHandle::listen` (two connections, sharing what they have asked for) reads announced transactions for payments to the receive addresses, only while that screen is open. What is seen is shown as not confirmed and never counted in a balance: nothing about it is checked. A payment announced before the screen opened shows once it is in a block.
- **The phone carries on without its gateway (2026-12-23):** balances, history and sending work from what it reads itself, once it has read to the end; until then what was last shown stays. Limits: a wallet with no known start date needs the gateway once; and where the date was guessed, a send that spent a coin from before it can be listed as change received when no gateway line says otherwise.

## 2026-12-23: watchers and a longer gap for whoever locks second

- **Requirement (user, 2026-12-23): "It must not be possible for anyone to loose coins."** No atomic swap can promise that without exception; what is left is listed in `docs/spec/10-swap-watchers.md`.
- **Decision (user, 2026-12-23: "yes please"):** (1) whoever locks second leaves its signed claim and refund with at least two other dexds before its coins leave, on the desktop too; (2) the gap between the refund times goes from 12 h to 48 h, so a failed swap keeps the first locker's coins for about 60 h; (3) phone swaps start with a size limit; (4) the desktop comes first, then the reversed order for phones (`docs/spec/09-phone-swaps.md`).
- **Built (branch `swap-watchers`, test coins only):** `crates/dex-swap/src/watch.rs`, `crates/dex-node/src/watcher.rs`, `[watch]` in `dexd.toml`, `watch.status`, `watchers` in `SwapInfo`. Serving others is off by default.
- **The refund is left with watchers too.** Without it, a first locker could wait until T1, refund, and then claim the other side's coins as well.
- **Chosen while building, open to change:** the owner's dexd has 15 minutes before a watcher acts; four fee versions, none above 10% of the amount; 200 swaps per watcher and 20 per peer; watchers asked again every 30 minutes.
- **Open:** whether watchers are required by default (`require = false` for now, because no public dexd serves yet); which dexds serve; the size limit for phone swaps.

## 2026-12-23: the taker of an offer can lock first (stage 1 of phone swaps)

- **Built (user, 2026-12-23: "start on the reversed swap"; test coins only):** `crates/dex-node/src/lock_first.rs`. The engine is unchanged: its two roles are about who locks first, so the taker of the offer plays the maker's part. `SwapInfo.role` still says who made the offer; the new `locks_first` says who locks first.
- **Off unless the offer's owner switches it on** (`[swaps] taker_locks_first`), because the one with the secret can wait and see how the price moves before finishing. **Refused on mainnet by both sides** until the later stages are done.
- **The owner refuses what it could not follow:** it counts coins already promised to swaps that have not locked yet. Otherwise the first locker's coins would sit locked for about 60 hours for nothing.
- **Open:** the default of that setting once phones can swap; whether such swaps should have a shorter first refund time (T2) to limit the waiting.

## 2026-12-23: a claim that was never sent no longer costs the first locker its coins

- **Found while preparing phone swaps; present in dexd up to and including 0.2.0**, for whoever locks first (today, the maker). With no connection at the moment of claiming, the engine still counted the claim as sent. Back online too late, it either showed the secret after its safe deadline, or, if the other side had already taken its coins back, ended as `Failed` and never refunded its own. Reproduced in `crates/dex-swap/tests/exec.rs` (cut off for 10 and for 20 hours) before it was fixed.
- **Fixed:** see "Did the claim get out?" in `docs/spec/04-swap-engine.md`. Swaps saved by an older dexd are taken to have sent what they began to send, as before.
- **Tests:** the first locker without a connection, and killed in the middle of any send (with the transaction getting out or not), at every few minutes of a swap and for up to 5 days: both paid or both refunded, always.

## 2026-12-23: dexd's engine runs inside the phone app (stage 2 of phone swaps)

- On test networks only; on mainnet the app does what it did before and refuses swaps. No screens yet.
- The phone keeps up to 5 connections per coin and does not watch unconfirmed transactions, to save data.

## 2026-12-23: the phone's refund is kept by two other dexds (stage 3 of phone swaps)

- **Built (user, 2026-12-23: "progress to making them live on the mobile"; test coins only):** whoever takes an offer locking first leaves its signed refund with two watchers before its coins leave, and its claim once the other side has locked. The phone refuses to swap if two cannot be found. An ordinary maker's swaps are unchanged. See "Whoever locks first" in `docs/spec/10-swap-watchers.md`.
- **A weakness closed on the way:** a watcher could have passed on a cut-down copy of a job with a false amount, which kept the owner's true job from being added at other watchers. A job is now named by both contracts and both amounts, and claims are merged as refunds were.
- **Still needed before real coins:** two watchers running on mainnet, in different places (**open: who runs them**); the size limit (**open: how much**); the screens and Android's foreground service, tried on a real phone.

## 2026-12-23: swap screens and a background service in the app (stage 4 of phone swaps)

- **Built (user, 2026-12-23: "yes please"; test coins only):** see stage 4 in `docs/spec/09-phone-swaps.md`. The app uses `swap.quote` and `swap.start`, so choosing offers and rounding are dexd's own.
- A build for test coins has its own Android id (`.regtest`), name and wallet, so trying swaps cannot touch real coins.
- The Android service is of the type "special use": the ordinary type for syncing is stopped by Android after 6 hours a day.
- **Tried on a real phone (user, 2026-12-23: "they all worked"):** three swaps over Wi-Fi, all completed. **Not done yet:** a swap lasting over an hour, as with real coins.
- **Open:** whether dexd should let takers lock first by default, or offers should say whether their owner does.
- **Trying it over Wi-Fi (user, 2026-12-23: no USB cable):** the playground can listen on the home network (`LISTEN`), and the build for test coins has a "Get test coins" button. The nodes' control ports stay on the computer itself.
- **Fault found and fixed, in dexd too:** when dexd began to read its wallet again (new addresses to watch), it could for a moment take the empty wallet for a complete one, and a swap or payment was refused with "0 available". Nothing was locked and no coins were at risk. The check now looks at the reading itself; a swap waits up to 20 seconds for it. It is in 0.2.0 as well.

## 2026-12-23: a wallet being read again is no longer taken for empty (0.2.1)

- When dexd began to read its wallet again (new addresses to watch), it could for a moment take the empty wallet for a complete one, and a swap or payment was refused with "0 available". Nothing was locked and no coins were at risk. The check now looks at the reading itself; a swap waits up to 20 seconds for it. The fault is in 0.2.0.

## 2026-12-23: the app has one wallet, dexd's

- **Built (user, 2026-12-23: "yes please"):** balances, addresses, payments and swaps in the app all come from the phone's own dexd, on mainnet too. See "One wallet" in `docs/spec/09-phone-swaps.md`. Swaps with real coins stay refused.
- **The gateway is no longer asked about the wallet.** It is left only in Settings; removing it there, and the gateway code in `dex-mobile`, is a later step.
- **Changed for users:** a restored wallet whose date is not known is read from the newest checkpoint (about three months) and says so, with a "Look for older coins" button that takes a date. Before, the date was guessed from the gateway. A date more than two years back is now followed.
- **Fault found and fixed, in dexd too:** for up to 10 minutes after a payment was in a block it was still listed as waiting as well, and its change was counted as on its way. What could be spent was right.

## 2026-12-23: first real swaps from the phone

- **Go on to small real swaps now (user):** the app's own security work (signing key, screenshots, Android backups) is postponed, and the swap of over an hour with the phone untouched has not been tried first. If Android stops the app, the watchers finish or refund.
- **Size limit (user): about 50 dollars**, in fixed amounts per coin and for all unfinished phone swaps together. See `docs/spec/09-phone-swaps.md`.
- **Watchers (user): both on the main server**, for the trial only. They do not protect against that server failing while the phone is lost.
- **`taker_locks_first` stays off by default.** The owner of an offer switches it on.
- **Set up on 2026-12-24:** the main server's dexd now watches (this needs its four coins switched on, since a watcher reads the chains), and a second dexd there does the same on port 7653. The app has both addresses built in and asks them first. **Open:** port 7653 is not reachable from outside yet, so the phone may be refused for want of a second watcher. The rule of two stays.

## 2026-12-24: no gateway in the app

- **Removed (user):** the gateway settings, its figures in Activity, the connection at startup and all gateway code in the app and `dex-mobile`. The Rust client is kept only as a test of the gateway (`bins/dex-gateway/tests/client`). The gateway on the server still runs, for older copies of the app; switching it off is a separate decision.
- **App version (user):** Settings shows the version (that of the dexd inside), a build number and the commit. The build number is the date and hour in UTC, `YYMMDDHH`, so it goes up by itself.
- **Balances and payments are shown without unlocking (user).** Unlocking is still needed to send, swap, get a new address or see the recovery words. Whoever holds the unlocked phone can see what the wallet holds. Only the phone app does this; dexd on a computer keeps nothing readable. See "One wallet" in `docs/spec/09-phone-swaps.md`.

## 2026-12-24: a watcher on a second server

- **The app's second watcher is now on another person's server** (`152.53.111.201:7651`, dexd 0.2.2), in place of the one on port 7653 of the main server. Both were asked over the internet and said they watch.
- **The second dexd on the main server is switched off (user)**, so a phone cannot end up with both its watchers on one server. Phone swaps are refused while either server is down, unless the peer network names another watcher.

## 2026-12-24: the Swap page says what can be swapped and at what rate

- **Reported by Kay (tester):** with 500 RDD to swap, it was not clear that nobody offered DIVI, what else could be swapped, or what a normal rate would be.
- **Built, in dexd's page and the phone app (user):** a plain notice when nobody offers the chosen swap; a list of every swap on offer for the coin being sent; and, under "Set my rate", the usual rate, your own rate, a warning when they are more than 10% apart, and other people's offers. The usual rate comes from other people's offers, or in dexd from the outside price sites if the owner switched them on. The phone asks no price site.
- **Also fixed:** the Swap page did not ask to hear offers itself (only Home did); the price of an offer was worked out with floating-point numbers, and is now exact to 8 decimals and never rounded against the person making it; changing a coin clears the amounts.

## 2026-12-24: the phone's Swap page shows what you get as you type

- **Reported by the user:** sending RDD for DIVI, "You get" only said "Quoted automatically"; the amount appeared after "Review swap".
- **Built:** "You get" is filled in from the phone's own `swap.quote`, the same answer the review shows, and asked again only when the amount, the coins or the offers change. It cannot be typed in under "Swap now". Below it: the rate, and how much of the amount is left unused.
- **Too little for any offer:** the error 1305 of `swap.quote` now names the least amount that can be given (many offers can only be taken whole). dexd's own page shows the same message.

## 2026-12-24: offers made on the Swap page can be taken in parts

- **Reported by the user:** on the phone, 228 RDD could not take part of an offer of 5 DIVI for 575 RDD. The Swap page never gave a smallest part, and `orders.create` without `min_amount` means the whole offer.
- **Decision (user):** "Set my rate" has a tick box, "Let people take part of this offer", on by default. The smallest part is a tenth of the offer, or more where network fees would be over a tenth of a smaller swap (the least of 2026-12-16). Unticked, the offer must be taken whole. My Offers says which it is.
- **Unchanged:** the RPC default (`min_amount` left out means the whole amount), and offers that already exist.

## 2026-12-25: peer network: stale addresses and lost relay slots

- **Asked by the user:** can dexds reach each other better without a central server? Any change must keep dexd light and efficient, so this adds no dependency and no new traffic.
- **Lost relay slots:** when a relay refused or dropped our slot, dexd went on believing it had it and never asked again. It now asks again (or asks another relay) after 30 s, doubling to an hour at most.
- **Stale addresses:** a peer's own word over a live connection now replaces an old address, unless the old one is direct and in use or still in its list. An address heard from others replaces ours only after ours failed three times, and a relayed one never replaces a direct one. Addresses from the config or the program are never replaced this way.
- **Forgetting:** a relayed address that has not answered for a day, or a direct one for a week, is forgotten. Only time in which dexd was connected to someone counts, and it starts again when dexd restarts.
- **100.64.0.0/10** (providers' inner networks, Tailscale) is no longer remembered or passed on, like other private addresses. `[p2p] bootstrap` accepts private addresses, since the owner chose them.
- **The DHT no longer makes us dial such addresses either.** Other dexds' answers still carry them, and in the first hour on a real node nearly half of all failed dials went to 100.x addresses that were no longer in our own list. Private and VPN addresses are now dropped before the DHT dials. Addresses the user gives, and dexds on the local network, do not go through this check.
- **Removed:** a loop meant to give saved peers to the DHT at start. It ran on an empty list. They are dialled directly and join the DHT when they answer; giving them to it earlier would only make it dial dead addresses.
- **A second built-in seed (user; Tamas agreed):** Tamas's server, `152.53.111.201:7651`, is on the built-in list for mainnet, so new users can join while the master node is down. The phone app uses the same list; its "can a seed be reached" check could not read these addresses and now tries each of them.
- **IPv6 is not switched on yet.** A dexd keeps one address per peer, and up to 0.2.3 it prefers any direct one, IPv6 included, to a relayed one. Home routers often let no IPv6 in, so announcing it now would make peers harder to reach for those versions. First step, done: an IPv6 address is kept only when there is nothing better (a direct IPv4 or a relayed one). Listening on IPv6 can follow once most people run a version with this. It must then also keep a relay slot unless IPv4 is reachable: AutoNAT gives one answer for both.
- **Fixed:** `net.info` showed the peer id twice at the end of this dexd's own relayed addresses.
- **Open:** listening on IPv6, QUIC (weigh the size first).

## 2026-12-25: less work for the disk, and a DHT of peers that can be reached (after 0.2.4)

- **Saved headers:** dexd copied all of a coin's headers and wrote the whole file again whenever a block came (RDD and DIVI: every minute). Measured on a running node: 25 MB written in 8 minutes, about 5 GB a day. New headers are now added to the end of the file; the whole file is written once per run and when the best chain changes branch. The format is the same. A header cut off by a crash is dropped when the file is read, as before, and every saved header is still checked at start.
- **Memory:** a node was seen to grow from 40 MB to 113 MB in 2.3 hours, idle and locked, and to 412 MB in 10 hours. Copying and rewriting the headers at every block was the main cause: side by side on the live network for 85 minutes, the old code went from 28 MB to 57 MB and was still growing, the new one from 25 MB to 22 MB. In 92 minutes the old one wrote 449 MB to disk, the new one 6 MB. A run of a day is still to be done.
- **DHT:** every dexd held records and answered lookups, also those behind a home router, so all others kept them in their tables and went on dialling them. A dexd that finds it cannot be reached directly now only asks (Kademlia client mode). Its offers are announced and found as before (tested). It serves again when it becomes reachable, or if `[p2p] external` says it is. Until AutoNAT has an answer it serves, so a private network of a few dexds works as before. The cost: fewer peers hold the records, so public dexds matter more.

## 2026-12-25: offers stay open across a restart

- **Asked by the user:** open offers should always be available, also after a restart. An offer needs the unlocked wallet, because dexd has to pay whoever takes it; the offers themselves were already saved.
- **dexd restarting itself** (`update.restart`, and the new `node.restart`) hands the unlocked wallet to the new process through a pipe on its standard input. The recovery words are never in a file, an argument or the environment. A locked wallet stays locked, and a time limit goes on.
- **Unlocking at the start (user: optional, off by default, on every system).** The alternatives were a password in a file (refused: plain text) and a separate wallet with little in it (later, perhaps). `wallet.auto` holds the wallet encrypted as in `wallet.dexw`, under a random key kept by the system: `secret-tool` on Linux, `security` on macOS, DPAPI on Windows. No store, no unlocking: dexd says so and never falls back to a file. It asks for the password and warns that whoever uses the account can use the coins. It also makes swaps safer: dexd can claim or refund after a power cut with nobody there.
- **Starting at login:** an autostart entry, a LaunchAgent or a file in the Startup folder, with the arguments dexd was started with.
- **Reminder:** 30 seconds after a start with a locked wallet and offers waiting, one notification; the unlock page says how many are hidden.
- **Not possible:** offers while the computer is off. They leave other people's lists within ten minutes, so nobody tries to take what cannot be paid.

## 2026-12-25: more people reached directly

- **NAT-PMP and PCP next to UPnP** (user: improve direct connections; stay small). Many routers have UPnP off, and its search is often blocked by the computer's own firewall. Written in dexd (`portmap.rs`): a few UDP packets every ten minutes and no new dependency. The same `[p2p] upnp` setting covers all three.
- **A router's word is only a hint:** an address opened this way is told to others only after another peer has connected to it (AutoNAT), so a wrong one is never spread.
- **dexd says why it is not reachable and what to do** (`net.info` `reach`, Settings page): router off, refusing, behind a second router, or a shared address at the provider. The project's own test network turned out to be the second-router case, which was logged as "no UPnP router found".
- **Not done:** asking a second router automatically (it means guessing its address), and IPv6.

## 2026-12-26: knowing that a locked wallet hides your offers, and no phone backups

- **Asked by the user:** how would I know that someone wants to swap while my wallet is locked? They would not: the offers are out of sight, and nobody can ask. So dexd now says it: a question before locking by hand, a desktop notification when the offers have left other people's lists (then once a day), the number in the page's header, and a notification when someone tries to take an offer in the minutes it is still visible (at most every ten minutes, because others decide how often they ask). No coins move in such an attempt.
- **Later:** the same on the owner's phone, which needs the two paired.
- **The phone app's data is no longer copied** to a cloud backup or to a new phone. An old copy of a running swap could come back, or run on two phones. The recovery words are the backup. Blocking screenshots of the words was put off by the user.
- **New DHT announcements are repeated after 10 and 40 seconds.** They have no answer, and libp2p sometimes loses one without noticing. Found because a test failed on an overloaded computer; without it an offer could be harder to find for ten minutes.

## 2026-12-26: the phone makes offers too, and one Home for both

- **Asked by the user:** making and managing offers on the phone, "the same as the desktop". This replaces "no publishing of offers from the phone for now" (2026-12-23). How it is kept safe is in `docs/spec/09-phone-swaps.md`, "Offers made on the phone".
- **Found on the way:** a maker's refund was never given to watchers, because the maker's own dexd was taken to be there. On a phone that is lost it would not be. Every swap of the phone's is now watched before its coins leave.
- **Declining a swap now reaches the other side.** The answer was put in the outbox from before there was a peer network, so the other person waited until the proposal ran out.
- **Home (user):** the phone and the desktop get the same Home: a swap in progress, your coins, what is available now, your offers, finished swaps, and one line about the network. The phone's Activity tab is gone; its tabs are Home, Swap, Wallet and Settings. The desktop's Home stays as it is for the moment (user, 2026-12-26).
- **Offers when the coins run short (user):** one offer too many used to hide every offer on that coin (100 RDD short hid three offers worth 64,138 RDD). dexd now keeps up as many as the coins cover: offers with an end time first, then the smallest, and of equal ones the newest. The Home header says why an offer is paused, as My Offers does; the rest of the desktop's Home is unchanged.
- **Memory that kept growing (user asked for the cause):** the live dexd grew by about 8 MB an hour (counting swap; the sudden drops first seen were largely memory moved to swap). Every connection that watches unconfirmed transactions remembered up to 100,000 of their ids (8 MB for each) until it closed. It now remembers 5,000; one that is forgotten is just read again. Found on the way: announcements that arrived during other requests were kept in a list nothing read, limited in number (1,000) but not in size (up to 8 MB each), so a hostile coin peer could have filled the memory. They are now dropped.
- **Share of your coins on the phone (user):** the phone's Swap page has the desktop's 25/50/75/100% buttons and slider. 100% is what can really be sent: the balance less what your offers promise and the network fee.
- **"You get" is filled in when setting a rate (user), on the phone and the desktop:** at the usual rate, for the amount to send, until the person types their own figure. It changes only with the amount or the coins, never because offers changed, so a figure cannot move as it is agreed to. The usual rate is never taken lower than what someone already offers to give; with only one odd offer about, it can still be off, so the note, the basis and other people's offers stay on screen.
- **Offers reach the phone in about a second (user: the suggested amount was slow to come):** measured on the real network, an app opened again heard no offer in 24 s; now it has them in 1 s. Causes and changes: (1) a peer behind a relay was dialled before the relay was connected, failed at once, and was then left alone for a minute or more: relayed addresses now wait for their relay, for up to 10 s after the start; (2) a search for who trades a pair answered only when it ended (10 s when some peers are gone) and forgot the addresses by then: peers are now dialled as they are found, up to 5 instead of 3; (3) dexd followed offers only once its page was opened, so servers had none to give: every dexd now follows all six pairs from the start; (4) the proof of work of saved headers is checked on up to 8 threads, with the same checks (start: 2.0 s to 0.36 s on the user's computer); (5) the app asks every second instead of every 5 until the first offers are there, for up to 30 s.
- **What arrives is said, and the fee can be added (reported by Kay, tester: asked for 100 DIVI, got 99.9996):** the network fee of collecting a swap's coins comes out of what you get; both apps only said "before network fees" or listed "estimated fees". Now the quote carries `receive` (what arrives), the review shows which fee is on top and which comes out, and "Set my rate" says what arrives under "You get", with a button "Add the fee" that asks for that much more. Not added by itself: the amount typed is the amount in the contract, and the figure must not change unasked. It says "about", as the fee goes up if the network is busy, and is paid again for each part when an offer is taken in parts.
- **Each offer says what it takes (reported by Kay, tester: the rate said 105 RDD for 1 DIVI, yet 200 and 220 RDD got nothing and 230 got 2 DIVI at 114):** the best rate was shown without saying that those offers were for 6 and 10 DIVI and could only be taken whole. "Swap now" on the phone and the desktop now lists each offer with its amounts, its rate and whether it can be split, always says the minimum under "You send" (so does "Set my rate", where it is what network fees allow at that rate; also asked for by Kay), and lets one be picked (`swap.quote` takes `order_id`; without it the best offers are used, as before). An offer that is renewed keeps its place by its terms, as its id changes. Error 1305 says that the amount is too little, and the least.
- **Unlocking no longer interrupts a swap on the phone (Kay):** pressing "Review swap" or "Create offer" with a locked wallet sent people to the Wallet tab and lost what they had typed. The phone now asks for the fingerprint or password there and goes on.

## 2026-12-29: two ways to lose coins to a dishonest trader, found and closed

The user asked to check once more that nobody can lose coins. Both faults were in every dexd up to 0.2.5; both need somebody to run a changed dexd on purpose. No loss is known.

- **A claim in an unusual form hid the secret.** Whoever claims a contract says which way it is spent with a value the signature does not cover. dexd writes 1, but the networks take any value that is not zero (tried on real nodes of all four coins), and dexd read the secret only from a claim with exactly 1. The one who locked second would have taken such a claim for a refund and never collected its own side. The secret is now read as the contract's script reads it, in dexd, for watchers and in the gateway.
- **An old secret could be brought back.** The secret came from the wallet's key for that swap number and the swap's id. The one who takes an offer chooses the id, and a wallet restored from its words (or the same words on a second device) counts from zero again. Someone who had swapped with that wallet before could make it use a secret they already knew, and take its coins without locking any. 32 random bytes of our own now go into every secret. They are saved with the swap before the first message. The keys come from the words as before, and swaps under way go on with the secret they have.
- **What no program can rule out** is as listed in `docs/spec/09-phone-swaps.md`.

## 2027-01-01: how much of one coin is on offer

- **Asked by the user:** someone interested in one coin should see on Home how much of it is available. "Available now" listed swaps, so the amounts had to be added up by hand.
- **A button for each coin at the top of "Available now", on the desktop and the phone,** with what other people offer of it on all pairs together. Pressing one shows only the swaps that get that coin; "All" is the start. A coin nobody offers says "none", and "Set my rate" then opens with that coin to get.
- The totals come from offers the apps hold already: no new call and no traffic. Amounts are cut short, never rounded up; on the desktop the whole amount is in the hover text.

## 2026-12-31: less coin network traffic, and memory that stays level

- **Found on the live desktop after 59 hours:** about 400 MB a day with the coin networks, and memory at 174 MB from 45 MB. Asked for by the user: more efficient.
- **Unconfirmed transactions are read only while a swap's contract is open on that chain** (or a watcher's job). Only swaps use them, to read the secret from a claim before it is mined; on Bitcoin and Litecoin they were about 255 MB a day. "Open" is what the light client already used to decide which blocks to read whole: contracts are watched before anything is paid into them, again when a swap goes on after a restart, and until it has ended well. A swap that failed keeps them until dexd restarts. Opening a contract wakes the watcher at once, and a peer that does not answer is given up after 20 s, not 10 minutes.
- **Peers are asked for new blocks briefly.** Every 15 s each peer got a locator of about a kilobyte (about 140 MB a day). A peer known to have our tip now gets the three newest hashes and the root. If it answers from the root (it left us further back than that), the answer is not used and the whole locator is sent, so it never counts as serving an old block. Checked as often as before.
- **A peer on a competing branch is asked again after the usual pause.** Found while measuring: when a peer's answer held only blocks we knew (another block at the same height, common on ReddCoin), it was asked again at once, thousands of times until one branch won, 5 to 9 MB in five minutes. Older than this change.
- **dlmalloc replaces musl's memory manager in the static Linux build of `dexd`.** Two hours side by side: musl went from 45.3 to 50.0 MB and still rose, dlmalloc from 47.6 to 48.3 MB and stayed there, with the same processor time. mimalloc took about 88 MB. The Windows, macOS and phone builds do not use musl and keep their own.

## 2026-12-29: fewer connections and fewer pointless dials

- **Found on the live desktop after ten hours:** three connections to the main server where one does the work, and 1,002 failed dials to a watcher that was switched off five days before.
- **The dials:** `dialgate` spaced out only peers that failed through a relay. Now every peer that could not be reached waits, 60 s doubling to an hour, whoever wants to dial it. Not counted: failures while connected to nobody, and hole punches to a peer we are connected to. Dials for the user or a swap are never held back. A dial the gate refused is no longer counted as a failure of the peer, so our own next try is not put off by the DHT's.
- **The connections:** AutoNAT opens a new connection to test whether a peer can be reached, and gossip keeps every connection it finds. A second direct connection is now closed after a minute; the oldest stays, because a relay slot lives on it. The two ends cannot both close: of two connections made from one end that end decides, otherwise the one with the smaller peer id. Never while a request waits for its answer, and never to the other side of a swap.
- `net.info` shows `connections` for each peer.

## 2026-12-29: a desktop's refund is held by watchers too

- **What was missing:** when someone takes a desktop's offer, the desktop locks first. If its disk died during the swap, the recovery words did not bring those coins back, because they do not describe the contract. Only phones left their refund with watchers.
- **Now every swap is watched**, whoever locks first. The size limit of phone swaps and the refusal without watchers stay with the phone.
- **Without two watchers a desktop warns and goes on (user, 2026-12-29).** Only two public dexds watch today, so refusing would stop every swap when one of them is down. The search takes at most three minutes and goes on during the swap. `[watch] require = true` refuses, now also for swaps from your own offers.
- **Tested on real nodes:** a desktop with the settings dexd comes with locked its LTC and was wiped; the watchers sent the refund after its time, and a new dexd with the words had the coins.

## 2026-12-28: what is available, and what offers and swaps have a claim on

The user asked to tell available coins from those allocated to a possible swap.

- The big number stays what the wallet holds (`confirmed`). Under it: available, in your offers, and set aside for a swap (agreed, not locked yet). The three always add up to it. Showing only what is available as the big number was not chosen: someone with many offers would think coins had gone.
- Coins locked in a running swap have left the wallet, so they are a line of their own and not in the big number. `locked_in_swaps` was always zero until now.
- Coins agreed to a swap but not locked yet no longer count as free for another offer or swap. Before, only the owner of an offer whose taker locks first checked this.
- Offers do not stop a payment from the wallet: `wallet.send` can still spend those coins, as before. The review of a payment now warns when it would pause offers (for good, or only until the change is back) or take coins a swap is about to lock.
- The phone's Home gets the first-swap steps and "Set my rate" of the desktop's Home. The version chart, the network's finished swaps and dollar values stay off it: small screen, and no outside price service on the phone.

## 2026-12-28: knowing who an offer is from

- **Asked by the user:** an ID for a wallet that other dexds can see, so that people know who they swap with. Every offer was already signed by its dexd's identity key; what was missing was a way for people to recognise it.
- **A code, and names that are yours alone:** the code is 75 bits of a hash of the peer id and one check letter. A name is given by the person who saves the code and is never sent. A name chosen by its owner was put off: without a central server nobody can stop a stranger from taking the same one, so it could only ever be shown as unchecked.
- **No public ratings:** one person can run many dexds and praise themselves. The number of completed swaps shown is your own, counted from the swaps on your disk, so it includes those from before this was added.
- **Trust changes no check.** Names decide only what is shown and, if asked for, which offers are used.
- **The identity stays apart from the recovery words** (as decided 2026-12-10: it must not be linked to the funds, and two devices with the same words must not have the same identity). So it has a backup of its own: one line of text, encrypted with a password.
- **A restored identity starts with a restart**, and is refused while a swap or an offer still belongs to the old one. The old key is kept, never overwritten.
