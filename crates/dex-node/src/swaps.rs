//! Swap operations on the node: the bridge between the swap engine (`dex-swap`) and the wallet, the light
//! clients and the store. Until the peer network exists (M5), messages to the other side wait in an outbox that
//! `swaps.outbox` drains, and incoming ones arrive through `swaps.receive`.

use crate::reach::ReachDto;
use crate::{Node, locked, unix_now};
use async_trait::async_trait;
use bitcoin::ScriptBuf;
use dex_chain::address::Address;
use dex_spv::SpvBackend;
use dex_net::{Multiaddr, PeerId};
use dex_swap::exec::{Env, Record, Swap, new_swap_id, SwapTransport, SwapWallet, decode_record};
use dex_swap::msg;
use dex_swap::{Proposal, Role, Side, SwapMessage, status};
use dex_types::{Amount, CoinId, DexError, ErrorCode};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

type SwapId = [u8; 32];

/// Who the proposal of a swap goes to.
pub(crate) enum PeerTarget {
    /// A full address to connect to.
    Addr(Multiaddr),
    /// A peer we are already connected to.
    Connected(PeerId),
}

/// A proposal nobody accepts is forgotten after this long, so peers cannot keep the waiting list full for ever.
const PROPOSAL_LIFETIME: std::time::Duration = std::time::Duration::from_secs(3600);

fn forget_stale(props: &mut HashMap<SwapId, (Proposal, Option<PeerId>, std::time::Instant)>) {
    props.retain(|_, (_, _, at)| at.elapsed() < PROPOSAL_LIFETIME);
}

/// Everything the node keeps in memory about swaps. The durable truth is in the store.
#[derive(Default)]
pub struct SwapHub {
    pub(crate) active: Mutex<HashMap<SwapId, Arc<Mutex<Swap>>>>,
    /// Proposals from other parties, waiting for the user to accept them. Nothing is locked for these.
    proposals: std::sync::Mutex<HashMap<SwapId, (Proposal, Option<PeerId>, std::time::Instant)>>,
    /// The counterparty of each swap that runs over the peer network. Only messages from this peer are accepted.
    pub(crate) peers: std::sync::Mutex<HashMap<SwapId, PeerId>>,
    outbox: std::sync::Mutex<VecDeque<OutMessage>>,
    /// Number of unfinished swaps (the wallet must stay unlocked while this is above zero).
    pub(crate) unfinished: std::sync::atomic::AtomicUsize,
    index_lock: std::sync::Mutex<()>,
    /// When (Unix seconds) the "wallet is locked" warning was last logged.
    lock_warned: std::sync::atomic::AtomicU64,
    /// Live notifications for `swaps.subscribe`.
    pushes: Pushes,
    /// The last journal entry already announced for each swap.
    announced: std::sync::Mutex<HashMap<SwapId, u64>>,
    /// Deadline warnings already given: (swap, 2 for the two-hour one, 1 for the half-hour one).
    warned: std::sync::Mutex<std::collections::HashSet<(SwapId, u8)>>,
}

impl SwapHub {
    /// Where the other side of a swap is kept in the store.
    pub(crate) fn peer_key(id: &SwapId) -> String {
        format!("swap.peer.{}", hex::encode(id))
    }
}

struct Pushes(tokio::sync::broadcast::Sender<SwapPush>);

impl Default for Pushes {
    fn default() -> Self {
        Pushes(tokio::sync::broadcast::channel(256).0)
    }
}

/// What `swaps.subscribe` delivers: a step a swap has taken, or a warning that dexd must stay online.
#[derive(Clone, Debug, Serialize)]
pub struct SwapPush {
    /// `event` or `warning`.
    pub kind: String,
    pub swap_id: String,
    /// The journal sequence number, for events.
    pub seq: Option<u64>,
    /// What happened and the phase it led to, for events.
    pub entry: Option<String>,
    /// Plain English, for warnings.
    pub message: Option<String>,
    /// The swap's status when this was sent.
    pub info: SwapInfo,
}

/// Which deadline warning applies when `remaining` seconds are left: 1 under 30 minutes, 2 under 2 hours.
fn warning_level(remaining: u64) -> Option<u8> {
    if remaining <= 30 * 60 {
        Some(1)
    } else if remaining <= 2 * 3600 {
        Some(2)
    } else {
        None
    }
}

fn utc_clock(t: u64) -> String {
    format!("{:02}:{:02} UTC", (t % 86_400) / 3600, (t % 3600) / 60)
}

/// What running swaps hold of one coin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InSwaps {
    /// Agreed but not locked yet: still in the wallet, and spoken for (with the network fee of locking it).
    pub to_lock: u64,
    /// Locked: it has left the wallet, and it either pays for what we get or comes back.
    pub locked: u64,
}

/// The coin we give in a swap, what we still have to lock of it, and what we have locked. Only one of the two is ever
/// above zero, and neither is once the swap has ended, the other side has taken the coins, or our refund is in a block
/// (the wallet counts it from then on).
fn given(st: &dex_swap::SwapState) -> (CoinId, u64, u64) {
    use dex_swap::Phase::*;
    let p = &st.proposal;
    let (coin, amount, contract) = if st.role == dex_swap::Role::Maker { (p.coin_a, p.amount_a, &st.a) } else { (p.coin_b, p.amount_b, &st.b) };
    match st.phase {
        // the locking payment is saved with the wallet's own payments as soon as it is signed: from then on it is not in the balance
        Accepted | Proposed | WaitingForA | FundingA { tx: None } | FundingB { tx: None } => (coin, amount, 0),
        ClaimingA { .. } | Completed | Refunded | Aborted | Failed => (coin, 0, 0),
        _ if contract.as_ref().and_then(|c| c.spend.as_ref()).is_some_and(|s| s.confirmations > 0) => (coin, 0, 0),
        _ => (coin, 0, amount),
    }
}

/// A swap needs the unlocked wallet unless both its claim and its refund were signed ahead of time.
fn needs_unlock(rec: &Record) -> bool {
    rec.presigned.len() < 2
}

