# M7 Hardening and Linux release

**Prerequisites:** M6.
**Goal:** a single static Linux x86_64 binary (`dexd`, plus `dex-cli`) that is safe to put in front of real users with real coins.

## Static build
- The user installs rustup alongside the Fedora toolchain (ask them; don't do it for them) and adds `x86_64-unknown-linux-musl`.
- Build with `cargo build --release --target x86_64-unknown-linux-musl`. Use a faster allocator (e.g. `mimalloc`) only if a measurement shows musl's allocator costs more than 10% in a benchmark.
- Check that `ldd` reports "not a dynamic executable", and that the binary runs on a clean, minimal Linux (a container image without glibc dev packages).
- Size budget **[default]**: `dexd` < 15 MB including the web UI. Report the size by crate (`cargo bloat` if available) if over budget.

## Fuzzing (cargo-fuzz; needs the nightly toolchain from rustup)
Each target runs for at least 30 minutes with no crashes; keep the corpora under `fuzz/corpus/`:
- `Tx::deserialize` for each chain format
- HTLC `parse_redeem_script` and `extract_secret`
- P2P coin messages (headers, merkleblock, cfilter)
- dex wire messages (CBOR) and order validation
- the swap state machine (`step` with arbitrary event sequences; checks the M4 invariants)
- the keystore file parser
- the RPC parameter parsing for amounts and addresses

## Security review
- Run `/security-review`. Check: secrets in logs (grep all log statements); `Debug` derives on secret-bearing types; every `unwrap`/`expect` outside tests; file permissions in `~/.dexd`; RPC exposure; DoS limits on every network input.
- `cargo audit` and `cargo deny` (licences must be MIT/Apache-compatible) on the dependency tree, if the user installs them.
- Threat-model write-up in `docs/security.md`: what dexd protects against, what it does not (e.g. a compromised OS user, and a user offline past both timelocks), and what users must do.

## Testnet trial
- At least 50 swaps on testnet across every enabled pair, between dexd instances on at least 3 different hosts and networks (one behind NAT), including forced crashes and an offline counterparty. Report the success and refund counts, times, and any stuck swap (there must be none).

## Release blockers (check with the user)
- [ ] Hard-coded P2P seed nodes supplied by the user (several operators).
- [ ] Mainnet checkpoints refreshed for every enabled chain (they set where a restore without a birthday starts, so keep them recent).
- [ ] The user has reviewed `docs/security.md` and the user-facing texts.
- [ ] Version number and changelog.

## Later (not this stage)
aarch64 Linux, macOS and Windows binaries; peer watchtowers; P2WSH HTLCs on LTC (PEC already uses them); fee estimation from mempool data.
