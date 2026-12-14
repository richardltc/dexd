# Pectara (PEC)

Source: `../pectara` (local checkout, Zig) @ `6b1d66e27755db2c4976c500ac21e36c00865437` (`v0.6.4-3-g6b1d66e`, 2026-12-09), the **current** repository. Specification: `docs/spec.md`; decisions: `docs/decisions.md` in that repo. The first pass of this survey (2026-12-10) read `../pec_coin` @ `283282c` (2026-10-22), an older copy; it was **re-checked against `../pectara`** the same day: magics, ports, decimals (6), header format, RandomX and the absence of light-client filters are unchanged. File and line references below are to the older copy and may have shifted. **Mainnet has not launched**; testnet 2 is running, with one public seed.

**Verdict: SWAPPABLE WITH CAVEATS.** PEC's decisions say outputs are native SegWit only (P2WPKH, P2WSH, P2TR), so the planned HTLC is a **P2WSH** (BIP143). The current code **does not actually forbid legacy output types** (docs/decisions.md and docs/deviations.md in `../pectara` say so), so P2SH may also work; the spike decides which one dexd uses. PEC has **6 decimals**, uses RandomX proof of work (too heavy for a light client to verify within the memory budget), and `pecd` has **no light-client services** yet ("Compact filters: a later design").

## Network parameters
| Item | Mainnet | Testnet | Regtest | Source |
|---|---|---|---|---|
| P2P magic | `c3f1afc7` | `dacac5f7` | `ecd68ffe` | src/net/networks.zig (`magic`) |
| P2P port | 48333 | 48334 | 48335 | networks.zig (`p2pPort`) |
| RPC port | 48332 | 48331 | 48330 | networks.zig (`rpcPort`) |
| Protocol version | 1 (min: undecided) | same | same | src/net/headers.zig:21; spec.md:372 |
| DNS seeds | none | none | none | |
| Seeds | none yet | `172.237.100.109:48334` (built in) | none | networks.zig (`publicSeeds`) |
| Genesis hash | **not read** | **not read** | **not read** | to take from `src/chain/chain_params.zig` in M2 |

