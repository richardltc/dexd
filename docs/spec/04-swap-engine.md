# M4 Swap engine (`dex-swap`)

**Prerequisites:** M2 and M3 (at least `MockBackend`; `SpvBackend` for the integration tests).
**Goal:** run an atomic swap between two dexd instances from agreement to completion. Either both sides receive their coins, or each side gets its own coins back. The engine must survive crashes, restarts, reorgs, a counterparty that disappears, and a counterparty that misbehaves.

This is the most safety-critical stage. When in doubt, choose the path that keeps coins refundable, and ask the user.

## Roles

A **maker** published an order; a **taker** accepts it.
- **[default, confirm with the user]** The maker is the **initiator**: it creates the secret, locks first, and has the longer timelock. This protects takers, the active users, from committing coins to an absent maker. The cost: a taker can make a maker lock coins and then walk away. That is limited by the anti-griefing rules below.
- Coin naming: the maker gives coin **A** (amount `amount_a`); the taker gives coin **B** (amount `amount_b`).

| | HTLC_A (on coin A, funded by the maker) | HTLC_B (on coin B, funded by the taker) |
|---|---|---|
| secret_hash | H | H |
| recipient | taker's swap key on A | maker's swap key on B |
| refund | maker's swap key on A | taker's swap key on B |
| locktime | **T1** (longer) | **T2** (shorter) |

The happy path: the maker funds HTLC_A. The taker waits for N_A confirmations, then funds HTLC_B. The maker waits for N_B confirmations, then claims HTLC_B, which reveals the secret. The taker reads the secret from coin B's chain and claims HTLC_A.

## Timelocks and safety margins

All times are Unix seconds, compared against the relevant chain's time (MTP or tip time, per params) **and** the local clock. Always use whichever is more conservative.

- `conf_time(c) = min_confirmations(c) × target_block_secs(c)`.
- **[default]** `T2 = t0 + max(12h, 4 × (conf_time(A) + conf_time(B)))` and `T1 = T2 + max(48h, 4 × conf_time(A))`, where `t0` is the time of acceptance. (Until 0.2.0 the gap was 12h; takers still accept 12h or more. See [10-swap-watchers.md](10-swap-watchers.md).)
- **Taker lock deadline:** the taker funds HTLC_B only if `now_B < T2 − max(6h, 3 × conf_time(B))` and `T1 − T2 ≥ 12h`. Otherwise it aborts; nothing of the taker's is at risk, and the maker refunds after T1.
- **Maker claim deadline:** the maker claims HTLC_B (revealing the secret) only if `now_B < T2 − max(3h, 3 × conf_time(B))`. If it is later than that, the maker **must not reveal** the secret. It refunds HTLC_A after T1 instead, and the taker refunds HTLC_B after T2.
- **Taker claim:** as soon as the secret is seen, even unconfirmed, the taker claims HTLC_A. If the claim has not confirmed after 3 × `target_block_secs(A)`, rebroadcast it with a 50% higher fee rate (re-signed; the taker holds the key). Repeat until it confirms or T1 passes.
- **Refunds:** broadcast as soon as `chain_time ≥ locktime`, and rebroadcast with fee increases on the same schedule. Refunds and claims are **never** dropped once their condition holds.
- Clock-skew guard: if the local clock and the chain time differ by more than 2 hours, pause *new* swaps on that coin and raise a warning. Active swaps continue on the conservative time.

## Identifying transactions
On RDD a third party can change a transaction's `nTime` and so its txid (see shared.md). The engine therefore identifies an HTLC by its **outpoint and script**, and a spend by the **input that spends the outpoint**, never by a remembered txid. When a funding txid changes, the stored outpoint is updated from the chain (and journaled).

## Checks before every irreversible step

Before **locking** (both roles), and before **claiming** (the maker):
1. The counterparty's HTLC output exists, pays the exact P2SH of the agreed `HtlcParams` (rebuild the script and compare; never trust a script supplied by the peer), and its value is ≥ the agreed amount.
2. It has ≥ `min_confirmations` on the verified chain, and the light client has no conflicting-peer warning for that coin.
3. Its locktime and secret hash are exactly the agreed ones; for the counterparty's HTLC, the recipient key is our own derived swap key.
4. The deadline rules above hold.
5. Our own key can sign for the recipient key (check by deriving it).

If any check fails, do not proceed: go to the refund path, and record the reason.

## Messages (sent through the `SwapTransport` trait; M5 carries them over libp2p)

CBOR, `version: 1` (see shared.md). They travel between the authenticated peer identities of the maker and taker.

```
SwapPropose  { swap_id: [u8;32] (taker random), order_id, amount_a, amount_b,
               taker_recipient_pk_a, taker_refund_pk_b }
SwapAccept   { swap_id, secret_hash, maker_refund_pk_a, maker_recipient_pk_b, t1, t2, n_a, n_b }
SwapReject   { swap_id, reason_code: u16, message }
SwapAck      { swap_id }                         // taker verified the terms; maker may lock now
FundingNotice{ swap_id, coin, txid, vout }       // a hint only; each side watches the chain itself
SwapAbort    { swap_id, reason_code, message }   // only valid before the sender has locked funds
```
- Amounts must match the order's price, rounded **in the maker's favour** by at most 1 smallest unit (the maker sets the price). Otherwise the maker rejects.
- A peer that sends a malformed message, or one for an unknown swap, gets a reduced score. It never causes a crash or a state change.
- Messages are **hints**: chain state is the authority. Losing every message after `SwapAck` must still end in completion or refunds.

## State machine (pure; no I/O)

