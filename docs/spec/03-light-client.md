# M3 Light client (`dex-spv`) and on-chain wallet

**Prerequisites:** M2.
**Goal:** dexd follows each enabled chain by itself, connecting directly to the coin's own P2P network with no full node and no Electrum server. It tracks the wallet's coins and the swap HTLCs, and broadcasts transactions. It also adds the wallet RPC for balances, addresses and sending.

## The `ChainBackend` trait (the only way the rest of dexd sees a chain)

```rust
#[async_trait::async_trait]   // or boxed futures; it must be dyn-compatible
pub trait ChainBackend: Send + Sync {
    fn coin(&self) -> CoinId;
    /// Best verified tip, and the chain time used for timelocks (MTP or tip time, per params).
    async fn tip(&self) -> Result<ChainTip, ChainError>;
    /// Start watching scripts (wallet addresses, HTLC P2SH scripts). Idempotent. Survives restarts (persisted).
    async fn watch(&self, scripts: &[ScriptBuf], from_height: u32) -> Result<(), ChainError>;
    /// Unspent outputs paying any watched script, with confirmation counts.
    async fn utxos(&self, scripts: &[ScriptBuf]) -> Result<Vec<ChainUtxo>, ChainError>;
    /// The confirmed or mempool transaction spending `outpoint`, if seen (used to read a swap secret).
    async fn spend_of(&self, outpoint: &OutPoint) -> Result<Option<SeenTx>, ChainError>;
    /// Relay to several peers; returns once at least 2 peers have it (`getdata` for it, or `inv` back).
    async fn broadcast(&self, tx: &Tx) -> Result<Txid, ChainError>;
    /// Events: new tip, reorg (with fork point), watched tx seen / confirmed / removed by reorg.
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ChainEvent>;
    fn status(&self) -> BackendStatus; // peers, synced height, verified height, progress 0..1, warnings
}
```
`dex-spv` provides `SpvBackend`. Tests provide an in-memory `MockBackend` (in a `testing` module behind a cargo feature) that M4 uses heavily: it can mine blocks, reorg, delay or drop transactions, and move chain time.

## Peer handling (coin networks)
- Peer sources: the saved address book (redb), then the chain's `fixed_seeds`, then its `dns_seeds`, then `addr`/`addrv2` messages. The coin's DNS seeds belong to the coin's own network; they are acceptable here, but fixed seeds and the saved book come first.
- **[default]** 8 outbound connections per chain, each from a distinct /16 (IPv4) or /32 (IPv6) netgroup. No inbound connections (dexd does not serve the coin networks).
- Handshake with the protocol version and services from params. Ban scoring for misbehaviour; timeouts on every request.

## Header sync and verification
- Headers are stored in redb (table `headers_<coin>`), from the last checkpoint at or below the wallet's birthday onwards. Do not sync from genesis when a checkpoint exists.
- **PoW chains (LTC):** fully validate linkage, PoW against the target (scrypt), and the difficulty-retarget rule from M0, and follow the most-work chain.
- **PEC (RandomX):** a light client cannot verify RandomX within the memory budget (256 MiB cache). Treat PEC like a PoS chain (checkpoints plus peer agreement) unless the user decides otherwise.
- **PoS chains (RDD, DIVI, and PEC once it adds PoS):** a light client cannot validate stake. Use the trust model the user decided in M0. The **[default]** proposal to put to the user is:
  1. Headers must link back to a hard-coded checkpoint.
  2. Accept a tip only when at least 3 peers from distinct netgroups announce headers on the same chain to that height, and none of the connected peers shows a conflicting chain of equal or greater length beyond the confirmation depth. If they disagree, raise a warning and **pause new swaps** on that coin (existing swaps continue, using the most conservative view).
  3. Use the larger confirmation depth decided in M0.
  4. Check header timestamps against median-time and future-drift rules from the chain's source.
- Reorgs: handle any depth back to the last checkpoint. Emit `ChainEvent::Reorg`, and un-confirm the affected transactions.

## Finding relevant transactions
**M0 found that the live networks differ** (`docs/chains/*.md`, probe of 2026-12-10): LTC peers serve BIP157/158 (25 of 30); DIVI peers serve only BIP37 (14 of 14); **RDD peers serve neither (0 of 18)**; PEC's `pecd` serves neither yet. So the backend supports three strategies, chosen per coin in the chain params and configurable:
1. **CompactFilters** (BIP157/158), preferred where available (LTC).
2. **BlockScan:** download every block from `NODE_NETWORK` peers and match locally. Private, and needs no cooperating peers; costs the chain's full block bandwidth. **Required for RDD and PEC unless filter service appears;** measure the bandwidth per day in M3 and report it.
3. **Bloom** (BIP37), only if the user accepts its privacy cost (DIVI).
The three produce the same `ChainEvent`s, so nothing above `ChainBackend` changes.