#[derive(Clone, Debug, Serialize)]
pub struct OutMessage {
    pub swap_id: String,
    /// The message in its wire form (CBOR, version 1), as hex.
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SwapInfo {
    pub swap_id: String,
    /// `maker` if you made the offer, `taker` if you took it (or proposed the swap).
    pub role: String,
    /// Do you lock your coins first? Then you give coin A and hold the secret. Usually the one who made the offer does.
    pub locks_first: bool,
    /// A short fixed name for the phase.
    pub state: String,
    pub coin_a: String,
    pub coin_b: String,
    pub amount_a_units: u64,
    pub amount_b_units: u64,
    /// Plain English.
    pub status: String,
    pub progress_percent: u8,
    /// Unix time by which dexd must be online, if any.
    pub deadline: Option<u32>,
    pub user_action: Option<String>,
    pub finished: bool,
    pub reason: Option<String>,
    /// What each side has put on its chain, as this dexd last saw it: coin A first, then coin B.
    pub sides: Vec<SwapSide>,
    /// How many other dexds are watching this swap for you, ready to finish it, or to send your refund, if yours is off or
    /// lost. Only while it matters: when your coins are about to be, or are, locked. `null` also while they are first looked for.
    pub watchers: Option<u32>,
    /// The other side. `null` when the swap did not run over the peer network.
    pub person: Option<crate::Person>,
    /// The stages of this swap for a step display. Empty when there is nothing to show (a swap that never locked coins).
    pub steps: Vec<SwapStep>,
}

/// One stage of a swap, worded as a milestone so it reads right whether it is done or still to come.
#[derive(Clone, Debug, Serialize)]
pub struct SwapStep {
    pub text: String,
    /// `done`, `current` or `todo`.
    pub state: String,
    /// For a step about a lock that has been seen on the chain, or about your own claim once it has been seen there:
    /// confirmations so far and how many the swap waits for.
    pub confirmations: Option<u32>,
    pub required: Option<u32>,
}

/// One locked contract of a swap, for showing both sides' progress.
#[derive(Clone, Debug, Serialize)]
pub struct SwapSide {
    pub coin: String,
    pub amount_units: u64,
    /// `you` or `them`: who puts these coins into the contract.
    pub locked_by: String,
    /// `waiting` (not seen on the chain yet), `locked` (seen, waiting for confirmations or for the other side) or `spent` (claimed or refunded).
    pub state: String,
    /// Confirmations of the lock transaction as last seen (0 until it appears).
    pub confirmations: u32,
    /// How many the swap waits for before it goes on.
    pub required: u32,
    /// The lock transaction, once seen, in the coin's usual hex form.
    pub txid: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReceiveResult {
    pub swap_id: String,
    /// `proposal` (waiting for `swaps.accept`) or `swap` (delivered to a running swap).
    pub kind: String,
    pub info: Option<SwapInfo>,
    pub proposal: Option<ProposalInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProposalInfo {
    pub swap_id: String,
    pub give_coin: String,
    pub give_amount_units: u64,
    pub get_coin: String,
    pub get_amount_units: u64,
    pub summary: String,
}

fn info_of(rec: &dex_swap::exec::Record) -> SwapInfo {
    let st = &rec.state;
    let mut s = status(st);
    if !needs_unlock(rec) && !s.finished && s.user_action.is_some() {
        s.user_action = Some("Keep dexd running. Your claim and refund are already signed, so the wallet can stay locked.".into());
    }
    SwapInfo {
        swap_id: hex::encode(st.swap_id()),
        // who made the offer, which is not always who locks first
        role: if (st.role == Role::Maker) != rec.taker_first { "maker" } else { "taker" }.into(),
        locks_first: st.role == Role::Maker,
        state: st.phase.name().into(),
        coin_a: st.proposal.coin_a.ticker().into(),
        coin_b: st.proposal.coin_b.ticker().into(),
        amount_a_units: st.proposal.amount_a,
        amount_b_units: st.proposal.amount_b,
        status: s.step_text,
        progress_percent: s.progress_percent,
        deadline: s.deadline,
        user_action: s.user_action,
        finished: s.finished,
        reason: st.reason.clone(),
        sides: sides_of(st),
        watchers: None,
        person: None,
        steps: steps_of(st),
    }
}

/// The stages to show, following the swap's own phase. The happy path and the way back (a refund) each have their own
/// list; a swap that ended before any coins were locked has none.
fn steps_of(st: &dex_swap::SwapState) -> Vec<SwapStep> {
    use dex_swap::Phase as P;
    let (a, b) = (st.proposal.coin_a.ticker(), st.proposal.coin_b.ticker());
    let maker = st.role == Role::Maker;
    let list = |v: &[String]| v.to_vec();
    let (labels, current): (Vec<String>, Option<usize>) = match (&st.phase, maker) {
        (P::Aborted | P::Failed, _) => return Vec::new(),
        (P::Accepted, true) | (P::Proposed, false) => (happy(maker, a, b), Some(0)),
        (P::FundingA { .. }, true) | (P::WaitingForA, false) => (happy(maker, a, b), Some(1)),
        (P::WaitingForB, true) | (P::FundingB { .. }, false) => (happy(maker, a, b), Some(2)),
        (P::ClaimingB { .. }, true) | (P::WaitingForSecret, false) => (happy(maker, a, b), Some(3)),
        (P::ClaimingA { .. }, false) => (happy(maker, a, b), Some(4)),
        (P::Completed, _) => (happy(maker, a, b), None),
        (P::WaitingToRefundA | P::RefundingA { .. }, true) => (list(&refund(maker, a, b)), Some(2)),
        (P::WaitingToRefundB | P::RefundingB { .. }, false) => (list(&refund(maker, a, b)), Some(3)),
        (P::Refunded, _) => (list(&refund(maker, a, b)), None),
        _ => return Vec::new(),
    };
    let sides = sides_of(st);
    let on_the_way_back = matches!(st.phase, P::WaitingToRefundA | P::RefundingA { .. } | P::WaitingToRefundB | P::RefundingB { .. } | P::Refunded);
    labels
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            // the second and third steps are about the locks of coin A and coin B (the maker's refund list has no coin B step)
            let side = match i {
                1 => sides.first(),
                2 if !(maker && on_the_way_back) => sides.get(1),
                _ => None,
            };
            let seen = side.filter(|d| d.state != "waiting");
            // your own claim, while the swap waits for it to be buried deep enough: the maker claims coin B, the taker coin A.
            // The count starts at 0 as soon as this step is reached, so the person can see dexd is waiting for the chain.
            let claim = match (&st.phase, maker, i) {
                (P::ClaimingB { .. }, true, 3) => st.b.as_ref().zip(st.terms.as_ref().map(|t| t.n_b)),
                (P::ClaimingA { .. }, false, 4) => st.a.as_ref().zip(st.terms.as_ref().map(|t| t.n_a)),
                _ => None,
            }
            .map(|(o, n)| (o.spend.as_ref().filter(|sp| sp.secret.is_some()).map_or(0, |sp| sp.confirmations), n.max(1)));
            // a lock step that is the current one is still waiting for the chain: count from 0 and say so
            let lock = side.filter(|d| current == Some(i) && !on_the_way_back && text.ends_with(" is locked") && d.required > 0).map(|d| (seen.map_or(0, |d| d.confirmations), d.required));
            // while it is under way the step says "Claiming", not "You have claimed"; likewise "Locking your X" and "Waiting for their X to be locked"
            let text = match (claim, lock, text.strip_prefix("You have claimed ")) {
                (Some(_), _, Some(rest)) => format!("Claiming {rest}"),
                (None, Some(_), _) => match (text.strip_prefix("Your "), text.strip_prefix("Their ")) {
                    (Some(rest), _) => format!("Locking your {}", rest.trim_end_matches(" is locked")),
                    (_, Some(rest)) => format!("Waiting for their {} to be locked", rest.trim_end_matches(" is locked")),
                    _ => text,
                },
                _ => text,
            };
            SwapStep {
                text,
                state: match current { None => "done", Some(c) if i < c => "done", Some(c) if i == c => "current", _ => "todo" }.into(),
                confirmations: claim.or(lock).map(|c| c.0).or(seen.map(|d| d.confirmations)),
                required: claim.or(lock).map(|c| c.1).or(seen.map(|d| d.required)),
            }
        })
        .collect()
}

fn happy(maker: bool, a: &str, b: &str) -> Vec<String> {
    if maker {
        vec!["Terms agreed".into(), format!("Your {a} is locked"), format!("Their {b} is locked"), format!("You have claimed their {b}"), "Swap complete".into()]
    } else {
        vec!["Terms agreed".into(), format!("Their {a} is locked"), format!("Your {b} is locked"), format!("They have claimed your {b}"), format!("You have claimed their {a}"), "Swap complete".into()]
    }
}

fn refund(maker: bool, a: &str, b: &str) -> Vec<String> {
    if maker {
        vec!["Terms agreed".into(), format!("Your {a} is locked"), "Time limit reached".into(), format!("Your {a} is back with you")]
    } else {
        vec!["Terms agreed".into(), format!("Their {a} is locked"), format!("Your {b} is locked"), "Time limit reached".into(), format!("Your {b} is back with you")]
    }
}

/// Coin A is locked by the maker and coin B by the taker.
fn sides_of(st: &dex_swap::SwapState) -> Vec<SwapSide> {
    let me_locks_a = st.role == Role::Maker;
    [(Side::A, st.proposal.coin_a, st.proposal.amount_a, st.a.as_ref(), me_locks_a), (Side::B, st.proposal.coin_b, st.proposal.amount_b, st.b.as_ref(), !me_locks_a)]
        .into_iter()
        .map(|(side, coin, amount, obs, mine)| {
            let seen = obs.filter(|o| o.value >= amount);
            SwapSide {
                coin: coin.ticker().into(),
                amount_units: amount,
                locked_by: if mine { "you" } else { "them" }.into(),
                state: match seen {
                    None => "waiting",
                    Some(o) if o.spend.is_some() => "spent",
                    Some(_) => "locked",
                }
                .into(),
                confirmations: seen.map_or(0, |o| o.confirmations),
                required: st.terms.as_ref().map_or(0, |t| if side == Side::A { t.n_a } else { t.n_b }),
                // transaction ids are shown the way each chain's explorers show them (byte-reversed hex)
                txid: seen.map(|o| dex_chain::Txid(o.txid).to_string()),
            }
        })
        .collect()
}

fn proposal_info(p: &Proposal) -> ProposalInfo {
    let fmt = |c: CoinId, u: u64| Amount(u).format(c.decimals());
    ProposalInfo {
        swap_id: hex::encode(p.swap_id),
        give_coin: p.coin_a.ticker().into(),
        give_amount_units: p.amount_a,
        get_coin: p.coin_b.ticker().into(),
        get_amount_units: p.amount_b,
        summary: format!("Someone offers {} {} for your {} {}", fmt(p.coin_b, p.amount_b), p.coin_b, fmt(p.coin_a, p.amount_a), p.coin_a),
    }
}

fn parse_id(s: &str) -> Result<SwapId, DexError> {
    hex::decode(s.trim()).ok().and_then(|v| <SwapId>::try_from(v).ok()).ok_or_else(|| DexError::new(ErrorCode::InvalidParams, "swap_id must be 64 hex characters"))
}

fn not_found() -> DexError {
    DexError::new(ErrorCode::SwapNotFound, "no swap with this id")
}

struct NodeWallet(Arc<Node>);

/// Runs `op` again while it fails only because something else holds the wallet for a moment (swaps starting side by
/// side). Only for steps that have saved nothing when they fail that way.
pub(crate) async fn when_wallet_free<T, F: std::future::Future<Output = Result<T, DexError>>>(mut op: impl FnMut() -> F) -> Result<T, DexError> {
    let busy = busy().message;
    let mut tries = 0;
    loop {
        match op().await {
            Err(e) if e.message == busy && tries < 100 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            result => return result,
        }
    }
}

fn busy() -> DexError {
    DexError::new(ErrorCode::Internal, "the wallet is busy for a moment; retrying")
}

impl NodeWallet {
    fn wallet(&self) -> Result<Arc<dex_wallet::Wallet>, DexError> {
        let slot = self.0.wallet.try_lock().map_err(|_| busy())?;
        slot.wallet.clone().ok_or_else(locked)
    }
}

#[async_trait]
impl SwapWallet for NodeWallet {
    fn next_swap_index(&self) -> Result<u32, DexError> {
        let _g = self.0.swaps.index_lock.lock().map_err(|_| busy())?;
        let cur = self.0.store.get_meta("swap.next_index")?.and_then(|b| b.try_into().ok()).map(u32::from_le_bytes).unwrap_or(0);
        let next = cur.checked_add(1).ok_or_else(|| DexError::internal("swap index overflow"))?;
        // saved before the index is used, so a crash can only skip an index, never reuse one
        self.0.store.set_meta("swap.next_index", &next.to_le_bytes())?;
        Ok(cur)
    }

