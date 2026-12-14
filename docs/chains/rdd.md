# ReddCoin (RDD)

Source: `../reddcoin` (local checkout, branch `develop`) @ `885b55c01f40f4d51234cb063f948d4f17ddd38b` (2026-12-08, `v4.22.9-1035-g885b55c01`). Surveyed 2026-12-10. Live peers run `Reddoshi:4.22.8` to `4.22.9.6`.

**Verdict: SWAPPABLE WITH CAVEATS.** The script features needed exist (P2SH, CLTV expected active), but: (1) **no live peer serves any light-client data**, (2) transactions carry an `nTime` field that is **not covered by the signature**, (3) no segwit and no CSV. The HTLC regtest spike has **not been run** (no `reddcoind` binary here).

Paths are relative to `src/` in the checkout.

## Network parameters
| Item | Mainnet | Testnet | Regtest | Source |
|---|---|---|---|---|
| P2P magic | `fbc0b6db` | `fec3b9de` | `fabfb5da` | chainparams.cpp:151, 441, 707 |
| Default P2P port | 45444 | 55444 | 56444 | chainparams.cpp:155, 445, 711 |
| Protocol version / min peer | 80016 / 80001 | same | same | version.h:13, 19 |
| DNS seeds | seed.reddcoin.net, reddcoin.com, dnsseed01/02/03.redd.ink | seed-testnet.reddcoin.com, dnsseed01-testnet.redd.ink | none | chainparams.cpp:170-174, 458-459 |
| Fixed seed nodes | none (`vFixedSeeds.clear()`) | none | none | chainparams.cpp:187 |
| Genesis hash | `b868e0d95a3c3c0e0dadc67ee587aaf9dc8acbf99e3b4b3110fad4eb74c1decc` | `33a3d9c862e11c8c6b4ca39c9a742556960dbd3b5ccc7154ce2d4e81b3fba56b` | `e817774b5fd9808e7e03a557a43ec2a37f35ea4cf38550a7ce4f414531e28ef6` | chainparams.cpp:162, 452, 721 |

**Caution:** the mainnet magic equals Litecoin's (`fbc0b6db`). See ltc.md.
The checkout also contains a third network block (lines ~553-622, port 45444, same prefixes as testnet), which looks like a signet/alternate setup; not examined.

## Addresses and keys
| | Mainnet | Testnet | Regtest |
|---|---|---|---|
| P2PKH | 61 | 111 | 122 |
| P2SH | 5 | 196 | 5 |
| WIF | 189 | 239 | 239 |
| Bech32 HRP | `rdd` | `trdd` | `rcrt` |
| BIP44 coin type | 4 (SLIP-44; doc/release-process.md:444) | 1 | 1 |
| Decimals | 8 (`COIN` = 100 000 000, amount.h:14) | | |

Source: chainparams.cpp:176-182, 461-467, 726-732. Bech32 exists in the code, but segwit is never active on mainnet (below), so dexd treats RDD as P2PKH/P2SH only.

## Transactions
- **`nTime` field.** Transactions with `nVersion > 1` serialize a `uint32 nTime` **after `nLockTime`** (primitives/transaction.h:239, 273). Version-1 transactions have none. In the PoS era (mainnet from height 260 800) transactions must have `nVersion > 1` and `nTime != 0` (`bad-txns-version-pos`, `bad-txns-time-zero`; validation.cpp:567-582). **Today on mainnet this is relay policy, not consensus:** the consensus floor `nPosTxVersionFloorHeight` is unset (validation.cpp:3767-3770), so such a rule will become consensus from a future height, while nodes already refuse to relay or mine violating transactions (validation.cpp:619-640). The wallet sets `nTime` to the current time (wallet.cpp:3499). **dexd must create version-2 transactions with `nTime` set to the current time.** To determine in the spike: any accepted range for `nTime` relative to chain time.
- **Sighash:** legacy (Bitcoin) algorithm. The serializer writes version, inputs, outputs and `nLockTime`; **`nTime` is not signed** (script/interpreter.cpp:1346-1362). Consequence (inference, to confirm in the spike): anyone can change `nTime` without invalidating the signatures, which changes the txid. dexd must track HTLCs and spends by **outpoint and script**, never by txid alone.
- **Segwit: never active** (`DEPLOYMENT_SEGWIT` = NEVER_ACTIVE). **CSV/BIP68/BIP112/BIP113: never active** (`DEPLOYMENT_CSV` = NEVER_ACTIVE) (chainparams.cpp:68-76 region). So: no P2WSH, no `OP_CHECKSEQUENCEVERIFY`, and consensus does not use median-time-past for locktimes.
- **CLTV (BIP65):** BIP9 deployment, start 2022-11-14, timeout 2024-11-14 (chainparams.cpp:63-66); a comment records the activation as height **5558400** (chainparams.cpp, `MinBIP9WarningHeight`). Consensus enables `SCRIPT_VERIFY_CHECKLOCKTIMEVERIFY` when active (validation.cpp:1906-1907). **Live activation not yet confirmed** (needs `getblockchaininfo` on a node).
- **Locktime clock:** the mempool uses `STANDARD_LOCKTIME_VERIFY_FLAGS` including `LOCKTIME_MEDIAN_TIME_PAST` (policy.h:85). Consensus without CSV compares against the block's own timestamp (standard Bitcoin Core behaviour; **not verified in this checkout**). dexd should use the MTP, the more conservative of the two.
- **Standard script flags** include MINIMALIF, CLEANSTACK, NULLFAIL, LOW_S, MINIMALDATA, CLTV and CSV (policy.h:60-72). The HTLC of shared.md is compatible (OP_IF argument is exactly 0 or 1; minimal locktime push; single result on the stack).
- **Fees:** `DEFAULT_MIN_RELAY_TX_FEE` = 100 000 sat/kB (0.001 RDD/kB), `MIN_TX_FEE` = 100 000 (validation.h:66, amount.h:18); `DUST_RELAY_TX_FEE` 3 000 (policy.h:54). Much higher than Bitcoin's; M2 must take fees from params.
- Max standard version 2 (policy.h:98).

