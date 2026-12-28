//! RPC method definitions and the data they return.

use jsonrpsee::core::RpcResult;
use jsonrpsee::proc_macros::rpc;
pub use dex_node::{IdBackup, PeopleView, Person, UpdateStatus, PricesView, TradesView, DeviceInfo, PairOffer, PendingPair, ChangeNotice, BookPair, BookPush, BookView, OrderInfo, ProposalInfo, NetInfoDto, OutMessage, ReceiveResult, Quote, StartResult, SwapEvents, SwapInfo, SwapPush, BackupChallenge, CoinBalance, CoinStatus, NewAddress, SendResult, WalletTx, CreatedWallet, NodeInfo, WalletStatus, WatchStatus};

#[rpc(server, namespace = "wallet", namespace_separator = ".")]
pub trait WalletRpc {
    /// Whether a wallet exists, is unlocked, and has a confirmed backup, plus the next step.
    #[method(name = "status")]
    async fn status(&self) -> RpcResult<WalletStatus>;

    /// Creates a new wallet protected by `password` (at least 8 characters) and returns its
    /// recovery words. This is the only time the words are shown: the user must write them down.
    #[method(name = "create")]
    async fn create(&self, password: String, word_count: Option<usize>) -> RpcResult<CreatedWallet>;

    /// Reads the chain again for the wallet's addresses (all coins, or just `coin`) and looks further into the addresses
    /// for coins. Use after restoring a wallet, or if a balance looks wrong. With `since` (`YYYY-MM-DD`, `YYYY-MM` or
    /// `all`) it reads from the date the wallet was first used, so older coins are counted too. Needs the wallet unlocked.
    #[method(name = "rescan")]
    async fn rescan(&self, coin: Option<String>, since: Option<String>) -> RpcResult<String>;

    /// Restores a wallet from its 12 or 24 recovery words. `since` is when the wallet was first used (`YYYY-MM-DD`,
    /// `YYYY-MM` or `all`): the chains are read from there, so older coins are counted. Without it dexd reads from the
    /// newest checkpoint, which is quick, and says that older coins are not counted.
    #[method(name = "restore")]
    async fn restore(&self, password: String, words: String, since: Option<String>) -> RpcResult<WalletStatus>;

    /// Unlocks the wallet. It stays unlocked until `wallet.lock`, dexd stops, or
    /// `timeout_secs` pass (if given).
    #[method(name = "unlock")]
    async fn unlock(&self, password: String, timeout_secs: Option<u64>) -> RpcResult<WalletStatus>;

    /// Locks the wallet and wipes its keys from memory.
    #[method(name = "lock")]
    async fn lock(&self) -> RpcResult<WalletStatus>;

    /// Lets dexd unlock the wallet by itself whenever it starts, so offers come back without anybody there. Off by
    /// default. The key goes in the system's password store (1010 if there is none). Whoever can use this computer
    /// account can then use the coins, so it asks for the `password`. `wallet.status` says whether it is on.
    #[method(name = "auto_unlock_on")]
    async fn auto_unlock_on(&self, password: String) -> RpcResult<String>;

    /// Ends `wallet.auto_unlock_on` and removes the key.
    #[method(name = "auto_unlock_off")]
    async fn auto_unlock_off(&self) -> RpcResult<String>;

    /// Picks three word positions for the user to repeat back, to prove they wrote the words down.
    #[method(name = "backup_challenge")]
    async fn backup_challenge(&self) -> RpcResult<BackupChallenge>;

    /// Checks the words for the positions from `wallet.backup_challenge`, in the same order.
    #[method(name = "confirm_backup")]
    async fn confirm_backup(&self, words: Vec<String>) -> RpcResult<WalletStatus>;

    /// The next unused receive address for `coin` (for example "LTC"). The wallet must be unlocked.
    #[method(name = "new_address")]
    async fn new_address(&self, coin: String) -> RpcResult<NewAddress>;