    fn swap_key(&self, coin: CoinId, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.wallet()?.swap_key(coin, self.0.settings.network, index)
    }

    fn swap_secret(&self, coin: CoinId, index: u32, swap_id: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.wallet()?.swap_secret(coin, self.0.settings.network, index, swap_id)
    }

    fn new_receive_script(&self, coin: CoinId) -> Result<ScriptBuf, DexError> {
        let w = self.wallet()?;
        let p = dex_chain::params(coin, self.0.settings.network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, "coin not supported"))?;
        let (addr, _) = self.0.hand_out_address(&w, coin)?;
        Ok(Address::parse(&addr, p)?.script_pubkey())
    }

    fn owns(&self, coin: CoinId, script: &ScriptBuf) -> bool {
        self.0.handle(coin).is_ok_and(|h| h.is_own(script))
    }

    fn fee_per_kb(&self, coin: CoinId) -> Amount {
        self.0.fee_per_kb(coin)
    }

    async fn fund(&self, coin: CoinId, script: ScriptBuf, amount: Amount) -> Result<dex_chain::Tx, DexError> {
        self.0.fund_script(coin, script, amount).await
    }
}

struct Outbox(Arc<Node>);

#[async_trait]
impl SwapTransport for Outbox {
    /// Over the peer network when the swap has a known counterparty (delivery is retried in the background so a slow
    /// or absent peer never blocks the swap), otherwise into the outbox for `swaps.outbox`.
    async fn send(&self, swap_id: &[u8; 32], m: SwapMessage) {
        let bytes = match msg::encode(&m) {
            Ok(b) => b,
            Err(e) => {
                tracing::error!("could not encode a swap message: {e}");
                return;
            }
        };
        let peer = self.0.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).get(swap_id).copied();
        match (peer, self.0.p2p.get()) {
            (Some(peer), Some(p2p)) => {
                let (p2p, id) = (p2p.clone(), hex::encode(&swap_id[..4]));
                tokio::spawn(async move {
                    for attempt in 1..=24 {
                        match p2p.send(peer, bytes.clone()).await {
                            Ok(()) => return,
                            Err(e) => {
                                tracing::debug!("swap {id}: message not delivered yet (try {attempt}): {e}");
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                        }
                    }
                    tracing::warn!("swap {id}: could not deliver a message to {peer} for 2 minutes; the swap goes on by itself and ends safely");
                });
            }
            _ => self.0.swaps.outbox.lock().unwrap_or_else(|e| e.into_inner()).push_back(OutMessage { swap_id: hex::encode(swap_id), message: hex::encode(bytes) }),
        }
    }
}

impl Node {
    pub(crate) fn swap_env(self: &Arc<Self>, coin_a: CoinId, coin_b: CoinId) -> Result<Arc<Env>, DexError> {
        let a = SpvBackend::new(self.handle(coin_a)?.clone());
        let b = SpvBackend::new(self.handle(coin_b)?.clone());
        let node = self.clone();
        Ok(Arc::new(Env {
            store: self.store.clone(),
            network: self.settings.network,
            a: Arc::new(a),
            b: Arc::new(b),
            wallet: Arc::new(NodeWallet(self.clone())),
            transport: Arc::new(Outbox(self.clone())),
            clock: Arc::new(move || node.swap_clock()),
            copy_dir: Some(self.settings.data_dir.join("swaps")),
            guard: Some(Arc::new(crate::watcher::Guard(self.clone()))),
        }))
    }

    /// Adds a swap that has just begun to the running ones.
    pub(crate) fn list_swap(&self, active: &mut HashMap<SwapId, Arc<Mutex<Swap>>>, swap: Swap) -> SwapInfo {
        let info = self.with_lock_notice(info_of(&swap.rec), needs_unlock(&swap.rec));
        active.insert(swap.id(), Arc::new(Mutex::new(swap)));
        self.recount_swaps(active);
        info
    }

    /// What running swaps hold of each coin we give in them.
    pub(crate) fn coins_in_swaps(&self) -> Result<HashMap<CoinId, InSwaps>, DexError> {
        let mut out: HashMap<CoinId, InSwaps> = HashMap::new();
        for (_, bytes) in self.store.list_swaps()? {
            let Ok(rec) = decode_record(&bytes) else { continue };
            let (coin, to_lock, locked) = given(&rec.state);
            let sum = out.entry(coin).or_default();
            if to_lock > 0 {
                sum.to_lock = sum.to_lock.saturating_add(to_lock).saturating_add(self.fund_fee(coin));
            }
            sum.locked = sum.locked.saturating_add(locked);
        }
        Ok(out)
    }

    /// What the wallet can spend of `coin`, less what running swaps will still take from it. Every check that promises
    /// coins to an offer or a swap starts from this, so the same coins are never promised to two swaps.
    pub(crate) fn spendable_beside_swaps(&self, coin: CoinId) -> Result<u64, DexError> {
        Ok(self.wallet_balance(Some(coin))?.first().map_or(0, |b| b.confirmed_units - b.for_swaps_units))
    }

    pub(crate) fn recount_swaps(&self, active: &HashMap<SwapId, Arc<Mutex<Swap>>>) {
        self.swaps.unfinished.store(active.len(), std::sync::atomic::Ordering::SeqCst);
        self.people.count_again();
    }