```rust
pub fn step(state: &SwapState, event: &SwapEvent, ctx: &StepContext) -> (SwapState, Vec<SwapAction>);
// StepContext: chain times per coin, local time, params for A and B, our role.
// SwapEvent: MessageReceived, ChainEvent (HTLC seen/confirmed/spent/reorged-out), Tick(now), UserRefundNow, ...
// SwapAction: SendMessage, Broadcast(signed tx), Watch(scripts), ScheduleTick(at), Notify(status change)
```

Maker states: `Accepted` → `Acked` → `FundingA` (signed funding tx persisted) → `WaitingForB` → `ClaimingB` (claim tx persisted *before* broadcast) → `Completed` | `WaitingToRefundA` → `RefundingA` → `Refunded` | `Aborted` (no funds moved).

Taker states: `Proposed` → `WaitingForA` → `FundingB` → `WaitingForSecret` → `ClaimingA` → `Completed` | `WaitingToRefundB` → `RefundingB` → `Refunded` | `Aborted`.

Every state stores: `swap_id`, role, both `HtlcParams`, amounts, `swap_index` per coin, known txids, the reason for the last transition, and a human-readable status (`step_text`, `progress_percent`, `deadline`, `user_action`). M6 shows these to users.

## Persistence and recovery

- redb tables: `swaps` (swap_id → latest state, CBOR) and `swap_journal` ((swap_id, seq) → (event, new state)). **Every** `step` result is committed *before* its actions run. Signed transactions are part of the state.
- Startup: load every unfinished swap, re-subscribe its watches, and re-run its pending actions. Every action is idempotent (rebroadcasting a transaction is harmless; messages carry the swap_id).
- **Second copy:** after each commit, also write `~/.dexd/<network>/swaps/<swap_id>.json` (atomic write, owner-only) holding the swap's public parameters and txids, with no secrets (the secret and keys come from the recovery words). This lets a user, or a future recovery tool, finish a swap if redb is lost.
- **Rescue data on chain [decide with the user; only on chains where M0 found OP_RETURN standard]:** the funding transaction adds an OP_RETURN of at most 80 bytes: `version(1) || ChaCha20(key = HKDF(swap key, "dex/rescue/v1"), nonce = 0)(counterparty_pk(33) || locktime(4) || secret_hash(32))`. With it, the recovery words alone can rebuild the user's **own** HTLC for a refund.
- RPC `swaps.export swap_id` returns the JSON record.

## Anti-griefing (makers)
- **[default]** One active swap per taker peer per maker. Each maker sets a limit on the total value it will lock in unacked or unfunded swaps.
- A taker that sends `SwapAck` but never funds HTLC_B before the lock deadline is locally banned for 7 days, and the maker refunds after T1. A taker can only waste the maker's time; it can never take the maker's coins.

## Node integration and RPC
- `dex-node` runs one task per active swap, which feeds events from `ChainBackend::subscribe`, `SwapTransport` and timers into `step`.
- The wallet must stay unlocked while swaps are active. `wallet.lock` with active swaps is refused, with a plain-English error that lists the swaps (new error code). If dexd restarts with active swaps and a locked wallet, every `wallet.status` and `swaps.list` says urgently that the wallet must be unlocked, with the earliest deadline.
- New RPC methods: `swaps.list`, `swaps.get`, `swaps.refund_now` (forces a refund attempt; refused before the locktime, with a message giving the time), `swaps.export`, and the subscription `swaps.events`. Starting a swap from an order arrives in M5 (`swaps.take`) and M6 (`swap.start`). For M4 tests, expose `dex-node` functions directly.

## Tests (acceptance)
- [ ] **Exhaustive state-machine tests:** a table of (state, event) → expected (state, actions) covering every state and every event, including events that are invalid for the state (no state change).
- [ ] **Property tests:** random event sequences, including reorgs, duplicates, out-of-order messages, delays, and time jumps. Invariants:
  - Neither party ever ends with less than it started with minus fees, unless it received the agreed counter-amount.
  - The maker never broadcasts a claim (revealing the secret) after the maker claim deadline.
  - The taker never funds after the taker lock deadline.
  - Every swap ends in `Completed`, `Refunded` or `Aborted` once both locktimes have passed and the chain keeps moving.
- [ ] **Crash tests** on `MockBackend`: kill and restart the node after every possible commit point in both roles. The swap must always end correctly.
- [ ] **Adversarial tests:** the counterparty funds a wrong amount, a wrong hash, a wrong locktime or a wrong key; never funds; funds late; claims at the last moment; double-spends its funding; sends garbage messages; replays old messages.
- [ ] **Ignored end-to-end test** (needs `LITECOIND` and `REDDCOIND`): two dexd instances on regtest swap LTC↔RDD through the real `SpvBackend`, covering the happy path, the maker disappearing after locking (both refund), the taker disappearing after the secret is revealed (the taker's dexd claims after restart), and a reorg of the funding transactions below the confirmation depth.
- [ ] `docs/protocol.md` documents every message with a hex vector, the timelock formulas, and the rescue OP_RETURN format if it was adopted.

## Did the claim get out? (added 2026-12-23)

"About to send" is saved before a transaction is sent, so it does not say that anyone received it. `SwapState.delivery` does: `No` (it certainly reached nobody), `Maybe` (stopped or cut off while sending) or `Yes` (a peer took it).

- The first locker shows the secret past its claim deadline only if `delivery` is `Yes`, that is, if the secret is already out.
- If the other side's coins are refunded before the claim confirms, the first locker does not stop: it waits for its own refund time. It ends as `Failed` only when its coins were claimed with the secret *and* the other side's were refunded, both in a block.
- If the claim turns out to be in a block after all, or the other side uses the secret, it goes back to claiming.
- After a restart, a transaction that may not have been sent is sent at once if that is still right.
