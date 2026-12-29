# Swap watchers (desktop dexd)

Status: built 2026-12-23 on branch `swap-watchers`, tested with test coins only. Not released.

## The problem

Whoever locks second in a swap (today the taker) is safe only while its dexd runs:

- once the other side claims, the secret is public and the second locker must claim before T1;
- if the other side claims nothing, the second locker must take its refund between T2 and T1. Otherwise a dishonest first
  locker can refund its own coins at T1 and then still claim the other coins with the secret.

A dexd that was off for that whole time lost its coins. The time was 12 hours.

## What changed

1. **More time.** The first locker now proposes T1 = T2 + 48 h (was 12 h). A failed swap therefore keeps the first
   locker's coins for about 60 h instead of 24 h. Takers still accept 12 h, so older dexds can swap with newer ones.
2. **Watchers.** Before the second locker's coins leave, two other dexds hold everything needed to finish for it.

## What a watcher is given

A `WatchJob` (`crates/dex-swap/src/watch.rs`): the two contracts, where coin A is locked, and signed transactions: the
claim of A and the refund of B, each at up to four rising fees, because a watcher cannot sign again. No fee is above a
tenth of the amount. **No key and no secret.** Every transaction pays the owner's own address, so a watcher can only send
it or fail to. It reads the secret from the chain once the other side's claim has shown it.

Order: sign the funding, the refund and the claims; save; hand out; get the answers; only then send the funding.

## What a watcher does

- **Before saying yes** it checks every signature against its contract, and that coin A is locked in a block and unspent.
  It saves the job, then answers.
- **It sends the claim** when the secret is on chain B, or **the refund** once chain B's time is past T2.
- **The owner's own dexd goes first:** nothing is sent for 15 minutes, unless T1 is under 6 hours away.
- **It repeats** every 10 minutes and moves to the next fee after three blocks' time. A job ends only when a spend is
  confirmed as deep as the coin asks for; if a reorganisation takes it out, sending goes on.
- Jobs survive restarts, and saved ones are finished even after `serve` is switched off.
- Limits: 200 swaps in all (`max_swaps`), 20 for one peer, 32 being checked. A job must end within 14 days, and may not
  ask for more than a day of blocks to be read again.

## Whoever locks first

Whoever locks first can be lost for good, a phone ([09-phone-swaps.md](09-phone-swaps.md)) or a computer whose disk
fails, and the recovery words alone do not describe a swap's contract. So it leaves a job too (`first`, version 2 of the
job). Until 0.2.6 a desktop that locked first did not; now every swap is watched (user, 2026-12-29). A swap an older dexd
began gets its watchers once its coins are in a block and the wallet is unlocked. The same dexd may watch both sides
of one swap: two jobs, each counted in its limits.

- **Before its coins leave:** the refund of coin A. The watcher cannot see the coins yet, so it takes the job unseen. To
  keep out swaps that do not exist, such jobs may fill only half of all places, 5 for one peer, and one whose coins are
  not seen within a day is dropped.
- **Once the other side has locked:** the claim of coin B is added.
- **It sends the refund** once chain A's time is past T1, both chains have been read to the end, and the owner's claim is
  neither in the chain nor still possible. So it never takes both coins.
- **It sends the claim** only after the chain has shown the secret, which only the owner can start: to resend or raise a
  claim that is stuck. The owner goes first for 15 minutes, unless T2 is under 3 hours away.

A job is named by both contracts and both amounts. LTC's signatures of the old kind do not cover the amount, so without
this a watcher could pass on a cut-down copy with a false amount, and the owner's true job would not be added to it.

## Finding watchers

A dexd with `[watch] serve = true` announces itself in the peer network. The owner of a swap asks those named in
`[watch] peers` first, then announced ones, **never the one it is swapping with**. Every 30 minutes it checks they still
have the job and replaces one that has gone. Messages use the order-book protocol with first byte 2 (watch this) or 3
(would you?); a dexd that does not know them answers with nothing, so older peers are unaffected.

`require = false` (default): if two cannot be found the swap goes on, waiting at most 3 minutes, and the swap page says to
keep dexd running. `require = true`: the swap is refused before it starts, and coins never leave without two watchers. The phone always
requires them.

## What is left

- Coins can still be lost if the second locker **and** all its watchers are off or fail for the whole gap, if a claim
  cannot get into a block in that time, or if a chain is rewritten deeper than the confirmations waited for.
- A watcher is trusted to act, not with coins. A maker could run many watchers and hope two of its own are picked, so name
  your own in `[watch] peers` if you have one. It would still need your dexd to be off.
- A watcher learns which peer owns the two contracts. The contracts themselves are public on the chains.
- If someone alters the funding's id before it is mined (possible on RDD and DIVI), the refund held by watchers no longer
  fits. The owner's dexd hands out a new one when it sees this; until then only the claim is covered.

## Open questions

1. **Should watchers be required by default?** Not until enough public dexds serve: today that would stop every swap.
2. **Who serves?** Two are needed. The master node can be one.
