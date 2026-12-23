# dexd build specification

This folder tells an implementing agent exactly what to build at each stage. Give the agent **this file, `CLAUDE.md`, and the file for the stage being built**. Each stage file lists its prerequisites, its scope, the interfaces to build, the safety rules, the tests, and what "done" means.

| Stage | File | Depends on | Status |
|---|---|---|---|
| M1 Foundation: wallet, store, RPC, CLI | [01-foundation.md](01-foundation.md) | none | **Done** (baseline) |
| M0 Chain survey | [00-chain-survey.md](00-chain-survey.md) | none | **Nearly done 2026-12-10:** chain files, live peer probe and HTLC regtest spikes (all four pass) written. Checkpoint candidates fetched and DIVI coin type decided (301). One decision left: the PEC coin type and registry symbol (development uses 1 until then). **Close that, or defer it explicitly, before M2.** |
| M2 Chain layer (`dex-chain`) and `dex-node` refactor | [02-chain.md](02-chain.md) | M0, M1 | **LTC, RDD and DIVI done 2026-12-10**: `dex-types`, `dex-chain` (params, transactions, addresses, HTLC, coin selection), wallet key helpers with independent BIP44 vectors, `dex-node` refactor, network selection, and real-node regtest tests (LTC, RDD and DIVI fund, claim and refund). **PEC, chain layer done 2026-12-12 (testnet and regtest):** parameters, segwit-only addresses, BIP143, P2WPKH payments and the P2WSH contract, rebuilt byte for byte from pecd 0.6.5's accepted transactions. **Left for PEC:** wallet keys, light client, swap wiring, a test against a real `pecd`, and mainnet once it launches. |
| M3 Light client (`dex-spv`) and on-chain wallet | [03-light-client.md](03-light-client.md) | M2 | In progress: wire protocol, headers, blocks, peer connection, `ChainBackend` trait and real-node peer tests (LTC, RDD, DIVI) done 2026-12-10. Header chain with validation and reorgs done (LTC scrypt PoW and retarget, median-time and future-drift rules, most work or longest chain). Multi-peer sync (8 peers in distinct netgroups, PoS quorum of 3, swap pause on deep disagreement) and `coins.list` done; live-tested on mainnet. Block scan, wallet tracking, `wallet.new_address` and `wallet.balance` done (real-node tests: coins found, immature coinbases, spend and change, reorg). `wallet.send` (with dry run, saved-before-broadcast, reserved coins, 10-minute rebroadcast) and `wallet.transactions` done. `ChainBackend` implemented for the live light client (`SpvBackend`) and an in-memory `MockBackend` (feature `testing`) with mining, reorgs, delayed/dropped broadcasts and chain time done. Left: `wallet.rescan`, mempool, header storage in redb, filters, wallet tracking, RPC, `MockBackend` |
| M4 Swap engine (`dex-swap`) | [04-swap-engine.md](04-swap-engine.md) | M2, M3 | In progress: pure state machine, timelock rules, CBOR messages, redb `swaps` and `swap_journal`, executor, node wiring and `swaps.*` RPC done 2026-12-10. Tested with an exhaustive scenario set, a random-failure property test, restart-before-every-step tests on `MockBackend`, and a real LTC to RDD swap between two nodes on regtest daemons. Left: JSON second copy, `swaps.export`, `swaps.events`, the adversarial message tests, a swap resumed after a real daemon restart |
| M5 Peer network and order book (`dex-net`) | [05-network.md](05-network.md) | M1 (can run in parallel with M2–M4) | In progress: encrypted peer connections (libp2p TCP, Noise, Yamux) with a persistent identity, network-scoped protocols, acknowledged message delivery with reconnect, `net.info` and `net.connect`, and swap messages routed to the right swap from the right peer. A real LTC to RDD swap runs between two nodes over it. Left: discovery, order book, QUIC, NAT traversal, scoring and bans, `net.peers`, the in-process simulation |
| M6 Ease-of-use layer and web UI | [06-ease-of-use.md](06-ease-of-use.md) | M4, M5 | To do |
| M7 Hardening and Linux release | [07-release.md](07-release.md) | M6 | To do |
| M8 Mobile app and public gateway | [08-mobile-gateway.md](08-mobile-gateway.md) | M4, M5, M6 | Spec written 2026-12-19 |
| Swaps on the phone | [09-phone-swaps.md](09-phone-swaps.md) | swap watchers | Stages 1 and 2 of 5 (the taker locks first; the engine in the app) built 2026-12-23, test coins only |
| Swap watchers (desktop) | [10-swap-watchers.md](10-swap-watchers.md) | M4, M5 | Built 2026-12-23, test coins only |

M0 is numbered first, but M1 was built first because it needs no chain facts.

