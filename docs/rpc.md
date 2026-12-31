# dexd JSON-RPC reference

JSON-RPC 2.0 over HTTP `POST /` (WebSocket on the same port), default `127.0.0.1:7650`.

**Authentication:** send `Authorization: Bearer <token>`, where the token is the contents of `rpc.cookie` in dexd's data folder (`~/.dexd` by default). A new token is made each time dexd starts.

**Parameters** may be given by position (array) or by name (object).

**Errors** have a stable numeric `code`, a plain-English `message`, and `data.hint`, a suggested fix:

| Code | Meaning |
|---|---|
| 1000 | Invalid parameters |
| 1001 | A wallet already exists (never overwritten) |
| 1002 | No wallet yet |
| 1003 | Wallet is locked |
| 1004 | Wrong password |
| 1005 | Invalid recovery words |
| 1006 | Password too short (minimum 8 characters) |
| 1007 | Backup words did not match |
| 1008 | No backup challenge open |
| 1009 | Wallet file damaged |
| 1100 | Storage error |
| 1500 | Internal error (a bug) |

Example:

```
curl -s -H "Authorization: Bearer $(cat ~/.dexd/rpc.cookie)" \
     -d '{"jsonrpc":"2.0","id":1,"method":"wallet.status","params":{}}' http://127.0.0.1:7650/
```

## wallet

| Method | Params | Result |
|---|---|---|
| `wallet.status` | – | `WalletStatus` |
| `wallet.create` | `password`, `word_count?` (12 or 24, default 24) | `{words, warning, next_step}`. The only time the words are shown. Leaves the wallet unlocked. |
| `wallet.restore` | `password`, `words`, `since`? | `WalletStatus` (backup counts as confirmed). `since` is the day the wallet was first used (`YYYY-MM-DD`, `YYYY-MM`, or `all`); see `wallet.rescan` |
| `wallet.unlock` | `password`, `timeout_secs?` | `WalletStatus`. While locked, the status also says `offers_hidden` (how many "until cancelled" offers others cannot take) and `missed_takes` (how often someone tried since; no coins moved) |
| `wallet.auto_unlock_on` | `password` | Has dexd unlock the wallet by itself whenever it starts, so offers come back with nobody there. Off by default; `wallet.status` says `auto_unlock`. A second encrypted copy of the wallet (`wallet.auto`) is kept, and its random key goes in the system's password store: GNOME Keyring or KWallet through `secret-tool`, the macOS login keychain, or on Windows a file only that Windows user can decrypt. 1010 `AutoUnlockUnavailable` if that does not work. Whoever can use the computer account can then use the coins. Not for paired devices. |
| `wallet.auto_unlock_off` | | Ends that, and removes the copy and the key. |
| `wallet.lock` | – | `WalletStatus` |
| `wallet.backup_challenge` | – | `{positions, instructions}`: three 1-based word positions, smallest first |
| `wallet.confirm_backup` | `words` (array, in the order of `positions`) | `WalletStatus`. One attempt per challenge. |

`WalletStatus` = `{exists, unlocked, backup_confirmed, unlocked_until (unix secs or null), next_step}`.

## node

| Method | Params | Result |
|---|---|---|
| `node.restart` | | Restarts dexd with the same arguments; an unlocked wallet stays unlocked. 1702 while a swap is running. Not for paired devices. |
| `node.start_at_login` | `on` | Has dexd start when the user logs in (Linux, macOS, Windows), or ends that. `node.info` says `starts_at_login`. Not for paired devices. |
| `node.info` | – | `{version, network, data_dir, rpc_listen, uptime_secs, starts_at_login}` (`network` is `mainnet`, `testnet` or `regtest`) |
| `node.methods` | – | list of every method name |
| `node.stop` | – | shuts dexd down cleanly. If it has not finished 10 seconds after the request (a connection that will not close, a task that will not end), dexd logs what it was waiting for and ends anyway; swap state is saved before every step, so nothing is lost. The same applies to SIGTERM and Ctrl+C. |

## Networks and data folders

dexd runs on one network, chosen with `network = "..."` in `dexd.toml` or `--network` (mainnet, testnet or regtest; default mainnet). Mainnet data lives in the data folder itself (`~/.dexd`); testnet and regtest use `~/.dexd/testnet` and `~/.dexd/regtest`, each with its own wallet, database and `rpc.cookie`. `dex-cli --network regtest` finds the matching cookie.

## Error codes added by M2 (chain layer)