(The testnet's magic was changed on its 2026-10-13 reset; docs/decisions.md:220.) The peer messages are Bitcoin-like but stricter: `addrv2` only (no legacy `addr`), blocks always sent with witness data (spec.md:402, 485).

## Addresses and keys
- **Only native SegWit outputs exist:** P2WPKH, P2WSH and P2TR. **Intended: no P2PKH, no P2SH, no bare scripts** (decisions.md:720). **The spike shows a P2SH output is in fact accepted and mined**, so this is not enforced. Addresses are Bech32/Bech32m with HRP `pec` / `tpec` / `rpec` (networks.zig; decisions.md:713). No Base58 address prefixes.
- WIF: left to the wallet design (decisions.md:713, spec.md:537).
- **BIP44 coin type:** testnet uses 1. Mainnet has **no SLIP-44 entry**, and the ticker `PEC` is already registered to Phoenix (991) (checked 2026-12-10). The user must choose a number and request an entry. Development uses 1 until then. See docs/decisions.md.
- **Decimals: 6** (spec.md:509: "coins with 6 decimals"). Not 8. Smallest unit name to confirm in M2.

## Transactions
- **Serialization:** Bitcoin's with segwit marker/flag, **no `nTime`** (src/core/transaction.zig:3).
- **Sighash:** BIP143 (segwit v0) and BIP341 for outputs; the legacy algorithm exists only for test vectors. It follows Bitcoin, **without** Peercoin's `nTime` commitment (src/script/sighash.zig:1-13).
- **Scripts:** all Bitcoin script rules are consensus: P2SH flag, STRICTENC, DERSIG, LOW_S, NULLDUMMY, MINIMALDATA, **CLEANSTACK, CHECKLOCKTIMEVERIFY, CHECKSEQUENCEVERIFY, WITNESS, MINIMALIF, NULLFAIL** (spec.md:122). P2WSH verification is implemented (src/script/verify.zig:160). `OP_SIZE`, `OP_SHA256` and `OP_IF`: standard opcodes, assumed present (**confirm in the spike**).
- **HTLC form on PEC:** P2WSH. The witness script is the redeem script of shared.md. The spend witness is `<sig> <secret> 0x01 <witness script>` (claim) or `<sig> <empty> <witness script>` (refund), and it is signed with BIP143. MINIMALIF is consensus, so the OP_IF argument must be exactly empty or `0x01`.
- **Malleability:** the txid does not depend on the witness, so the txid is stable.
- **Fees, dust, relay rules:** the mempool's minimum is `min_fee_per_vb` (1 base unit per vbyte when enabled; src/node/mempool.zig:199, 287). Dust not surveyed (M2).
- **Locktime clock (BIP113 / MTP):** median time past, confirmed by the spike.

## Blocks and headers
- **Header:** 116 bytes before PoS activation, integers little-endian (spec.md section 7.1). After PoS activation a staked block's header is followed by its signature in the `headers` message (spec.md:485). Block id = SHA-256d of the 116-byte header.
- **PoW:** **RandomX** (v2, custom salt `PECRandomX\x01`, key from a block 2 048 blocks back) (spec.md:183). Verifying one header in light mode needs a **256 MiB cache** per key, and fast mode needs 2 GiB. This does not fit dexd's memory budget of about 60 MB.
- **PoS:** later, "side by side" with PoW from block 1 000 on testnet, 400 on regtest; mainnet height undecided (decisions.md:220).
- **Spacing:** 60 s now; the plan moves each kind (mined, staked) to 120 s of its own (spec.md:275).
- **Coinbase maturity:** 500 mainnet, 100 testnet (spec.md:307).
- **Light-client verification:** PoW cannot be checked within the budget, and stake cannot be checked at all. It would rely on checkpoints, many-peer agreement and merkle proofs. **Needs the user's decision.**
- **Swap confirmations: 30** (decided 2026-12-10; revisit if the final block spacing is 120 s). **Checkpoints:** none yet (no mainnet).

## Light-client support
- **No NODE_BLOOM or NODE_COMPACT_FILTERS support found** anywhere in the spec or source (grep for `bloom`, `filterload`, `compact filter`, `bip157`, `bip158`, `cfilter` in docs/spec.md returned nothing). Blocks are served in full, always with witnesses.
- No live probe: PEC mainnet is not running, and the testnet's seed is a single host.
- Options for the user: (a) add BIP157/158 to `pecd` (best; compact filters fit a native-SegWit-only chain well); (b) full-block scan (cheap at the chain's expected volume); (c) both.

## HTLC spike results
Changes we would like in pecd before mainnet are listed in [pec-requests.md](pec-requests.md).
**Run: 18/18 checks pass** against `pecd` built from `../pectara` (version string `0.0.0-dev`).
Reproduce: `tools/spikes/htlc_spike_pec.py`; vectors (raw hex of funding, claim and refund transactions) in `tools/spikes/pec/vectors.json`. Run 2026-12-10 on an isolated regtest node (scratch datadir, no peers).

- **Finding that corrects the survey: PEC accepts a legacy P2SH output.** A transaction paying to a P2SH output was accepted by the mempool and mined (6 confirmations), so "native SegWit only" is a *policy intention*, not a rule the code enforces. The spike still uses **P2WSH** for the HTLC, since that is the intended wrapper; P2SH could be used if ever needed, but should not be relied on, because the project may start refusing it.
- P2WSH HTLC with BIP143 signing: funding accepted and mined; the txid does not depend on the witness; wrong secret and `OP_SIZE` violations rejected; claim accepted and confirmed; the secret is readable from the witness (4 items: sig, secret, `01`, script); early refund rejected (`locked until a later block or time`); refund after the locktime accepted and confirmed; a non-minimal `OP_IF` selector (`02`) is rejected (MINIMALIF).
- Locktime clock: median time past (checked after waiting in real time and mining 12 blocks).
- **PEC's error messages are generic** ("a signature is wrong or missing" covers a bad secret, a CLTV failure and MINIMALIF). The checks prove rejection, not the cause. For the cause, add distinct error codes to pecd or test with known-good control transactions, as the spike does.
- **Not tested:** a *block*-level consensus check (pecd has no `generateblock`; the script flags are documented as consensus in spec.md:122), minimum fee (the node's floor is 1 base unit per vbyte, from the code), dust.
- Units: **6 decimals** (1 PEC = 1,000,000 base units). The spike first assumed 8 and was refused with "pays out more than it spends".
- Running pecd on regtest still tries its configured seed nodes unless `seeds = []` is set, and checks for new releases over the network. The spike sets `seeds = []`, `listen = false`, and a loopback-only `connect`.

## Re-run against pectara v0.6.5 (2026-12-12)
The sibling repo moved on after the survey above (it was written against the 2026-12-10 build). Re-surveyed from its git log and `docs/chain-params.json`, then rebuilt `pecd` from the working tree (reports `0.0.0-dev`, commit unknown) and re-ran `tools/spikes/htlc_spike_pec.py`: **17 passed, 0 failed**. New vectors are in `tools/spikes/pec/vectors.json` (the previous run is not kept).
- **P2SH is now refused in consensus** (code `legacy_output`; P2PKH, P2SH, P2PK and bare multisig; from block 0 on mainnet and regtest, testnet height to be set). This replaces the finding above. P2WSH, the form dexd uses, is unaffected. The check count fell from 18 to 17 because "P2SH accepted" is now an INFO line.
- **Specific script failure reasons with codes** (`equal_verify`, `unsatisfied_locktime` "may be accepted later", `minimalif`, `locked`), as requested in pec-requests.md A2. dexd can tell "retry later" from "invalid".
- **Now available in pecd** (not yet used by the spike or by dexd): `testmempoolaccept`, `decodescript`, `decoderawtransaction`, `createrawtransaction`, `signrawtransactionwithkey`, `gettxout`, `generatetoaddress`, `generateblock`, `setmocktime`, offline regtest, commit id in `getinfo`, and `docs/chain-params.json` (magic, ports, HRP, coinbase maturity, seeds, checkpoints, testnet genesis hash `dbd12f3d...d69d`). Requests A1-A4 and C1, C4, C5 are therefore done; A4's block-level CLTV check is still not run by our spike.
- **Still open:** no compact filters or bloom support (B1; dexd reads whole blocks), mainnet not launched (no genesis, checkpoints or BIP44 number; testnet coin type 1), RandomX cannot be verified by a light client.

## Risks and caveats
1. Resolved by the spike: P2WSH works (use it); P2SH is also accepted today but is not the intended form.
2. 6 decimals, not 8: amount handling must be per coin.
3. RandomX PoW is too heavy to verify in a light client.
4. No light-client service in `pecd` yet.
5. Mainnet parameters (genesis, seeds, checkpoints, coin type, PoS start) are not final; testnet is reset when decisions change.
6. PEC's rules are young and its protocol version is 1: expect changes, so pin the version dexd talks to.
