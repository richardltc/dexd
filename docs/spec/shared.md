# Shared definitions

These definitions are used by every stage. Changing one changes a public contract (see the README, rule 3).

## Coins

```rust
// dex-types
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CoinId { Divi, Ltc, Pec, Rdd }   // declaration order = alphabetical by ticker
```

- Tickers, used everywhere in RPC and on the wire: `"DIVI"`, `"LTC"`, `"PEC"`, `"RDD"`. They are upper-case and parsed case-insensitively from RPC input.
- A coin is **enabled** only if its `docs/chains/<coin>.md` says that M0 verified it is swappable. Disabled coins are rejected with a clear error (`CoinNotSupported`, see the error codes below).

## Networks

```rust
pub enum Network { Mainnet, Testnet, Regtest }
```

- A dexd instance runs on exactly one network, set by `network = "mainnet"` in `dexd.toml` or `--network` on the command line. **[default]** mainnet.
- Mainnet data lives in `~/.dexd`, the others in `~/.dexd/testnet` and `~/.dexd/regtest`. Each network has its own wallet file, database, cookie and P2P identity.
- dexd peers on different networks must never connect to each other: the network name is part of every P2P protocol ID (see [05-network.md](05-network.md)).

## Amounts and prices

- `Amount(u64)`: a quantity in the coin's smallest unit (e.g. litoshi). It has checked arithmetic only (`checked_add`, `checked_sub`); overflow is an error, never a wrap.
- Display and parsing use the coin's decimal places, from the chain params. **M0 found: LTC, RDD and DIVI have 8; PEC has 6.** Never assume 8. Parse `"1.5"` exactly with integer maths; reject more decimals than the coin has, negatives, exponents and empty strings.
- A **price** is a rational number: `Price { quote_per_base_num: u64, quote_per_base_den: u64 }`, both greater than zero. It means "quote smallest units per base smallest unit". To convert: `quote = base * num / den`, computed in `u128`. The rounding direction is stated wherever the conversion is used.
- A **pair** is written `BASE-QUOTE`, with the two tickers in alphabetical order (e.g. `LTC-RDD`). Every pair has exactly one canonical form.

## Time

- Timestamps are Unix seconds, `u64`. Timelocks are **timestamp-based** CLTV values (≥ 500 000 000), because seconds compare across chains while block heights do not.
- A chain's "now" for a timelock is its **median time past** (MTP) where the chain enforces BIP113, otherwise its tip timestamp. M0 records which rule each chain uses. The swap engine compares deadlines against chain time, never only against the local clock.

## HTLC (hash time-locked contract)

The redeem script, byte for byte:

```
OP_IF
    OP_SIZE <0x20> OP_EQUALVERIFY
    OP_SHA256 <secret_hash:32> OP_EQUALVERIFY
    <recipient_pubkey:33>
OP_ELSE
    <locktime: minimal CScriptNum> OP_CHECKLOCKTIMEVERIFY OP_DROP
    <refund_pubkey:33>
OP_ENDIF
OP_CHECKSIG
```

- The wrapper is **per chain** (`HtlcWrapper` in the chain params; M0 result): **P2SH** on LTC, RDD and DIVI, and **P2WSH** on PEC, which has no P2SH or legacy outputs at all (`docs/chains/pec.md`). **[default]** LTC uses P2SH too, to keep one script path where possible.
- Pubkeys are compressed secp256k1. The secret is 32 random bytes, `secret_hash = SHA256(secret)`. `OP_SIZE 32` stops an attack where the secret has an accepted size on one chain and not the other.
- **P2SH claim** scriptSig: `<sig> <secret> OP_1 <redeem_script>`. **P2SH refund** scriptSig: `<sig> OP_0 <redeem_script>`. **P2WSH** (PEC): the same items as the witness stack, `<sig> <secret> 0x01 <witness_script>` for a claim and `<sig> <empty> <witness_script>` for a refund. A refund transaction sets `nLockTime = locktime` and input `nSequence = 0xFFFFFFFE`.
- Signatures are low-S DER ECDSA with `SIGHASH_ALL`, using the chain's sighash algorithm: **legacy** (LTC, RDD, DIVI, whose P2SH inputs use it) or **BIP143** (PEC's P2WSH). Not all chains have the same transaction layout: **RDD transactions (version 2) carry a trailing `nTime` that the signature does not cover, so their txid can be changed by a third party.** Track HTLCs and spends by outpoint and script, never by txid alone.
- `dex-chain` must provide `build`, `parse` (strict, recognising only exactly this template) and `extract_secret(spend)` (from the scriptSig or the witness), each with test vectors.

## Keys

- BIP44 paths: `m/44'/coin_type'/0'/change/index`. The coin types come from `docs/chains/<coin>.md`. PEC's is undecided, so ask the user.
- **Swap keys:** each swap uses fresh keys from a dedicated account, `m/44'/coin_type'/1'/0/swap_index` **[default]**. `swap_index` comes from a persistent counter and is never reused. That way the recovery words alone can re-derive every swap key and secret. Rebuilding an HTLC also needs its public parameters (the counterparty key, the locktime and the hash). M4 keeps those in the database, in a second copy on disk, and (if adopted) in rescue data on the chain; see [04-swap-engine.md](04-swap-engine.md), "Persistence and recovery".
- **Swap secret:** `HMAC-SHA256(key = swap private key bytes, msg = "dex/swap-secret/v1" || swap_id)`. Deriving the secret this way means a crash cannot lose it either. **Since 2026-12-29** what stands in the place of `swap_id` is `SHA256("dex/swap-secret-id/v1" || swap_id || salt)`, with 32 random bytes `salt` made by whoever holds the secret and saved with the swap before anything is sent (`Record::secret_salt`; swaps saved without one keep the old form). Record this in `docs/protocol.md`.

## Wire encoding (peer-to-peer messages)

- **CBOR** (RFC 8949) via `ciborium`, with deterministic encoding: definite lengths, and map keys in the order the struct declares them. **[default]**
- Every message is an enum with a `version: u16` field (currently 1). Unknown versions are rejected with a typed error, never a crash.
- Maximum message size is 64 KiB. Larger messages are dropped and the peer's score is reduced.
- Every message type is documented in `docs/protocol.md` with a hex test vector. That makes third-party implementations possible.

## New error codes

Error codes are added in `dex-types`, never renumbered, and each comes with a hint. Ranges: 1000–1099 wallet, 1100–1199 storage, **1200–1299 chain/light client**, **1300–1399 swaps/orders**, **1400–1499 network**, 1500 internal. Each stage adds its own codes and lists them in `docs/rpc.md`.
