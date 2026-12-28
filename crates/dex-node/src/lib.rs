//! dexd's shared state and operations. Everything here returns plain `DexError`s; the RPC layer
//! (`dex-rpc`) only maps its methods onto these and converts errors.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dex_store::Store;
use dex_spv::SyncHandle;
use std::collections::HashMap;
use std::net::SocketAddr;
use dex_chain::address::Address;
use dex_chain::htlc::SpendOptions;
use bitcoin::ScriptBuf;
use dex_chain::payment::{WalletUtxo, build_payment};
use dex_types::{Amount, CoinId, DexError, ErrorCode, Network};
use dex_wallet::{Keystore, Wallet};
use serde::Serialize;
use tokio::sync::{Mutex, watch};
use zeroize::Zeroize;

const BACKUP_CONFIRMED: &str = "wallet.backup_confirmed";
const RESTORED: &str = "wallet.restored";
/// `scan.want.<COIN>`: the block height (little-endian u32) the wallet's history is to be read from, as asked for with a
/// date; the light client starts at the newest checkpoint at or below it. Absent: the newest checkpoint.
const SCAN_WANT: &str = "scan.want.";
/// How many addresses past the last one handed out are watched (the BIP44 gap limit).
const GAP: u32 = 20;
const CHALLENGE_WORDS: usize = 3;
const PRICES_KEY: &str = "prices.enabled";

/// One coin's approximate price for display.
#[derive(Clone, Debug, Serialize)]
pub struct PriceDto {
    pub coin: String,
    /// US dollars for one whole coin, times 10^18 (an integer as text).
    pub usd_e18: String,
    /// Only one outside service had a price: treat it as rough.
    pub rough: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PricesView {
    /// Whether the outside price services are switched on.
    pub enabled: bool,
    /// Unix time the prices were read.
    pub as_of: Option<u64>,
    /// One entry per coin with a usable price (a coin without one is missing).
    pub prices: Vec<PriceDto>,
}

pub mod clock;
mod history;
mod live;
mod pairing;
pub use pairing::{DeviceInfo, PairOffer, PendingPair};
mod orders;
mod swaps;
mod takeover;
mod trades;
mod update;
mod view;
mod watcher;
mod lock_first;
mod reach;
mod stay_open;
mod people;
pub use people::{IdBackup, PeopleView, Person};
pub use watcher::{WatchSettings, WatchStatus};
pub use update::UpdateStatus;
pub use takeover::Known;
pub use trades::{TradeDto, TradesView};
pub use live::{ChangeNotice, ChangeTracker, TOPICS};
pub use orders::{BookPair, BookPush, BookView, FeeEstimate, LiveOffer, OfferPlan, OrderInfo, OrdersHub, PAIRS, Quote, QuoteFill, StartResult};
pub use swaps::{NetInfoDto, PeerDto, OutMessage, ProposalInfo, ReceiveResult, SwapEvent, SwapEvents, SwapHub, SwapInfo, SwapPush};

/// Fixed settings the node is started with.
#[derive(Debug, Clone)]
pub struct NodeSettings {
    /// The network's own data folder (`~/.dexd` for mainnet, `~/.dexd/regtest` for regtest, ...).
    pub data_dir: PathBuf,
    pub rpc_listen: String,
    pub network: Network,
}

/// State shared by every RPC call and, later, by the swap engine and the network.
pub struct Node {
    settings: NodeSettings,
    keystore: Keystore,
    store: Arc<Store>,
    wallet: Mutex<WalletSlot>,
    started: Instant,
    shutdown: watch::Sender<bool>,
    /// Set when the stop was asked for by `update.restart`: dexd starts the installed program as it ends.
    restart: std::sync::atomic::AtomicBool,
    chains: std::sync::OnceLock<Vec<SyncHandle>>,
    /// True once the wallet has been unlocked, so its addresses are being watched.
    tracked: std::sync::atomic::AtomicBool,
    scan_saver_started: std::sync::atomic::AtomicBool,
    view: view::View,
    /// Signed transactions we broadcast that no block has settled yet, per coin. Also saved in the store.
    pending: std::sync::Mutex<HashMap<CoinId, Vec<dex_chain::Tx>>>,
    /// Coins whose pending list could not be read, so the error is logged once, not on every balance request.
    pending_unreadable: std::sync::Mutex<std::collections::HashSet<CoinId>>,
    /// Held while the next receive index is read and moved on, so two callers never get the same address and the gap
    /// extension never moves it back.
    addr_lock: std::sync::Mutex<()>,
    /// Only one send runs at a time, so two sends never pick the same coins.
    send_lock: Mutex<()>,
    swaps: SwapHub,
    orders: OrdersHub,
    trades: trades::TradesHub,
    watch: watcher::WatchHub,
    lock_first: lock_first::LockFirstHub,
    people: people::People,
    p2p: std::sync::OnceLock<Arc<dex_net::P2p>>,
    /// Fee rates set by the user in dexd.toml, per coin (per kB).
    fee_overrides: std::sync::OnceLock<HashMap<CoinId, Amount>>,
    /// Seconds added to the swap clock (see `advance_swap_clock`). Zero in normal use.
    clock_offset: std::sync::atomic::AtomicU32,
    /// Only for tests: the clock difference to report instead of asking peers (other computers' time minus ours).
    clock_override: std::sync::Mutex<Option<i64>>,
    /// Outside price hints (only when switched on in dexd.toml). Used for nothing but a suggested price.
    prices: std::sync::Mutex<Option<dex_prices::Snapshot>>,
    prices_on: std::sync::atomic::AtomicBool,
    prices_running: std::sync::atomic::AtomicBool,
    price_coins: std::sync::OnceLock<Vec<String>>,
    /// What the update check last found (see `update.rs`).
    update: std::sync::Mutex<update::State>,
    update_on: std::sync::atomic::AtomicBool,
    update_busy: std::sync::atomic::AtomicBool,
    /// Where the key for unlocking at the start is kept (see `stay_open.rs`).
    vault: Box<dyn stay_open::Vault>,
    /// Starts dexd at login or stops that, and says whether it does; set by the program, which knows how it was started.
    login_start: std::sync::OnceLock<LoginStart>,
    /// Shows the user something outside the page (title, text); set by the program (see `start_reminders`).
    notify: std::sync::OnceLock<Notify>,
    /// How often someone tried to take an offer of ours since the wallet was locked, and when that was last said.
    missed: std::sync::Mutex<(u32, Option<Instant>)>,
}

pub type Notify = Box<dyn Fn(&str, &str) + Send + Sync>;

/// `get`: whether dexd starts at login (`None`: cannot be arranged here). `set`: switch it.
pub struct LoginStart {
    pub get: Box<dyn Fn() -> Option<bool> + Send + Sync>,
    pub set: Box<dyn Fn(bool) -> Result<(), DexError> + Send + Sync>,
}

#[derive(Default)]
struct WalletSlot {
    wallet: Option<Arc<Wallet>>,
    /// Bumped on every unlock/lock, so an old auto-lock timer cannot lock a newer session.
    generation: u64,
    unlocked_until: Option<u64>,
    challenge: Option<Vec<usize>>,
}

impl Node {
    /// The database, for parts that keep their own records in it (paired devices).
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn new(settings: NodeSettings, keystore: Keystore, store: Arc<Store>) -> Arc<Self> {
        let (shutdown, _) = watch::channel(false);
        let people = people::People::load(&store);
        Arc::new(Self {
            settings,
            keystore,
            people,
            store,
            wallet: Mutex::new(WalletSlot::default()),
            started: Instant::now(),
            shutdown,
            restart: std::sync::atomic::AtomicBool::new(false),
            chains: std::sync::OnceLock::new(),
            tracked: std::sync::atomic::AtomicBool::new(false),
            view: Default::default(),
            scan_saver_started: std::sync::atomic::AtomicBool::new(false),
            pending: std::sync::Mutex::new(HashMap::new()),
            pending_unreadable: Default::default(),
            addr_lock: Default::default(),
            send_lock: Mutex::new(()),
            swaps: SwapHub::default(),
            orders: OrdersHub::default(),
            trades: trades::TradesHub::default(),
            watch: watcher::WatchHub::default(),
            lock_first: Default::default(),
            p2p: std::sync::OnceLock::new(),
            fee_overrides: std::sync::OnceLock::new(),
            clock_offset: std::sync::atomic::AtomicU32::new(0),
            prices: std::sync::Mutex::new(None),
            prices_on: std::sync::atomic::AtomicBool::new(false),
            prices_running: std::sync::atomic::AtomicBool::new(false),
            price_coins: std::sync::OnceLock::new(),
            update: std::sync::Mutex::new(update::State::default()),
            update_on: std::sync::atomic::AtomicBool::new(false),
            update_busy: std::sync::atomic::AtomicBool::new(false),
            vault: Box::new(stay_open::SystemVault),
            login_start: std::sync::OnceLock::new(),
            notify: std::sync::OnceLock::new(),
            missed: Default::default(),
            clock_override: std::sync::Mutex::new(None),
        })
    }