**Decided 2026-12-10:** RDD, DIVI and PEC use BlockScan now and **switch to CompactFilters automatically**; bloom filters are not used for any coin.
- Per coin, the backend counts connected peers advertising `NODE_COMPACT_FILTERS`. It switches to filters when at least **3 peers in distinct netgroups** serve them (**[default]**), and falls back to BlockScan if fewer than 2 remain for 10 minutes. It re-evaluates every few minutes and on every peer connect or disconnect.
- Filter data from a single peer is never trusted alone: fetch filter headers from at least 2 peers and compare them (BIP157). If they disagree, ignore filters from the disagreeing peers and keep scanning blocks.
- Switching must lose nothing: before switching, finish scanning to the verified tip; after switching, filter-scan resumes from the last scanned height. Switching back does the same. The scanned height is persisted per coin, so a restart resumes where it left off.
- `coins.status` reports the current strategy (`compact_filters` or `block_scan`) and, for block scan, the bytes downloaded in the last 24 hours.
- Acceptance: a test with `MockBackend` peers that start without filter service, gain it (switch, no missed transaction), and lose it again (fallback, no missed transaction), with a transaction paying a watched script in each phase.
- **BIP157/158** when peers advertise `NODE_COMPACT_FILTERS`: fetch the filter headers and check them against at least 2 peers; match the watched scripts against the filters; download matching blocks; verify the merkle root against the verified header.
- **BIP37 fallback** (only if the user agreed in M0): load a bloom filter with false-positive rate ≥ 0.0005 **[default]**, verify the `merkleblock` partial trees, and rotate the filter as scripts are added.
- A transaction counts as **confirmed** only if it is included in a block whose header is on the verified chain, with the merkle proof checked locally. Mempool-only sightings are marked unconfirmed and never trusted for swap decisions.
- **Spends of watched HTLC outpoints:** to read a secret, scan blocks that match the HTLC script. A claim's scriptSig contains the redeem script, so a filter on the P2SH script, or on the outpoint for BIP37, finds it.

## Fees
**[default]** Use the `default_fee_per_kb` from params, multiplied by a user-configurable factor (`[fees] <coin>_per_kb` in `dexd.toml`). If peers support `feefilter`, raise the fee to at least the peers' floor. Fee estimation from mempool data is out of scope.

## On-chain wallet
- Address discovery: BIP44 gap limit **[default]** 20 on the receive and change chains, plus the swap account (scanned up to the persisted swap counter + 20).
- Store the wallet birthday (creation time) in the meta table on `wallet.create`. For `wallet.restore`, take an optional `birthday` (a date). **Decided 2026-12-10: with no birthday, start from the newest hard-coded checkpoint of each coin, never from genesis or the oldest checkpoint.**
- **That start point can miss older coins, so the wallet must say so.** While a wallet's scan start is a default rather than a date the user gave, `wallet.status`, `wallet.balance` and `coins.list` carry `history_complete: false` and a plain-English warning, e.g. "Your balance only counts coins received since 2026-11-02, because no wallet creation date was given. Older coins will not appear until you rescan from an earlier date." The UI (M6) shows it next to the balance.
- New RPC `wallet.rescan {birthday, coin?}`: rewinds the scan start to an earlier date (using the nearest checkpoint at or before it) and rescans. It only ever lowers the start point, never loses wallet data, and is safe to run while swaps are active (swap watches are unaffected).
- Checkpoints must be refreshed each release (see M7), so the default start stays recent.
- Pending outgoing transactions are kept until they confirm or are replaced by a conflict, and are rebroadcast every **[default]** 10 minutes.

## New RPC methods (document in docs/rpc.md)
| Method | Params | Result |
|---|---|---|
| `coins.list` | – | per coin: `{coin, enabled, network, synced, progress, peers, tip_height, warnings[]}` |
| `coins.status` | `coin` | detailed backend status |
| `wallet.balance` | `coin?` | per coin: `{confirmed, unconfirmed, locked_in_swaps, history_complete, warning?}` as decimal strings plus smallest-unit integers |
| `wallet.rescan` | `birthday, coin?` | starts a rescan from an earlier date; progress via `coins.status` |
| `wallet.new_address` | `coin` | `{address}` (next unused receive address) |
| `wallet.send` | `coin, address, amount, fee_per_kb?, dry_run?` | `{txid, fee, amount}`, or with `dry_run` the fee and change, without broadcasting |
| `wallet.transactions` | `coin, limit?, before?` | list of the wallet's transactions |

`wallet.send` must check the address against the coin and network, refuse to spend coins locked in swaps, and return a plain-English summary (e.g. "Sends 1.5 LTC to Lxyz…, fee 0.0001 LTC").

## Tests (acceptance)
- [ ] Unit: header validation against vectors for each chain (valid chain, bad PoW, bad link, bad retarget, timestamp rules); filter matching (BIP158 test vectors); merkle and partial-merkle verification (the Bitcoin Core vectors adapted).
- [ ] `MockBackend` tests: reorg handling, the conflicting-peer warning that pauses swaps, rebroadcast.
- [ ] Ignored integration tests per coin (needs `LITECOIND`/`REDDCOIND`/…): start 2–3 regtest nodes with filters (or bloom) enabled. dexd syncs headers; receives coins to `wallet.new_address`; `wallet.balance` shows them after N confirmations; `wallet.send` works; a reorg made with `invalidateblock` is handled; the HTLC claim from M2 is seen and its secret extracted.
- [ ] Restore without a birthday starts at the newest checkpoint, reports `history_complete: false` with the warning, and `wallet.rescan` with an earlier date finds coins received before the checkpoint (regtest: fund an address, restore from a later checkpoint, check the balance is missing, rescan, check it appears).
- [ ] A testnet sync run for LTC and RDD, with time-to-sync and bandwidth reported.
- [ ] Idle resource budget, measured and reported: with all enabled chains synced and idle, RSS under **[default]** 60 MB and CPU under 1%.