    /// Loads unfinished swaps from disk and starts the loop that moves them forward. Call once, inside the runtime,
    /// after `start_chains`.
    pub async fn start_swaps(self: &Arc<Self>) {
        let mut loaded = Vec::new();
        match self.store.list_swaps() {
            Ok(rows) => {
                for (id, bytes) in rows {
                    match decode_record(&bytes) {
                        Ok(rec) if !rec.state.phase.is_final() => loaded.push((id, rec)),
                        Ok(_) => {}
                        Err(e) => tracing::error!("a saved swap could not be read: {e}"),
                    }
                }
            }
            Err(e) => tracing::error!("cannot list saved swaps: {e}"),
        }
        {
            let mut active = self.swaps.active.lock().await;
            for (id, rec) in loaded {
                match self.swap_env(rec.state.proposal.coin_a, rec.state.proposal.coin_b) {
                    Ok(env) => {
                        if let Ok(Some(s)) = Swap::load(&env, &id) {
                            tracing::info!("resuming swap {}: {}", hex::encode(id), s.rec.state.phase.name());
                            // what happened before this start is history, not news
                            if let Some((seq, _)) = self.store.swap_journal(&id).ok().and_then(|j| j.last().cloned()) {
                                self.swaps.announced.lock().unwrap_or_else(|e| e.into_inner()).insert(id, seq);
                            }
                            active.insert(id, Arc::new(Mutex::new(s)));
                        }
                    }
                    Err(e) => tracing::error!("cannot resume swap {}: {e}", hex::encode(id)),
                }
            }
            self.recount_swaps(&active);
        }
        self.restore_swap_peers().await;
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let Some(n) = node.upgrade() else { break };
                n.tick_swaps().await;
            }
        });
    }

    async fn tick_swaps(self: &Arc<Self>) {
        let list: Vec<Arc<Mutex<Swap>>> = self.swaps.active.lock().await.values().cloned().collect();
        // side by side: sending a transaction can wait many seconds for a peer, and one swap must not hold up another's
        // claim or refund. Funding and new addresses take turns inside the wallet.
        let mut round = tokio::task::JoinSet::new();
        for s in list {
            round.spawn(async move {
                let mut s = s.lock().await;
                if let Err(e) = s.tick().await {
                    tracing::debug!("swap {}: waiting ({e})", hex::encode(s.id()));
                }
            });
        }
        while let Some(done) = round.join_next().await {
            if let Err(e) = done {
                tracing::error!("a swap step stopped unexpectedly: {e}");
            }
        }
        let mut active = self.swaps.active.lock().await;
        let ids: Vec<SwapId> = active.keys().copied().collect();
        self.push_updates(&ids);
        let mut done = Vec::new();
        let mut completed = Vec::new();
        for (id, s) in active.iter() {
            let st = s.lock().await;
            if st.rec.state.phase == dex_swap::Phase::Completed {
                completed.push(*id);
            }
            if st.rec.state.phase.is_final() {
                // a swap that ended without a trade gives back what it took from one of our orders
                done.push((*id, matches!(st.rec.state.phase, dex_swap::Phase::Aborted | dex_swap::Phase::Refunded)));
            }
        }
        for (id, _) in &done {
            active.remove(id);
            self.forget_cover(id);
        }
        self.trades_queue(&completed);
        self.recount_swaps(&active);
        if !active.is_empty() && self.wallet_locked_now() {
            let now = unix_now();
            let last = self.swaps.lock_warned.load(std::sync::atomic::Ordering::Relaxed);
            if now.saturating_sub(last) >= 60 {
                self.swaps.lock_warned.store(now, std::sync::atomic::Ordering::Relaxed);
                // swaps whose claim and refund were signed ahead finish without the wallet
                let waiting = self.store.list_swaps().map(|l| l.iter().filter_map(|(_, b)| decode_record(b).ok()).filter(|r| !r.state.phase.is_final() && needs_unlock(r)).count()).unwrap_or(active.len());
                if waiting > 0 {
                    tracing::warn!("{waiting} unfinished swap(s) are waiting: unlock the wallet (wallet.unlock) so they can claim or refund their coins");
                }
            }
        }
        // a peer we have an unfinished swap with is never banned automatically
        let protected: Vec<PeerId> = {
            let peers = self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner());
            active.keys().filter_map(|id| peers.get(id).copied()).collect()
        };
        drop(active);
        for (id, restore) in done {
            self.release_fill(&id, restore).await;
        }
        if let Ok(p2p) = self.p2p() {
            p2p.set_protected(protected).await;
        }
    }

    /// Starts a swap as the taker: gives `coin_b`, gets `coin_a`. With `peer` (an address ending in `/p2p/<peer id>`) the
    /// proposal is sent over the peer network; without it the proposal goes to the outbox.
    pub async fn swaps_propose(self: &Arc<Self>, coin_a: CoinId, coin_b: CoinId, amount_a: String, amount_b: String, peer: Option<String>) -> Result<SwapInfo, DexError> {
        let parse = |c: CoinId, s: &str| Amount::parse(s.trim(), c.decimals()).map_err(|e| DexError::new(ErrorCode::InvalidAmount, e.to_string()));
        let (a, b) = (parse(coin_a, &amount_a)?, parse(coin_b, &amount_b)?);
        let target = match peer {
            Some(addr) => {
                let addr: Multiaddr = addr.trim().parse().map_err(|_| DexError::new(ErrorCode::InvalidParams, "peer must be an address such as /ip4/1.2.3.4/tcp/7651/p2p/12D3Koo..."))?;
                Some(PeerTarget::Addr(addr))
            }
            None => None,
        };
        self.propose_inner(coin_a, coin_b, a, b, [0; 32], target).await
    }

    /// The shared start of a swap as the taker. `order_id` is the order being taken (zero for a manual proposal).
    pub(crate) async fn propose_inner(self: &Arc<Self>, coin_a: CoinId, coin_b: CoinId, a: Amount, b: Amount, order_id: [u8; 32], target: Option<PeerTarget>) -> Result<SwapInfo, DexError> {
        if coin_a == coin_b {
            return Err(DexError::new(ErrorCode::InvalidParams, "the two coins must differ"));
        }
        self.wallet.lock().await.wallet.as_ref().ok_or_else(locked)?;
        if a.is_zero() || b.is_zero() {
            return Err(DexError::new(ErrorCode::InvalidAmount, "amounts must be more than zero"));
        }
        let env = self.swap_env(coin_a, coin_b)?;
        let swap_id = new_swap_id()?;
        match target {
            Some(PeerTarget::Addr(addr)) => {
                let peer_id = self.net_connect_addr(addr.clone()).await?;
                // saved before the proposal leaves, so a restart still knows who the counterparty is
                self.set_swap_peer(&swap_id, peer_id, Some(&addr))?;
            }
            Some(PeerTarget::Connected(peer_id)) => {
                self.set_swap_peer(&swap_id, peer_id, None)?;
            }
            None => {}
        }
        let other = self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).get(&swap_id).copied();
        if let Err(e) = self.check_watchers(coin_a, coin_b, other).await {
            self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).remove(&swap_id);
            return Err(e);
        }
        let swap = when_wallet_free(|| Swap::propose(env.clone(), swap_id, order_id, coin_a, coin_b, a.0, b.0)).await?;
        let info = self.with_lock_notice(info_of(&swap.rec), needs_unlock(&swap.rec));
        let mut active = self.swaps.active.lock().await;
        active.insert(swap.id(), Arc::new(Mutex::new(swap)));
        self.recount_swaps(&active);
        Ok(info)
    }

    pub(crate) fn set_swap_peer(&self, swap_id: &SwapId, peer: PeerId, addr: Option<&Multiaddr>) -> Result<(), DexError> {
        let hexid = hex::encode(swap_id);
        self.store.set_meta(&SwapHub::peer_key(swap_id), peer.to_string().as_bytes())?;
        if let Some(a) = addr {
            self.store.set_meta(&format!("swap.addr.{hexid}"), a.to_string().as_bytes())?;
        }
        self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).insert(*swap_id, peer);
        Ok(())
    }

    pub(crate) fn p2p(&self) -> Result<&Arc<dex_net::P2p>, DexError> {
        self.p2p.get().ok_or_else(|| DexError::new(ErrorCode::SwapNotPossible, "the peer network is not running in this dexd"))
    }

    async fn net_connect_addr(&self, addr: Multiaddr) -> Result<PeerId, DexError> {
        self.p2p()?.dial(addr).await.map_err(|e| DexError::new(ErrorCode::SwapNotPossible, e.to_string()))
    }

    /// A message from the other side, in its wire form as hex (the manual path, without the peer network).
    pub async fn swaps_receive(self: &Arc<Self>, message_hex: String) -> Result<ReceiveResult, DexError> {
        let bytes = hex::decode(message_hex.trim()).map_err(|_| DexError::new(ErrorCode::InvalidSwapMessage, "the message is not valid hex"))?;
        self.handle_swap_message(None, &bytes).await
    }

    /// A message from a peer over the network. Errors are logged: the sender is not told anything.
    pub(crate) async fn on_peer_message(self: &Arc<Self>, peer: PeerId, bytes: Vec<u8>) {
        if let Err(e) = self.handle_swap_message(Some(peer), &bytes).await {
            tracing::warn!("ignored a swap message from {peer}: {}", e.message);
        }
    }

    async fn handle_swap_message(self: &Arc<Self>, from: Option<PeerId>, bytes: &[u8]) -> Result<ReceiveResult, DexError> {
        let m = msg::decode(bytes).map_err(|e| DexError::new(ErrorCode::InvalidSwapMessage, e.to_string()))?;
        let id = m.swap_id();
        if let SwapMessage::Propose(p) = m {
            if p.coin_a == p.coin_b || p.amount_a == 0 || p.amount_b == 0 {
                return Err(DexError::new(ErrorCode::InvalidSwapMessage, "the proposal is not valid"));
            }
            // the taker's keys go into both contracts: a proposal with a key that is no valid point could never be funded
            if [&p.taker_recipient_pk_a, &p.taker_refund_pk_b].iter().any(|k| bitcoin::secp256k1::PublicKey::from_slice(&k.0).is_err()) {
                return Err(DexError::new(ErrorCode::InvalidSwapMessage, "the proposal carries an invalid public key"));
            }
            for c in [p.coin_a, p.coin_b] {
                self.handle(c).map_err(|_| DexError::new(ErrorCode::SwapNotPossible, format!("{c} is not enabled in this dexd")))?;
            }
            let info = proposal_info(&p);
            if self.swaps.active.lock().await.contains_key(&id) || self.store.load_swap(&id)?.is_some() {
                return Err(DexError::new(ErrorCode::InvalidSwapMessage, "a swap with this id already exists"));
            }
            // the owner of an offer answering our own ask to lock first
            if let Some(peer) = from
                && let Some(r) = self.proposal_we_asked_for(&p, peer).await
            {
                return r.map(|i| ReceiveResult { swap_id: hex::encode(id), kind: "swap".into(), info: Some(i), proposal: None });
            }
            let mut props = self.swaps.proposals.lock().unwrap_or_else(|e| e.into_inner());
            forget_stale(&mut props);
            if props.len() >= 64 && !props.contains_key(&id) {
                return Err(DexError::new(ErrorCode::SwapNotPossible, "too many proposals are waiting; accept or reject some first"));
            }
            // one peer cannot fill the whole list and shut the others out
            if let Some(peer) = from
                && props.iter().filter(|(k, (_, f, _))| **k != id && *f == Some(peer)).count() >= 8
            {
                return Err(DexError::new(ErrorCode::SwapNotPossible, "this peer already has too many proposals waiting"));
            }
            let for_auto = p.clone();
            props.insert(id, (p, from, std::time::Instant::now()));
            drop(props);
            if from.is_some() {
                tracing::info!("swap {}: proposal received: {}", hex::encode(&id[..4]), info.summary);
                // a proposal that fits one of our own orders exactly is accepted without asking
                let node = self.clone();
                tokio::spawn(async move { node.try_auto_accept(&for_auto).await });
            }
            return Ok(ReceiveResult { swap_id: hex::encode(id), kind: "proposal".into(), info: None, proposal: Some(info) });
        }
        // a message over the network counts only if it comes from this swap's own counterparty
        if let Some(sender) = from {
            let expected = self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).get(&id).copied();
            if expected != Some(sender) {
                return Err(DexError::new(ErrorCode::InvalidSwapMessage, "the message is not from this swap's counterparty"));
            }
        }
        let swap = self.swaps.active.lock().await.get(&id).cloned().ok_or_else(not_found)?;
        let mut s = swap.lock().await;
        s.on_message(m).await?;
        Ok(ReceiveResult { swap_id: hex::encode(id), kind: "swap".into(), info: Some(self.with_lock_notice(info_of(&s.rec), needs_unlock(&s.rec))), proposal: None })
    }

    /// The user accepts a waiting proposal: this dexd becomes the maker and will lock its own coins once the
    /// taker confirms.
    pub async fn swaps_accept(self: &Arc<Self>, swap_id: String) -> Result<SwapInfo, DexError> {
        let id = parse_id(&swap_id)?;
        self.wallet.lock().await.wallet.as_ref().ok_or_else(locked)?;
        let (p, from) = {
            let mut props = self.swaps.proposals.lock().unwrap_or_else(|e| e.into_inner());
            forget_stale(&mut props);
            props.get(&id).map(|(p, from, _)| (p.clone(), *from)).ok_or_else(not_found)?
        };
        let watch = self.watch_settings();
        if watch.always {
            self.check_lock_first_size((p.coin_a, p.amount_a), (p.coin_b, p.amount_b))?;
        }
        if watch.require {
            // our coins go first and this device can be lost: nothing begins that its watchers could not finish
            let found = self.check_watchers(p.coin_a, p.coin_b, from);
            tokio::time::timeout(crate::lock_first::ANSWER_WITHIN, found).await.map_err(|_| DexError::new(ErrorCode::SwapNotPossible, "no watchers were found in time"))??;
        }
        let env = self.swap_env(p.coin_a, p.coin_b)?;
        let (na, nb) = (dex_chain::params(p.coin_a, self.settings.network), dex_chain::params(p.coin_b, self.settings.network));
        let (Some(na), Some(nb)) = (na, nb) else { return Err(DexError::new(ErrorCode::CoinNotSupported, "coin not supported")) };
        if let Some(peer) = from {
            self.set_swap_peer(&id, peer, None)?;
        }
        let swap = when_wallet_free(|| Swap::accept(env.clone(), p.clone(), na.min_confirmations, nb.min_confirmations)).await?;
        self.swaps.proposals.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        let info = self.with_lock_notice(info_of(&swap.rec), needs_unlock(&swap.rec));
        let mut active = self.swaps.active.lock().await;
        active.insert(id, Arc::new(Mutex::new(swap)));
        self.recount_swaps(&active);
        Ok(info)
    }

    /// Proposals from other parties that wait for `swaps.accept` or `swaps.reject`.
    pub fn swaps_proposals(&self) -> Vec<ProposalInfo> {
        let mut props = self.swaps.proposals.lock().unwrap_or_else(|e| e.into_inner());
        forget_stale(&mut props);
        props.values().map(|(p, _, _)| proposal_info(p)).collect()
    }

    pub async fn swaps_reject(self: &Arc<Self>, swap_id: String) -> Result<(), DexError> {
        let id = parse_id(&swap_id)?;
        let (_, from, _) = self.swaps.proposals.lock().unwrap_or_else(|e| e.into_inner()).remove(&id).ok_or_else(not_found)?;
        // to whoever proposed it: `send` looks them up at once, and nothing about a declined swap is kept
        if let Some(peer) = from {
            self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).insert(id, peer);
        }
        Outbox(self.clone()).send(&id, SwapMessage::Reject { swap_id: id, reason_code: 1, message: "the other side declined".into() }).await;
        if from.is_some() {
            self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }
        Ok(())
    }

    /// Lets go of the running swaps (their saved state is untouched), which releases the database. Used when this node
    /// is replaced, for example by a test that restarts it.
    pub async fn release_swaps(&self) {
        self.swaps.active.lock().await.clear();
    }

    /// Unfinished swaps that still need the unlocked wallet (their claim and refund were not both signed ahead).
    pub fn swaps_needing_wallet(&self) -> usize {
        match self.store.list_swaps() {
            Ok(rows) => rows.iter().filter_map(|(_, b)| decode_record(b).ok()).filter(|r| !r.state.phase.is_final() && needs_unlock(r)).count(),
            // when in doubt, keep the wallet unlocked
            Err(_) => self.swaps_unfinished(),
        }
    }

    /// Unfinished swaps with something to do now. One that only waits for its refund time is not among them.
    pub fn swaps_in_progress(&self) -> usize {
        match self.store.list_swaps() {
            Ok(rows) => rows.iter().filter_map(|(_, b)| decode_record(b).ok()).filter(|r| !r.state.phase.is_final() && r.state.phase != dex_swap::Phase::WaitingToRefundA).count(),
            Err(_) => self.swaps_unfinished(),
        }
    }

    /// True when the wallet is known to be locked (a busy wallet counts as unlocked).
    fn wallet_locked_now(&self) -> bool {
        self.wallet.try_lock().is_ok_and(|w| w.wallet.is_none())
    }

    /// Unfinished swaps without pre-signed spends cannot claim or refund while the wallet is locked: say so.
    fn with_lock_notice(&self, mut info: SwapInfo, needs_unlock: bool) -> SwapInfo {
        info.person = parse_id(&info.swap_id).ok().and_then(|id| self.swap_peer(&id)).map(|p| self.person(&p));
        if !info.finished {
            info.watchers = parse_id(&info.swap_id).ok().and_then(|id| self.watchers_of(&id));
        }
        if !info.finished && info.state != "proposed" && self.wallet_locked_now() && needs_unlock {
            info.user_action = Some("Unlock your wallet now. This swap cannot claim or refund all of its coins while the wallet is locked.".into());
        }
        info
    }

    pub fn swaps_list(&self) -> Result<Vec<SwapInfo>, DexError> {
        let mut out: Vec<(u32, SwapInfo)> = Vec::new();
        for (_, bytes) in self.store.list_swaps()? {
            if let Ok(rec) = decode_record(&bytes) {
                out.push((rec.state.created_at, self.with_lock_notice(info_of(&rec), needs_unlock(&rec))));
            }
        }
        out.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        Ok(out.into_iter().map(|(_, i)| i).collect())
    }

    pub fn swaps_get(&self, swap_id: String) -> Result<SwapInfo, DexError> {
        let id = parse_id(&swap_id)?;
        let bytes = self.store.load_swap(&id)?.ok_or_else(not_found)?;
        {
            let rec = decode_record(&bytes)?;
            Ok(self.with_lock_notice(info_of(&rec), needs_unlock(&rec)))
        }
    }

    /// Cancels a swap that has not locked anything yet. Once coins are locked the swap runs to its own end.
    pub async fn swaps_abort(&self, swap_id: String) -> Result<SwapInfo, DexError> {
        let id = parse_id(&swap_id)?;
        let swap = self.swaps.active.lock().await.get(&id).cloned().ok_or_else(not_found)?;
        let mut s = swap.lock().await;
        s.abort().await?;
        Ok(self.with_lock_notice(info_of(&s.rec), needs_unlock(&s.rec)))
    }

    /// Checks the swap right now (instead of at the next 5-second round). Refunds happen by themselves as soon
    /// as the contract's refund time has passed; this just does not wait for the next round.
    pub async fn swaps_refund_now(&self, swap_id: String) -> Result<SwapInfo, DexError> {
        let id = parse_id(&swap_id)?;
        let swap = self.swaps.active.lock().await.get(&id).cloned().ok_or_else(not_found)?;
        let mut s = swap.lock().await;
        s.tick().await?;
        Ok(self.with_lock_notice(info_of(&s.rec), needs_unlock(&s.rec)))
    }

    /// Live notifications about swaps (steps and deadline warnings). Each receiver sees what happens after it subscribes.
    pub fn swap_pushes(&self) -> tokio::sync::broadcast::Receiver<SwapPush> {
        self.swaps.pushes.0.subscribe()
    }

    /// Sends a notification as if a swap had produced it. For tests of the layers above (RPC, front ends).
    #[doc(hidden)]
    pub fn inject_swap_push(&self, push: SwapPush) {
        let _ = self.swaps.pushes.0.send(push);
    }

    /// Announces every journal entry not yet announced for these swaps, and the two deadline warnings (2 hours and 30
    /// minutes before the time by which dexd must be running).
    fn push_updates(&self, ids: &[SwapId]) {
        if self.swaps.pushes.0.receiver_count() == 0 {
            // nobody listens: only keep the bookkeeping current so a later listener is not flooded with history
            for id in ids {
                if let Ok(j) = self.store.swap_journal(id)
                    && let Some((seq, _)) = j.last()
                {
                    self.swaps.announced.lock().unwrap_or_else(|e| e.into_inner()).insert(*id, *seq);
                }
            }
            return;
        }
        let now = unix_now();
        for id in ids {
            let Ok(Some(bytes)) = self.store.load_swap(id) else { continue };
            let Ok(rec) = decode_record(&bytes) else { continue };
            let info = self.with_lock_notice(info_of(&rec), needs_unlock(&rec));
            let last = self.swaps.announced.lock().unwrap_or_else(|e| e.into_inner()).get(id).copied().unwrap_or(0);
            let Ok(journal) = self.store.swap_journal(id) else { continue };
            for (seq, entry) in journal.into_iter().filter(|(seq, _)| *seq > last) {
                let _ = self.swaps.pushes.0.send(SwapPush { kind: "event".into(), swap_id: hex::encode(id), seq: Some(seq), entry: Some(String::from_utf8_lossy(&entry).into_owned()), message: None, info: info.clone() });
                self.swaps.announced.lock().unwrap_or_else(|e| e.into_inner()).insert(*id, seq);
            }
            if let (false, Some(deadline)) = (info.finished, info.deadline.map(u64::from)) {
                let remaining = deadline.saturating_sub(now);
                if deadline > now {
                    let mut warned = self.swaps.warned.lock().unwrap_or_else(|e| e.into_inner());
                    // the most urgent threshold that applies; it also covers the less urgent one
                    if let Some(level) = warning_level(remaining)
                        && !warned.contains(&(*id, level))
                    {
                        warned.insert((*id, level));
                        if level == 1 {
                            warned.insert((*id, 2));
                        }
                        let message = format!("Keep dexd running: this swap needs it online until {} (in {} minutes) to finish or refund you.", utc_clock(deadline), remaining.div_ceil(60));
                        let _ = self.swaps.pushes.0.send(SwapPush { kind: "warning".into(), swap_id: hex::encode(id), seq: None, entry: None, message: Some(message), info: info.clone() });
                    }
                }
            }
        }
    }

    /// One swap as plain JSON, without secrets, with everything needed to finish it by hand (see `export_json`).
    pub fn swaps_export(&self, swap_id: String) -> Result<serde_json::Value, DexError> {
        let id = parse_id(&swap_id)?;
        let bytes = self.store.load_swap(&id)?.ok_or_else(not_found)?;
        Ok(dex_swap::exec::export_json(&decode_record(&bytes)?))
    }

    /// The history of one swap: every saved step after `after` (a sequence number; 0 for all), oldest first, and the
    /// number to pass next time. Poll this to follow a swap.
    pub fn swaps_events(&self, swap_id: String, after: Option<u64>) -> Result<SwapEvents, DexError> {
        let id = parse_id(&swap_id)?;
        if self.store.load_swap(&id)?.is_none() {
            return Err(not_found());
        }
        let after = after.unwrap_or(0);
        let events: Vec<SwapEvent> = self.store.swap_journal(&id)?.into_iter().filter(|(seq, _)| *seq > after).map(|(seq, e)| SwapEvent { seq, entry: String::from_utf8_lossy(&e).into_owned() }).collect();
        let next = events.last().map_or(after, |e| e.seq);
        Ok(SwapEvents { events, next })
    }

    /// Takes the queued messages for the other side.
    pub fn swaps_outbox(&self) -> Vec<OutMessage> {
        self.swaps.outbox.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }

    /// How many swaps are still running.
    pub fn swaps_unfinished(&self) -> usize {
        self.swaps.unfinished.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SwapEvent {
    pub seq: u64,
    /// What happened and the phase it led to, such as `message -> funding_a`.
    pub entry: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SwapEvents {
    pub events: Vec<SwapEvent>,
    /// Pass this as `after` next time to get only what is new.
    pub next: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeerDto {
    pub peer_id: String,
    pub address: String,
    pub direction: String,
    /// What the peer calls itself, such as `dexd/0.1.28`; absent until it has said so.
    pub version: Option<String>,
    /// Open connections to this peer. Normally one; a second one is closed after a minute.
    pub connections: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct NetInfoDto {
    pub peer_id: String,
    /// Addresses others can use to reach this dexd (add `/p2p/<peer_id>` if it is not already at the end).
    pub listen_addrs: Vec<String>,
    pub peers: Vec<PeerDto>,
    /// `unknown`, `public` or `private`: can other dexd instances connect to this one directly?
    pub reachability: String,
    /// The same in plain words, with what the user can do about it.
    pub reach: ReachDto,
    /// Addresses confirmed reachable from outside (set by hand, mapped by the router, or confirmed by other peers).
    pub external_addrs: Vec<String>,
    /// Peers that relay connections to this dexd because it cannot be reached directly.
    pub relays: Vec<String>,
    /// How many peer addresses are remembered.
    pub known_peers: usize,
    /// Banned peers: `{peer_id, seconds_left}`.
    pub bans: Vec<BanDto>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BanDto {
    pub peer_id: String,
    pub seconds_left: u64,
}

impl Node {
    /// Starts the peer network and the task that routes incoming swap messages. Call once, inside the runtime.
    pub fn start_p2p(self: &Arc<Self>, cfg: dex_net::NetConfig) -> Result<(), DexError> {
        let p2p = Arc::new(dex_net::P2p::start(cfg).map_err(|e| DexError::new(ErrorCode::SwapNotPossible, e.to_string()))?);
        let ch = p2p.take_channels().ok_or_else(|| DexError::internal("the peer network has no incoming channels"))?;
        tracing::info!("p2p: this dexd is {}", p2p.peer_id());
        let _ = self.p2p.set(p2p);
        let (mut swap_rx, mut book_rx, mut gossip_rx, mut peer_rx) = (ch.swap, ch.book, ch.gossip, ch.peers);
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(m) = swap_rx.recv().await {
                let Some(n) = node.upgrade() else { break };
                n.on_peer_message(m.peer, m.data).await;
            }
        });
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(r) = book_rx.recv().await {
                let Some(n) = node.upgrade() else { break };
                if matches!(r.data.first(), Some(&crate::watcher::REQ_WATCH | &crate::watcher::REQ_WATCH_ASK)) {
                    // looks at the chains, so it must not hold up other requests
                    tokio::spawn(n.handle_watch_request(r));
                } else if r.data.first() == Some(&crate::lock_first::REQ_LOCK_FIRST) {
                    tokio::spawn(n.handle_lock_first(r));
                } else {
                    n.handle_book_request(r);
                }
            }
        });
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(g) = gossip_rx.recv().await {
                let Some(n) = node.upgrade() else { break };
                n.handle_gossip(g);
            }
        });
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(e) = peer_rx.recv().await {
                let Some(n) = node.upgrade() else { break };
                n.on_peer_event(e).await;
            }
        });
        Ok(())
    }

    /// After a restart: who each unfinished swap's counterparty is, and where to reach it.
    async fn restore_swap_peers(&self) {
        let ids: Vec<SwapId> = self.swaps.active.lock().await.keys().copied().collect();
        for id in ids {
            let hexid = hex::encode(id);
            let get = |key: String| self.store.get_meta(&key).ok().flatten().and_then(|b| String::from_utf8(b).ok());
            if let Some(peer) = self.swap_peer(&id) {
                self.swaps.peers.lock().unwrap_or_else(|e| e.into_inner()).insert(id, peer);
            }
            if let (Some(p2p), Some(addr)) = (self.p2p.get(), get(format!("swap.addr.{hexid}")).and_then(|s| s.parse::<Multiaddr>().ok())) {
                p2p.remember(addr).await;
            }
        }
    }

    pub async fn net_info(&self) -> Result<NetInfoDto, DexError> {
        let p2p = self.p2p()?;
        let i = p2p.info().await.map_err(|e| DexError::internal(e.to_string()))?;
        Ok(NetInfoDto {
            peer_id: i.peer_id.to_string(),
            listen_addrs: i.listen_addrs.iter().map(|a| dex_net::with_peer_id(a, i.peer_id).to_string()).collect(),
            peers: i.peers.iter().map(|p| PeerDto { peer_id: p.peer_id.to_string(), address: p.address.to_string(), direction: if p.outbound { "outbound" } else { "inbound" }.into(), version: p.version.clone(), connections: p.connections }).collect(),
            reachability: i.nat.clone(),
            reach: crate::reach::describe(&i),
            external_addrs: i.external_addrs.iter().map(|a| a.to_string()).collect(),
            relays: i.relays.iter().map(|r| r.to_string()).collect(),
            known_peers: i.known.len(),
            bans: i.bans.iter().map(|(p, s)| BanDto { peer_id: p.to_string(), seconds_left: *s }).collect(),
        })
    }

    /// Bans a peer by hand (default one hour, at most a day).
    pub async fn net_ban(&self, peer_id: String, seconds: Option<u64>) -> Result<String, DexError> {
        let peer: PeerId = peer_id.trim().parse().map_err(|_| DexError::new(ErrorCode::InvalidParams, "peer_id is not a valid peer id"))?;
        self.p2p()?.ban(peer, seconds.unwrap_or(3600)).await;
        Ok(format!("{peer} is banned."))
    }

    pub async fn net_unban(&self, peer_id: String) -> Result<String, DexError> {
        let peer: PeerId = peer_id.trim().parse().map_err(|_| DexError::new(ErrorCode::InvalidParams, "peer_id is not a valid peer id"))?;
        Ok(if self.p2p()?.unban(peer).await { format!("{peer} is no longer banned.") } else { format!("{peer} was not banned.") })
    }

    /// Connects to another dexd given its address: `203.0.113.5:7651`, or a full address such as
    /// `/ip4/203.0.113.5/tcp/7651/p2p/<peer id>` (which also checks who answers).
    pub async fn net_connect(&self, address: String) -> Result<String, DexError> {
        let addr = dex_net::parse_address(&address).map_err(|_| DexError::new(ErrorCode::InvalidParams, "address must look like 203.0.113.5:7651 or /ip4/1.2.3.4/tcp/7651/p2p/12D3Koo..."))?;
        Ok(self.net_connect_addr(addr).await?.to_string())
    }
}

