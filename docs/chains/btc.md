# Bitcoin (BTC)

Added 2026-12-11. Unlike the other chain files there is no source checkout of the coin's code here (the sibling repos hold LTC-like and RDD code, not Bitcoin Core), so **every value below was written from memory of Bitcoin Core's `chainparams.cpp` and then checked against something other than that memory**. The "Checked how" column says what. Later the same day it was also run against a real Bitcoin Core node: see "Verified against Bitcoin Core".

**Verdict: SWAPPABLE in principle.** Bitcoin's script is what Litecoin's is: CLTV, `OP_SIZE`, `OP_SHA256` and P2SH are all standard, so the HTLC in `docs/spec/shared.md` is used unchanged, wrapped in P2SH like LTC, RDD and DIVI. The risk is fees (below), not scripts.

## Network parameters
| Item | Mainnet | Regtest | Checked how |
|---|---|---|---|
| P2P magic | `f9beb4d9` | `fabfb5da` | mainnet: live handshakes with 12 peers and a full header sync; regtest: not checked (same value as LTC's regtest, which is verified) |
| Default port | 8333 | 18444 | mainnet: the DNS seeds' peers answer there; regtest: not checked |
| Protocol version | 70016 | | live peers report 70016 |
| DNS seeds | seed.bitcoin.sipa.be, dnsseed.bluematt.me, dnsseed.bitcoin.dashjr-list-of-p2p-nodes.us, seed.bitcoin.jonasschnelli.ch, seed.btc.petertodd.net, seed.bitcoin.sprovoost.nl, dnsseed.emzy.de, seed.bitcoin.wiz.biz | none | all eight resolve to 18-29 addresses each (2026-12-11) |
| Genesis hash | `000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f` | `0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206` | both rebuilt from their header fields (time, bits, nonce, merkle root) in `pow.rs` tests; mainnet also reached by a real sync from genesis |
| Checkpoint | 979450 `0000000000000000000058b80be3b92cea8b110fa432bbaf543d2614ffe1096d` (CANDIDATE) | none | 11 of 12 peers in 11 netgroups (`tools/spikes/fetch_checkpoints.py btc`), and blockstream.info and mempool.space |
| Testnet | not supported (no parameters) | | Testnet3 is being retired and testnet4 differs; add one when needed |

## Addresses and keys
| | Mainnet | Regtest | Checked how |
|---|---|---|---|
| P2PKH prefix | 0 (`1…`) | 111 | BIP44 vector `1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA` from the "abandon … about" words; the published `1BvBMSEY…` example |
| P2SH prefix | 5 (`3…`) | 196 | the published `3J98t1Wp…` example |
| WIF prefix | 128 | 239 | not checked by a test |
| Bech32 HRP | `bc` | `bcrt` | BIP173's own vectors for `bc` and `bcrt` |
| BIP44 coin type | 0 | 1 | the BIP44 vector above |
| Decimals | 8 | | |

dexd's wallet uses P2PKH receive addresses on every coin, as before.

## Consensus and policy
- **Proof of work:** double SHA-256 of the 80-byte header. **Retarget:** every 2016 blocks, target 600 s a block, limited to a quarter or four times. Bitcoin's version measures **2015** block gaps per window (Litecoin fixed that off-by-one; Bitcoin never did) and has no overflow shift. `PowAlgo::Sha256d` selects this. Checked with four real cases from Bitcoin Core's own `pow_tests.cpp`, and by syncing all 979,649 headers from genesis on 2026-12-11 (31 s, 8 peers, nothing refused).
- **Timelocks** compare with the median time past (BIP113), as on LTC.
- **Blocks and transactions:** transactions are the Bitcoin layout with the segwit marker, so `TxFormat::BitcoinSegwit` is right. Four real, busy blocks (18,177 transactions with segwit and taproot ones) parsed and matched their merkle roots (`crates/dex-spv/examples/block_check.rs`). dexd asks peers for blocks without witness data, so the HTLC claim (a P2SH input, whose unlock script is not witness data) still shows the secret.
- **Fees:** relay minimum 1000 sat/kB (1 sat/vB); dust relay 3000 sat/kB, which gives the well-known 546 sat dust limit (tested); default fee 20 000 sat/kB = 20 sat/vB (DEFAULT, not derived). Coinbase maturity 100. Confirmations before a swap step counts: 6 (PROPOSED).

## Fees: fixed rate plus bumping
dexd pays a **fixed** rate on swap transactions. Bitcoin's fee market can sit far above any fixed rate for hours or days. If the claim of a swap is not mined before the other side's refund time, the claimer can lose the swap. dexd now raises a stuck claim or refund (see `docs/decisions.md`, "Fee bumping": +50% every three blocks, replaceable spends, capped at half the contract), but it does not read the current fee level (no coin does), so a first version can still start too low. **BTC is on by default** like the other coins (decision 2026-12-11) (`enabled = ["BTC", ...]` in `dexd.toml`), and the user can set the rate with `[coins.fee_per_kb]`. The setting is refused if it is below the relay minimum or more than 1000 times it.

## Verified against Bitcoin Core (2026-12-11)
Bitcoin Core **v32.1.0** (official `x86_64-linux-gnu` release, SHA-256 checked against the release's `SHA256SUMS`, which carries 8 valid signatures from Bitcoin Core builders; their keys came from the `guix.sigs` repository, a different origin from bitcoincore.org) on regtest:
- `dex-wallet` test `btc_fund_claim_and_refund_on_regtest`: dexd's wallet-built funding transaction, an HTLC claim with the secret, an early refund (refused as non-final) and a later refund (confirmed) are all accepted by the node.
- `dex-spv` test `btc_peer_against_a_real_node`: the light client handshakes with the regtest magic, syncs headers, reads blocks, broadcasts and sees confirmations.
- `dex-node` tests `swap_btc`: a complete swap with real Bitcoin Core and Litecoin Core, in both directions (Bitcoin as the coin locked first, and as the coin locked second); both sides ended `completed` and received the other coin less the claim fee.
Run them with `BITCOIND=/path/to/bitcoind` (and `LITECOIND` for the swaps), see the test files.

## Not verified yet
- Regtest's port (18444) is not exercised by any test (the tests choose their own ports); the magic is.
- Fee bumping exists and replaces a stuck spend on real Bitcoin Core (regtest); no test covers a real fee spike.
- Wallet restore: like every coin, a restore without a birthday starts at the checkpoint (979450), so older Bitcoin held by the words is not counted until `wallet.rescan` exists.
- Testnet is not supported.