    /// Pays `amount` (a decimal string such as "1.5") of `coin` to `address`. With `dry_run` it only reports the fee and
    /// change. `fee_per_kb` overrides the default fee rate. Returns a plain-English summary. A paired device (a phone)
    /// must also give the wallet `password` to really send, even when the wallet is unlocked; a dry run needs none.
    #[method(name = "send", with_extensions)]
    async fn send(&self, coin: String, address: String, amount: String, fee_per_kb: Option<String>, dry_run: Option<bool>, password: Option<String>) -> RpcResult<SendResult>;

    /// The wallet's transactions on `coin`, newest first (pending ones first). `before` is a block height cursor.
    #[method(name = "transactions")]
    async fn transactions(&self, coin: String, limit: Option<usize>, before: Option<u32>) -> RpcResult<Vec<WalletTx>>;

    /// What the wallet holds, per coin (or for one `coin`). The wallet must have been unlocked since dexd started.
    #[method(name = "balance")]
    async fn balance(&self, coin: Option<String>) -> RpcResult<Vec<CoinBalance>>;
}

#[rpc(server, namespace = "node", namespace_separator = ".")]
pub trait NodeRpc {
    /// Version, data folder, RPC address and uptime.
    #[method(name = "info")]
    async fn info(&self) -> RpcResult<NodeInfo>;

    /// Shuts dexd down cleanly.
    #[method(name = "stop")]
    async fn stop(&self) -> RpcResult<String>;

    /// Restarts dexd with the same arguments. An unlocked wallet stays unlocked. Refused while a swap is running (1702).
    /// dexd makes a new RPC token, so open pages must be opened again (`dex-cli ui`).
    #[method(name = "restart")]
    async fn restart(&self) -> RpcResult<String>;

    /// Has dexd start when the user logs in to this computer, or ends that.
    /// `node.info` says whether it does.
    #[method(name = "start_at_login")]
    async fn start_at_login(&self, on: bool) -> RpcResult<String>;
}


#[rpc(server, namespace = "coins", namespace_separator = ".")]
pub trait CoinsRpc {
    /// Every coin dexd follows: its sync state, progress, peers and heights.
    #[method(name = "list")]
    async fn list(&self) -> RpcResult<Vec<CoinStatus>>;
}

#[rpc(server, namespace = "swaps", namespace_separator = ".")]
pub trait SwapsRpc {
    /// Starts a swap by taking an offer from the book. `amount` is in the pair's first coin. With `lock_first` (default
    /// false) you lock your coins before the offer's owner does and hold the swap's secret, so your dexd may be off for a
    /// while without risk; the owner must allow it, and it is refused on mainnet for now.
    #[method(name = "take")]
    async fn take(&self, order_id: String, amount: String, lock_first: Option<bool>) -> RpcResult<SwapInfo>;

    /// Starts a swap as the taker: you give `amount_b` of `coin_b` and get `amount_a` of `coin_a`. Amounts are decimal
    /// strings. With `peer` (the other dexd's address from its `net.info`, ending in `/p2p/<peer id>`) the proposal is sent over
    /// the peer network; without it the proposal is queued for you to carry (see `swaps.outbox`).
    /// This is the manual way; see `swaps.take` for the usual one.
    #[method(name = "propose")]
    async fn propose(&self, coin_a: String, coin_b: String, amount_a: String, amount_b: String, peer: Option<String>) -> RpcResult<SwapInfo>;

    /// Hands dexd a swap message from the other side (hex, as given by their `swaps.outbox`). A proposal waits for
    /// `swaps.accept`; any other message goes to the running swap it belongs to.
    #[method(name = "receive")]
    async fn receive(&self, message: String) -> RpcResult<ReceiveResult>;

    /// Proposals from other parties that are waiting for `swaps.accept` or `swaps.reject`. Nothing is locked for them.
    #[method(name = "proposals")]
    async fn proposals(&self) -> RpcResult<Vec<ProposalInfo>>;

    /// Accepts a proposal that `swaps.receive` reported. dexd will lock your coins only after the taker confirms.
    #[method(name = "accept")]
    async fn accept(&self, swap_id: String) -> RpcResult<SwapInfo>;