#[cfg(test)]
mod push_tests {
    use super::*;

    #[test]
    fn warnings_start_two_hours_and_half_an_hour_before() {
        assert_eq!(warning_level(3 * 3600), None);
        assert_eq!(warning_level(2 * 3600 + 1), None);
        assert_eq!(warning_level(2 * 3600), Some(2));
        assert_eq!(warning_level(31 * 60), Some(2));
        assert_eq!(warning_level(30 * 60), Some(1));
        assert_eq!(warning_level(1), Some(1));
    }

    #[test]
    fn the_deadline_is_shown_as_a_clock_time() {
        assert_eq!(utc_clock(0), "00:00 UTC");
        assert_eq!(utc_clock(14 * 3600 + 5 * 60 + 59), "14:05 UTC");
        assert_eq!(utc_clock(86_400 + 3600), "01:00 UTC");
    }
}

#[cfg(test)]
mod proposal_expiry_tests {
    use super::*;

    #[test]
    fn old_proposals_are_forgotten_and_new_ones_kept() {
        let key = dex_swap::types::Key33([2u8; 33]);
        let p = Proposal { swap_id: [0; 32], order_id: [0; 32], coin_a: dex_types::CoinId::Ltc, coin_b: dex_types::CoinId::Rdd, amount_a: 1, amount_b: 1, taker_recipient_pk_a: key.clone(), taker_refund_pk_b: key };
        let mut m = HashMap::new();
        let now = std::time::Instant::now();
        m.insert([1u8; 32], (p.clone(), None, now));
        if let Some(old) = now.checked_sub(PROPOSAL_LIFETIME + std::time::Duration::from_secs(1)) {
            m.insert([2u8; 32], (p, None, old));
            forget_stale(&mut m);
            assert!(m.contains_key(&[1u8; 32]) && !m.contains_key(&[2u8; 32]));
        }
    }
}