    /// Moves the clock the swap engine uses forward by `secs`, so tests can wait out the minutes a fee bump needs without
    /// waiting. A Rust call only (not an RPC method); dexd never calls it. The chains' own clocks do not move, so a
    /// test must keep the jump well inside the swap's timelocks.
    pub fn advance_swap_clock(&self, secs: u32) {
        self.clock_offset.fetch_add(secs, std::sync::atomic::Ordering::SeqCst);
    }

    /// `advance_swap_clock`, and the chain followers' clocks too, which judge whether a block's time is plausible. A test
    /// that also moves the test chains' time forward (`setmocktime`) by about the same amount can then pass a swap's
    /// timelock for real. A Rust call only; dexd never calls it.
    pub fn advance_clocks(&self, secs: u32) {
        self.advance_swap_clock(secs);
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            h.advance_clock(secs);
        }
    }

    /// Sets the fee rates the user chose (per kB, by coin). Call once at start. Each must be at least the coin's relay
    /// minimum and at most 1000 times it, so a typo cannot burn coins in fees.
    pub fn set_fee_overrides(&self, fees: HashMap<CoinId, Amount>) -> Result<(), DexError> {
        for (coin, fee) in &fees {
            let p = dex_chain::params(*coin, self.settings.network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, format!("{coin} is not supported on {}", self.settings.network)))?;
            let (min, max) = (p.min_relay_fee_per_kb.0, p.min_relay_fee_per_kb.0.saturating_mul(1000));
            if fee.0 < min || fee.0 > max {
                return Err(DexError::new(ErrorCode::InvalidAmount, format!("the {coin} fee must be between {} and {} per kB", Amount(min).format(coin.decimals()), Amount(max).format(coin.decimals()))));
            }
        }
        let _ = self.fee_overrides.set(fees);
        Ok(())
    }

    /// The fee rate (per kB) for transactions dexd makes by itself (swaps, sends without a fee given): the user's
    /// setting if there is one, else the coin's default, and never below the relay minimum.
    pub fn fee_per_kb(&self, coin: CoinId) -> Amount {
        let Some(p) = dex_chain::params(coin, self.settings.network) else { return Amount(0) };
        let chosen = self.fee_overrides.get().and_then(|m| m.get(&coin)).copied().unwrap_or(p.default_fee_per_kb);
        chosen.max(p.min_relay_fee_per_kb)
    }

    /// Starts following the chains of `coins` on the node's network (call once, inside the runtime).
    pub fn start_chains(&self, coins: &[CoinId], connect: &HashMap<CoinId, Vec<SocketAddr>>) {
        self.start_chains_with(coins, connect, |_| {});
    }

    /// `start_chains`, changing each coin's settings first: a phone keeps fewer connections than a desktop.
    pub fn start_chains_with(&self, coins: &[CoinId], connect: &HashMap<CoinId, Vec<SocketAddr>>, tune: impl Fn(&mut dex_spv::SyncConfig)) {
        let handles = coins
            .iter()
            .filter_map(|&c| match dex_chain::params(c, self.settings.network) {
                Some(p) => {
                    let mut cfg = dex_spv::SyncConfig::for_network(self.settings.network);
                    cfg.connect = connect.get(&c).cloned().unwrap_or_default();
                    cfg.start_height = self.scan_want(c);
                    cfg.cache_path = Some(self.settings.data_dir.join(format!("headers-{}-{}.bin", c.ticker(), self.settings.network.name())));
                    tune(&mut cfg);
                    Some(dex_spv::sync::spawn(p, cfg))
                }
                None => {
                    tracing::warn!("{c}: not supported on {} yet; skipping", self.settings.network);
                    None
                }
            })
            .collect();
        let _ = self.chains.set(handles);
    }

    /// Sets up the outside price services (CoinGecko, CoinPaprika) for `coins`. They are on if the user chose so in the
    /// Settings page (saved), or else if `[prices]` in dexd.toml says so (`default_on`). Call once, inside the runtime.
    pub fn configure_prices(self: &Arc<Self>, coins: Vec<String>, default_on: bool) {
        let _ = self.price_coins.set(coins);
        let chosen = self.store.get_meta(PRICES_KEY).ok().flatten().map(|b| b == [1]);
        let on = chosen.unwrap_or(default_on);
        self.prices_on.store(on, std::sync::atomic::Ordering::Relaxed);
        if on {
            tracing::info!("outside prices are on: asking api.coingecko.com and api.coinpaprika.com for prices (only shown to you, never used in a swap)");
            self.start_prices();
        }
    }

    /// The loop that asks for prices now and every 10 minutes, until switched off. Only one runs at a time.
    fn start_prices(self: &Arc<Self>) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.prices_running.swap(true, Relaxed) {
            return;
        }
        let coins = self.price_coins.get().cloned().unwrap_or_default();
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            'outer: loop {
                let snap = dex_prices::refresh(&coins).await;
                let Some(n) = node.upgrade() else { break };
                if !n.prices_on.load(Relaxed) {
                    n.prices_running.store(false, Relaxed);
                    break;
                }
                if snap.quotes.is_empty() {
                    tracing::info!("outside prices: none could be read; suggestions come from other people's offers only");
                } else {
                    tracing::debug!("outside prices: {} coins priced", snap.quotes.len());
                    *n.prices.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap);
                }
                drop(n);
                for _ in 0..120 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    let Some(n) = node.upgrade() else { break 'outer };
                    if !n.prices_on.load(Relaxed) {
                        n.prices_running.store(false, Relaxed);
                        break 'outer;
                    }
                }
            }
        });
    }

    /// The prices for the front end, or an empty list while the services are off.
    pub fn prices_get(&self) -> PricesView {
        use std::sync::atomic::Ordering::Relaxed;
        let enabled = self.prices_on.load(Relaxed);
        let snap = self.prices.lock().unwrap_or_else(|e| e.into_inner());
        let now = dex_prices::unix_now();
        let mut prices = Vec::new();
        if enabled && let Some(s) = snap.as_ref() {
            for coin in s.quotes.keys() {
                if let Some(p) = dex_prices::coin_price(s, coin, now) {
                    prices.push(PriceDto { coin: coin.clone(), usd_e18: p.usd.to_string(), rough: p.rough });
                }
            }
        }
        PricesView { enabled, as_of: snap.as_ref().filter(|_| enabled).map(|s| s.fetched_at), prices }
    }

    /// Switches the outside price services on or off (saved; this beats `[prices]` in dexd.toml from then on).
    pub fn prices_enable(self: &Arc<Self>, enabled: bool) -> Result<PricesView, DexError> {
        use std::sync::atomic::Ordering::Relaxed;
        self.store.set_meta(PRICES_KEY, &[u8::from(enabled)])?;
        self.prices_on.store(enabled, Relaxed);
        if enabled {
            tracing::info!("outside prices switched on: asking api.coingecko.com and api.coinpaprika.com");
            self.start_prices();
        } else {
            tracing::info!("outside prices switched off");
            *self.prices.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        Ok(self.prices_get())
    }

    /// A suggested price from the outside services for `base`/`quote`, if they are switched on and usable.
    pub(crate) fn outside_price(&self, base: &str, quote: &str) -> Option<(u128, String)> {
        let snap = self.prices.lock().unwrap_or_else(|e| e.into_inner());
        dex_prices::pair_price(snap.as_ref()?, base, quote, dex_prices::unix_now())
    }

    /// Starts the 10-minute loop that sends pending payments again. Call once, inside the runtime.
    pub fn start_rebroadcast(self: &Arc<Self>) {
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(600)).await;
                match node.upgrade() {
                    Some(n) => drop(n.rebroadcast_pending().await),
                    None => break,
                }
            }
        });
    }

    /// One entry per coin dexd follows.
    pub fn coins_list(&self) -> Vec<CoinStatus> {
        let network = self.settings.network;
        self.chains
            .get()
            .map(|v| v.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|h| {
                let s = h.status();
                CoinStatus {
                    coin: h.params.coin.ticker().to_string(),
                    enabled: true,
                    network: network.to_string(),
                    state: s.state.to_string(),
                    synced: s.state == "synced",
                    progress: s.progress,
                    peers: s.peers,
                    tip_height: s.tip_height,
                    peer_height: s.peer_height,
                    verified_height: s.verified_height,
                    swaps_paused: s.swaps_paused,
                    warnings: s.warnings,
                }
            })
            .collect()
    }

    /// Resolves when `node.stop` is called.
    pub fn shutdown_requested(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    pub async fn wallet_status(&self) -> Result<WalletStatus, DexError> {
        let slot = self.wallet.lock().await;
        let exists = self.keystore.exists();
        let unlocked = slot.wallet.is_some();
        let backup_confirmed = exists && self.store.get_flag(BACKUP_CONFIRMED)?;
        let next_step = if !exists {
            "Create a wallet with wallet.create, or restore one from recovery words with wallet.restore."
        } else if !unlocked {
            "Unlock the wallet with wallet.unlock."
        } else if !backup_confirmed {
            "Confirm you wrote down your recovery words: call wallet.backup_challenge, then wallet.confirm_backup."
        } else {
            "The wallet is ready."
        };
        Ok(WalletStatus { exists, unlocked, backup_confirmed, unlocked_until: slot.unlocked_until, auto_unlock: self.auto_unlock_is_on(), offers_hidden: if unlocked { 0 } else { self.own_lasting_offers() }, missed_takes: if unlocked { 0 } else { self.missed_takes() }, next_step: next_step.into() })
    }

    /// Saves a new wallet file and unlocks it. Argon2 is slow on purpose, so it runs off the async threads.
    async fn save_and_open(&self, wallet: Wallet, mut password: String) -> Result<Arc<Wallet>, DexError> {
        let wallet = Arc::new(wallet);
        let (ks, w) = (self.keystore.clone(), wallet.clone());
        let result = tokio::task::spawn_blocking(move || {
            let r = ks.save_new(&w, &password);
            password.zeroize();
            r
        })
        .await
        .map_err(|e| DexError::internal(e.to_string()))?;
        result?;
        Ok(wallet)
    }

    async fn open(self: &Arc<Self>, wallet: Arc<Wallet>, timeout_secs: Option<u64>) {
        self.track_wallet(&wallet);
        let mut slot = self.wallet.lock().await;
        slot.generation += 1;
        slot.wallet = Some(wallet);
        slot.challenge = None;
        slot.unlocked_until = timeout_secs.map(|t| unix_now() + t);
        self.missed_takes_seen();
        // coins beyond the first addresses are found once the chains are read
        self.start_floors();
        self.start_gap_extension(None);
        self.start_scan_saver();
        self.renew_after_unlock();
        if let Some(t) = timeout_secs {
            let generation = slot.generation;
            let node = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(t)).await;
                if let Some(node) = node.upgrade() {
                    // never lock while a swap is running: it needs the keys to claim or refund
                    loop {
                        let mut slot = node.wallet.lock().await;
                        if slot.generation != generation {
                            break;
                        }
                        if node.swaps_unfinished() == 0 {
                            close(&mut slot);
                            tracing::info!("wallet locked after its unlock timeout");
                            break;
                        }
                        drop(slot);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            });
        }
    }
}