    /// Declines a waiting proposal. Nothing was locked.
    #[method(name = "reject")]
    async fn reject(&self, swap_id: String) -> RpcResult<String>;

    /// Every swap, newest first, in plain English.
    #[method(name = "list")]
    async fn list(&self) -> RpcResult<Vec<SwapInfo>>;

    /// One swap's status.
    #[method(name = "get")]
    async fn get(&self, swap_id: String) -> RpcResult<SwapInfo>;

    /// Cancels a swap that has not locked any coins yet.
    #[method(name = "abort")]
    async fn abort(&self, swap_id: String) -> RpcResult<SwapInfo>;

    /// Checks the swap right now. Refunds happen by themselves once the refund time has passed; this does not wait for
    /// the next 5-second round.
    #[method(name = "refund_now")]
    async fn refund_now(&self, swap_id: String) -> RpcResult<SwapInfo>;

    /// Live notifications over a WebSocket connection: each step a swap takes (`kind: "event"`), and warnings
    /// 2 hours and 30 minutes before the time by which dexd must be running (`kind: "warning"`). With `swap_id` only
    /// that swap's. Notifications are sent within about 5 seconds of the step. If you fall behind you get
    /// `kind: "missed"`: read `swaps.events` to catch up.
    #[subscription(name = "subscribe" => "notification", unsubscribe = "unsubscribe", item = SwapPush, with_extensions)]
    async fn subscribe(&self, swap_id: Option<String>) -> jsonrpsee::core::SubscriptionResult;

    /// One swap as plain JSON, without any secret: terms, contracts, funding and, if one was signed ahead, your
    /// refund transaction, ready to broadcast with any tool once its refund time has passed.
    #[method(name = "export")]
    async fn export(&self, swap_id: String) -> RpcResult<serde_json::Value>;

    /// The saved steps of one swap after sequence number `after` (default: all), oldest first, plus `next` to pass
    /// next time. Poll it to follow a swap.
    #[method(name = "events")]
    async fn events(&self, swap_id: String, after: Option<u64>) -> RpcResult<SwapEvents>;

    /// Takes the messages waiting for the other side (hex). Until the peer network exists, carry them over yourself.
    #[method(name = "outbox")]
    async fn outbox(&self) -> RpcResult<Vec<OutMessage>>;
}

/// The easy way to trade: say what you give and what you get, look at the quote, start it.
#[rpc(server, namespace = "swap", namespace_separator = ".")]
pub trait SwapRpc {
    /// Prices a swap from the best orders in the book (up to 3). Give an amount for exactly one side:
    /// `give: "1.5 LTC", get: "RDD"` (how much RDD do I get for 1.5 LTC?) or `give: "LTC", get: "200 RDD"` (how much
    /// LTC does 200 RDD cost?). Rounding is always in your favour. The quote is good for 60 seconds, once. Nothing is
    /// locked by asking.
    ///
    /// `order_id` (optional) asks about that one offer only, instead of the best ones.
    #[method(name = "quote")]
    async fn quote(&self, give: String, get: String, order_id: Option<String>) -> RpcResult<Quote>;

    /// Starts the swaps of a quote. Checks that the wallet is unlocked and backed up, that you hold enough, that both
    /// coins are in sync and that the orders are still there. Follow progress with `swap.status` or `swaps.events`.
    #[method(name = "start")]
    async fn start(&self, quote_id: String) -> RpcResult<StartResult>;

    /// One swap's status in plain English (the same as `swaps.get`).
    #[method(name = "status")]
    async fn status(&self, swap_id: String) -> RpcResult<SwapInfo>;
}