#[cfg(test)]
mod sides_tests {
    use super::*;
    use dex_swap::{HtlcObs, SpendObs, Terms};

    fn state(role: Role) -> dex_swap::SwapState {
        let key = dex_swap::types::Key33([2u8; 33]);
        let p = Proposal { swap_id: [0; 32], order_id: [0; 32], coin_a: CoinId::Divi, coin_b: CoinId::Rdd, amount_a: 900, amount_b: 1053, taker_recipient_pk_a: key.clone(), taker_refund_pk_b: key.clone() };
        let terms = Terms { secret_hash: [0; 32], maker_refund_pk_a: key.clone(), maker_recipient_pk_b: key, t1: 2, t2: 1, n_a: 10, n_b: 6 };
        let (mut st, _) = dex_swap::SwapState::new_maker(p, terms, 0);
        st.role = role;
        st
    }

    #[test]
    fn each_side_shows_who_locks_it_and_how_many_confirmations_it_has() {
        let mut st = state(Role::Maker);
        st.a = Some(HtlcObs { txid: [1; 32], vout: 0, value: 900, confirmations: 7, spend: None });
        let s = sides_of(&st);
        assert_eq!((s[0].coin.as_str(), s[0].locked_by.as_str(), s[0].state.as_str(), s[0].confirmations, s[0].required), ("DIVI", "you", "locked", 7, 10));
        assert_eq!((s[1].coin.as_str(), s[1].locked_by.as_str(), s[1].state.as_str(), s[1].required), ("RDD", "them", "waiting", 6));
        assert!(s[0].txid.is_some() && s[1].txid.is_none());
        // the taker sees the same two contracts from the other side
        let t = sides_of(&{ let mut x = st.clone(); x.role = Role::Taker; x });
        assert_eq!((t[0].locked_by.as_str(), t[1].locked_by.as_str()), ("them", "you"));
    }