| Code | Name | Meaning |
|---|---|---|
| 1200 | `CoinNotSupported` | The coin is not enabled yet |
| 1201 | `InvalidAddress` | Address malformed, or for another coin or network |
| 1202 | `InsufficientFunds` | Balance too low for the amount plus the fee |
| 1203 | `FeeTooHigh` | The fee would be more than 10% of the amount |
| 1204 | `InvalidAmount` | Not a plain decimal, too many decimals, below dust, or below the fee |
| 1205 | `InvalidTransaction` | Transaction data damaged or not for this coin |
| 1400 | `NotAllowed` | A paired device calls a method its role does not allow, or its login was removed |
| 1401 | `PairingFailed` | A pairing code is wrong, already used or expired, or the owner declined |
| 1700 | `UpdateFailed` | An update could not be checked or installed (no connection, a download that did not match its signed checksum, or a folder dexd cannot write to). Nothing was changed |
| 1701 | `UpdateUnavailable` | There is nothing to install: no newer release is known, it is already installed and waits for a restart, or this build has no release key or no program for this system |
| 1702 | `UpdateBlocked` | A swap is running; dexd never updates while one is |
| 1600 | `ClockWrong` | This computer's clock is 4 minutes or more different from what other computers say, so an offer could not be seen by others; `orders.create` is refused until it is fixed |
| 1207 | `WalletScanning` | `wallet.send` (also as a dry run) while dexd is still reading blocks for this coin's wallet: the balance is incomplete. Wait for `scanning: false` in `wallet.balance` |
| 1208 | `TradeTooSmall` | `orders.create`, when the smallest part of the offer is so small that a swap's network fees (about 1,150 bytes at the coin's default fee rate, on each coin) would be more than a tenth of it. The message gives the least amount. Also `swaps.take` (and so `swap.quote`/`swap.start`), when the amount to take is below that least: the message says the least, or that the whole offer is too small to take. Offers from other peers with a smaller smallest part are listed in the book anyway (2026-12-17); `swap.quote` leaves out the ones it cannot take. Not applied on regtest |



## coins.list

Every coin dexd follows. No parameters. Returns a list of:

| Field | Meaning |
|---|---|
| `coin`, `network` | Ticker and network |
| `enabled` | Always true for listed coins |
| `state` | `starting`, `connecting`, `syncing` or `synced` |
| `synced`, `progress` | Whether headers are up to date, and 0.0 to 1.0 |
| `peers` | Connected peers (up to 8, each in a different network group) |
| `tip_height` | Best header we have validated |
| `verified_height` | Highest block dexd trusts for swaps. On RDD and DIVI, one that at least 3 peers in different network groups have delivered |
| `peer_height` | Highest height a peer reports |
| `swaps_paused` | True while peers disagree deeply about the chain: no new swaps on this coin |
| `warnings` | Plain-English problems, for example "Waiting for peers" |

Coins are chosen in `dexd.toml` under `[coins] enabled`.


## wallet.new_address

`coin` (for example `LTC`). The wallet must be unlocked. Returns `{coin, address, index, qr}`: the next unused receive address. `qr` is the plain address as a QR code, one string per row (`1` dark, `0` light, no border; draw it with a 2-module light margin). It is left out if the address cannot be encoded. The counter is saved, so an address is never handed out twice. dexd also watches the 20 addresses after it.

## wallet.balance

Optional `coin`. Returns one entry per coin:

| Field | Meaning |
|---|---|
| `confirmed`, `confirmed_units` | Spendable coins, as a decimal string and in the smallest unit. Mined or staked coins count only after 100 confirmations (a conservative value for all coins) |
| `immature`, `immature_units` | Mined or staked coins not yet spendable |
| `unconfirmed`, `unconfirmed_units` | Always zero for now: dexd does not look at mempools yet |
| `available`, `available_units` | The part of `confirmed` that nothing has a claim on. `available`, `in_offers` and `for_swaps` always add up to `confirmed` |
| `in_offers`, `in_offers_units` | The part of `confirmed` that your offers promise, paused ones included, as far as the wallet covers them. It has not left the wallet: `wallet.send` can still spend it, and offers the wallet then no longer covers are not renewed |
| `for_swaps`, `for_swaps_units` | The part of `confirmed` that running swaps are about to lock, with the network fee of locking it. New offers and swaps cannot promise it again |
| `locked_in_swaps`, `locked_in_swaps_units` | Locked in running swaps. It has left the wallet, so it is not in `confirmed`: it pays for what you get, or comes back to you |
| `scanned_height`, `verified_height`, `scan_from`, `scanning` | How far dexd has read blocks for the wallet, and whether it is still reading. Progress is `(scanned_height - scan_from + 1)` of `(verified_height - scan_from + 1)` blocks. The same progress is logged on the console every 10 seconds while a scan is far behind |
| `history_complete` | False when the wallet was restored and the scan starts at a checkpoint, so older coins may be missing |
| `warnings` | Plain-English notes (still scanning, older coins missing) |

The wallet must have been unlocked since dexd started: dexd only learns the wallet's addresses on unlock, and error 1003 (wallet locked) is returned before that.


## wallet.send

