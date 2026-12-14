# Divi (DIVI)

Source: https://github.com/DiviProject/Divi @ `v3.0.0` (`9e2f76c4408380e72f6e369fff3882ed13667a42`, 2023-07-06; this is the newest release tag and the newest commit on the default branch), cloned to `~/src/ref/divi`. Surveyed 2026-12-10. Live peers all run `DIVI Core: 3.0.0.0`.

**Verdict: SWAPPABLE WITH CAVEATS.** CLTV is consensus-enforced since a fixed fork time that has passed, so HTLC refunds are safe on mainnet. Caveats: light clients can only use BIP37 bloom filters, the project has had no commits since July 2023, and CLTV has to be forced on for any test network. The HTLC regtest spike has **not been run** (no `divid` here).

Paths are relative to `divi/src/` in the checkout.

## Network parameters
| Item | Mainnet | Testnet | Regtest | Source |
|---|---|---|---|---|
| P2P magic | `dfa08d8f` | `dfa08d78` | `a1cf7eac` | chainparams.cpp:170-173, 386-389, 464-467 |
| Default P2P port | 51472 | 51474 | 51476 | chainparams.cpp:177, 393, 505 |
| Protocol version / min peer | 70915 / 70915 | same | same | version.h:21, version.cpp:11-18 |
| DNS seeds | autoseeds.diviseed.diviproject.org + IPs 178.62.195.16, 178.62.221.33, 178.128.251.20 | autoseeds.tiviseed.diviproject.org | none | chainparams.cpp:230-233, 424 |
| Fixed seeds | yes (`pnSeed6_main`), count not checked | none | none | chainparams.cpp:243, 422 |
| Genesis hash | `00000e258596876664989374c7ee36445cf5f4f80889af415cc32478214394ea` | `00000f43b54bbcae395d815b255ac4ed0693bca7987d72b873d5d4b68d73a6bd` | `0000000b3f9980dcf71f5f52d69e30d3b02f807e0a77b91b6091701e4ae51a6f` | chainparams.cpp:227, 420, 508; **all three confirmed with divid v3.0.0 (`getblockhash 0`)** |

**Corrected 2026-12-10.** The first survey mapped these wrongly. The source has four parameter classes: `CMainParams`, `CBetaParams` (magic `dfa08d8a`, port 51472, genesis `0000050d77a86f7a…`, a separate "beta" network selected by a different switch; not used by dexd), `CTestNetParams` and `CRegTestParams`. Testnet and regtest share testnet's address prefixes.

## Addresses and keys
| | Mainnet | Testnet |
|---|---|---|
| P2PKH | 30 (`D…`) | 139 (`x…`/`y…`; also regtest) |
| P2SH | 13 (`6…`) | 19 (`8…`/`9…`; also regtest) |
| WIF | 212 | 239 (`c…`; also regtest) |
| Bech32 | none (no segwit) | none |
| BIP44 coin type | **301** per the SLIP-44 registry (proposed). The code sets 119 (`EXT_COIN_TYPE`, chainparams.cpp:241), which is PIVX's number; no other code uses it. See docs/decisions.md. | |
| Decimals | 8 (unverified in this checkout) | |

## Transactions
- **Serialization:** Bitcoin pre-segwit. `nVersion` 1 (`CURRENT_VERSION=1`), no `nTime` (`primitives/transaction.h:103` is commented out), no witness.
- **Sighash:** legacy (Bitcoin) algorithm; `SIGHASH_ALL`, `NONE`, `SINGLE` and ANYONECANPAY accepted (script/SignatureCheckers.cpp:136-137).
- **CLTV:** implemented (`script/StackManager.cpp:984`). Consensus-enforced only when `Fork::CheckLockTimeVerify` is active: block **median time past ≥ 1692792000** (2023-08-23 12:00 UTC) (ForkActivation.cpp:15-30, 49-52; BlockTransactionChecker.cpp:118-119). On mainnet that is long past. The policy flag has `SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY` too (script/standard.h:43-44). **For testnet and regtest, the fork activates by the same timestamp unless `-manual_fork=<timestamp>` is given.** (To be checked in the spike.)
- **CSV:** not implemented (`OP_NOP3`). **Segwit:** none. **BIP113:** not found; which time `nLockTime` is checked against (`IsFinalTx`) is **unverified**.
- **CLTV rules as coded:** the locktime type (height vs time) of script and transaction must match; the script value must be ≤ `nLockTime`; the input must not be final (SignatureCheckers.cpp:330-355). This matches BIP65.
- **Other Divi opcodes:** `OP_REQUIRE_COINSTAKE` (= `OP_NOP10`) and `OP_LIMIT_TRANSFER`: not used by the HTLC.
- **OP_SIZE and OP_SHA256** are implemented (StackManager.cpp:415, 638).
- **Fees and dust (from source, 2026-12-10):** minimum relay fee 10,000 per kB (`DEFAULT_TX_RELAY_FEE_PER_KILOBYTE`; `getinfo` reports relayfee 0.0001). Dust is any output below `3 x minRelayFee.GetFee(size + 148)`, which is 5,460 for a 34-byte output (FeeAndPriorityCalculator.cpp:30-47).
- **Standardness, P2SH:** P2SH is mandatory (`MANDATORY_SCRIPT_VERIFY_FLAGS` includes `SCRIPT_VERIFY_P2SH`). Whether the exact HTLC redeem script is standard, plus minimum relay fee and dust limit: **unverified** (the spike will tell; minimum fee values were not found by grep).