## Blocks and headers
- **Header:** 80 bytes, Bitcoin layout: `nVersion, hashPrevBlock, hashMerkleRoot, nTime, nBits, nNonce` (primitives/block.h:35-50).
- **Consensus:** PoW until height 260 799 (`nLastPowHeight`), **Proof-of-Stake-Velocity (PoSV v2) from 260 800**. Stake min age 8 h, max age 45 days. Spacing 60 s (chainparams.cpp "consensus" block). The stake proof lives in the block body (coinstake transaction and block signature); exact layout to document in M3.
- **Light-client verification:** a light client cannot check stake (needs the UTXO set and stake modifier). It can check header linkage, timestamps and checkpoints. See the proposed PoS trust model in docs/spec/03-light-client.md.
- **Swap confirmations: 10** (about 10 minutes at 60 s). Decided 2026-12-11; it was 30 from 2026-12-10.
- **Checkpoints:** the repo has one mainnet checkpoint at height 10 only. Recent candidate fetched 2026-12-10: see `docs/decisions.md` (Mainnet checkpoint candidates).
- **Chain split 2026-12 (block 6,728,799):** see `docs/decisions.md` ("RDD chain split"). dexd refuses that block, needs peers on 4.22.9.6 or newer, and its checkpoint is 6,728,501.

## Light-client support on the live network
Probe of 30 peers from the DNS seeds, 2026-12-10, handshake only (`tools/spikes/results/rdd-peers.json`); 18 answered:

| Service | Peers |
|---|---|
| NODE_NETWORK | 18/18 |
| NODE_NETWORK_LIMITED | 18/18 |
| **NODE_COMPACT_FILTERS (BIP157/158)** | **0/18** |
| **NODE_BLOOM (BIP37)** | **0/18** |
| NODE_WITNESS | 0/18 |

Protocol 80016; user agents `/Reddoshi:4.22.8/` … `/Reddoshi:4.22.9.6/`. Code defaults: `-peerbloomfilters` false, `-peerblockfilters` false (net_processing.h:21-22). The release code supports both; operators just haven't enabled them.

**So a filter- or bloom-based light client cannot work on RDD today.** Options (for the user to choose; see docs/decisions.md, open questions):
1. **Full-block scan:** download every block from `NODE_NETWORK` peers and match locally. Private and trustless on inclusion, no peer cooperation needed. Cost: the chain's full block bandwidth (1 440 blocks/day at 60 s). Block sizes unmeasured; **to measure in M3**.
2. Get operators (and the ReddCoin project's seed nodes) to enable `-blockfilterindex=1 -peerblockfilters=1`, then use BIP157/158.
3. Both: scan blocks until filter peers exist.

## HTLC spike results
**Run: 20/20 checks pass** against `reddcoind` v4.22.9.5 (the build in `~/.boxwallet`; older than the checkout surveyed).
Reproduce: `tools/spikes/htlc_spike.py rdd`; vectors (raw hex of funding, claim and refund transactions) in `tools/spikes/rdd/vectors.json`. Run 2026-12-10 on an isolated regtest node (scratch datadir, no peers).

- Same results as LTC for P2SH funding (standard), wrong secret, `OP_SIZE`, claim, secret recovery, early and late refund, and CLTV enforced at **block** level (`generateblock`).
- Transactions are version 2 with `nTime` after `nLockTime`, accepted by the node. **Confirmed: `nTime` is not signed.** The same signed scriptSig with two different `nTime` values is valid for both and gives two different txids (`testmempoolaccept`; vectors in `ntime_malleability`). The txid is malleable, so dexd must track HTLCs by outpoint and script, never by txid alone.
- Locktime clock: median time past (as LTC).
- Regtest limits: proof-of-work only up to block 89, coinbase maturity 60, and CLTV is a BIP9 deployment that the spike forces on with `-vbparams=cltv:-1:-1`. The whole test therefore fits in 89 blocks. On mainnet CLTV is already active (survey).
- **Not tested:** the permitted range of `nTime` for a transaction, minimum relay fee, dust.

## Risks and caveats
1. No light-client service on the network (above).
2. Unsigned `nTime`: the txid is malleable (to confirm).
3. PoS: a light client trusts peer agreement and checkpoints for the stake rules.
4. Min relay fee is 0.001 RDD/kB: fine at RDD's price, but check that dust and fee limits in shared.md ("fee ≤ 10% of amount") do not block small swaps.
5. CLTV mainnet activation to be confirmed live.
6. Same magic as LTC.
