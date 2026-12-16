# Checklist: a small DIVI <-> RDD swap between two computers on one network (mainnet)

Status: written 2026-12-11, **not yet followed by anyone**. dexd 0.1.11 has passed full DIVI/RDD swaps on regtest nodes only (`crates/dex-node/tests/swap_divi.rs`). This is its first run on the real chains. Treat every step as a test and write down anything odd.

**Use a small amount.** A couple of pounds' worth of each coin. The swap is designed so that either both sides are paid or each gets its own coins back, but this is the first real run.

## 0. Before you start
- [ ] Both computers run **dexd 0.1.11** (`dexd --version`). Version 0.1.10 asks for 30 confirmations and refuses 10.
- [ ] Both computers have a **different** wallet. Call them **A** (the maker: sells DIVI for RDD) and **B** (the taker: pays RDD for DIVI). You can swap roles; only the commands change.
- [ ] A holds DIVI, B holds RDD (a little of the other coin helps for fees only if you want to swap back later).
- [ ] Each wallet's **recovery words are written down on paper** before any coins are sent to it.
- [ ] Both computers can stay on, awake and online for **at least 2 hours**. A swap has deadlines (`deadline` in `swap.status`): if dexd is off past them, the swap fails safe by refund, but you wait.
- [ ] Optional, saves bandwidth: in `dexd.toml` (in the data folder, `~/.dexd`), set `enabled = ["DIVI", "RDD"]` under `[coins]`. The default also follows BTC and LTC. Restart dexd after changing it.

## 1. Start and sync (both computers)
```
dexd                                   # leave it running (a terminal of its own)
dex-cli check                          # self-test: all lines should pass
dex-cli ui                             # opens the web UI again (dexd also opens it at start on a desktop)
```
- [ ] DIVI and RDD show **amber rings** while they sync and **green "up to date"** when both the headers and the wallet scan are done. The first sync on mainnet can take several minutes.
- [ ] Send, offers and swaps are blocked while a coin says "reading blocks" (error 1207). That is expected.

## 2. Create the wallets (each computer)
```
dex-cli wallet.create                  # asks for a password; shows the words ONCE
dex-cli wallet.backup_challenge        # asks for three of the words
dex-cli wallet.confirm_backup words='["...","...","..."]'   # in the order asked
```
- [ ] Words written down and the backup confirmed. `swap.start` refuses an unconfirmed backup.
- [ ] The wallet is unlocked (`dex-cli wallet.status`). Unlock with `dex-cli wallet.unlock` if not.

## 3. Fund the wallets
```
dex-cli receive DIVI                   # on A: shows a DIVI address; send a small amount to it
dex-cli receive RDD                    # on B: shows an RDD address; send a small amount to it
```
- [ ] Send **one small test amount first** if you want to check the address works, then the rest.
- [ ] Wait until `dex-cli balance` shows the coins as **confirmed** (not only "unconfirmed" or "immature"). The wallet card says "ready to use" only when the coin is up to date.

## 4. Connect the two computers
They should find each other by themselves on the same network (mDNS). Check on each:
```
dex-cli net.info                       # peers: the other computer should appear within a minute
```
- [ ] If not, copy a line from `listen_addrs` on A (one that ends `/p2p/<peer id>` and has A's LAN address, such as `192.168.x.x`) and run on B: `dex-cli net.connect address=<that line>`.

## 5. Make the swap
Pick an amount and a price you both accept. Example: A sells 5 DIVI at 0.8 RDD each (price is RDD per DIVI; the pair name is alphabetical, `DIVI-RDD`).

**On A (maker):**
```
dex-cli orders.create pair=DIVI-RDD side=sell amount=5 price=0.8
```
**On B (taker):**
```
dex-cli book.get pair=DIVI-RDD         # the order should appear within a few seconds
dex-cli swap.quote give="4 RDD" get=DIVI    # shows what B gets, the fees and the time; nothing is locked
dex-cli swap.start quote_id=<id from the quote>
```
(The web UI does the same: Swap view.)

- [ ] The quote's fees and time look reasonable. Stop here if anything looks wrong.
- [ ] After `swap.start`, the maker accepts by itself because the proposal matches its order.

## 6. Watch it
```
dex-cli swaps.list                     # on either computer
dex-cli swap.status swap_id=<id>       # plain-English state, progress, deadline, what you must do
```
Expected path: *waiting for accept -> maker locks DIVI -> (10 confirmations) -> taker locks RDD -> (10 confirmations) -> maker claims RDD -> taker claims DIVI -> completed*. With 60 s blocks, expect roughly **30 to 40 minutes** in total.
- [ ] **Keep both dexd running** the whole time. The wallet can be locked after the swap starts (claims and refunds are signed ahead).
- [ ] When both say `completed`, check `dex-cli balance` on both: A has RDD, B has DIVI (each less the network fee).

## 7. If something goes wrong
- **Nothing is lost by waiting.** If the other side disappears, each side's coins come back by an automatic refund after the swap's timelock (hours, not minutes). Keep dexd running; it does this by itself.
- To look: `dex-cli swaps.get swap_id=<id>`, `dex-cli swaps.events swap_id=<id>`.
- To save everything dexd knows about a swap for support: `dex-cli swaps.export swap_id=<id>` (it holds no key or secret). A copy is also kept in `<datadir>/swaps/<id>.json`.
- `dex-cli swaps.refund_now swap_id=<id>` asks for the refund as soon as the timelock allows it.
- If dexd crashes, `crash.log` in the data folder says what and where. Restart dexd; unfinished swaps resume.
- Send me: the output of `dex-cli check`, `swaps.export`, the last 100 lines of dexd's output, and `crash.log` if it exists. They hold no secrets.

## What this does not test
Another network (NAT, relay), Windows, a swap with a third coin, a crash or restart in the middle, and a refund. Do those as separate tests once this one is done; the restart test is the most valuable (stop dexd on one side during step 6, start it again, and check the swap carries on).
