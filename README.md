# dexd

A small, fast, peer-to-peer exchange for swapping coins directly with other people. No exchange in the middle, no account, no one holding your coins.

dexd swaps **Bitcoin (BTC), Litecoin (LTC), ReddCoin (RDD) and Divi (DIVI)** with atomic swaps: either both sides are paid, or each side gets its own coins back. dexd instances find each other with no central servers, share an order book, and keep your coins in a wallet that stays on your computer.

> **Early testing.** dexd completes swaps end to end in testing, but it is young. Start with small amounts, keep your recovery words safe, and read "Status" below.

## What you get
- **One program, nothing else to install.** It has its own wallet and its own light client, so you do not need a full node for any coin.
- **A web page built in.** Run dexd and your browser opens on it: create a wallet, see your balances, make or take offers, follow each swap step by step.
- **Plain English.** Errors say what went wrong and what to do next.
- **Open to other front ends.** Everything dexd does is available over JSON-RPC, so anyone can write their own screen or script ([`docs/rpc.md`](docs/rpc.md)).

## A look at it
These screenshots are from a test network (note the "regtest (test coins)" tag at the top) with demonstration balances and offers, not real money.

**Markets:** offers for a pair, the price of finished swaps, and the form to make your own.

![The Markets page showing the LTC / RDD pair with a price chart, sell and buy offers, and the Make an offer form](docs/images/markets.png)

**Your swap, step by step:** what is done, what dexd is waiting for, and how many confirmations each side has.

![A swap in progress: five steps, with the first two done and confirmations counting on the third](docs/images/swap.png)

**Wallet:** your four coins, each with its state and a Receive and Send button.

![The Wallet page with BTC, LTC, RDD and DIVI balances, all up to date](docs/images/wallet.png)

It works on a phone too: <img src="docs/images/swap-phone.png" alt="The swap page on a phone" width="260" align="top">

## Safety
- **Your coins are never held by anyone else.** Keys are made from your recovery words and stay on your computer.
- **A swap cannot half-complete.** If the other side disappears, you get your own coins back when the time lock runs out. dexd saves each step to disk before it acts, so a swap carries on after a restart.
- **Keep dexd running during a swap.** Your refund is automatic, but dexd has to be running to make it. The swap page tells you what it is waiting for.
- **Write your recovery words on paper** and check them when dexd asks. Nobody, including this project, can recover your coins without them.
- **Offers have a minimum size**, so network fees never swallow more than a tenth of a trade.

## Get started
1. Download the file for your computer from the [latest release](https://github.com/richardltc/dexd/releases/latest):

   | Computer | File |
   |---|---|
   | Linux (64-bit, any distribution) | `dexd-<version>-linux-x86_64` |
   | Windows 10 or 11 | `dexd-<version>-windows-x86_64.exe` |
   | Mac, Apple chip | `dexd-<version>-macos-aarch64` |
   | Mac, Intel | `dexd-<version>-macos-x86_64` |

   `SHA256SUMS` and its signature `SHA256SUMS.sig` are beside them if you want to check the download.
2. Run it (on Linux and Mac: `chmod +x dexd-*` first). Leave the window open.
3. Your browser opens on the dexd page. Create a wallet, write down the recovery words, and confirm three of them.
4. Use **Receive** on the Wallet page to get an address for a coin, then trade on **Markets**.

If no browser opens, run `dex-cli ui` (the command-line helper in the same release) in another window. dexd keeps its data in `~/.dexd` (the equivalent folder on Windows) and updates itself only when you press Install on the page. The full walk-through is in [`docs/ui-guide.md`](docs/ui-guide.md).

## Status
- **Linux and Windows** programs have been run on real machines and work. Windows will warn about an unsigned program the first time (SmartScreen).
- **Mac** programs are built and checked, but have not yet been run on a real Mac by the project. macOS Gatekeeper will ask you to confirm, because the program is not notarised.
- **Updates** are signed. dexd checks every update against the project's public key before installing it.
- The coins above are the first set. More can be added.

## For developers
```
cargo build --release          # dexd and dex-cli
cargo test --workspace         # all tests
target/release/dexd --datadir /tmp/d --network regtest
target/release/dex-cli --datadir /tmp/d wallet.status
```
- Layout, rules and conventions: [`CLAUDE.md`](CLAUDE.md). Plan and build specs: [`docs/plan.md`](docs/plan.md), [`docs/spec/`](docs/spec/). Decisions with dates: [`docs/decisions.md`](docs/decisions.md).
- The swap protocol: [`docs/protocol.md`](docs/protocol.md). The JSON-RPC methods: [`docs/rpc.md`](docs/rpc.md) (machine-readable: [`docs/rpc.json`](docs/rpc.json)).
- Building the release programs: [`docs/building.md`](docs/building.md). Running a public master node: [`docs/master-node.md`](docs/master-node.md).

## Licence
MIT. See [`LICENSE`](LICENSE).
