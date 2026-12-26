# Swaps on the phone (approved 2026-12-23; stages 1 to 4 built and tried on a real phone with test coins; stage 5, small real swaps, begun)

**Build order (user, 2026-12-23):** first, in the desktop dexd, watchers and a longer gap between the refund times
([10-swap-watchers.md](10-swap-watchers.md)); then the reversed order for phones described here.

The phone runs dexd's own swap engine (`dex-swap` through `dex-node`) and talks to the other side as any dexd does.
Stage one is **taking an offer** ("Swap now"). Publishing offers was added on 2026-12-26 (see "Offers made on the phone").

**Requirement (user, 2026-12-23): it must not be possible for anyone to lose coins.**

## The change that makes it safe: the phone locks first

In dexd today the offer's publisher (maker) locks first and holds the secret. Whoever locks second must be running to
claim once the secret appears, or loses. A phone cannot promise that. So when a phone takes an offer the order is
reversed: **the phone locks first and holds the secret; the maker's dexd locks second.** In the engine the phone plays
today's maker part and the desktop plays today's taker part.

**How it begins (built, `crates/dex-node/src/lock_first.rs`).** The taker sends the offer's owner an ask: a new swap id,
the offer, both coins and both amounts (order-book protocol, first byte 4, then CBOR `[1, ask]`). The owner checks it
against its offer to the unit, that it holds the coins, and that watchers can be found if it requires them. It answers
yes (1) or no (3 and a reason), and on yes sends the ordinary `Propose` with that swap id. The taker accepts it only if it
is exactly what it asked for, from the same peer, once. The rest is the ordinary swap, with the same saved steps,
deadlines and watchers. Older dexds answer with nothing, and the taker is told the owner cannot do this.

`swaps.take` has `lock_first`; the owner must set `[swaps] taker_locks_first = true`. On mainnet both sides
refuse more than the size limit below.

Nobody can learn the secret unless the phone itself chooses to claim, while it is awake. Until then a switched-off
phone only delays things: the maker gets its coins back after T2, and the phone can take its own back after T1, a day
later or a month later.

| When the phone switches off | What happens | Coins lost |
|---|---|---|
| Before locking | The swap lapses | None |
| While sending its lock | The saved transaction is sent again, or nothing was locked | None |
| After locking, before claiming | Both sides take their own coins back | None |
| While sending its claim | If a peer took it, it is on the network. If none did, the secret is still unknown, and it is not shown after the deadline | None, see below |
| Just after sending its claim | The claim is already on the network | None, see below |

T2 (the maker's refund) is about 12 h ahead and T1 (the phone's) about 60 h.

## What is left, said plainly

No swap of this kind can rule out every loss. It depends on each claim reaching the chain before the other refund:

- **The phone's claim must confirm before T2.** It is only sent with at least 3 h to spare, at a fee that can be
  raised, and kept up until confirmed. It could still fail if the chain jammed for hours.
- **The maker's dexd must claim before T1** (about 48 h after T2) once the secret is out. This is the duty every dexd
  taker has today. If it stays off that long, its two watchers claim for it; coins are lost only if they all fail.
- **A chain that is rewritten** deeper than the confirmations waited for breaks any swap.

## The refund is kept off the phone (built)

The phone's recovery words alone do not describe a swap's contract, so a phone that is destroyed while its coins are
locked would lose them. Therefore **its coins never leave before two other dexds hold its signed refund**
([10-swap-watchers.md](10-swap-watchers.md), "Whoever locks first"). If two cannot be found, the swap is refused with
nothing begun. Once the other side has locked, they are given the phone's claim as well, at several fees. They cannot
start that claim, because they do not know the secret; they only finish one the phone has already sent.

The coins come back to an address of the phone's own wallet, so a new phone with the same recovery words has them.
(Saving the refund to a file, the other way decided on, is not built.)

What this does not cover: on RDD and DIVI someone can change a transaction's id before it is mined. If that happens to the
phone's lock **and** the phone is lost before it is next switched on, the refund held by the watchers no longer fits.

## The price

- Whoever holds the secret can wait and decide whether to finish, as prices move. Today that is the maker; here it is
  the phone. Makers need a setting to accept phone takers, and may want shorter times.
- A phone whose swap fails waits about two and a half days for its own coins.
- **Phone swaps start with a size limit** (user, 2026-12-23): about 50 dollars, as fixed amounts at that day's prices: 0.00106
  BTC, 1.18 LTC, 2,870,000 RDD, 28,700 DIVI (`most` in `lock_first.rs`). On the phone it covers either side of the swap, and
  all its unfinished swaps together; the offer's owner checks each swap.
- A phone that walks away leaves the maker's coins tied up until T2.

## Stages (each tested on regtest before the next)

1. **Reversed swap between two desktop-style nodes. Done 2026-12-23.** The first locker switched off at 75 moments of a
   swap, for 10 minutes to 3 weeks (750 runs, simulated): always both paid or both refunded. On real regtest nodes, from
   an offer in the book, with the first locker switched off and restarted while its coins were locked.
2. **Engine in the app. Done 2026-12-23, test networks only, no screens yet.** The node the app already ran to find
   offers (`crates/dex-mobile/src/peers.rs`) is, on a test network, a whole dexd: chains, wallet, swaps. The app asks it
   with dexd's own method names (`dex_swaps_json`, `crates/dex-mobile/src/swaps.rs`), and `swaps.take` always locks first.
   In the background it keeps running only while a swap is unfinished. Tested as a separate process on real regtest
   nodes: killed (SIGKILL) 14 times across every step of one swap, which completed; and killed with both sides locked
   and off for three days, after which both had their own coins back.
   Still separate from this: the app's own balance and sending code (`chains.rs`, `own.rs`), which should later use the
   engine too, so that the two can never spend the same coin or follow the chains twice.
