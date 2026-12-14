# Swap protocol, version 1

Messages between the two parties of a swap. They are hints: each side decides from what it sees on the chains, and never trusts a message about money. The rules (timelocks, deadlines, checks before each irreversible step) are in `docs/spec/04-swap-engine.md` and `docs/decisions.md`.

## Encoding

CBOR (RFC 8949) as written by serde: `[version, message]`, where `version` is `1` and `message` is a one-entry map from the message name to its fields. At most 64 KiB; anything larger, with trailing bytes, with another version, or nested deeper than 16 levels is refused. 32-byte values (swap id, order id, secret hash, txid) and 33-byte public keys are CBOR byte strings. Amounts are unsigned integers in the smallest unit.

## Messages

| Name | Fields | Sent by |
|---|---|---|
| `Propose` | `swap_id`, `order_id`, `coin_a`, `coin_b`, `amount_a`, `amount_b`, `taker_recipient_pk_a`, `taker_refund_pk_b` | taker |
| `Accept` | `swap_id`, `terms`: `secret_hash`, `maker_refund_pk_a`, `maker_recipient_pk_b`, `t1`, `t2`, `n_a`, `n_b` | maker |
| `Reject` | `swap_id`, `reason_code`, `message` | maker |
| `Ack` | `swap_id` (the taker checked the terms; the maker may lock now) | taker |
| `FundingNotice` | `swap_id`, `coin`, `txid`, `vout` (a hint only) | either |
| `Abort` | `swap_id`, `reason_code`, `message` (only valid before the sender locked coins) | either |

`coin_a` is what the maker gives and the taker gets; `coin_b` is what the taker gives. `t1` and `t2` are the refund times of the maker's and the taker's contracts.

## Test vector

`Ack { swap_id: 0xab * 32 }` encodes to

```
8201a16341636ba167737761705f69645820abababababababababababababababababababababababababababababababab
```

(`82` array of 2, `01` the version, `a1` a map of one entry, `63 41636b` the text "Ack", `a1` a map of one field, `67 737761705f6964` the text "swap_id", `58 20` a 32-byte string.) The same vector is pinned in `crates/dex-swap/src/msg.rs` (`encoding_is_stable`): any change to it is a protocol change and needs a new version number.


## Trade reports (gossip topic `dex/<network>/trades/1`)

A finished swap is announced as a message `[1, report]` in CBOR (at most 32 KB; about 4 KB in practice). The report has, for each of the two coins, `coin`, `vout` and two transaction proofs (`fund`: the contract's funding transaction; `claim`: the transaction that spent it). A transaction proof is `raw` (the serialized transaction), `height`, `index` and `branch` (the merkle branch, 32 bytes per level, concatenated). Nothing is signed.

A receiver checks it with its own headers and decides: `Accept` (checked, new: shown and passed on), `Ignore` (cannot tell yet, already known, too small or too old, or over the rate limit: dropped quietly) or `Reject` (does not check out: dropped, sender marked down). The checks are listed in docs/decisions.md ("Verified trade feed"). Peers drop reports beyond 30 per peer or 120 in all per 10 minutes. A dexd that does not know the topic never joins it, so older versions see none of this traffic.
