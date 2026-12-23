# CLAUDE.md

Guidance for Claude Code when working in this repository.

## Project

**dexd** is a peer-to-peer decentralized exchange (DEX) daemon in Rust. dexd instances find each other with no central servers, share an order book, and swap coins with HTLC atomic swaps (hash- and time-locked contracts). It is driven only through a JSON-RPC interface, so anyone can write a front end. `dex-cli` is the command-line client.

The full plan and milestones are in `docs/plan.md`. **The build specification for each stage is in `docs/spec/`** (start with `docs/spec/README.md`); decisions, with dates, are in `docs/decisions.md`. Do not invent values for open questions: flag them, propose options, and record what the user decides in `docs/decisions.md`.

First coins: Litecoin (LTC), Pectara (PEC, `../pectara`), ReddCoin (RDD, `../reddcoin`), Divi (DIVI); Bitcoin (BTC) added 2026-12-11. The local sibling repos are read-only references.

## Requirements (non-negotiable)

- **Users can never lose coins.** Either both sides of a swap are paid, or each side gets its own coins back. Every swap state change and every signed transaction is saved durably *before* it is broadcast; swaps resume after a restart.
- **Protect funds and secrets.** Amounts are integers in the smallest unit, never floats. Secrets (recovery words, keys, passwords) are zeroized after use and never logged or sent over the network. The wallet file is owner-only, written atomically, and never overwritten. Only vetted cryptography. When input is ambiguous, refuse rather than guess.
- **Small, fast, efficient.** Choose small dependencies (`default-features = false`). Watch binary size, idle memory and startup time.
- **No central servers.** Everything stays peer-to-peer. DNS seeds are one optional bootstrap source among several, never required.
- **As easy as possible to use.** Safe defaults for every setting; zero setup on first run; errors carry a stable code, a plain-English message and a suggested fix (`dex_types::ErrorCode::hint`); a high-level RPC path for every feature.
- **Peers find each other efficiently.** See "Fast, efficient peer discovery" in `docs/plan.md`.
- **One single binary per platform.** Linux (x86_64, static musl) first; keep code portable, with OS-specific code behind `cfg`.

## Layout

```
crates/dex-types   error codes (stable, public API), shared constants
crates/dex-chain   chain rules, pure code: params, transactions, addresses, HTLC, coin selection (BTC, LTC, RDD and DIVI so far)
crates/dex-wallet  BIP39/BIP32 HD wallet, per-coin keys, encrypted keystore (argon2id + XChaCha20-Poly1305), safe file writes
crates/dex-store   redb database (meta table so far)
crates/dex-node    shared daemon state and operations (wallet slot, status, shutdown); no RPC code
crates/dex-spv    light client (M3, in progress): wire protocol, headers, blocks, peer connection, ChainBackend trait
crates/dex-net     peer network (M5, in progress): libp2p connections between dexd instances, acknowledged messages, persistent identity
crates/dex-swap    swap engine (M4): pure state machine (`machine`), timelock rules, CBOR messages, executor over `ChainBackend` and a wallet trait
crates/dex-testnodes  test helper that runs real coin daemons on regtest
crates/dex-rpc     jsonrpsee server, bearer-token auth middleware, maps methods onto dex-node, minimal blocking client
bins/dexd          the daemon: data folder (~/.dexd), dexd.toml, rpc.cookie, logging, shutdown
bins/dex-cli       command-line client (name=value params, hidden prompts for passwords and words)
bins/dex-gateway   public non-custodial gateway for mobile clients (M8: script indexer, watchtower, relay)
crates/dex-mobile  Rust core for the Flutter mobile app: runs a whole dexd (`peers`), the app's only wallet (`swaps` is what the app can ask)
mobile/            Flutter Android-first mobile app (M8.3)
```

## Commands

```
cargo build                    # debug (crypto crates are optimised even in debug, see Cargo.toml)
cargo test --workspace         # all tests
LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind DIVID=~/.boxwallet/divid cargo test -p dex-wallet --test regtest -- --ignored --test-threads=1   # real-node tests
cargo build --release          # LTO, stripped, panic=abort
target/debug/dexd --datadir /tmp/d --rpc-listen 127.0.0.1:17650
target/debug/dex-cli --datadir /tmp/d --rpc 127.0.0.1:17650 wallet.status
```

The toolchain is Fedora's `rust` + `cargo` (no clippy installed). The musl target for static release builds needs rustup later.

## Conventions

- RPC method names are `namespace.method`. New error codes are only ever added, never renumbered. Document every method in `docs/rpc.md`.
- The swap state machine (later) stays pure: all I/O goes through traits, so it can be tested deterministically.
- Every key-derivation or script change needs official test vectors.
- This folder is not a git repository yet: do not commit, push or publish unless the user asks.
