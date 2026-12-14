# Requests to the PEC (pectara) project

From the dexd project, written 2026-12-10 after the M0 HTLC spike (`docs/chains/pec.md`, `tools/spikes/htlc_spike_pec.py`). PEC is not on mainnet yet, so changes that would need a fork later are cheap now. `../pectara` is a read-only reference for us: **these are proposals for its maintainer to accept or reject, not changes we made.** Each item says why, what we saw, and what "done" looks like.

Tested against pecd built from `../pectara` (`0.0.0-dev`) on regtest. Nothing here is a bug in what PEC already does: the HTLC claim and refund work (18/18 checks pass). The requests are what makes PEC easy and safe for swap software.

## A. Must have: swaps depend on these

### A1. Decide the P2SH rule and enforce it before mainnet
- **Seen:** the decisions say outputs are native SegWit only (`docs/decisions.md:720` in pectara), but a transaction with a P2SH output was accepted by the mempool and mined (6 confirmations).
- **Why it matters:** wallets and swap software cannot know which script types to support, and a rule added after launch needs a fork.
- **Proposal:** follow Bitcoin Core's split. Policy (`IsStandard`) decides what the mempool relays; consensus decides what a block may contain. Either (a) refuse P2SH outputs as non-standard now and decide later whether consensus should too, or (b) officially allow P2SH and update the decisions. dexd uses P2WSH and works with either.
- **Done when:** a test shows the chosen behaviour, and the decisions and spec say the same thing.

### A2. Specific script failure reasons
- **Seen:** a wrong secret, a CLTV failure, an `OP_SIZE` failure and a non-minimal `OP_IF` selector all returned the same text: "transaction not accepted: a signature is wrong or missing".
- **Why it matters:** swap software must tell "wait for the locktime" (retry later) from "this claim is invalid" (never retry). A single generic message forces it to guess, and guessing is how funds get stuck.
- **Proposal:** return Bitcoin Core's reasons, for example `Locktime requirement not satisfied`, `Script failed an OP_EQUALVERIFY operation`, `OP_IF/NOTIF argument must be minimal`, `Non-canonical signature`, with a machine-readable code beside the text.
- **Done when:** each script error in `src/script` maps to a distinct RPC error, with a test per error.

### A3. Standard raw-transaction RPCs
- **Needed:** `testmempoolaccept` (check a refund or claim before broadcasting, without side effects), `decodescript`, `decoderawtransaction`, `createrawtransaction`, and a `signrawtransaction` that can sign with a supplied key and a supplied witness script. Today it only signs inputs that spend this wallet's coins.
- **Why it matters:** dexd signs its own transactions, but every other integrator and every test harness needs to build and check HTLC spends without a wallet.
- **Done when:** the calls exist with Bitcoin Core's argument and result shapes (or documented differences).

### A4. Regtest control
- **Needed:** `generatetoaddress` (or `generateblock` with a transaction list) and `setmocktime`, regtest only.
- **Why it matters:** with only `setmining on|off`, tests cannot place a chosen transaction in a block, so we could not prove CLTV at block level on PEC (we could on LTC, RDD and DIVI), and every locktime test has to wait in real time.
- **Done when:** a test can mine to a given address, include a given transaction in a block (also an invalid one, to see it refused), and move the clock.

## B. Strongly recommended: light clients need these

### B1. BIP157/158 compact block filters
- **Seen:** no `NODE_BLOOM` or `NODE_COMPACT_FILTERS` anywhere in pectara. Blocks are served whole.
- **Why it matters:** dexd is a light client with no full node. Without filters it must download every block from the wallet's birthday. PEC is native-SegWit-only, which makes basic filters small and effective.
- **Proposal:** a filter index, the service bit, `getcfilters`, `getcfheaders` and `getcfcheckpt`, following BIP157/158 unchanged (so existing client code works).
- **Done when:** a BIP157 client can sync filters from a regtest pecd, with the filter header chain matching published test vectors.

### B2. Cheap detection of a spent HTLC (to read the secret)
- **Seen:** `getaddressutxos`, `getaddresstxids` and `getaddressdeltas` exist; there is no `gettxout`-style lookup and no "who spent this outpoint" call.
- **Why it matters:** the second party reads the secret from the transaction that spends the first party's HTLC. A direct lookup is faster and cheaper than scanning.
- **Proposal:** `gettxout txid vout` (spent or unspent, with the output), and a spent-by lookup (txid and input index) if the node keeps a spent index.

## C. Housekeeping

- **C1. Machine-readable chain parameters:** one JSON file listing magic, ports, HRP (`pec`, `tpec`, `rpec`), 6 decimals, recommended confirmations, and checkpoints (height, hash). Today these have to be read from Zig source.
- **C2. SLIP-44 coin type:** request an entry for Pectara. The ticker `PEC` is already registered to Phoenix (coin type 991), so a different symbol is probably needed. Until then dexd's development path uses coin type 1.
- **C3. Documented script rules:** keep the statement that CLTV, MINIMALIF, CLEANSTACK and NULLFAIL are consensus, and add the locktime clock (the spike found median time past) to the spec as a stated rule.
- **C4. Offline regtest:** running regtest still contacts the configured seed and checks for releases over the network. A `--offline` option, or no seeds on regtest by default, would stop tests from reaching real hosts. pecd also refuses to start with listening off and nothing to connect to, so tests need a dummy `connect` address.
- **C5. Version string:** `getinfo` reports `0.0.0-dev` for a source build. A real version and commit hash help integrators pin what they test against.

## Evidence

| Item | Evidence |
|---|---|
| A1 | `tools/spikes/pec/vectors.json`: `p2sh_output_accepted` and `p2sh_output_confirmed` are true |
| A2 | `checks` in the same file: five different failures, one message |
| A4 | `consensus_block_level_check`: "not run: PEC has no generateblock" |
| B1 | `docs/chains/pec.md`, light-client section |

Reproduce: `python3 tools/spikes/htlc_spike_pec.py --binary <pecd> --workdir <scratch> --out pec/vectors.json`.

## How another DEX would integrate PEC

A swap project that uses Bitcoin-Core-style RPC, or an Electrum-protocol server, cannot use pecd as it is, because pecd's RPC and built-in wallet are its own. A1 to A4 plus B2 make pecd usable by any engine that can build and check transactions itself. For engines that need an Electrum server, that is a separate component, and nothing here needs to wait for it.