`coin`, `address`, `amount` (a decimal string such as `"1.5"`, never a number), optional `fee_per_kb` (decimal string, default the coin's default fee rate) and optional `dry_run` (true to only work out the fee and change) and optional `password`. **A paired device must give the wallet `password` for every real send** (not a dry run), even when the wallet is unlocked: a wrong or missing one is error 1004 before anything else is looked at. Programs on this computer do not need it.

Returns `{coin, txid, to, amount, amount_units, fee, fee_units, change, change_units, summary, dry_run, broadcast_peers, warnings}`. `summary` is a sentence such as "Sends 10.0 LTC to mxkw..., fee 0.0000226 LTC".

- The signed transaction is saved to the database **before** it is sent, so a crash cannot lose it. If no peer could be reached it is kept and `warnings` says so; dexd sends it again every 10 minutes until a block settles it.
- Coins already promised to a pending payment are not used again; immature mined or staked coins are not used.
- `warnings` also says, in a dry run too, when the payment takes coins your offers need (those offers are then paused) or coins a swap is about to lock. Show it before asking the user to confirm.
- A fee above 10% of the amount is refused (error 1203). The address is checked for this coin and network (1201), the amount for format and precision (1204), and the balance for the amount plus fee (1202).
- While dexd is still reading blocks for the wallet it refuses to send (1206): it does not know the full balance yet.

## wallet.transactions

`coin`, optional `limit` (default 50, at most 500) and `before` (a block height cursor: only older transactions). Newest first, pending ones before confirmed ones. Each entry: `txid`, `status` (`pending` or `confirmed`), `height`, `confirmations`, `direction` (`received`, `sent`, `self`), `net` (signed decimal string, a minus sign for outgoing, fee included), `received`, `sent`.

## swaps.* (M4)

Until the peer network exists (M5), two dexd instances exchange swap messages by hand: each side's `swaps.outbox` gives hex messages to carry to the other side's `swaps.receive`. The wallet must be unlocked, and stays unlocked while a swap is unfinished.

| Method | Params | Result |
|---|---|---|
| `swaps.propose` | `coin_a`, `coin_b`, `amount_a`, `amount_b` (decimal text), `peer?` | `SwapInfo`. You are the taker: you give `amount_b` of `coin_b` and get `amount_a` of `coin_a`. With `peer` (the other dexd's address from its `net.info`) the proposal is sent over the peer network; without it, it waits in `swaps.outbox`. |
| `swaps.proposals` | | `ProposalInfo[]`: proposals from other parties waiting for `swaps.accept` or `swaps.reject` (`swap_id`, `give_coin`, `give_amount_units`, `get_coin`, `get_amount_units`, `summary`) |
| `swaps.receive` | `message` (hex) | `{swap_id, kind, info, proposal}`. `kind` is `proposal` (waits for `swaps.accept`) or `swap`. |
| `swaps.accept` | `swap_id` | `SwapInfo`. You become the maker. Your coins are locked only after the taker confirms. |
| `swaps.reject` | `swap_id` | Text. Nothing was locked. The other side is told over the peer network. |
| `swaps.list` | | `SwapInfo[]`, newest first |
| `swaps.get` | `swap_id` | `SwapInfo`. Besides the status fields it has `sides`: two entries (coin A, then coin B), each `{coin, amount_units, locked_by ("you" or "them"), state ("waiting", "locked" or "spent"), confirmations, required, txid}`, as this dexd last saw the chains. `txid` is null until the lock is seen. It also has `steps`: the stages for a step display, each `{text, state ("done", "current" or "todo"), confirmations?, required?}` (the last two only on a step about a lock that has been seen on the chain, or about your own claim once it shows on the chain: "Claiming their RDD" (it reads "You have claimed" once the swap is complete) counts the claim's confirmations, starting at 0 as soon as the step is reached, until the swap is complete), worded as milestones ("Their RDD is locked"; while a lock step is the current one it reads "Locking your DIVI" or "Waiting for their RDD to be locked" and counts from 0 confirmations). A swap that is refunded gets its own ending, and one that ended before any coins were locked has an empty list. |
| `swaps.abort` | `swap_id` | `SwapInfo`. Only before any of your coins are locked. |
| `swaps.refund_now` | `swap_id` | `SwapInfo`. Checks right now instead of at the next 5-second round. Refunds happen by themselves once the refund time has passed. |
| `swaps.export` | `swap_id` | The swap as plain JSON, with no secret or key: terms, both contracts (redeem script, script pubkey, refund time), funding outputs, and, once signed, your own refund transaction (`a.signed_refund_tx` / `b.signed_refund_tx`, hex) that any tool can broadcast after its refund time. The same JSON is kept up to date in `<datadir>/swaps/<swap_id>.json` (owner-only), as a way back if the database is lost. |
| `swaps.events` | `swap_id`, `after?` | `{events: [{seq, entry}], next}`. The saved steps of the swap after sequence number `after` (default: all), oldest first. Pass `next` back to get only what is new. This is polling; `swaps.subscribe` pushes the same news over a WebSocket. |
| `swaps.outbox` | | `{swap_id, message}[]`. Takes the queued messages. |

`SwapInfo`: `swap_id`, `role` (`maker` if you made the offer, else `taker`), `locks_first` (you lock first and give `coin_a`), `state` (a short fixed name such as `waiting_for_b`, `claiming_b`, `completed`, `refunded`, `aborted`), `coin_a`, `coin_b`, `amount_a_units`, `amount_b_units`, `status` (plain English), `progress_percent`, `deadline` (Unix time by which dexd must be online), `user_action`, `finished`, `reason`, `watchers` (how many other dexds are ready to finish this swap for you; absent when it does not apply, see `watch.status`).

Error codes: 1300 `SwapsActive` (`wallet.lock` while a swap runs that still needs the wallet; swaps whose claim and refund were signed ahead of time do not block it), 1301 `SwapNotFound`, 1302 `InvalidSwapMessage`, 1303 `SwapNotPossible`.

## net.* (M5)

The peer network listens on `[p2p] listen` in `dexd.toml` (default `/ip4/0.0.0.0/tcp/7651`; `dexd --p2p-listen` overrides it). A dexd's address is shown by `net.info`.

| Method | Params | Result |
|---|---|---|
| `net.info` | | `{peer_id, listen_addrs, peers}`. `listen_addrs` end in `/p2p/<peer_id>` and can be given to another dexd. `peers` lists `{peer_id, address, direction, version, connections}`; `connections` is how many connections are open to it (normally one); `version` is what the peer calls itself (`dexd/0.1.28`) and is absent until it has said so (a moment after connecting). |
| `net.connect` | `address` (`203.0.113.5:7651`, or a full address ending in `/p2p/<peer id>`, which also checks who answers) | The peer's id. Connects now. A dexd on another network (mainnet, testnet, regtest) is refused. |

When swaps are sent over the network, only messages from a swap's own counterparty are accepted. Messages are acknowledged by the peer; sending retries for 2 minutes in the background.

## people.* (who is behind an offer)

Every dexd has an identity of its own (`p2p.key` in the data folder), which signs each offer it makes. Its **code**, such as `K7QF-2M9X-4TRB-8WHC`, is a short form of that identity: nobody else can make offers under it. People tell each other their codes and save them under names of their own.

Names stay on your computer. A dexd never tells others a name for itself, because anyone could call themselves anything. **A known person changes nothing about how a swap is checked**: the swap protects your coins from a stranger and a friend alike.

- `people.list` — `code` (your own, or `null` with the peer network off), `only_saved`, and `people`: those you saved, by name, then the others you have completed swaps with (`name` is `null`). Each has `code`, `name` and `swaps_done`, counted from your own swaps.
- `people.save code name` — names a code, or renames it. Small letters, missing dashes and O for 0 are fine; most typing mistakes are noticed. A whole peer id will do too. Two people cannot have the same name.
- `people.remove code` — forgets the name.
- `people.only_saved enabled` — with `true`, `book.get` and `swap.quote` leave out offers from everyone you have not saved (`hidden_count` in `book.get` says how many; the suggested price still comes from everyone's offers). Anyone can still take your own offers.
- `people.id_backup password` — the identity as one line of text that starts with `dexd-id:`, encrypted with the password (argon2id and XChaCha20-Poly1305, as the wallet file is). Your recovery words do not bring the identity back. It holds no coins, but whoever has it and its password can pass for you.
- `people.id_restore backup password` — takes over the identity in a backup and restarts dexd. Refused while a swap runs or you have offers. The identity there was is kept as `p2p.key.<its code>`. **Never use one identity on two running dexds**: other people could then reach only one of them.

The same three fields are in `person` of every offer in `book.get`, every fill of `swap.quote` and every swap (`null` on your own offer, and for a swap that did not run over the peer network).

A paired phone may call `people.list` with any role, and save, remove and `only_saved` with the trade role; the two `id_*` calls work only on the computer itself.

## watch.*

If dexd is off for too long during a swap, or its computer is lost, your coins in it could be lost too. So before your coins leave, in every swap, dexd hands the refund and what finishes the swap, already signed, to two other dexds. If two cannot be found it goes on after a search of at most three minutes, warns (in the log and on the swap's page) and keeps looking. See `[watch]` in `dexd.toml` and [the design](spec/10-swap-watchers.md).

| Method | Params | Result |
|---|---|---|
| `watch.status` | | `{serving, swaps, max_swaps, required, wanted}`: whether this dexd watches other people's swaps, how many it is watching now and takes at most, whether your own swaps must have watchers before your coins are locked, and how many each looks for. |

With `[watch] require = true`, starting a swap fails with 1303 `SwapNotPossible` when two watchers cannot be found. Nothing has been started then.

## update.*

Finding and installing a newer dexd. dexd looks at GitHub (`github.com/richardltc/dexd`, the latest release) 45 seconds after it starts and every 12 hours, only on mainnet, unless `[update] check = false` in dexd.toml. GitHub sees this computer's internet address; nothing about the wallet or swaps is sent.

| Method | Params | Result |
|---|---|---|
| `update.status` | | `{enabled, current, latest, available, page, can_install, checked_at, error, installed, note}`. `enabled`: dexd looks by itself. `latest`: the newest release seen. `available`: `latest` is newer than `current`. `page`: the release notes. `can_install`: `update.install` can install it here (it needs a release key built in and a program for this system). `error`: why the last look failed. `installed`: set after an install, the version waiting for a restart. `note`: plain English for the person. Needs only the view role. |
| `update.check` | | Looks now and returns the same. 1700 `UpdateFailed` if GitHub cannot be reached. Master token only. |
| `update.install` | | Downloads and installs the newest release, then returns `update.status` (`installed` is set). Master token only. |
| `update.restart` | | Stops dexd and starts the installed version in its place, with the same arguments. On Linux and macOS the process id stays the same (a service manager sees no restart). Returns plain English. 1701 `UpdateUnavailable` if no update is installed, 1702 `UpdateBlocked` while a swap is running (nothing is stopped then). An unlocked wallet stays unlocked: it is handed to the new process through a pipe, never through a file. dexd has a new RPC token afterwards, so open pages and `rpc.cookie` readers must reconnect (`dex-cli ui`); dexd opens the page itself when it was started from a terminal on a desktop. Master token only. |

What `update.install` checks, before it replaces anything: the release's `SHA256SUMS` file carries a valid ed25519 signature (`SHA256SUMS.sig`) from a release key built into dexd; each program matches its signed checksum; the version is strictly newer than the running one (an old signed release cannot be replayed); and the new program starts and says it is that version. The download is only from GitHub's own hosts over https. The old program is kept as `dexd.previous` (and `dex-cli.previous`), and `dex-cli` beside dexd is replaced too. It never restarts dexd by itself (a running swap is never touched; call `update.restart`, or restart dexd by hand, and unlock the wallet again, to use the new version) and it is refused while a swap is running (1702 `UpdateBlocked`). 1701 `UpdateUnavailable` when there is nothing to install. 1700 when a check failed: nothing was changed. A dexd built without a release key still reports that an update exists, but cannot install it.

`dex-cli update` checks, shows what is new and asks before it installs.

## trades.*

A live list of swaps that finished on the network. Every entry was checked by this dexd against its own copy of both chains (docs/protocol.md, "Trade reports"); the pair, amounts and time are read from the chains.

| Method | Params | Result |
|---|---|---|
| `trades.recent` | `limit?` (default 50, at most 1000) | `{announcing, trades}`, newest first. Each trade: `pair` (`LTC-RDD`), `base`, `quote`, `base_amount`, `quote_amount` (decimal text), `time` (unix seconds, from the block headers), `id` (the swap's hash lock in hex: the same on both chains). Needs only the view role. |
| `trades.announce` | `enabled` | Switches announcing this dexd's own finished swaps on or off (saved; on by default). Same result as `trades.recent`. Needs the full role. |

A dexd shows a swap of its own right away, and announces it once both claims are 6 blocks deep. The feed keeps up to 1000 trades for 90 days, saved in the database. Trades under 10000 smallest units on either side are not listed. Nothing but a swap's public transactions is ever announced.

## prices.*

Approximate values for showing next to amounts. Off unless switched on (Settings page, `prices.enable`, or `[prices] enabled = true` in dexd.toml; the choice made with `prices.enable` is saved and wins from then on).

| Method | Params | Result |
|---|---|---|
| `prices.get` | | `{enabled, as_of, prices}`. `prices` is empty while off. Otherwise one entry per coin with a usable price: `coin`, `usd_e18` (US dollars for one whole coin times 10^18, an integer as text) and `rough` (only one service had a price). A coin whose two services disagree by more than 15%, or whose prices are older than 30 minutes, is left out. Needs only the view role. |
| `prices.enable` | `enabled` | Switches the services on or off. Same result as `prices.get`. Needs the full role. |

A value is `units * usd_e18 / 10^decimals`; BTC values are the dollar value divided by BTC's dollar price. Use them only to show the user a rough worth: never to work out an amount, accept an offer or run a swap. While on, api.coingecko.com and api.coinpaprika.com see this computer's internet address and the coins dexd follows, nothing about the wallet, offers or amounts.

## orders.* and book.*

- `book.get` rows (and `orders.list`) carry `unconfirmed`: true for another person's offer that dexd saved before it was stopped and reloaded at start-up, and that no peer has sent again since. dexd saves other people's offers every 15 seconds, each is checked again when loaded (signature, times, coins, cancellations), and offers last at most ten minutes, so this only helps across a short restart. An unconfirmed offer is not passed on to other peers; the mark clears when a peer sends the offer again, and the offer disappears when it runs out.
- `orders.create pair side amount price [min_amount] [expires_in]` — signs and announces an order. Without `expires_in` (seconds, at most 86400) the offer stays until you cancel it: dexd signs it again every few minutes (each signed offer lasts ten minutes) while it runs, the wallet is unlocked and the coins are there (`until_cancelled: true`). If the wallet is locked or dexd was off for a while the offer is hidden from others (`live: false`) and comes back by itself once the wallet is unlocked. Peers only ever see an offer that lives ten minutes, so an offer from a dexd that has gone away leaves their books within ten minutes. A take that names the offer's previous id is still honoured for two minutes after a renewal. `pair` is alphabetical (`LTC-RDD`), `side` is `sell` or `buy` of the first coin, `price` is second coin per first coin as a decimal (`50.5`). Needs an unlocked wallet holding what the order gives (on top of other open orders). The smallest part must be large enough that network fees stay under a tenth of it (error 1208 says how much is the least): about 0.0023 BTC, 0.0012 LTC, 0.0115 RDD or 0.0012 DIVI at the default fee rates; the other coin of the pair must meet its own least too.
- `orders.cancel order_id`, `orders.list` — your own orders. Every order row has `base_amount_units` (what can still be taken) and `original_base_amount_units` (what the order was made for). They differ only for your own order after a swap has taken part of it and not given it back; the original amount stays with the order through renewals and part-fills. An order saved by an older dexd shows the two as equal.
- `book.pairs`, `book.get pair [depth]`, `book.watch pair`, `book.unwatch pair` — the order book as seen by this dexd. The result also has `claim_fee_base_units` and `claim_fee_quote_units` (about what the network takes when a swap's coins are collected; it comes out of what you get, so ask for that much more to have a round amount arrive), `suggested_price` (quote coins per base coin, 8 decimals) and `suggested_basis` (plain English): a starting price for making an offer, halfway between the best selling and best buying offer from other people (never your own), or the one side that exists, or, only if `[prices] enabled = true` in dexd.toml and nobody else has offered, a price from two outside services (`suggested_source` is `outside`, and `suggested_basis` says whether both services agreed or only one had the coin); otherwise `null`. `suggested_source` is `offers` or `outside`. It is only a suggestion. It also has `least_base_units` and `least_quote_units`: the least, in smallest units, that a trade of the pair's first and second coin may be, so that network fees stay under a tenth of it (see error 1208); an offer must meet both, at its price. `0` where this is not enforced (regtest). It also has `ask_count` and `bid_count`, how many live selling and buying offers the pair has (yours included), `yours_ask_count` and `yours_bid_count`, how many of those are your own, and `offered_base_units` and `offered_quote_units`: what other people (never you) offer in all their live offers, in smallest units — the first coin on selling offers (what you could buy) and the second coin on buying offers (what you would receive for selling the first coin, rounded down as a swap would be). These are not limited by `depth`. `yours_base_units` and `yours_quote_units` are the same two amounts for your own live offers, so adding them to the `offered_*` pair gives everything on offer on the pair. `offerable_base_units` and `offerable_quote_units` are the most of each coin you could still put into a new offer: what the wallet can spend, less what your other offers already promise, less the network fee of locking the coins for a swap (an offer giving more is refused with error 1202). They are `null` while the wallet is locked or its coins are not known yet.
- `book.subscribe` (`pair?`; ends with `book.unsubscribe`) — live changes, as `book.notification`. `{kind:"book", pair, book}` carries the whole current book of `pair` (top 20 per side) after it changed; `{kind:"own", own}` carries all your own orders after they changed (created, partly filled, cancelled, expired); `{kind:"missed"}` means you fell behind, so call `book.get` and `orders.list`. With `pair`, other pairs' books are not sent (own-order news always is). Changes are noticed within about 2 seconds; nothing is sent while nothing changes.
- `swaps.take order_id amount [lock_first]` — starts a swap with the order's maker (connected to first if needed). A maker accepts automatically only proposals that match one of its own live orders exactly. With `lock_first` (default false) you lock before the offer's owner does and hold the secret, so your dexd can be off for a while without risk ([the design](spec/09-phone-swaps.md)). The owner must have `[swaps] taker_locks_first = true`; otherwise it fails with 1303, as it does on mainnet for more than 0.00106 BTC, 1.18 LTC, 2,870,000 RDD or 28,700 DIVI at a time (on either side, unfinished swaps of this kind included).

Peer settings in `dexd.toml` `[p2p]`: `bootstrap` (addresses to connect to first), `mdns` (find peers on the local network, default true), `target_peers` (connections to keep, default 8), `max_inbound` (most connections others may open to you, default 128) and `max_connections` (most connections of any kind, default 160; keep it above `max_inbound` so dexd can always reach a swap partner). Remembered peers are kept in `peers.txt` and bans in `bans.txt` in the data folder.

`net.info` also returns `reachability` (`unknown`, `public`, `private`), `reach` (the same in plain words: `{state, summary, reason, steps}`, where `state` is `direct`, `relay`, `none` or `checking`, `reason` says why others cannot connect directly and `steps` what the user can do), `external_addrs`, `relays` (peers carrying connections to this dexd when it is not directly reachable) and `known_peers`. `[p2p]` options: `upnp` (default true: ask the router to open the port, with UPnP, NAT-PMP or PCP), `relay` (default true) and `external` (addresses you know are reachable).

`net.ban peer_id [seconds]` and `net.unban peer_id` ban and unban a peer by hand. Peers that send invalid data are banned automatically (for an hour, doubling with each repeat, at most a day); `net.info` lists current bans in `bans`. Bans are saved in `bans.txt`, so restarting dexd does not lift them.

`wallet.rescan [coin] [since]` reads the chain again for the wallet's addresses and looks further into the addresses for coins (needs the wallet unlocked). It returns at once; follow progress with `coins.status` or `wallet.balance` (`scanning`). The same address search runs by itself after every unlock and restore, so a restored wallet finds its coins without a manual rescan, as far as the usual gap of 20 unused addresses allows. **`since`** (`YYYY-MM-DD`, `YYYY-MM` or `all`) moves where the chain is read from back to the day the wallet was first used: dexd keeps a list of checkpoints about every three months for each coin and starts at the newest one at or before that day (a little earlier, because block times wander), downloads the headers from there and reads the blocks from there. `all` starts at the first block. Without `since`, dexd reads from the newest checkpoint, which is quick but does not count coins received before it; a wallet restored that way says so in `wallet.balance` (`history_complete: false`, plus a warning naming the month it starts from). The same `since` can be given to `wallet.restore`. The answer says where each coin starts and roughly how long reading takes (measured speeds: Reddcoin about 33 blocks a second, Litecoin about 12, Divi about 7, Bitcoin well under 1, so `all` can take many hours or days). The choice is saved and kept across restarts. Refused with error 1000 for a date that is malformed, before 2009 or in the future, and with error 1300 while a swap is running (the start is not moved under a swap).


## The easy way to trade: `swap.*`
| Method | Params | Result |
|---|---|---|
| `swap.quote` | `give`, `get`, `order_id?` | A quote. With `order_id`, from that one offer instead of the best ones. Give an amount for exactly one side: `give: "1.5 LTC", get: "RDD"` (how much RDD for 1.5 LTC?) or `give: "LTC", get: "200 RDD"` (what does 200 RDD cost in LTC?). Nothing is locked. |
| `swap.start` | `quote_id` | `{swaps: SwapInfo[], warnings: []}`. Starts the quote's swaps. |
| `swap.status` | `swap_id` | `SwapInfo` (the same as `swaps.get`). Follow progress with it, or with `swaps.events`. |

`Quote`: `quote_id`, `give` and `get` (text such as `1.5 LTC`), `give_units`, `get_units`, `receive` and `receive_units` (about what arrives in the wallet: `get` less the network fee of collecting it), `pair`, `price` (the pair's base coin priced in its quote coin, as in the order book; this is the average over all fills), `fills` (one per order used: `order_id`, `maker`, plain-English `summary`), `fees` (estimates per coin: `coin`, `units`, `text`), `estimated_duration_secs`, `expires_at` (Unix time) and `warnings`.
- A quote fills from the best-priced orders, **at most 3**, and never lets you pay more than a fixed `give` or get less than a fixed `get` (rounding is in your favour). If the book cannot fill all of it, the quote says so in `warnings` and shows what it can fill; with no fill at all, error 1305.
- A quote is valid for **60 seconds** and can be started **once** (error 1304 afterwards). Your own orders are never used. When network fees would be more than 5% of a swap (on either coin) the quote's `warnings` say so, with the percentage.
- Warnings tell you early what `swap.start` will refuse: locked wallet, too little balance, a coin still syncing.
- `swap.start` checks: the wallet exists, is unlocked and its backup is confirmed; the coins are synced and not paused; the balance covers the amount and fees; every order is still in the book with enough left. If a later swap of a multi-order quote cannot start, the earlier ones stay started and `warnings` says so; ask for a new quote for the rest.
- The pair's book is joined automatically on the first quote, so a short wait (about 1.5 s) is normal then.

Error codes added: 1304 `QuoteExpired`, 1305 `NotEnoughLiquidity`.

`dex-cli` shortcuts (add `--json` for raw output): `dex-cli quote 1.5 LTC RDD`, `dex-cli swap 1.5 LTC RDD` (shows the quote, asks, then follows the swap in plain English), `dex-cli balance`, `dex-cli receive LTC`.


## Paired devices: `pair.*` and `devices.*`

A phone (or any other client) can control this dexd with a login of its own, kept apart from the master token in `rpc.cookie`. The master token is for programs on this computer and can do everything. A paired device has a role:

- **view**: look only (balances, history, swaps, offers, the network). The default.
- **full**: also send coins (**always with the wallet password**, see `wallet.send`), unlock and lock the wallet, ask for refunds, manage peers, and everything under the trade methods (`orders.create`, `orders.cancel`, `swap.start`, `swaps.take`, `swaps.accept`, `swaps.reject`, `swaps.propose`, `swaps.receive`, `swaps.abort`).
- **trade** (view plus those trade methods, within spending limits) is planned and cannot be chosen yet.

Never open to any paired device, whatever its role (error 1400): `wallet.create`, `wallet.restore`, `wallet.backup_challenge`, `wallet.confirm_backup`, `node.stop`, `pair.*`, `devices.*`, and any method nobody has given a role. JSON-RPC batches are checked call by call.

| Method | Params | Result |
|---|---|---|
| `pair.start` | `role?` (`view` or `full`, default `view`) | `{code, role, expires_in_secs}`. A one-time code (32 hex characters), valid for two minutes, for one device. At most three codes are open at once, and at most 16 devices are paired. |
| `pair.pending` | | `{id, name, role, expires_in_secs}[]`. Devices that sent their code and wait for you. Check the name is the device you are pairing. |
| `pair.approve` | `id` | `DeviceInfo`. The device gets its own token and is paired. Saved before the device hears about it. |
| `pair.reject` | `id` | `true` when a waiting device was turned away. |
| `devices.list` | | `{id, name, role, created_at, last_seen}[]`. Never holds a token. `last_seen` is updated about once a minute. |
| `devices.revoke` | `id` | `true` when there was such a device. Its token stops working at once (HTTP 401), calls on its open connections get error 1400, and its open subscriptions stop within a second. |

All of these are for programs on this computer (the master token) only. `dex-cli pair [view|full]`, `dex-cli devices` and `dex-cli unpair <id>` do the same.

**The device's side: `POST /pair`**, answered without a token (the code is the proof): body `{"code": "...", "name": "Alice's phone"}` as `application/json` (at most 1 KB). The request waits until the owner approves it here (or declines, or two minutes pass), then answers `{"token": "<64 hex characters>", "role": "view"|"full"}`, or status 403 with `{"error": "..."}`. A code works for one request. Ten wrong codes in a minute and every code is refused until the minute has passed. The device then sends its token as `Authorization: Bearer <token>` (or, from a page, as the WebSocket protocol `dex.token.<token>`). dexd keeps only a SHA-256 hash of it, so it cannot be shown again: pair again if it is lost.

Error codes: 1400 `NotAllowed` (this device may not call that), 1401 `PairingFailed` (wrong, used or expired code, or declined). `pair.start` with a role that cannot be chosen is 1000.

## WebSocket and live notifications
The RPC port also speaks WebSocket (same address, `ws://127.0.0.1:7650`), carrying the same JSON-RPC calls plus subscriptions.
- **Token:** send `Authorization: Bearer <token>` as for HTTP. Browsers cannot set headers on a WebSocket, so a page served by dexd itself (same origin) may instead offer the WebSocket protocol `dex.token.<token>`; dexd accepts it only when the `Origin` matches the `Host` and echoes the protocol back. Anything else gets HTTP 401.
- **`swaps.subscribe`** (`swap_id?`; ends with `swaps.unsubscribe`): notifications arrive as `{"method":"swaps.notification","params":{"subscription":<id>,"result":<push>}}`. A push is `{kind, swap_id, seq, entry, message, info}`:
  - `kind: "event"`: a step the swap took (`entry` as in `swaps.events`, with its `seq`) and the swap's `info` (a `SwapInfo`) at that moment.
  - `kind: "warning"`: sent **2 hours** and again **30 minutes** before the time by which dexd must be running to finish or refund the swap (`message` says when, in UTC).
  - `kind: "missed"`: this connection fell behind and some notifications were dropped; read `swaps.events` to catch up.
  - Steps are announced within about 5 seconds. History from before dexd started is not replayed (use `swaps.events`). With `swap_id` only that swap's news arrives; a malformed id is refused at once.
- **`events.subscribe`** (ends with `events.unsubscribe`): tells a front end *that* something changed, so it can ask for the new state instead of polling on a timer. Notifications arrive as `{"method":"events.notification","params":{"subscription":<id>,"result":{"kind":..., "topics":[...]}}}`.
  - `kind: "hello"` comes first and names every topic: read everything once. A reconnect gets it again, so a page that was away catches up with one round of calls.
  - `kind: "changed"` follows whenever what a topic reads has changed. dexd looks twice a second, so a burst of changes is at most two notices a second, and nothing is sent while nothing changes.
  - Topics and what to call when one changes: `wallet` (`wallet.status`, `wallet.balance`), `coins` (`coins.list`: sync state, peers, heights), `network` (`net.info`), `history` (`wallet.transactions`), `swaps` (`swaps.list`), `trades` (`trades.recent`).
  - A notice carries **no data**, only the topic: call the method. That keeps one source of truth and nothing to get out of step. The details of a swap step or an order-book change come from `swaps.subscribe` and `book.subscribe`, which stay as they are.
  - Nothing is computed while nobody is subscribed. Keep a slow poll as a safety net in case the socket drops (the web page checks every 30 s while the socket is up).

## OpenRPC and examples
- `docs/rpc.json` is the machine-readable description (OpenRPC 1.3.2): every method with parameters, results, the result types and the error codes with their hints. It is generated by `python3 tools/gen_openrpc.py` from the API definition; a test fails when the document and the served methods differ, so regenerate it after changing `crates/dex-rpc/src/api.rs`.
- `docs/examples/` has the whole flow (wallet check, quote, start, follow) as `swap.sh` (curl and jq), `swap.py` (Python standard library, polling) and `swap.js` (Node 22 or a browser, live WebSocket notifications).

## Web interface (`/ui/`)
dexd serves a small web interface on its RPC port: `dex-cli ui` opens it in your browser (or prints the address). It does everything a first-time user needs: create or restore a wallet, write down and check the recovery words, unlock and lock, see balances, receive and send, quote and start swaps, follow a swap's progress live, make and cancel offers, watch the order book live, and see swap history and node status. It is plain HTML, CSS and JavaScript, about 45 KB in total, with no build step and nothing loaded from other sites.
- **Token:** the page gets the RPC token in the address fragment (`/ui/#token=...`, which browsers never send over the network), removes it from the address bar and keeps it in the tab's session storage. The files themselves are served without the token (they hold no secrets); every call the page makes carries it.
- **Protections:** a request whose `Host` is not `localhost`, `127.0.0.1` or `[::1]` gets 403 (stops DNS-rebinding pages). A strict Content-Security-Policy allows only this origin's own script and style: no inline code, no framing, connections only to this origin. Text from other peers is only ever shown as text. Only `GET` and `HEAD` are answered on `/ui/`.
- **Build:** the cargo feature `web-ui` (on by default in `dexd`) embeds the files. Without it `/ui/` is a 404 and the binary is a few tens of KB smaller.
- The recovery words are held only in the page's memory while shown, and the page warns before it is left. They cannot be shown again: if the page is lost before the words are written down, restore from a new wallet.

## Paired devices over HTTPS

With `[remote] enabled = true` in dexd.toml, dexd also listens (default `0.0.0.0:7652`) with TLS and a self-signed certificate. Only device tokens work there, never the master token. `pair.start` then returns `url`, `fingerprint` and `qr` (rows of 1/0 for drawing the code) besides `code`, `role` and `expires_in_secs`; `dex-cli pair` shows them as a QR code.

## The computer's clock

`node.info` also returns `clock_offset_secs` (other computers' time minus this computer's, from what the coin peers say when they connect; positive means this clock is behind; `null` until three different peers have said), `clock_peers` (how many peers that is from) and `clock_warning` (plain English, set when the difference is a minute or more). From 4 minutes (240 seconds) `orders.create` fails with 1600 `ClockWrong`, and dexd does not renew "until cancelled" offers. The median is used, so a few peers with wrong clocks do not matter. dexd never changes the clock itself.