3. **The off-phone refund. Done 2026-12-23, test networks only.** Simulated: the phone destroyed at 60 moments of a swap,
   from just after sending its lock: always both paid or both refunded; a stuck claim is raised by the watcher; a watcher
   never starts the claim and never takes both coins. On real regtest nodes: phone and its files deleted with both sides
   locked; the watchers sent the refund, and a new phone with only the recovery words had the coins back.
4. **Screens, a notification and Android's foreground service.** Built 2026-12-23, and tried the same day by the
   user on a real phone over Wi-Fi: three swaps, all completed. **Still to be tried: a swap as long as a real one** (over
   an hour, where Android's battery saving bites harder; these took minutes). Price, start, progress, refund and cancel screens (`mobile/lib/src/swaps.dart`) over dexd's own
   `swap.quote` and `swap.start`, always locking first. Whole swaps were run through these screens on a computer with the
   real core and real regtest nodes (`mobile/live_test.sh`).
   `SwapService.kt` keeps the app alive with the screen off while a swap has something to do, and takes it up again if
   Android ended the app. It stops when only a refund is left to wait for: the watchers hold that, and two days of
   waiting would empty the battery. Locking the app also locks the engine's wallet, at once or as soon as no swap needs
   it. A build for test coins is a separate app with its own wallet; in the ordinary build nothing has changed.
5. **Small real swaps**, LTC with RDD or DIVI. Only then switched on by default.

## Trying it

1. `LISTEN=<this computer's home address> BITCOIND=... LITECOIND=... cargo run -p dex-mobile --example playground` starts
   test chains, a dexd with an offer and two watchers on this computer, and makes a block every 5 seconds (`BLOCK_SECS`).
2. `HOST_FOR_PHONE=<the same address> ./mobile/build.sh testcoins` builds the app "dexd TEST". Install it on a phone that is
   on the same Wi-Fi. (On a USB cable instead: leave both addresses out and use `adb reverse` for each port.)
3. Make a wallet in it, confirm the words, and tap "Get test coins" on the Swap tab.
4. Swap LTC for BTC. Try it with the screen off, with the app swiped away, and with the phone in flight mode. (Test
   blocks come every 5 seconds, so times are much shorter than with real coins.)

## Before real coins: found while building the screens

- An offer does not say whether its owner lets the taker lock first (`taker_locks_first`, off by default). The phone finds
  out by asking, and is refused. Either the default changes or offers have to say it.
- (Done, 2026-12-23.) The app's balances and payments were its own code beside the engine, so the two could have spent the
  same coins. Now dexd's wallet is the app's only one, with real coins too: see "One wallet" below.

## One wallet

- `wallet.*` and `app.state` in `crates/dex-mobile/src/swaps.rs` are dexd's own functions. The app's own chain scan, payment
  signer, outbox and checks of the gateway's coins are gone, and the wallet asks no gateway for anything.
- **Taken over on the first start** (`crates/dex-mobile/src/outbox.rs`, `crates/dex-node/src/takeover.rs`): signed payments
  not yet in a block (before any coin can be chosen; if they cannot be read the wallet stays shut), the number of addresses
  given out, and the date to read each chain from. The coins are then read once more from that date.
- **While locked** balances and payments are still shown and kept up to date (`crates/dex-node/src/view.rs`). For that a copy
  of the scan, which holds addresses and amounts but no key, is kept readable in the app's private folder that Android leaves
  out of backups. It is only ever shown: unlocking drops it and goes on from the copy sealed with the wallet's key.
- **The date:** a desktop dexd reads from a checkpoint, up to three months of blocks more than a new wallet needs. A phone
  gives a date, and until its block is known the wallet is "still being read", never empty. The block is worked out from the
  usual time between blocks and then checked against the block's own time, so a chain that ran fast cannot hide a coin.

## Offers made on the phone (2026-12-26)

Whoever takes an ordinary offer locks second, and the offer's maker locks first and holds the secret. So the phone is on its
safe side here without any new order of steps. What had to be added:

- **Its refund is held by two watchers before its coins leave**, as when it takes an offer. The engine asked this only of
  whoever locks second, or of a taker who locks first; `SwapGuard::always` (`WatchSettings::always`, set by the phone's core
  only) asks it of every swap. Without two watchers the taker is told no and nothing is locked.
- **The same size limit** as for taking (about 50 dollars), at publishing and again when someone takes it.
- **The phone never locks second:** it does not let takers lock first. So one phone cannot take another phone's offer yet.
- **It must be on, online and unlocked** for an offer to be up. With the app in the background the core goes on while an offer
  is up, held awake by the same Android service as a swap, with a notification saying so. This uses battery. If Android ends
  the app, the offer leaves other people's lists within ten minutes and a notification says so.
- **The automatic lock** then locks only the screens, because the keys are needed when someone takes the offer. Locking by
  hand asks first, and hides the offers.

## Decided (user, 2026-12-23)

1. When a phone takes an offer, the phone locks first.
2. Its refund is kept off the phone before it locks: with a watcher, or in a file the user saves.
3. No publishing of offers from the phone for now. **Changed 2026-12-26 (user): the phone makes and manages offers too.**
4. Whoever locks second has at least two watchers, and about 48 h between the refund times.
5. A size limit on phone swaps at first: about 50 dollars.
6. For the first real swaps both watchers run on the user's main server. **What that leaves open:** if that server fails and
   the phone is lost during the same swap, the coins in it are lost. A second host is needed before anyone else uses this.
   **2026-12-24:** the app now names one watcher on the main server and one on a second host, run by another person.

This replaces the gateway watchtower in [08-mobile-gateway.md](08-mobile-gateway.md).
