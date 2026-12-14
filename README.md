# dexd

A small, fast, peer-to-peer decentralized exchange daemon. dexd instances find each other with no central servers and swap coins using atomic swaps: either both sides are paid, or both get their coins back. Front ends drive dexd over JSON-RPC (`docs/rpc.md`).

Status: Milestone 1 (wallet, storage, RPC, CLI). No trading yet. See `docs/plan.md`.

```
cargo build --release
target/release/dexd                       # first run creates ~/.dexd
target/release/dex-cli wallet.create      # asks for a password, shows your recovery words
target/release/dex-cli node.methods
```
