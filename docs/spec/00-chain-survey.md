# M0 Chain survey

**Goal:** establish, with evidence, the facts every later stage needs about LTC, RDD, DIVI and PEC, and prove by hand that an HTLC claim and refund work on each chain. No dexd code is written in this stage, only documents and spike scripts.

**Why it comes first:** the safety of every swap depends on these facts (script support, transaction format, how a light client can verify the chain). Later stages must not guess them.

## Sources (in order of authority)
1. The chain's own source code, at the release tag that mainnet nodes run. Local copies: `../reddcoin` (RDD) and `../pectara` (PEC, Zig). LTC and Divi: clone the official repositories into a folder **outside** this project (e.g. `~/src/ref/`), check out the latest release tag, and record the commit hash.
2. Behaviour observed on the chain's regtest (or testnet if regtest is unavailable).
3. Official documentation.
4. Anything else, marked *unverified*.

Cite each fact with its source: file and line at the commit, or the command and its output.

## Deliverables

### 1. `docs/chains/<coin>.md` for each coin (`ltc.md`, `rdd.md`, `divi.md`, `pec.md`), using this template exactly

```markdown
# <Coin name> (<TICKER>)
Source: <repo URL> @ <tag> (<commit>). Surveyed <date>.
Verdict: SWAPPABLE | SWAPPABLE WITH CAVEATS | NOT SWAPPABLE (reason)

## Network parameters
| Item | Mainnet | Testnet | Regtest | Source |
| P2P magic bytes | | | | |
| Default P2P port | | | | |
| Protocol version / min peer version | | | | |
| DNS seeds | | | | |
| Fixed seed nodes (count, file) | | | | |
| Genesis hash | | | | |

## Addresses and keys
| P2PKH prefix | P2SH prefix | WIF prefix | Bech32 HRP (or none) | BIP44 coin type (SLIP-44) | decimals |

## Transactions
- Serialization: version, has `nTime` field? (where), segwit? (activation height), other differences from Bitcoin.
- Sighash algorithm for P2SH inputs: legacy Bitcoin / other (describe exactly).
- Standardness: is a P2SH output with the HTLC script in shared.md standard to relay? Are OP_SIZE, OP_SHA256, OP_CHECKLOCKTIMEVERIFY allowed in redeem scripts? Is the scriptSig size within limits?
- CLTV (BIP65): active? since height/time? CSV (BIP112)? BIP113 (median time past for locktime)?
- Minimum relay fee, dust threshold, typical fee rate; is RBF supported?
- Max standard tx size.

## Blocks and headers
- Header layout (byte-exact; e.g. extra fields for PoS signatures), header hash algorithm, PoW algorithm (scrypt/sha256d/...), or PoS.
- Target block interval; difficulty-adjustment rule (enough to validate headers, or "cannot be validated without UTXO set").
- Can a light client verify headers? How? (PoW: yes by work. PoS: what can and cannot be checked.)
- Recommended confirmations for swaps, with reasoning (reorg depth seen, finality).
- Checkpoint candidates: 3 recent (height, hash) pairs with source.

## Light-client support on the live network
- BIP37 (bloom filters): implemented? enabled by default (NODE_BLOOM)? 
- BIP157/158 (compact filters): implemented? served by default? (`-peerblockfilters`)
- `getheaders` / `headers` / `getdata` / `merkleblock` / `cfilter` message support.
- Live check: connect to N mainnet peers (script in tools/spikes), record their service bits. Report % advertising NODE_BLOOM / NODE_COMPACT_FILTERS.

## HTLC spike results (regtest/testnet)
- Funding txid, claim txid (with secret visible), refund txid (after locktime), and the exact commands used.
- Any rejection messages encountered and how they were fixed.

## Risks and caveats
```

### 2. Spike scripts in `tools/spikes/<coin>/`
Python 3 or shell scripts that drive the coin's daemon over its own RPC (on regtest) to:
1. Create the HTLC from `shared.md` with a known secret and locktime.
2. Fund it, then **claim** it with the secret and check that the secret can be read from the spending transaction.
3. Fund a second one, try a refund **before** the locktime (it must be rejected), then refund **after** it (it must be accepted).

Raw transactions are built and signed by the script itself (e.g. with `python-bitcoinlib` or hand-written serialization), not by the coin's wallet, because dexd will sign without a node wallet. The scripts write their transaction hexes to `tools/spikes/<coin>/vectors.json`; M2 uses them as test vectors.

### 3. Peer service-bit probe `tools/spikes/probe_peers.py`
Connects to mainnet peers found through the coin's DNS seeds or fixed seeds, completes the `version`/`verack` handshake only, and records each peer's service bits and protocol version. It never relays or sends anything else. Results go into each chain file.

### 4. Updates to `docs/decisions.md`
Settle risks 1–4 from `docs/plan.md` (PoS light-client verification, service availability, script support, tx formats) **with the user**. Typical decisions:
- Which coins are enabled in the first release.
- For each PoS chain, the light-client trust model (see [03-light-client.md](03-light-client.md), "PoS chains") and its confirmation count.
- Whether to support BIP37 at all, given its privacy cost, or only BIP157/158.
- PEC: which missing features (e.g. filter serving, CLTV) must be added to `pecd`. That would be a task in the pectara repository (see `docs/chains/pec-requests.md`), so raise it with the user; do not do it from here.

## Acceptance
- [ ] Four chain files exist and every table cell is filled in or marked *unverified* with a reason.
- [ ] HTLC claim and refund work on regtest for every coin marked SWAPPABLE, with vectors saved.
- [ ] The probe ran against mainnet for LTC, RDD and DIVI. (PEC: mainnet if it is live, otherwise its testnet.)
- [ ] The user has confirmed the decisions above and they are in `docs/decisions.md`.

## Hints (things to check, not facts to assume)
- Peercoin-derived chains historically had a transaction `nTime` field, removed in later versions. Check whether PEC (Pectara) and RDD (PoSV) have it.
- Divi derives from PIVX/Dash (older Bitcoin Core). Check CLTV activation, P2SH standardness of non-template scripts, and whether BIP37 is on.
- RDD is based on Bitcoin Core v22, so BIP157/158 code likely exists but may be off by default on the network.
- LTC uses scrypt for PoW, which light clients must verify. MWEB transactions must be ignored safely.