/// Live notices, so a front end can react to what dexd does instead of polling on a timer.
#[rpc(server, namespace = "events", namespace_separator = ".")]
pub trait EventsRpc {
    /// Over a WebSocket connection. The first notice is `{"kind": "hello", "topics": [all of them]}` (read everything once;
    /// a reconnect gets it again). After that, `{"kind": "changed", "topics": [...]}` whenever what one of these
    /// reads has changed (checked twice a second; a burst is at most two notices a second). Topics: `wallet`
    /// (wallet.status, wallet.balance), `coins` (coins.list), `network` (net.info), `history` (wallet.transactions),
    /// `swaps` (swaps.list), `trades` (trades.recent). A notice carries no data: call the method it names. Swap steps and order-book changes
    /// have their own subscriptions (`swaps.subscribe`, `book.subscribe`) with the details.
    #[subscription(name = "subscribe" => "notification", unsubscribe = "unsubscribe", item = ChangeNotice, with_extensions)]
    async fn subscribe(&self) -> jsonrpsee::core::SubscriptionResult;
}

/// Approximate values in dollars and BTC, from outside price services (off unless switched on).
#[rpc(server, namespace = "prices", namespace_separator = ".")]
pub trait PricesRpc {
    /// `{enabled, as_of, prices}`. While the outside services are off, `prices` is empty. Otherwise `prices` has, per coin
    /// (`coin`, the ticker), `usd_e18` (US dollars for one whole coin, times 10^18, an integer as text) and `rough` (only one service
    /// had a price). A coin without a usable price is missing. Only ever for showing the user an approximate value:
    /// never use it to work out an amount, accept an offer or run a swap.
    #[method(name = "get")]
    async fn get(&self) -> RpcResult<PricesView>;

    /// Switches the outside price services (api.coingecko.com and api.coinpaprika.com) on or off. Saved; it beats
    /// `[prices]` in dexd.toml from then on. While on, those sites see this computer's internet address and the
    /// names of the coins dexd follows, nothing about the wallet, offers or amounts. Returns the same as `prices.get`.
    #[method(name = "enable")]
    async fn enable(&self, enabled: bool) -> RpcResult<PricesView>;
}

/// Finding and installing a newer dexd.
#[rpc(server, namespace = "update", namespace_separator = ".")]
pub trait UpdateRpc {
    /// What the last look for a newer release found: `{enabled, current, latest, available, page, can_install, checked_at,
    /// error, installed, note}`. `enabled` is whether dexd looks by itself (`[update] check` in dexd.toml; mainnet only).
    /// `note` is plain English for the person when there is something to do or something they cannot do from here.
    #[method(name = "status")]
    async fn status(&self) -> RpcResult<UpdateStatus>;

    /// Looks for a newer release now (this contacts GitHub, which sees this computer's internet address) and returns
    /// the same as `update.status`. Error 1700 if GitHub cannot be reached or answers nonsense.
    #[method(name = "check")]
    async fn check(&self) -> RpcResult<UpdateStatus>;

    /// Downloads and installs the newest release. It is installed only if its checksum list carries a valid signature
    /// from the project's release key, the program matches its signed checksum, the version is newer than the running
    /// one and the new program starts and reports that version. The old program is kept as `dexd.previous`. It does not
    /// restart dexd by itself (`update.restart` does, or restart it by hand) and is refused while a swap is running (1702). 1701 if there is
    /// nothing to install, 1700 if something did not check out (nothing is changed then). Returns `update.status`.
    #[method(name = "install")]
    async fn install(&self) -> RpcResult<UpdateStatus>;

    /// Stops dexd and starts the installed version in its place, with the same arguments (the process id stays the
    /// same, so a service manager sees no restart). Only after `update.install` (1701 if nothing is installed), and
    /// refused while a swap is running (1702). An unlocked wallet stays unlocked. dexd makes a new RPC token, so
    /// open pages must be opened again (`dex-cli ui`). If dexd was started from a terminal on a desktop it opens the
    /// page by itself. Returns plain English.
    #[method(name = "restart")]
    async fn restart(&self) -> RpcResult<String>;
}

/// The live list of swaps that finished on the network.
#[rpc(server, namespace = "trades", namespace_separator = ".")]
pub trait TradesRpc {
    /// The latest finished swaps seen on the network, newest first (at most `limit`, default 50), and whether this dexd
    /// announces its own. Every entry was checked by this dexd against its own copy of both chains: the pair, the two
    /// amounts and the time are read from the chains, not taken from whoever sent it. Each has `pair`, `base`, `quote`,
    /// `base_amount`, `quote_amount` (decimal text), `time` (unix seconds) and `id` (the swap's hash lock, hex).
    #[method(name = "recent")]
    async fn recent(&self, limit: Option<usize>) -> RpcResult<TradesView>;