Shared definitions (coins, amounts, networks, the HTLC, the wire format) are in [shared.md](shared.md). Every stage uses them.

## Rules for every stage

### Ground truth and decisions
1. **Never invent chain facts.** Values such as magic bytes, address prefixes, ports, activation heights, fee rules and checkpoints come only from `docs/chains/<coin>.md`, which M0 writes. If a value is missing or marked *unverified*, stop and ask the user. Do not guess.
2. **Record decisions.** When a stage file says "decide", or you have to choose something the spec doesn't cover, propose options to the user. Then record their choice, with the date, in `docs/decisions.md`. Choices marked **[default]** in this spec may be implemented as written, but list them in your final report.
3. **Do not change public contracts silently.** That covers RPC method names and shapes, error codes, wire messages, the on-disk formats (`wallet.dexw` and redb tables) and the HTLC script. If a change is needed, bump the version as the relevant file describes and record it in `docs/decisions.md`.

### Safety (from CLAUDE.md; these override everything else)
- Users must never lose coins. If a swap step could leave coins stuck or claimable by the other side, it is a bug, however unlikely.
- Persist before you act: durably commit a state change, or a signed transaction, to redb *before* broadcasting it or sending a message about it.
- No floats for amounts or prices. Use `u64` in the smallest unit, `u128` for intermediate products, and explicit rounding that never favours the local user at the counterparty's expense. (Where the spec says to round in the user's favour, as for quotes, that rule wins.)
- Zeroize secrets (keys, swap secrets, passwords, recovery words) and never log them. `Debug` implementations must redact them.
- Never use `unwrap`, `expect` or `panic!` on data from the network, a chain, RPC, or disk. They are allowed only for true invariants, and need a comment saying why the invariant holds.

### Code
- Rust 2024 edition and the existing workspace layout. Add new crates under `crates/`. Use workspace dependencies with `default-features = false`, and justify each new dependency in the PR or report: what it does, and its rough size cost.
- The toolchain is Fedora's `rust` 1.100 and `cargo`. Clippy isn't installed. If the user installs it (`sudo dnf install clippy`), keep `cargo clippy --workspace` warning-free.
- `cargo build --workspace` must finish with **no warnings**, and `cargo test --workspace` must pass.
- Keep the code portable: no Linux-only APIs outside `#[cfg(unix)]` or `#[cfg(target_os = "linux")]` blocks that have a fallback.
- Tests that need external binaries (`litecoind`, `reddcoind`, `divid`, `pecd`) read the binary's path from an environment variable (`LITECOIND`, `REDDCOIND`, `DIVID`, `PECD`). They are `#[ignore]`d by default and run with `cargo test -- --ignored`. When the variable is unset they print a skip message; they never fail for that reason alone.

### Documentation
- Every new RPC method goes into `docs/rpc.md`, and from M6 also into `docs/rpc.json`, with its parameters, result and error codes.
- Every wire message goes into `docs/protocol.md`.
- Update `CLAUDE.md`'s "Layout" section when you add a crate.

### Definition of done (every stage)
1. All scope items are built, and every acceptance test in the stage file passes.
2. There are no build warnings and all tests pass. External-binary tests were run, if the binaries are available, and their results are reported.
3. The docs are updated, and decisions are recorded.
4. A final report to the user lists: what was built; every **[default]** choice taken; open questions; anything skipped, and why.
5. Nothing is committed or pushed unless the user asks. The folder is not a git repository yet.

## Handing a stage to an agent

Paste this, replacing `<NN-stage>`:

> Build stage `<NN-stage>` of dexd in this repository. Read `CLAUDE.md`, `docs/spec/README.md`, `docs/spec/shared.md` and `docs/spec/<NN-stage>.md` first, then the existing code. Follow the spec exactly. Where it says "decide" or "ask the user", or where a chain fact is missing from `docs/chains/`, stop and ask me rather than guessing. When done, meet the definition of done in `docs/spec/README.md` and give me the final report it describes.

Hand over one stage at a time, and review each final report before starting the next stage. M5 can run alongside M3 and M4 once the `SwapTransport` trait is agreed.

## Decisions you will be asked for (collected here so you can prepare)

| Stage | Question |
|---|---|
| M0 | Which coins are enabled in the first release; the light-client trust model and confirmation count for each PoS chain; whether BIP37 (bloom filters, a privacy cost) is acceptable as a fallback; whether `pecd` needs changes (CLTV, filter serving) |
| M2 | PEC's BIP44 coin type |
| M4 | Maker as initiator (the proposed default); whether to add the rescue OP_RETURN to funding transactions |
| M5 | Hosts for the hard-coded seed nodes and the optional DNS seeds |
| M6 | Whether a confirmed backup is required before the first swap (the proposed default) |
| M7 | Installing rustup, nightly and the audit tools; release version; review of the security write-up |