## Blocks and headers
- **Header:** 80 bytes, plus a 32-byte `nAccumulatorCheckpoint` when `nVersion > 3` (primitives/block.h:44-55). A block signature (`vchBlockSig`) follows the transactions for PoS blocks (block.h:110-114).
- **Consensus:** `nLastPOWBlock` = 100 on mainnet: effectively all blocks are Proof-of-Stake (chainparams.cpp:189). Spacing 60 s (chainparams.cpp:183). Masternodes deprecated by the same Aug 2023 fork.
- **Light-client verification:** stake cannot be validated without the UTXO set; header-level checks only (linkage, timestamps, checkpoints, peer agreement).
- **Swap confirmations: 10** (about 10 minutes at 60 s). Decided 2026-12-11; it was 30 from 2026-12-10.
- **Checkpoints:** not found in the checkout (no `checkpoints.cpp`). Recent candidate fetched 2026-12-10: see `docs/decisions.md` (Mainnet checkpoint candidates).

## Light-client support on the live network
Probe of 30 peers (4 DNS/IP seeds), 2026-12-10, handshake only (`tools/spikes/results/divi-peers.json`); 14 answered:

| Service | Peers |
|---|---|
| NODE_NETWORK | 14/14 |
| **NODE_BLOOM (BIP37)** | **14/14** |
| NODE_COMPACT_FILTERS | 0/14 |
| NODE_WITNESS | 0/14 |

`-peerbloomfilters` defaults to **true** (defaultValues.h:100). So BIP37 works, with its known privacy cost (the filter reveals the wallet's addresses to the peer). Full-block scan is the private alternative (a 60 s chain with a small number of transactions).

## HTLC spike results
**Run: 19/19 checks pass** against `divid` v3.0.0 (the build in `~/.boxwallet`).
Reproduce: `tools/spikes/htlc_spike_divi.py`; vectors (raw hex of funding, claim and refund transactions) in `tools/spikes/divi/vectors.json`. Run 2026-12-10 on an isolated regtest node (scratch datadir, no peers).

- Divi's RPC differs from Bitcoin Core's: no `generatetoaddress`, `setmocktime` or `testmempoolaccept`. The spike mines with `setgenerate N` (regtest only, pays the node wallet, which then funds our key) and waits in real time.
- Transaction version 1, no `nTime`, no segwit. P2SH funding of the redeem script is **standard**. Wrong secret and 31-byte secret rejected; claim accepted and confirmed; secret readable from the scriptSig; early refund `non-final`; refund after the locktime accepted and confirmed.
- CLTV is enforced at **block** level on this regtest: `generateblock` with `extratx` and `ignoreMempool` refuses blocks that contain a bad refund and accepts the correct one. (Regtest had CLTV active without `-manual_fork`; the mainnet activation is the fork time 1692792000, already passed, per the survey.)
- Locktime clock: the refund became valid once the chain tip's time passed the locktime (the test cannot distinguish median time past from tip time, because it waited in real time). **Use median time past as the conservative choice.**
- Regtest coinbase maturity is 20 blocks and PoW lasts to block 100.
- **Not tested against a node:** the minimum relay fee and dust limit (both read from the source above, not from a rejected transaction).
- **dex-chain** rebuilds this spike's claim and refund byte-for-byte, and `crates/dex-wallet/tests/regtest.rs` funds, claims and refunds on `divid` with dexd's own keys.

## Risks and caveats
1. **Maintenance:** no commits or releases since July 2023. The chain may be thinly staked; check live health (tip age, peer count, stake participation) before enabling.
2. **BIP37 only** (privacy), or full-block scan.
3. PoS: light client trusts peer agreement and checkpoints.
4. Test networks need `-manual_fork` for CLTV (or a chain time past the fork).
5. Coin type: registry says 301, code says 119 (PIVX's). Proposal 301, awaiting confirmation.
6. Several items marked unverified above (fees, dust, `nLockTime` clock).
