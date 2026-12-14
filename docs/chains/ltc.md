# Litecoin (LTC)

Source: https://github.com/litecoin-project/litecoin @ `v0.21.5.8` (`ec1b6489a900d09cf5991e220dce089c77a232a2`, 2026-09-09), cloned to `~/src/ref/litecoin`. Surveyed 2026-12-10. (The repo's `v24.x` tags are Bitcoin Core's, not Litecoin releases.)

**Verdict: SWAPPABLE.** Standard Bitcoin scripting, CLTV, CSV and segwit are all active, and most live peers serve compact filters. The HTLC regtest spike **passes** (see "HTLC spike results").

Paths below are relative to `src/` in that checkout.

## Network parameters
| Item | Mainnet | Testnet | Regtest | Source |
|---|---|---|---|---|
| P2P magic | `fbc0b6db` | `fdd2c8f1` | `fabfb5da` | chainparams.cpp:120, 236, 335 |
| Default P2P port | 9333 | 19335 | 19444 | chainparams.cpp:124, 240, 339 |
| Protocol version / min peer | 70017 / 31800 | same | same | version.h:12, 18 |
| DNS seeds | seed-a.litecoin.loshan.co.uk, dnsseed.thrasher.io, dnsseed.litecointools.com, dnsseed.ltcpool.org, dnsseed.koin-project.com | testnet-seed.litecointools.com, seed-b.litecoin.loshan.co.uk, dnsseed-testnet.thrasher.io | none | chainparams.cpp:139-143, 253-255 |
| Fixed seed nodes | present (`chainparamsseeds.h`); count not checked | | none | |
| Genesis hash | `12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2` | `4966625a4b2851d9fdee139e56211a0d88575f59ed816ff5e6a63deb4e3e29a0` | `530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9` | chainparams.cpp:131, 247, 348 |

**Caution:** LTC's mainnet magic (`fbc0b6db`) is identical to ReddCoin's mainnet magic. Ports differ (9333 vs 45444). dexd must only dial a coin's own ports and seeds, and must check that the first header received is that chain's genesis, or ban the peer.

## Addresses and keys
| | Mainnet | Testnet |
|---|---|---|
| P2PKH prefix | 48 (`L…`) | 111 |
| P2SH prefix | **50** (`M…`, written by litecoind v0.21.5.5) and 5 (`3…`, older, still valid; line 146-147) | **58** (`Q…`, written by the daemon) and 196 (still valid) |
| WIF prefix | 176 | 239 |
| Bech32 HRP | `ltc` | `tltc` (regtest HRP: unverified) |
| MWEB HRP | `ltcmweb` | `tmweb` |
| BIP44 coin type | 2 (SLIP-44; **unverified here**, recall from the registry) | 1 |
| Decimals | 8 (`COIN`; unverified in this checkout) | |

Source: chainparams.cpp:145-153, 257-265.