    /// Switches announcing this dexd's own finished swaps on or off (saved; on by default). Nothing but the finished
    /// swap's public transactions is ever sent. Returns the same as `trades.recent`.
    #[method(name = "announce")]
    async fn announce(&self, enabled: bool) -> RpcResult<TradesView>;
}

#[rpc(server, namespace = "net", namespace_separator = ".")]
pub trait NetRpc {
    /// This dexd's peer-network identity, the addresses others can use to reach it, and who it is connected to.
    #[method(name = "info")]
    async fn info(&self) -> RpcResult<NetInfoDto>;

    /// Connects to another dexd. `address` can be just `1.2.3.4:7651`, or what its `net.info` shows, such as
    /// `/ip4/1.2.3.4/tcp/7651/p2p/12D3Koo...` (which also checks who answers). Returns the peer's id.
    #[method(name = "connect")]
    async fn connect(&self, address: String) -> RpcResult<String>;

    /// Bans a peer: it is disconnected and refused. `seconds` defaults to one hour (at most a day). Peers that misbehave
    /// are banned automatically, for longer each time; see `net.info`.
    #[method(name = "ban")]
    async fn ban(&self, peer_id: String, seconds: Option<u64>) -> RpcResult<String>;

    /// Lifts a ban.
    #[method(name = "unban")]
    async fn unban(&self, peer_id: String) -> RpcResult<String>;
}

#[rpc(server, namespace = "people", namespace_separator = ".")]
pub trait PeopleRpc {
    /// Your own code, the people you saved, and the others you have completed swaps with. A code is made from a dexd's
    /// identity, which signs every offer it makes, so nobody else can make offers under it. Names are yours alone: they are
    /// kept on this computer and never sent. A known person changes nothing about how a swap is checked.
    #[method(name = "list")]
    async fn list(&self) -> RpcResult<PeopleView>;

    /// Gives the dexd with this `code` a `name`, or another one. Ask the person for their code by a way you trust. A whole
    /// peer id will do as well.
    #[method(name = "save")]
    async fn save(&self, code: String, name: String) -> RpcResult<Person>;

    /// Forgets the name of a code. True when there was one.
    #[method(name = "remove")]
    async fn remove(&self, code: String) -> RpcResult<bool>;

    /// With `enabled`, `book.get` and `swap.quote` leave out offers from everyone you have not saved. Your own offers can
    /// still be taken by anyone. Returns the same as `people.list`.
    #[method(name = "only_saved")]
    async fn only_saved(&self, enabled: bool) -> RpcResult<PeopleView>;

    /// This dexd's identity as one line of text, encrypted with `password` (at least 8 characters; it need not be the
    /// wallet's). Your recovery words do not bring the identity back: with this, people still know you after dexd was
    /// installed again. It holds no coins.
    #[method(name = "id_backup")]
    async fn id_backup(&self, password: String) -> RpcResult<IdBackup>;

    /// Takes over the identity in `backup` (from `people.id_backup`) and restarts dexd. Not while a swap runs or you have
    /// offers. Never use one identity on two running dexds. The identity there was is kept in the data folder. Returns
    /// your new code.
    #[method(name = "id_restore")]
    async fn id_restore(&self, backup: String, password: String) -> RpcResult<String>;
}

#[rpc(server, namespace = "watch", namespace_separator = ".")]
pub trait WatchRpc {
    /// Swaps this dexd watches for other people, and whether your own must have watchers (`[watch]` in dexd.toml).
    #[method(name = "status")]
    async fn status(&self) -> RpcResult<WatchStatus>;
}