/// Has a block settled this payment of ours? Seen by its change, or by its coins being spent (by it, or by another in its
/// place). The saved list is only cleared of these every few minutes, so whatever shows it asks this too.
fn in_a_block(h: &SyncHandle) -> impl Fn(&dex_chain::Tx) -> bool + '_ {
    let seen: std::collections::HashSet<_> = h.history().iter().map(|r| r.txid).collect();
    move |t| seen.contains(&t.txid(h.params)) || t.inputs.iter().any(|i| h.value_of(&i.prev).is_some() && !h.is_unspent(&i.prev))
}

/// Splits what the wallet can spend into (available, in offers, for swaps). The three always add up to `confirmed`:
/// swaps come first, then offers, and a promise the wallet cannot cover counts only as far as the coins go.
fn split_balance(confirmed: u64, offered: u64, to_lock: u64) -> (u64, u64, u64) {
    let for_swaps = to_lock.min(confirmed);
    let in_offers = offered.min(confirmed - for_swaps);
    (confirmed - for_swaps - in_offers, in_offers, for_swaps)
}

/// Has the wallet's scan read every verified block, right now?
fn wallet_is_read(h: &SyncHandle) -> bool {
    let st = h.status();
    st.scanned_height.is_some_and(|s| s >= st.verified_height)
}

/// Drops the wallet; its secrets are wiped when the last reference goes.
fn close(slot: &mut WalletSlot) {
    slot.generation += 1;
    slot.wallet = None;
    slot.unlocked_until = None;
    slot.challenge = None;
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Picks `n` distinct positions in `1..=len` at random, and returns them smallest first (easier to follow on a written copy).
fn random_positions(len: usize, n: usize) -> Result<Vec<usize>, DexError> {
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).map_err(|e| DexError::internal(format!("no OS randomness: {e}")))?;
        let p = (u32::from_le_bytes(b) as usize % len) + 1;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out.sort_unstable();
    Ok(out)
}

impl Node {
    pub async fn wallet_create(self: &Arc<Self>, password: String, word_count: Option<usize>) -> Result<CreatedWallet, DexError> {
        if self.keystore.exists() {
            return Err(DexError::new(ErrorCode::WalletExists, "a wallet already exists"));
        }
        let wallet = Wallet::generate(word_count.unwrap_or(24))?;
        let wallet = self.save_and_open(wallet, password).await?;
        self.store.set_flag(BACKUP_CONFIRMED, false)?;
        self.store.set_flag(RESTORED, false)?;
        let words = wallet.recovery_words().split(' ').map(str::to_owned).collect();
        self.open(wallet, None).await;
        tracing::info!("new wallet created");
        Ok(CreatedWallet {
            words,
            warning: "Write these words down on paper, in order, and keep them somewhere safe and private. \
                      They are the only way to recover your coins if this computer is lost or the password is forgotten. \
                      Anyone who sees them can take your coins. They will not be shown again."
                .into(),
            next_step: "Confirm the backup: call wallet.backup_challenge, then wallet.confirm_backup.".into(),
        })
    }

    pub async fn wallet_restore(self: &Arc<Self>, password: String, words: String) -> Result<WalletStatus, DexError> {
        self.wallet_restore_since(password, words, None).await
    }