    #[test]
    fn a_lock_for_less_than_the_agreed_amount_does_not_count_and_a_spent_one_says_so() {
        let mut st = state(Role::Maker);
        st.a = Some(HtlcObs { txid: [1; 32], vout: 0, value: 899, confirmations: 3, spend: None });
        assert_eq!(sides_of(&st)[0].state, "waiting");
        st.a = Some(HtlcObs { txid: [1; 32], vout: 0, value: 900, confirmations: 3, spend: Some(SpendObs { confirmations: 1, secret: None }) });
        assert_eq!(sides_of(&st)[0].state, "spent");
    }
}

#[cfg(test)]
mod steps_tests {
    use super::*;
    use dex_swap::Phase;

    fn st(role: Role, phase: Phase) -> dex_swap::SwapState {
        let key = dex_swap::types::Key33([2u8; 33]);
        let p = Proposal { swap_id: [0; 32], order_id: [0; 32], coin_a: CoinId::Divi, coin_b: CoinId::Rdd, amount_a: 900, amount_b: 1053, taker_recipient_pk_a: key.clone(), taker_refund_pk_b: key.clone() };
        let terms = dex_swap::Terms { secret_hash: [0; 32], maker_refund_pk_a: key.clone(), maker_recipient_pk_b: key, t1: 2, t2: 1, n_a: 10, n_b: 6 };
        let (mut s, _) = dex_swap::SwapState::new_maker(p, terms, 0);
        s.role = role;
        s.phase = phase;
        s
    }
    fn states(v: &[SwapStep]) -> Vec<&str> {
        v.iter().map(|x| x.state.as_str()).collect()
    }

    #[test]
    fn the_maker_waiting_for_the_other_lock_has_two_steps_done_and_one_current() {
        let v = steps_of(&st(Role::Maker, Phase::WaitingForB));
        assert_eq!(states(&v), ["done", "done", "current", "todo", "todo"]);
        assert_eq!(v[2].text, "Waiting for their RDD to be locked");
        assert_eq!(v[1].text, "Your DIVI is locked");
        assert_eq!(steps_of(&st(Role::Maker, Phase::FundingA { tx: None }))[1].text, "Locking your DIVI");
    }