#[rpc(server, namespace = "orders", namespace_separator = ".")]
pub trait OrdersRpc {
    /// Creates and announces an order. `pair` is two tickers in alphabetical order (`LTC-RDD`); `side` is `sell` or `buy`
    /// of the first coin; `amount` is in the first coin; `price` is second-coin per first-coin, such as `50.5`.
    /// `min_amount` (default: all of it) is the smallest part a taker may take; `expires_in` is seconds (at most 86400). Without it the offer stays until you cancel it: dexd signs it again before each ten minutes run out, for as long as it runs, the wallet is unlocked and the coins are there (peers only ever see an offer that lives ten minutes, so one from a dexd that has gone away disappears from their books within ten minutes).
    #[method(name = "create")]
    async fn create(&self, pair: String, side: String, amount: String, price: String, min_amount: Option<String>, expires_in: Option<u64>) -> RpcResult<OrderInfo>;

    /// Withdraws one of your orders.
    #[method(name = "cancel")]
    async fn cancel(&self, order_id: String) -> RpcResult<String>;

    /// Your own live orders.
    #[method(name = "list")]
    async fn list(&self) -> RpcResult<Vec<OrderInfo>>;
}

#[rpc(server, namespace = "book", namespace_separator = ".")]
pub trait BookRpc {
    /// Live changes to the order book and to your own orders, as `book.notification`. `kind: "book"` carries the whole
    /// current book of `pair` (top 20 each side) after it changed; `kind: "own"` carries all your own orders after they
    /// changed (created, filled, cancelled, expired). With `pair` only that pair's book changes (own orders are always
    /// sent). Changes are noticed within about 2 seconds. A `kind: "missed"` note means you fell behind: call `book.get`.
    #[subscription(name = "subscribe" => "notification", unsubscribe = "unsubscribe", item = BookPush, with_extensions)]
    async fn subscribe(&self, pair: Option<String>) -> jsonrpsee::core::SubscriptionResult;

    /// Pairs that have orders in your book, and how many.
    #[method(name = "pairs")]
    async fn pairs(&self) -> RpcResult<Vec<BookPair>>;

    /// The orders of one pair: asks (selling the first coin, cheapest first) and bids (buying it, best price first).
    #[method(name = "get")]
    async fn get(&self, pair: String, depth: Option<usize>) -> RpcResult<BookView>;

    /// Starts receiving the orders of a pair from the network.
    #[method(name = "watch")]
    async fn watch(&self, pair: String) -> RpcResult<String>;

    /// Stops receiving the orders of a pair.
    #[method(name = "unwatch")]
    async fn unwatch(&self, pair: String) -> RpcResult<String>;
}

#[rpc(server, namespace = "pair", namespace_separator = ".")]
pub trait PairRpc {
    /// Makes a one-time code for pairing a new device (a phone). The device sends the code and a name of its own to
    /// `POST /pair`; the request then waits for you to approve it here. A code works once and expires after two
    /// minutes. `role` is `view` (look only; the default) or `full` (everything except creating or restoring the
    /// wallet, showing recovery words, managing devices and stopping dexd; every send still needs the wallet password).
    /// Only programs on this computer holding the master token may call it.
    #[method(name = "start")]
    async fn start(&self, role: Option<String>) -> RpcResult<PairOffer>;

    /// Devices that have sent their code and wait for you. Check the name is the device you are pairing.
    #[method(name = "pending")]
    async fn pending(&self) -> RpcResult<Vec<PendingPair>>;

    /// Approves a waiting device: it gets its own token and becomes a paired device.
    #[method(name = "approve")]
    async fn approve(&self, id: String) -> RpcResult<DeviceInfo>;

    /// Turns a waiting device away. True when there was one.
    #[method(name = "reject")]
    async fn reject(&self, id: String) -> RpcResult<bool>;
}

#[rpc(server, namespace = "devices", namespace_separator = ".")]
pub trait DevicesRpc {
    /// The paired devices, with when each was last seen.
    #[method(name = "list")]
    async fn list(&self) -> RpcResult<Vec<DeviceInfo>>;

    /// Removes a paired device: its token stops working at once, and its open connections are refused. True when
    /// there was such a device.
    #[method(name = "revoke")]
    async fn revoke(&self, id: String) -> RpcResult<bool>;
}