    /// Restores a wallet from its recovery words. `since` (see `history::parse_since`) is when the wallet was first used:
    /// the chains are read from there, so older coins are counted. Without it the chains are read from the newest
    /// checkpoint, which is quick, and the wallet says that older coins are not counted.
    pub async fn wallet_restore_since(self: &Arc<Self>, password: String, mut words: String, since: Option<String>) -> Result<WalletStatus, DexError> {
        // refuse a date we cannot use before anything is written
        let since = match since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => Some(history::parse_since(t, unix_now()).inspect_err(|_| words.zeroize())?),
            None => None,
        };
        if self.keystore.exists() {
            words.zeroize();
            return Err(DexError::new(ErrorCode::WalletExists, "a wallet already exists"));
        }
        let wallet = Wallet::from_words(&words);
        words.zeroize();
        let wallet = self.save_and_open(wallet?, password).await?;
        // The user just typed every word in, so the backup is known to be good.
        self.store.set_flag(BACKUP_CONFIRMED, true)?;
        self.store.set_flag(RESTORED, true)?;
        if let Some(since) = since {
            for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
                match self.start_from(h, since) {
                    Ok(msg) => tracing::info!("{msg}"),
                    Err(e) => tracing::warn!("{}: cannot start from that date: {}", h.params.coin, e.message),
                }
            }
        }
        self.open(wallet, None).await;
        tracing::info!("wallet restored from recovery words");
        self.wallet_status().await
    }

    pub async fn wallet_unlock(self: &Arc<Self>, mut password: String, timeout_secs: Option<u64>) -> Result<WalletStatus, DexError> {
        let ks = self.keystore.clone();
        let wallet = tokio::task::spawn_blocking(move || {
            let r = ks.unlock(&password);
            password.zeroize();
            r
        })
        .await
        .map_err(|e| DexError::internal(e.to_string()))??;
        self.open(Arc::new(wallet), timeout_secs).await;
        tracing::info!("wallet unlocked");
        self.wallet_status().await
    }

    /// Opens a wallet the caller has already unlocked from the wallet file (the phone app does that itself, and the
    /// password check is slow on purpose, so it is not done twice). `backed_up`: the caller has had the owner confirm
    /// the recovery words, which swaps ask for. `known`: what the caller knew about the wallet before dexd looked after it.
    pub async fn wallet_use(self: &Arc<Self>, wallet: Wallet, backed_up: bool, known: &Known) -> Result<(), DexError> {
        if backed_up {
            self.store.set_flag(BACKUP_CONFIRMED, true)?;
        }
        // opening it again would put back the scan saved some seconds ago, without the coins that came since
        if self.wallet.lock().await.wallet.as_ref().is_some_and(|w| w.recovery_words() == wallet.recovery_words()) {
            return Ok(());
        }
        self.note_known(known)?;
        let all_known = self.chains.get().is_some_and(|v| v.iter().all(|h| known.since.contains_key(&h.params.coin)));
        self.store.set_flag(RESTORED, !all_known)?;
        self.open(Arc::new(wallet), None).await;
        Ok(())
    }

    /// Checks a password against the wallet file without unlocking or changing anything.
    pub async fn wallet_verify_password(&self, mut password: String) -> Result<(), DexError> {
        let ks = self.keystore.clone();
        tokio::task::spawn_blocking(move || {
            let r = ks.unlock(&password).map(drop);
            password.zeroize();
            r
        })
        .await
        .map_err(|e| DexError::internal(e.to_string()))?
    }

    pub async fn wallet_lock(&self) -> Result<WalletStatus, DexError> {
        if self.swaps_needing_wallet() > 0 {
            return Err(DexError::new(ErrorCode::SwapsActive, "a swap is still running: dexd needs the wallet unlocked to claim or refund safely"));
        }
        close(&mut *self.wallet.lock().await);
        tracing::info!("wallet locked");
        self.wallet_status().await
    }

    pub async fn backup_challenge(&self) -> Result<BackupChallenge, DexError> {
        let mut slot = self.wallet.lock().await;
        let count = slot.wallet.as_ref().map(|w| w.word_count()).ok_or_else(locked)?;
        let positions = random_positions(count, CHALLENGE_WORDS)?;
        slot.challenge = Some(positions.clone());
        let list = positions.iter().map(|p| format!("#{p}")).collect::<Vec<_>>().join(", ");
        Ok(BackupChallenge {
            instructions: format!("From your written copy, give words {list}, in that order, to wallet.confirm_backup."),
            positions,
        })
    }

    pub async fn confirm_backup(&self, mut words: Vec<String>) -> Result<WalletStatus, DexError> {
        let mut slot = self.wallet.lock().await;
        let wallet = slot.wallet.clone().ok_or_else(locked)?;
        // A challenge can be answered once: a wrong answer needs a new challenge.
        let positions = slot.challenge.take().ok_or_else(|| DexError::new(ErrorCode::NoBackupChallenge, "no backup challenge is open"))?;
        drop(slot);
        let ok = words.len() == positions.len()
            && positions.iter().zip(&words).all(|(p, w)| wallet.word(*p) == Some(w.trim().to_lowercase().as_str()));
        words.zeroize();
        if !ok {
            return Err(DexError::new(ErrorCode::BackupMismatch, "the words do not match the wallet"));
        }
        self.store.set_flag(BACKUP_CONFIRMED, true)?;
        tracing::info!("wallet backup confirmed");
        self.wallet_status().await
    }

    fn next_index(&self, coin: CoinId) -> Result<u32, DexError> {
        let v = self.store.get_meta(&format!("addr.next.{}", coin.ticker()))?;
        Ok(v.and_then(|b| b.try_into().ok()).map(u32::from_le_bytes).unwrap_or(0))
    }

    /// The wallet's scripts on one coin: receive and change addresses up to the gap limit past the last one in use.
    fn wallet_scripts(&self, wallet: &Wallet, h: &SyncHandle) -> Vec<(bitcoin::ScriptBuf, bool, u32)> {
        let net = self.settings.network;
        let coin = h.params.coin;
        let used = self.next_index(coin).unwrap_or(0);
        let used_change = self.next_change_index(coin).unwrap_or(0);
        let mut scripts = Vec::new();
        for i in 0..used.max(used_change) + GAP {
            for change in [false, true] {
                if i >= if change { used_change } else { used } + GAP {
                    continue;
                }
                let addr = if change { wallet.change_address(coin, net, i) } else { wallet.receive_address(coin, net, i) };
                match addr.ok().and_then(|a| dex_chain::address::Address::parse(&a, h.params).ok()) {
                    Some(a) => scripts.push((a.script_pubkey(), change, i)),
                    None => tracing::warn!("{coin}: cannot derive address {i}"),
                }
            }
        }
        scripts
    }

    /// Tells every coin's scanner which scripts belong to the wallet.
    fn track_wallet(&self, wallet: &Wallet) {
        self.drop_view();
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            let scripts: Vec<_> = self.wallet_scripts(wallet, h).into_iter().map(|(s, _, _)| s).collect();
            let coin = h.params.coin;
            // Carry on from the scan saved by an earlier run, if it is the same wallet's and still fits (see
            // `ScanState::restore`). Anything that does not open, fit or match the chain is ignored: the blocks are read again.
            let saved = match self.store.get_meta(&self.scan_key(coin)) {
                Ok(Some(blob)) => match wallet.open_local(&self.scan_label(coin), &blob) {
                    Some(plain) => Some(plain),
                    None => {
                        tracing::info!("{coin}: the saved wallet scan is not this wallet's or is damaged: reading blocks again");
                        None
                    }
                },
                _ => None,
            };
            let restored = h.track_from(&scripts, self.scan_floor_for(coin), saved.as_ref().map(|v| v.as_slice()));
            tracing::info!("{coin}: watching {} addresses", scripts.len());
            match restored {
                Some(Ok(height)) => tracing::info!("{coin}: wallet scan restored: carrying on after block {}", dex_types::thousands(height.into())),
                Some(Err(why)) => tracing::info!("{coin}: saved wallet scan not used ({why}): reading blocks again"),
                None => {}
            }
        }
        self.tracked.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn scan_label(&self, coin: CoinId) -> String {
        format!("scan:{}:{}", coin.ticker(), self.settings.network)
    }

    fn scan_key(&self, coin: CoinId) -> String {
        format!("scan.v1.{}.{}", coin.ticker(), self.settings.network)
    }

    /// Saves each coin's wallet scan (encrypted with a key from the wallet's seed) a few seconds after it changes, so a
    /// restart carries on instead of reading every block again. Only while the wallet is unlocked: the key exists only then.
    /// A crash loses at most the last few seconds of reading. Started once, by the first unlock or `keep_view`, which has
    /// a copy for showing saved too, locked or not.
    fn start_scan_saver(self: &Arc<Self>) {
        if self.scan_saver_started.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut saved: HashMap<CoinId, u64> = HashMap::new();
            let mut viewed: HashMap<CoinId, u64> = HashMap::new();
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Some(node) = weak.upgrade() else { return };
                let wallet = node.wallet.lock().await.wallet.clone();
                for h in node.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
                    let coin = h.params.coin;
                    let now = h.scan_generation();
                    let (seal, view) = (wallet.is_some() && saved.get(&coin) != Some(&now), node.view.is_kept() && viewed.get(&coin) != Some(&now));
                    if !seal && !view {
                        continue;
                    }
                    let Some((generation, bytes)) = h.scan_snapshot() else { continue };
                    let bytes = zeroize::Zeroizing::new(bytes);
                    if view {
                        node.save_view(h, &bytes);
                        viewed.insert(coin, generation);
                    }
                    let Some(wallet) = wallet.as_ref().filter(|_| seal) else { continue };
                    match wallet.seal_local(&node.scan_label(coin), &bytes).and_then(|sealed| node.store.set_meta(&node.scan_key(coin), &sealed)) {
                        Ok(()) => {
                            saved.insert(coin, generation);
                        }
                        Err(e) => tracing::warn!("{coin}: cannot save the wallet scan: {}", e.message),
                    }
                }
            }
        });
    }

    /// After the chain has been read, moves the "used" counters past the last address that received coins and watches
    /// the addresses beyond (so a restored wallet finds coins however far into its addresses they are). Repeats until
    /// nothing new turns up. Stops if the wallet is locked or the node is gone.
    async fn extend_gap(self: Arc<Self>, coin: CoinId) {
        let weak = Arc::downgrade(&self);
        drop(self);
        for _round in 0..100 {
            // wait for the scan to catch up with the chain
            let mut waited = 0u32;
            loop {
                let Some(n) = weak.upgrade() else { return };
                let Ok(h) = n.handle(coin) else { return };
                if h.scan_caught_up() {
                    break;
                }
                drop(n);
                waited += 1;
                if waited > 1800 {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let Some(n) = weak.upgrade() else { return };
            let Some(wallet) = n.wallet.lock().await.wallet.clone() else { return };
            let Ok(h) = n.handle(coin) else { return };
            let paid = h.paid_scripts();
            let (mut recv, mut chg) = (n.next_index(coin).unwrap_or(0), n.next_change_index(coin).unwrap_or(0));
            let (old_recv, old_chg) = (recv, chg);
            for (script, change, i) in n.wallet_scripts(&wallet, h) {
                if paid.contains(&script) {
                    if change {
                        chg = chg.max(i + 1);
                    } else {
                        recv = recv.max(i + 1);
                    }
                }
            }
            if (recv, chg) == (old_recv, old_chg) {
                return;
            }
            {
                // only ever forwards: an address handed out meanwhile (to the Wallet page or a swap) is never given again
                let _one = n.addr_lock.lock().unwrap_or_else(|e| e.into_inner());
                recv = recv.max(n.next_index(coin).unwrap_or(0));
                chg = chg.max(n.next_change_index(coin).unwrap_or(0));
                for (key, v) in [("addr.next", recv), ("change.next", chg)] {
                    if let Err(e) = n.store.set_meta(&format!("{key}.{}", coin.ticker()), &v.to_le_bytes()) {
                        tracing::error!("{coin}: cannot save how far the wallet's addresses are used ({}); the addresses beyond are not watched until the next start", e.message);
                        return;
                    }
                }
            }
            let scripts: Vec<_> = n.wallet_scripts(&wallet, h).into_iter().map(|(s, _, _)| s).collect();
            tracing::info!("{coin}: coins found up to address {}; now watching {} addresses", recv.max(chg), scripts.len());
            // the new addresses may have been paid in blocks already read
            h.watch(&scripts, n.scan_floor_for(coin), true);
        }
    }

    /// Runs `extend_gap` for every coin (or one).
    fn start_gap_extension(self: &Arc<Self>, only: Option<CoinId>) {
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            if only.is_none_or(|c| c == h.params.coin) {
                tokio::spawn(self.clone().extend_gap(h.params.coin));
            }
        }
    }

    /// Reads the chain again from the start for this wallet's addresses (one coin, or all), then looks further into the
    /// addresses for coins. For a restored wallet, or after something looked wrong. The wallet must be unlocked.
    pub async fn wallet_rescan(self: &Arc<Self>, coin: Option<CoinId>) -> Result<String, DexError> {
        self.wallet_rescan_since(coin, None).await
    }

    /// Like `wallet_rescan`, and with `since` (`YYYY-MM-DD`, `YYYY-MM` or `all`) it also moves where the chain is read
    /// from back to the date the wallet was first used, so coins older than the default start are counted.
    pub async fn wallet_rescan_since(self: &Arc<Self>, coin: Option<CoinId>, since: Option<String>) -> Result<String, DexError> {
        let since = match since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => Some(history::parse_since(t, unix_now())?),
            None => None,
        };
        let wallet = self.wallet.lock().await.wallet.clone().ok_or_else(locked)?;
        if since.is_some() && self.swaps_needing_wallet() > 0 {
            return Err(DexError::new(ErrorCode::SwapsActive, "a swap is still running: change where the chain is read from after it has finished"));
        }
        let mut n = 0;
        let mut notes = Vec::new();
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            if coin.is_none_or(|c| c == h.params.coin) {
                let scripts: Vec<_> = self.wallet_scripts(&wallet, h).into_iter().map(|(s, _, _)| s).collect();
                self.forget_floor(h.params.coin)?;
                h.watch(&scripts, 0, false);
                match since {
                    Some(since) => notes.push(self.start_from(h, since)?),
                    None => h.rescan(),
                }
                n += 1;
            }
        }
        if n == 0 {
            return Err(DexError::new(ErrorCode::CoinNotSupported, "that coin is not enabled in this dexd"));
        }
        self.start_gap_extension(coin);
        let mut msg = format!("Reading the chains again for {n} coin(s). Balances may be incomplete until `coins.status` shows each one as synced.");
        for note in notes {
            msg.push(' ');
            msg.push_str(&note);
        }
        Ok(msg)
    }

    /// The block height asked for with a date (see `SCAN_WANT`), if any.
    fn scan_want(&self, coin: CoinId) -> Option<u32> {
        let v = self.store.get_meta(&format!("{SCAN_WANT}{}", coin.ticker())).ok()??;
        v.try_into().ok().map(u32::from_le_bytes)
    }

    /// Makes one coin's light client read from the checkpoint that covers `since`, remembers it for the next start, and
    /// returns a sentence telling the user where it starts and roughly how long reading takes.
    fn start_from(&self, h: &SyncHandle, since: history::Since) -> Result<String, DexError> {
        let coin = h.params.coin;
        let st = h.status();
        // the newest height known; before the first peers have answered it is only the checkpoint, which errs towards an
        // earlier start (more to read), never a later one
        let tip = st.tip_height.max(st.peer_height);
        let want = match since {
            history::Since::All => 0,
            history::Since::Date(d) => h.params.height_before_date(tip, unix_now(), d),
        };
        self.store.set_meta(&format!("{SCAN_WANT}{}", coin.ticker()), &want.to_le_bytes())?;
        let from = h.restart_from(Some(want));
        let blocks = u64::from(tip.saturating_sub(from));
        let when = if from == 0 { "the first block".to_string() } else { format!("about {}, block {}", history::month_year(h.params.date_of_height(tip, unix_now(), from)), dex_types::thousands(from.into())) };
        Ok(format!("{coin}: reading from {when}; that is about {} blocks and takes {}.", dex_types::thousands(blocks), history::how_long(blocks, coin)))
    }

    fn handle(&self, coin: CoinId) -> Result<&SyncHandle, DexError> {
        self.chains
            .get()
            .and_then(|v| v.iter().find(|h| h.params.coin == coin))
            .ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, format!("{coin} is not enabled in this dexd")))
    }

    /// The next unused receive address (the wallet must be unlocked). Handing one out advances a saved counter,
    /// so an address is never given twice.
    pub async fn wallet_new_address(&self, coin: CoinId) -> Result<NewAddress, DexError> {
        let wallet = self.wallet.lock().await.wallet.clone().ok_or_else(locked)?;
        let (address, index) = self.hand_out_address(&wallet, coin)?;
        Ok(NewAddress { coin: coin.ticker().into(), address, index, qr: None })
    }

    /// Hands out the next unused receive address: the counter is moved on and saved before the address is returned, and
    /// the gap after it is watched. Used by the Wallet page and by swaps (each swap's claim gets one of its own).
    pub(crate) fn hand_out_address(&self, wallet: &Wallet, coin: CoinId) -> Result<(String, u32), DexError> {
        let _one = self.addr_lock.lock().unwrap_or_else(|e| e.into_inner());
        let h = self.handle(coin)?;
        let index = self.next_index(coin)?;
        let address = wallet.receive_address(coin, self.settings.network, index)?;
        self.store.set_meta(&format!("addr.next.{}", coin.ticker()), &(index + 1).to_le_bytes())?;
        // keep the gap watched; a new script cannot have been paid before we gave it out, so no rescan
        let mut scripts = Vec::new();
        for i in index..index + 1 + GAP {
            if let Ok(a) = wallet.receive_address(coin, self.settings.network, i)
                && let Ok(a) = dex_chain::address::Address::parse(&a, h.params)
            {
                scripts.push(a.script_pubkey());
            }
        }
        h.watch(&scripts, self.scan_floor_for(coin), false);
        Ok((address, index))
    }

    /// How far dexd's reading of the blocks for this coin's wallet has come, in percent, or `None` once it is level with
    /// the chain (or the coin is not followed).
    pub fn wallet_scan_percent(&self, coin: CoinId) -> Option<u64> {
        let st = self.handle(coin).ok()?.status();
        if !st.scanned_height.is_none_or(|s| s < st.verified_height) {
            return None;
        }
        let total = st.verified_height.saturating_add(1).saturating_sub(st.scan_from).max(1);
        let done = st.scanned_height.map_or(0, |s| s.saturating_add(1).saturating_sub(st.scan_from)).min(total);
        Some(u64::from(done) * 100 / u64::from(total))
    }

    /// Refuses (error 1207) while the wallet is still being read for this coin: the balance is incomplete, so nothing
    /// that spends or promises coins may be built from it.
    pub fn require_wallet_read(&self, coin: CoinId) -> Result<(), DexError> {
        match self.wallet_scan_percent(coin) {
            Some(p) => Err(DexError::new(ErrorCode::WalletScanning, format!("{coin}: dexd is still reading blocks for your wallet ({p}% done), so your balance is not complete yet. Try again in a moment"))),
            None => Ok(()),
        }
    }

    /// What the wallet holds on each coin dexd follows (or on one coin).
    pub fn wallet_balance(&self, coin: Option<CoinId>) -> Result<Vec<CoinBalance>, DexError> {
        if !self.tracked.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(locked());
        }
        let restored = self.store.get_flag(RESTORED).unwrap_or(false);
        let handles: Vec<&SyncHandle> = match coin {
            Some(c) => vec![self.handle(c)?],
            None => self.chains.get().map(|v| v.iter().collect()).unwrap_or_default(),
        };
        let in_swaps = self.coins_in_swaps()?;
        Ok(handles
            .into_iter()
            .map(|h| {
                let c = h.params.coin;
                let st = h.status();
                let maturity = h.params.coinbase_maturity;
                let pending = self.pending_txs(c);
                let reserved: std::collections::HashSet<dex_chain::OutPoint> = pending.iter().flatten().flat_map(|t| t.inputs.iter().map(|i| i.prev)).collect();
                let utxos: Vec<_> = h.wallet_utxos().into_iter().filter(|u| !reserved.contains(&u.outpoint)).collect();
                let mature = |u: &dex_spv::ChainUtxo| u.confirmations >= if u.coinbase { maturity } else { 1 };
                let confirmed: u64 = utxos.iter().filter(|u| mature(u)).map(|u| u.value.0).sum();
                let immature: u64 = utxos.iter().filter(|u| !mature(u)).map(|u| u.value.0).sum();
                // change coming back from our own pending payments
                let in_a_block = in_a_block(h);
                let unconfirmed: u64 = pending.iter().flatten().filter(|t| !in_a_block(t)).flat_map(|t| t.outputs.iter()).filter(|o| h.is_own(&o.script_pubkey)).map(|o| o.value.0).sum();
                let floor = h.scan_floor();
                let scanning = st.scanned_height.is_none_or(|s| s < st.verified_height);
                // a restored wallet is complete once it is read from a date it was asked to cover (or from the first block)
                let history_complete = floor == 0 || !restored || self.start_known(c) || self.scan_want(c).is_some_and(|w| floor <= w);
                let mut warnings = Vec::new();
                if let Err(e) = &pending {
                    warnings.push(format!("{} The balance may count coins already promised to those payments.", e.message));
                }
                if !history_complete {
                    let tip = st.tip_height.max(st.peer_height);
                    let since = history::month_year(h.params.date_of_height(tip, unix_now(), floor));
                    warnings.push(format!("Your balance only counts {c} received since about {since} (block {}), because the wallet was restored without saying when it was first used. Coins received earlier do not appear. To count them, rescan from the date you first used this wallet (use the Rescan button on the Wallet page, or wallet.rescan with since=YYYY-MM-DD).", dex_types::thousands(floor.into())));
                }
                if scanning {
                    warnings.push("Still reading blocks: the balance may be incomplete.".into());
                }
                // the scan has stopped moving: say so on the Wallet page too, not only in the coin status
                if st.warnings.iter().any(|w| w == dex_spv::sync::STALL_WARNING) {
                    warnings.push(dex_spv::sync::STALL_WARNING.into());
                }
                let swaps = in_swaps.get(&c).copied().unwrap_or_default();
                let (available, in_offers, for_swaps) = split_balance(confirmed, self.committed(c), swaps.to_lock);
                CoinBalance {
                    coin: c.ticker().into(),
                    available: Amount(available).format(c.decimals()),
                    available_units: available,
                    in_offers: Amount(in_offers).format(c.decimals()),
                    in_offers_units: in_offers,
                    for_swaps: Amount(for_swaps).format(c.decimals()),
                    for_swaps_units: for_swaps,
                    confirmed: Amount(confirmed).format(c.decimals()),
                    confirmed_units: confirmed,
                    immature: Amount(immature).format(c.decimals()),
                    immature_units: immature,
                    unconfirmed: Amount(unconfirmed).format(c.decimals()),
                    unconfirmed_units: unconfirmed,
                    locked_in_swaps: Amount(swaps.locked).format(c.decimals()),
                    locked_in_swaps_units: swaps.locked,
                    scanned_height: st.scanned_height,
                    verified_height: st.verified_height,
                    scan_from: st.scan_from,
                    scanning,
                    history_complete,
                    warnings,
                }
            })
            .collect())
    }

    // ---- pending transactions: signed, saved, broadcast, not yet settled ----

    fn pending_key(coin: CoinId) -> String {
        format!("pending.{}", coin.ticker())
    }

    /// The pending transactions of `coin`, loading them from the store the first time. A list that cannot be read is an
    /// error, never an empty list: its coins are promised to payments already signed, and treating them as free would let
    /// a new payment spend them again (and saving would then overwrite the list). Only a good load is cached, so the
    /// error repeats until the cause is fixed.
    fn pending_txs(&self, coin: CoinId) -> Result<Vec<dex_chain::Tx>, DexError> {
        let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = map.get(&coin) {
            return Ok(v.clone());
        }
        let unreadable = |why: String| {
            if self.pending_unreadable.lock().unwrap_or_else(|e| e.into_inner()).insert(coin) {
                tracing::error!("{coin}: the saved pending payments cannot be read ({why}); payments and swaps on {coin} are refused until this is fixed");
            }
            DexError::new(ErrorCode::Storage, format!("dexd cannot read the {coin} payments it has signed but not yet seen settle ({why}). To keep from spending their coins twice, new {coin} payments and swaps are refused. Restart dexd; if this stays, report it and keep the data folder as it is."))
        };
        let params = dex_chain::params(coin, self.settings.network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, "unsupported coin"))?;
        let bytes = self.store.get_meta(&Self::pending_key(coin)).map_err(|e| unreadable(e.message))?.unwrap_or_default();
        let mut out = Vec::new();
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let len = rest.get(..4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")) as usize).ok_or_else(|| unreadable("the list is cut short".into()))?;
            let raw = rest.get(4..4usize.saturating_add(len)).ok_or_else(|| unreadable("the list is cut short".into()))?;
            out.push(dex_chain::Tx::deserialize(raw, params).map_err(|e| unreadable(format!("a transaction is unreadable: {e}")))?);
            rest = &rest[4 + len..];
        }
        map.insert(coin, out.clone());
        Ok(out)
    }

    /// Replaces the pending list, saving it (fsynced by the store) before returning.
    fn save_pending(&self, coin: CoinId, txs: Vec<dex_chain::Tx>) -> Result<(), DexError> {
        let params = dex_chain::params(coin, self.settings.network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, "unsupported coin"))?;
        let mut bytes = Vec::new();
        for t in &txs {
            let raw = t.serialize(params);
            bytes.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&raw);
        }
        self.store.set_meta(&Self::pending_key(coin), &bytes)?;
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(coin, txs);
        Ok(())
    }

    /// Coins promised to a pending payment: they are not spendable again.
    fn reserved_outpoints(&self, coin: CoinId) -> Result<std::collections::HashSet<dex_chain::OutPoint>, DexError> {
        Ok(self.pending_txs(coin)?.iter().flat_map(|t| t.inputs.iter().map(|i| i.prev)).collect())
    }

    /// Forgets pending payments whose coins a block has spent (settled or replaced), and sends the rest again.
    /// Called every few minutes.
    /// True if every one of them reached somebody.
    pub async fn rebroadcast_pending(&self) -> bool {
        let mut all_sent = true;
        let handles: Vec<SyncHandle> = self.chains.get().cloned().unwrap_or_default();
        for h in handles {
            let coin = h.params.coin;
            let st = h.status();
            let caught_up = st.scanned_height.is_some_and(|s| s >= st.verified_height);
            // unreadable: leave the saved list exactly as it is (the error is logged when loading)
            let Ok(pending) = self.pending_txs(coin) else { continue };
            if pending.is_empty() {
                continue;
            }
            let (settled, open): (Vec<_>, Vec<_>) = if caught_up {
                pending.into_iter().partition(in_a_block(&h))
            } else {
                (Vec::new(), pending)
            };
            if !settled.is_empty() {
                tracing::info!("{coin}: {} pending payment(s) settled", settled.len());
                if let Err(e) = self.save_pending(coin, open.clone()) {
                    tracing::warn!("{coin}: cannot save the pending list: {}", e.message);
                }
            }
            for tx in &open {
                match h.broadcast(tx).await {
                    Ok(n) => tracing::info!("{coin}: rebroadcast {} to {n} peer(s)", tx.txid(h.params)),
                    Err(e) => {
                        all_sent = false;
                        tracing::warn!("{coin}: cannot rebroadcast {}: {e}", tx.txid(h.params));
                    }
                }
            }
        }
        all_sent
    }

    /// Pays `amount` of `coin` to `address`. With `dry_run` only works out the fee and change.
    pub async fn wallet_send(&self, coin: CoinId, address: String, amount: String, fee_per_kb: Option<String>, dry_run: bool) -> Result<SendResult, DexError> {
        let _one_at_a_time = self.send_lock.lock().await;
        let wallet = self.wallet.lock().await.wallet.clone().ok_or_else(locked)?;
        let h = self.handle(coin)?.clone();
        // coins promised to earlier payments must be known before anything is chosen
        self.pending_txs(coin)?;
        // while the wallet is still being read the balance is incomplete: a payment would be built from part of the coins
        self.require_wallet_read(coin)?;
        let p = h.params;
        let amount = Amount::parse(amount.trim(), coin.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, e.to_string()))?;
        if amount.is_zero() {
            return Err(DexError::new(ErrorCode::InvalidAmount, "the amount must be more than zero"));
        }
        let to = Address::parse(address.trim(), p)?.script_pubkey();
        let fee_rate = match fee_per_kb {
            Some(f) => Amount::parse(f.trim(), coin.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, format!("fee_per_kb: {e}")))?,
            None => self.fee_per_kb(coin),
        };

        let (tx, utxos, change_script, change_index) = self.build_payment_tx(&wallet, coin, &h, to, amount, fee_rate)?;
        let txid = tx.txid(p);
        let input_total: u64 = tx.inputs.iter().filter_map(|i| utxos.iter().find(|u| u.outpoint == i.prev)).map(|u| u.value.0).sum();
        let output_total: u64 = tx.outputs.iter().map(|o| o.value.0).sum();
        let fee = Amount(input_total - output_total);
        let change = Amount(tx.outputs.iter().filter(|o| o.script_pubkey == change_script).map(|o| o.value.0).sum());
        let fmt = |a: Amount| a.format(coin.decimals());
        let summary = format!("Sends {} {coin} to {}, fee {} {coin}", fmt(amount), address.trim(), fmt(fee));
        let mut result = SendResult {
            coin: coin.ticker().into(),
            txid: txid.to_string(),
            to: address.trim().to_string(),
            amount: fmt(amount),
            amount_units: amount.0,
            fee: fmt(fee),
            fee_units: fee.0,
            change: fmt(change),
            change_units: change.0,
            summary,
            dry_run,
            broadcast_peers: 0,
            warnings: self.send_warnings(coin, input_total, change.0),
        };
        if dry_run {
            return Ok(result);
        }

        // Save the signed transaction and the used change address BEFORE it leaves this computer.
        let mut pending = self.pending_txs(coin)?;
        pending.push(tx.clone());
        self.save_pending(coin, pending)?;
        if change.0 > 0 {
            self.store.set_meta(&format!("change.next.{}", coin.ticker()), &(change_index + 1).to_le_bytes())?;
            self.watch_change_gap(&wallet, coin, &h, change_index);
        }
        match h.broadcast(&tx).await {
            Ok(n) => {
                result.broadcast_peers = n;
                tracing::info!("{coin}: sent {} to {} peer(s)", txid, n);
            }
            Err(e) => {
                tracing::warn!("{coin}: could not broadcast {txid} yet: {e}");
                result.warnings.push("The payment is saved but could not be sent to the network yet. dexd keeps trying every 10 minutes; your coins are not lost.".into());
            }
        }
        Ok(result)
    }

    /// Picks mature, unreserved coins and builds a signed payment of `amount` to `to`. Nothing is saved or sent.
    /// Returns the transaction, the coins it chose from, the change script and the change index used.
    #[allow(clippy::type_complexity)]
    fn build_payment_tx(&self, wallet: &Arc<Wallet>, coin: CoinId, h: &SyncHandle, to: ScriptBuf, amount: Amount, fee_rate: Amount) -> Result<(dex_chain::Tx, Vec<WalletUtxo>, ScriptBuf, u32), DexError> {
        let p = h.params;
        let net = self.settings.network;
        // coins that are mature and not promised to a pending payment
        let reserved = self.reserved_outpoints(coin)?;
        // asked before and after the coins are read: the scan may start again in between
        let read_before = wallet_is_read(h);
        let utxos: Vec<WalletUtxo> = h
            .wallet_utxos()
            .into_iter()
            .filter(|u| !reserved.contains(&u.outpoint) && u.confirmations >= if u.coinbase { p.coinbase_maturity } else { 1 })
            .map(|u| WalletUtxo { outpoint: u.outpoint, value: u.value, script_pubkey: u.script_pubkey })
            .collect();
        if !read_before || !wallet_is_read(h) {
            return Err(DexError::new(ErrorCode::ChainUnavailable, format!("dexd is still reading {coin} blocks for your wallet, so it does not know your full balance yet. Try again in a moment.")));
        }

        let change_index = self.next_change_index(coin)?;
        let change_script = Address::parse(&wallet.change_address(coin, net, change_index)?, p)?.script_pubkey();
        let used = self.next_index(coin)?;
        let ring = wallet.key_ring(coin, net, used + GAP, change_index + 1 + GAP)?;
        let now = unix_now() as u32;
        let tx = build_payment(p, &utxos, &[(to, amount)], &change_script, fee_rate, &ring, now, SpendOptions::default())?;
        Ok((tx, utxos, change_script, change_index))
    }

    /// Builds a payment to an arbitrary script (a swap contract), saves it as pending and returns it. The caller
    /// broadcasts it. The wallet must be unlocked.
    pub async fn fund_script(&self, coin: CoinId, to: ScriptBuf, amount: Amount) -> Result<dex_chain::Tx, DexError> {
        let h = self.handle(coin)?.clone();
        // coins promised to earlier payments must be known; if they cannot be, waiting does not help
        self.pending_txs(coin)?;
        // Each new block leaves the wallet a moment behind, and a swap whose lock is refused tries again only a minute
        // later: wait that moment here. Still behind afterwards: `build_payment_tx` refuses.
        for _ in 0..80 {
            if wallet_is_read(&h) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let _one_at_a_time = self.send_lock.lock().await;
        let wallet = self.wallet.lock().await.wallet.clone().ok_or_else(locked)?;
        let fee_rate = self.fee_per_kb(coin);
        let (tx, _utxos, change_script, change_index) = self.build_payment_tx(&wallet, coin, &h, to, amount, fee_rate)?;
        let change = tx.outputs.iter().any(|o| o.script_pubkey == change_script);
        let mut pending = self.pending_txs(coin)?;
        pending.push(tx.clone());
        self.save_pending(coin, pending)?;
        if change {
            self.store.set_meta(&format!("change.next.{}", coin.ticker()), &(change_index + 1).to_le_bytes())?;
            // as in `wallet_send`: keep the gap watched. The address at its end was never given out, so it cannot have been
            // paid and needs no rescan; without this the next start finds an address the saved scan does not cover and
            // reads the whole chain again
            self.watch_change_gap(&wallet, coin, &h, change_index);
        }
        Ok(tx)
    }

    /// After change address `used` was taken: watches the change address that now ends the gap (no rescan, see `fund_script`).
    fn watch_change_gap(&self, wallet: &Wallet, coin: CoinId, h: &SyncHandle, used: u32) {
        if let Ok(a) = wallet.change_address(coin, self.settings.network, used + GAP).and_then(|a| Address::parse(&a, h.params).map_err(DexError::from)) {
            h.watch(&[a.script_pubkey()], self.scan_floor_for(coin), false);
        }
    }

    fn next_change_index(&self, coin: CoinId) -> Result<u32, DexError> {
        let v = self.store.get_meta(&format!("change.next.{}", coin.ticker()))?;
        Ok(v.and_then(|b| b.try_into().ok()).map(u32::from_le_bytes).unwrap_or(0))
    }

    /// The wallet's transactions on `coin`, newest first: pending ones, then confirmed ones.
    pub fn wallet_transactions(&self, coin: CoinId, limit: Option<usize>, before: Option<u32>) -> Result<Vec<WalletTx>, DexError> {
        if !self.tracked.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(locked());
        }
        let h = self.handle(coin)?;
        let d = coin.decimals();
        let signed = |received: u64, sent: u64| {
            let (neg, v) = if sent > received { (true, sent - received) } else { (false, received - sent) };
            format!("{}{}", if neg { "-" } else { "" }, Amount(v).format(d))
        };
        let dir = |received: u64, sent: u64| if sent == 0 { "received" } else if received >= sent { "self" } else { "sent" };
        let mut out = Vec::new();
        if before.is_none() {
            // an unreadable list is reported by the balance; the confirmed history is still shown
            let in_a_block = in_a_block(h);
            for t in self.pending_txs(coin).unwrap_or_default().iter().rev().filter(|t| !in_a_block(t)) {
                let sent: u64 = t.inputs.iter().filter_map(|i| h.value_of(&i.prev)).sum();
                let received: u64 = t.outputs.iter().filter(|o| h.is_own(&o.script_pubkey)).map(|o| o.value.0).sum();
                out.push(WalletTx { txid: t.txid(h.params).to_string(), status: "pending".into(), height: None, confirmations: 0, direction: dir(received, sent).into(), net: signed(received, sent), received: Amount(received).format(d), sent: Amount(sent).format(d) });
            }
        }
        for r in h.history().iter().rev().filter(|r| before.is_none_or(|b| r.height < b)) {
            out.push(WalletTx {
                txid: r.txid.to_string(),
                status: "confirmed".into(),
                height: Some(r.height),
                confirmations: h.confirmations_at(r.height),
                direction: dir(r.received, r.sent).into(),
                net: signed(r.received, r.sent),
                received: Amount(r.received).format(d),
                sent: Amount(r.sent).format(d),
            });
        }
        out.truncate(limit.unwrap_or(50).min(500));
        Ok(out)
    }

    pub fn info(&self) -> NodeInfo {
        let clock = self.clock_check();
        NodeInfo {
            version: dex_types::VERSION.into(),
            network: self.settings.network.name().into(),
            data_dir: self.settings.data_dir.display().to_string(),
            rpc_listen: self.settings.rpc_listen.clone(),
            uptime_secs: self.started.elapsed().as_secs(),
            clock_offset_secs: clock.offset_secs,
            clock_peers: clock.peers,
            clock_warning: clock.warning,
            starts_at_login: self.login_start.get().and_then(|l| (l.get)()),
        }
    }

    /// How far this computer's clock is from the other computers', from what the coin peers said (see `clock`).
    pub fn clock_check(&self) -> clock::ClockCheck {
        if let Some(off) = *self.clock_override.lock().unwrap_or_else(|e| e.into_inner()) {
            return clock::ClockCheck { offset_secs: Some(off), peers: 3, warning: clock::warning_for(off) };
        }
        let samples: Vec<_> = self.chains.get().map(|v| v.iter().flat_map(|h| h.peer_clock_offsets()).collect()).unwrap_or_default();
        clock::check_from(&samples)
    }

    /// Refuses while the clock is so far out that offers made now would not be seen (see `clock::REFUSE_SECS`).
    pub(crate) fn require_clock_ok(&self) -> Result<(), DexError> {
        match self.clock_check().offset_secs {
            Some(off) if off.abs() >= clock::REFUSE_SECS => Err(DexError::new(ErrorCode::ClockWrong, clock::warning_for(off).unwrap_or_default())),
            _ => Ok(()),
        }
    }

    /// Only for tests of the layers above: pretend peers say the clock is `secs` out.
    #[doc(hidden)]
    pub fn inject_clock_offset(&self, secs: Option<i64>) {
        *self.clock_override.lock().unwrap_or_else(|e| e.into_inner()) = secs;
    }

    pub fn configure_login_start(&self, l: LoginStart) {
        let _ = self.login_start.set(l);
    }

    pub fn start_at_login(&self, on: bool) -> Result<String, DexError> {
        let l = self.login_start.get().ok_or_else(|| DexError::internal("this program cannot start at login"))?;
        (l.set)(on)?;
        Ok(if on { "dexd will start when you log in to this computer." } else { "dexd will no longer start when you log in." }.into())
    }

    pub fn network(&self) -> Network {
        self.settings.network
    }

    pub fn stop(&self) {
        tracing::info!("shutdown requested");
        let _ = self.shutdown.send(true);
    }

    /// True when the shutdown was asked for by `update.restart`.
    pub fn restart_requested(&self) -> bool {
        self.restart.load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn locked() -> DexError {
    DexError::new(ErrorCode::WalletLocked, "the wallet is locked")
}

#[derive(Debug, Clone, Serialize)]
pub struct WalletStatus {
    pub exists: bool,
    pub unlocked: bool,
    pub backup_confirmed: bool,
    /// Unix time at which the wallet locks itself, if a timeout was set.
    pub unlocked_until: Option<u64>,
    /// dexd unlocks this wallet by itself when it starts (`wallet.auto_unlock_on`).
    pub auto_unlock: bool,
    /// While locked: how many "until cancelled" offers of yours others cannot take. They leave other people's lists
    /// within ten minutes of locking, and come back when you unlock.
    pub offers_hidden: usize,
    /// While locked: how often someone tried to take an offer of yours since. No coins moved.
    pub missed_takes: u32,
    /// What the user should do next, in plain English.
    pub next_step: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreatedWallet {
    pub words: Vec<String>,
    pub warning: String,
    pub next_step: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupChallenge {
    /// 1-based word positions, in the order the answers must be given.
    pub positions: Vec<usize>,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeInfo {
    pub version: String,
    /// mainnet, testnet or regtest.
    pub network: String,
    pub data_dir: String,
    pub rpc_listen: String,
    pub uptime_secs: u64,
    /// Other computers' time minus this computer's, in seconds (positive: this clock is behind). `null` until at least
    /// three coin peers have said what time it is.
    pub clock_offset_secs: Option<i64>,
    /// How many different coin peers that is based on (at least three are needed).
    pub clock_peers: usize,
    /// Plain English, when this computer's clock is off by a minute or more.
    pub clock_warning: Option<String>,
    /// Whether dexd starts when the user logs in (`node.start_at_login`); `null` where dexd cannot arrange it.
    pub starts_at_login: Option<bool>,
}

/// How far one coin's chain has been followed (`coins.list`).
#[derive(Debug, Clone, Serialize)]
pub struct CoinStatus {
    pub coin: String,
    pub enabled: bool,
    pub network: String,
    /// starting, connecting, syncing or synced
    pub state: String,
    pub synced: bool,
    /// 0.0 to 1.0
    pub progress: f32,
    pub peers: usize,
    pub tip_height: u32,
    pub peer_height: u32,
    /// Highest block dexd trusts for swap decisions (on proof-of-stake coins, one that enough different peers agree on).
    pub verified_height: u32,
    /// True while peers disagree deeply about the chain: no new swaps on this coin.
    pub swaps_paused: bool,
    pub warnings: Vec<String>,
}

impl CoinStatus {
    /// Syncing, but only a block or two behind the best peer: this happens for a few seconds after every new block
    /// (on a one-minute chain, often), and it is no reason to refuse a swap. The confirmations a swap waits for are counted
    /// from the verified height, so being a block behind only makes it a little more careful.
    pub fn nearly_synced(&self) -> bool {
        self.state == "syncing" && self.peers > 0 && self.peer_height > 0 && self.peer_height.saturating_sub(self.verified_height) <= 2
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NewAddress {
    pub coin: String,
    pub address: String,
    pub index: u32,
    /// The address as a QR code, one string per row ("1" dark, "0" light). Added by the RPC layer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr: Option<Vec<String>>,
}

/// `wallet.balance` for one coin. Amounts are decimal strings; `*_units` are the same in the smallest unit.
#[derive(Debug, Clone, Serialize)]
pub struct CoinBalance {
    pub coin: String,
    pub confirmed: String,
    pub confirmed_units: u64,
    /// Mined or staked coins that cannot be spent yet.
    pub immature: String,
    pub immature_units: u64,
    pub unconfirmed: String,
    pub unconfirmed_units: u64,
    /// The part of `confirmed` that nothing has a claim on. `available`, `in_offers` and `for_swaps` add up to `confirmed`.
    pub available: String,
    pub available_units: u64,
    /// The part of `confirmed` that your offers promise (as far as the wallet covers them).
    pub in_offers: String,
    pub in_offers_units: u64,
    /// The part of `confirmed` that running swaps are about to lock, with the network fee.
    pub for_swaps: String,
    pub for_swaps_units: u64,
    /// Locked in running swaps. No longer in `confirmed`: it pays for what you get, or comes back.
    pub locked_in_swaps: String,
    pub locked_in_swaps_units: u64,
    pub scanned_height: Option<u32>,
    pub verified_height: u32,
    /// The first block the scan reads: with `scanned_height` and `verified_height`, the scan's progress.
    pub scan_from: u32,
    /// True while dexd is still reading blocks for this wallet.
    pub scanning: bool,
    /// False when older coins may be missing because the scan started at a checkpoint.
    pub history_complete: bool,
    pub warnings: Vec<String>,
}

/// The result of `wallet.send` (also of its dry run).
#[derive(Debug, Clone, Serialize)]
pub struct SendResult {
    pub coin: String,
    pub txid: String,
    pub to: String,
    pub amount: String,
    pub amount_units: u64,
    pub fee: String,
    pub fee_units: u64,
    pub change: String,
    pub change_units: u64,
    /// A sentence for the user, for example "Sends 1.5 LTC to Lxyz, fee 0.0001 LTC".
    pub summary: String,
    pub dry_run: bool,
    /// How many peers asked for the transaction (0 for a dry run).
    pub broadcast_peers: usize,
    pub warnings: Vec<String>,
}

/// One line of `wallet.transactions`.
#[derive(Debug, Clone, Serialize)]
pub struct WalletTx {
    pub txid: String,
    /// `pending` (broadcast, not in a block yet) or `confirmed`
    pub status: String,
    pub height: Option<u32>,
    pub confirmations: u32,
    /// `received`, `sent` or `self`
    pub direction: String,
    /// Change to the wallet's balance, with a minus sign for outgoing (includes the fee).
    pub net: String,
    pub received: String,
    pub sent: String,
}

#[cfg(test)]
mod nearly_synced_tests {
    use super::CoinStatus;

    fn status(state: &str, peers: usize, peer_height: u32, verified: u32) -> CoinStatus {
        CoinStatus { coin: "DIVI".into(), enabled: true, network: "mainnet".into(), state: state.into(), synced: state == "synced", progress: 1.0, peers, tip_height: verified, peer_height, verified_height: verified, swaps_paused: false, warnings: vec![] }
    }

    #[test]
    fn a_block_or_two_behind_is_close_enough_but_more_is_not() {
        assert!(status("syncing", 8, 101, 100).nearly_synced(), "one block behind, right after a new block");
        assert!(status("syncing", 8, 102, 100).nearly_synced());
        assert!(!status("syncing", 8, 103, 100).nearly_synced(), "three behind still waits");
        assert!(!status("syncing", 0, 101, 100).nearly_synced(), "no peers: nothing to go on");
        assert!(!status("connecting", 8, 101, 100).nearly_synced());
        assert!(!status("syncing", 8, 0, 100).nearly_synced(), "peer height unknown");
    }
}

#[cfg(test)]
mod balance_tests {
    use super::split_balance;

    #[test]
    fn the_parts_of_a_balance_always_add_up_to_it() {
        assert_eq!(split_balance(100, 0, 0), (100, 0, 0));
        assert_eq!(split_balance(100, 60, 10), (30, 60, 10));
        assert_eq!(split_balance(100, 95, 10), (0, 90, 10), "offers count only as far as the coins go");
        assert_eq!(split_balance(100, 50, 200), (0, 0, 100), "swaps come first");
        for (have, offered, to_lock) in [(0, 0, 0), (0, 5, 5), (7, u64::MAX, u64::MAX), (u64::MAX, u64::MAX, 1), (9, 3, 4)] {
            let (a, o, s) = split_balance(have, offered, to_lock);
            assert_eq!(a + o + s, have);
        }
    }
}
