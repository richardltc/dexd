# M1 Foundation (done: the baseline for later stages)

This stage is already built. The file describes what exists, so later stages build on it rather than redo it.

## What exists

| Crate | Contents |
|---|---|
| `dex-types` | `ErrorCode` (stable codes with a `hint()`), `DexError`, `DEFAULT_RPC_PORT` = 7650, `DEFAULT_P2P_PORT` = 7651, `VERSION`, `default_datadir()` → `~/.dexd` |
| `dex-wallet` | `Wallet` (BIP39 12/24 words, no BIP39 passphrase, `derive(path)`, `bip44_path(..)`, redacted `Debug`); `Keystore` (`wallet.dexw`: argon2id + XChaCha20-Poly1305, header authenticated, NFKD passwords of at least 8 characters, never overwritten); `fsutil::{write_new_file, open_owner_only, create_private_dir}` |
| `dex-store` | `Store` over redb: `meta` table, `get_meta/set_meta/get_flag/set_flag`, `SCHEMA_VERSION = 1` (refuses unknown versions) |
| `dex-rpc` | jsonrpsee server, bearer-token `AuthLayer`, `Node` (shared state, wallet slot with unlock timeout and generation counter), `wallet.*` and `node.*` methods, blocking `client::call` |
| `dexd` | Data folder, `dexd.toml` (written on first run; unknown keys rejected), single-instance `.lock`, fresh `rpc.cookie` each start, refuses non-loopback RPC unless `allow_remote`, logs to stderr, clean shutdown on SIGINT/SIGTERM/`node.stop` |
| `dex-cli` | `dex-cli [--datadir] [--rpc] METHOD name=value...`; hidden prompts for passwords and words |

RPC methods are listed in `docs/rpc.md`. Tests: `cargo test --workspace` runs 21 tests, including the BIP39/BIP44 vectors and HTTP end-to-end wallet flows.

## Known follow-ups that later stages own
- `Node` lives in `dex-rpc`. M2 moves it into a new `dex-node` crate (see [02-chain.md](02-chain.md)).
- `dex-store` has only the `meta` table. Each stage adds its own tables and bumps `SCHEMA_VERSION` with a migration.
- Network selection (`Network`, per-network subfolders) is added in M2.
- The binary is not yet static. M7 does that.