## Transactions
- **Serialization:** Bitcoin's, with segwit marker/flag. No `nTime`. MWEB adds an extension block to blocks and a "HogEx" transaction at the end of each block that carries MWEB data; ordinary transactions are unchanged. A client that does not advertise `NODE_MWEB` should be sent blocks without the extension (**unverified**; to check in M3).
- **Sighash:** legacy (Bitcoin) algorithm for P2SH/P2PKH inputs; BIP143 for segwit inputs.
- **Standardness:** same policy flags as Bitcoin Core v0.21. HTLC script shape of shared.md is a standard P2SH redeem script (**spike pending**).
- **Activation heights (mainnet):** BIP65 CLTV at 918684; CSV (BIP68/112/**113**) and Segwit both at 1201536 (chainparams.cpp:80-83). So timelocks compare against **median time past**.
- **Fees:** `DEFAULT_MIN_RELAY_TX_FEE` = 1000 sat/kB (validation.h:56); `DUST_RELAY_TX_FEE` = 30 000 sat/kB (policy.h:52); incremental relay fee 1000.
- RBF: Bitcoin Core v0.21 semantics (BIP125); **not verified** on LTC mainnet policy.

## Blocks and headers
- **Header:** 80 bytes, Bitcoin layout. PoW hash is `scrypt_1024_1_1_256` of the header (primitives/block.cpp:22); the block id is, as in Bitcoin, expected to be SHA-256d of the header (**verify with vectors in M2**).
- **Spacing:** 150 s (`nPowTargetSpacing`, chainparams.cpp:87). Retarget as Bitcoin, window sized for 150 s blocks. Exact parameters to copy in M3 from `consensus` block (chainparams.cpp:84-92).
- **Light-client verification:** PoW can be fully checked by a light client (scrypt is cheap per header: 128 KiB of memory).
- **Swap confirmations: 6** (about 15 minutes at 150 s). Decided 2026-12-10.
- **Checkpoints:** the repo's list (chainparams.cpp:162+) ends at low heights (161 500 in the lines read). Recent candidate fetched 2026-12-10: see `docs/decisions.md` (Mainnet checkpoint candidates).

## Light-client support on the live network
Probe of 30 peers from the DNS seeds, 2026-12-10, handshake only (`tools/spikes/results/ltc-peers.json`):

| Service | Peers |
|---|---|
| NODE_NETWORK | 30/30 |
| NODE_WITNESS | 30/30 |
| **NODE_COMPACT_FILTERS (BIP157/158)** | **25/30 (83%)** |
| NODE_BLOOM (BIP37) | 1/30 (3%) |
| NODE_NETWORK_LIMITED | 29/30 |
| NODE_MWEB | 29/30 |
| NODE_MWEB_LIGHT_CLIENT | 25/30 |

Protocol versions seen: 70015, 70016, 70017. User agents: `/LitecoinCore:0.21.2.1/` through `0.21.5.8/`. Core defaults: `-peerblockfilters` true but only when `-blockfilterindex` is on; `-peerbloomfilters` false (net_processing.h:30-31).

BIP157/158 is therefore the right approach for LTC; BIP37 is not needed.

## HTLC spike results
**Run: 18/18 checks pass** against `litecoind` v0.21.5.5 (the build in `~/.boxwallet`; the survey read v0.21.5.8).
Reproduce: `tools/spikes/htlc_spike.py ltc`; vectors (raw hex of funding, claim and refund transactions) in `tools/spikes/ltc/vectors.json`. Run 2026-12-10 on an isolated regtest node (scratch datadir, no peers).

- P2SH funding of the shared.md redeem script (118 bytes) is **standard**, and mined.
- Wrong secret rejected; a 31-byte secret whose SHA256 matches is rejected (`OP_SIZE 32` works).
- Claim with the right secret accepted and confirmed; the secret is readable from the on-chain scriptSig.
- Refund before the locktime: `non-final`. Refund after: accepted and confirmed. **The locktime clock is median time past** (the test moved it with `setmocktime` plus 12 blocks).
- CLTV is **consensus**, not just relay policy: a *block* built with `generateblock` containing a refund with a too-low `nLockTime`, or a final `nSequence`, is refused, while the same path accepts the correct refund. (The mempool label `non-mandatory-script-verify-flag` only means "not in the minimum mandatory set"; it is not evidence either way.)
- Regtest needs `-vbparams=mweb:-2:-2`, or mined blocks carry an MWEB HogEx transaction the spike cannot build. Mainnet is unaffected.
- **Not tested:** minimum relay fee and dust limit (the spike pays a fixed generous fee); read them from the code in M2.

## Risks and caveats
1. MWEB: the light client must tolerate MWEB blocks and HogEx transactions without panicking, and must never treat MWEB outputs as spendable.
2. Same magic as RDD (see above).
3. The `v24.x` tags in the LTC repo are Bitcoin's: take versions only from `v0.21.x`.
4. A Segwit/P2WSH HTLC would be possible on LTC, but shared.md uses P2SH everywhere except where the chain has no P2SH (PEC).