    #[test]
    fn the_taker_has_one_more_step_and_a_finished_swap_is_all_done() {
        assert_eq!(steps_of(&st(Role::Taker, Phase::WaitingForA)).len(), 6);
        assert_eq!(states(&steps_of(&st(Role::Taker, Phase::Completed))), ["done"; 6]);
        assert_eq!(states(&steps_of(&st(Role::Maker, Phase::Completed))), ["done"; 5]);
    }

    #[test]
    fn a_lock_step_carries_its_confirmations_once_the_lock_has_been_seen() {
        let mut s = st(Role::Maker, Phase::WaitingForB);
        s.a = Some(dex_swap::types::HtlcObs { txid: [1; 32], vout: 0, value: 900, confirmations: 7, spend: None });
        let v = steps_of(&s);
        assert_eq!((v[1].confirmations, v[1].required), (Some(7), Some(10)));
        assert_eq!((v[2].confirmations, v[2].required), (Some(0), Some(6)), "their lock has not appeared: counting from 0");
        assert_eq!((v[0].confirmations, v[3].confirmations), (None, None));
    }

    #[test]
    fn the_claim_step_counts_the_confirmations_of_your_own_claim() {
        let obs = |value, spend| Some(dex_swap::types::HtlcObs { txid: [1; 32], vout: 0, value, confirmations: 11, spend });
        let claim = |c| Some(dex_swap::types::SpendObs { confirmations: c, secret: Some([7; 32]) });
        // the maker claims coin B (RDD, 6 confirmations in these terms)
        let mut m = st(Role::Maker, Phase::ClaimingB { tx: None });
        m.b = obs(1053, claim(2));
        let v = steps_of(&m);
        assert_eq!((v[3].text.as_str(), v[3].state.as_str(), v[3].confirmations, v[3].required), ("Claiming their RDD", "current", Some(2), Some(6)));
        // the claim has not shown up yet: the count starts at 0 so the wait for the chain is visible
        m.b = obs(1053, None);
        assert_eq!((steps_of(&m)[3].confirmations, steps_of(&m)[3].required), (Some(0), Some(6)));
        // a refund by the other side is not our claim
        m.b = obs(1053, Some(dex_swap::types::SpendObs { confirmations: 3, secret: None }));
        assert_eq!(steps_of(&m)[3].confirmations, Some(0));
        // the taker claims coin A (DIVI, 10)
        let mut t = st(Role::Taker, Phase::ClaimingA { secret: [7; 32], tx: None });
        t.a = obs(900, claim(4));
        let v = steps_of(&t);
        assert_eq!((v[4].state.as_str(), v[4].confirmations, v[4].required), ("current", Some(4), Some(10)));
    }

    #[test]
    fn a_refund_has_its_own_ending_and_a_swap_that_never_locked_has_no_steps() {
        let v = steps_of(&st(Role::Maker, Phase::WaitingToRefundA));
        assert_eq!(states(&v), ["done", "done", "current", "todo"]);
        assert_eq!(v[3].text, "Your DIVI is back with you");
        assert_eq!(states(&steps_of(&st(Role::Taker, Phase::Refunded))), ["done"; 5]);
        assert!(steps_of(&st(Role::Taker, Phase::Aborted)).is_empty());
    }
}

#[cfg(test)]
mod payout_tests {
    use super::*;
    use crate::NodeSettings;
    use dex_store::Store;
    use dex_types::Network;
    use dex_wallet::{KdfParams, Keystore};
    use std::collections::HashMap;

    const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[tokio::test(flavor = "multi_thread")]
    async fn each_swap_gets_its_own_address_and_the_wallet_page_never_hands_it_out_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
        let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
        let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
        node.start_chains(&[CoinId::Ltc], &HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], 9).into()])]));
        node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();
        let p = dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap();
        let w = NodeWallet(node.clone());

        // two swaps running side by side
        let (one, two) = (w.new_receive_script(CoinId::Ltc).unwrap(), w.new_receive_script(CoinId::Ltc).unwrap());
        assert_ne!(one, two, "two swaps never pay the same address");
        assert!(w.owns(CoinId::Ltc, &one) && w.owns(CoinId::Ltc, &two), "both are watched by the wallet");
        // the Wallet page's next address is a third one
        let shown = node.wallet_new_address(CoinId::Ltc).await.unwrap();
        let shown_script = Address::parse(&shown.address, p).unwrap().script_pubkey();
        assert!(shown_script != one && shown_script != two, "an address a swap uses is never handed out again");
        assert_eq!(shown.index, 2);
        assert_eq!(node.next_index(CoinId::Ltc).unwrap(), 3, "the counter was saved past all three");
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use crate::NodeSettings;
    use dex_store::Store;
    use dex_types::Network;
    use dex_wallet::{KdfParams, Keystore};
    use std::collections::HashMap;

    const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    /// Several swaps starting at once share one wallet. A proposal that arrives while another holds it must still be
    /// accepted, not left waiting until someone runs `swaps.accept` by hand.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn accepting_waits_for_a_wallet_that_is_busy_for_a_moment() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
        let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
        let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
        let peer = vec![([127, 0, 0, 1], 9).into()];
        node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &HashMap::from([(CoinId::Ltc, peer.clone()), (CoinId::Rdd, peer)]));
        node.wallet_restore("a-test-password".into(), WORDS.into()).await.unwrap();
        let key = dex_swap::Key33(bitcoin::secp256k1::PublicKey::from_secret_key(&bitcoin::secp256k1::Secp256k1::new(), &bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap()).serialize());
        let proposal = dex_swap::Proposal { swap_id: [3; 32], order_id: [0; 32], coin_a: CoinId::Ltc, coin_b: CoinId::Rdd, amount_a: 1_000_000, amount_b: 5_000_000, taker_recipient_pk_a: key, taker_refund_pk_b: key };
        node.swaps_receive(hex::encode(msg::encode(&SwapMessage::Propose(proposal)).unwrap())).await.unwrap();

        // queue: the accept's own first look at the wallet, then someone who keeps it for a while
        let first = node.wallet.lock().await;
        let n = node.clone();
        let accept = tokio::spawn(async move { n.swaps_accept(hex::encode([3; 32])).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let n = node.clone();
        let other = tokio::spawn(async move {
            let _held = n.wallet.lock().await;
            tokio::time::sleep(Duration::from_millis(400)).await;
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(first);
        let accepted = accept.await.unwrap();
        other.await.unwrap();
        assert!(accepted.is_ok(), "{:?}", accepted.err().map(|e| e.message));
        // what was agreed is spoken for from now on, with the fee of locking it, and nothing is once it has ended
        let held = node.coins_in_swaps().unwrap();
        assert_eq!(held, HashMap::from([(CoinId::Ltc, InSwaps { to_lock: 1_000_000 + node.fund_fee(CoinId::Ltc), locked: 0 })]));
        node.swaps_abort(hex::encode([3; 32])).await.unwrap();
        assert_eq!(node.coins_in_swaps().unwrap()[&CoinId::Ltc], InSwaps::default());

        // and phase by phase
        let mut st = decode_record(&node.store.load_swap(&[3; 32]).unwrap().unwrap()).unwrap().state;
        let spent = |confirmations| Some(dex_swap::types::HtlcObs { txid: [1; 32], vout: 0, value: 1_000_000, confirmations: 3, spend: Some(dex_swap::types::SpendObs { confirmations, secret: None }) });
        use dex_swap::Phase::*;
        for (phase, seen, want) in [
            (FundingA { tx: None }, None, (1_000_000, 0)),
            (FundingA { tx: Some(vec![1]) }, None, (0, 1_000_000)),
            (WaitingForB, None, (0, 1_000_000)),
            (ClaimingB { tx: None }, None, (0, 1_000_000)),
            (ClaimingB { tx: None }, spent(1), (0, 0)),
            (RefundingA { tx: None }, spent(0), (0, 1_000_000)),
            (RefundingA { tx: None }, spent(1), (0, 0)),
            (Completed, None, (0, 0)),
            (Refunded, None, (0, 0)),
        ] {
            (st.phase, st.a) = (phase, seen);
            let (coin, to_lock, locked) = given(&st);
            assert_eq!((coin, (to_lock, locked)), (CoinId::Ltc, want), "{:?}", st.phase);
        }
        st.role = dex_swap::Role::Taker;
        for (phase, want) in [(Proposed, (5_000_000, 0)), (WaitingForA, (5_000_000, 0)), (WaitingForSecret, (0, 5_000_000)), (ClaimingA { secret: [0; 32], tx: None }, (0, 0))] {
            st.phase = phase;
            let (coin, to_lock, locked) = given(&st);
            assert_eq!((coin, (to_lock, locked)), (CoinId::Rdd, want), "{:?}", st.phase);
        }
    }
}
