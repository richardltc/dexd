//! Taking an offer the other way round (docs/spec/09-phone-swaps.md): **the taker locks first and holds the secret**, and
//! the offer's owner locks second. For a dexd that may be switched off at any moment, such as a phone: nobody can learn
//! the secret until it chooses to claim, so being off only delays things.
//!
//! In the swap engine whoever locks first plays the maker's part. So the taker asks (`Ask`), the owner checks the ask
//! against its offer and answers by *proposing* the swap, and the taker accepts that proposal if it is what it asked for.
//! From there on it is the ordinary swap, with the ordinary rules.

use crate::swaps::when_wallet_free;
use crate::{Node, SwapInfo};
use dex_net::{BookRequest, PeerId};
use dex_swap::exec::{Swap, decode_record, new_swap_id};
use dex_swap::{Phase, Proposal, Role, SwapMessage, msg};
use dex_types::{Amount, CoinId, DexError, ErrorCode, Network};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

type SwapId = [u8; 32];

/// First byte of the request on the order-book protocol, followed by CBOR `[1, Ask]`. Older dexds answer with nothing.
pub(crate) const REQ_LOCK_FIRST: u8 = 4;
const VERSION: u8 = 1;
const MAX_LEN: usize = 1024;

const YES: u8 = 1;
const NO: u8 = 3;

/// Why the owner said no: the second byte of the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Refusal {
    Off = 1,
    NoMatch = 2,
    NotNow = 3,
}

/// How long the taker waits for the owner's proposal once it has said yes.
const PROPOSAL_WAIT: Duration = Duration::from_secs(30);
/// The owner answers within this, so the taker (which waits 30 s) is never left guessing.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(15);

/// The most that may be at stake with real coins while this is new (user, 2026-12-23): about 50 dollars of each coin at that
/// day's prices, rounded down. Fixed amounts, so that no price service has to be asked or believed.
const fn most(coin: CoinId) -> u64 {
    match coin {
        CoinId::Btc => 106_000,                  // 0.00106
        CoinId::Ltc => 118_000_000,              // 1.18
        CoinId::Rdd => 287_000_000_000_000,      // 2,870,000
        CoinId::Divi => 2_870_000_000_000,       // 28,700
        // not swapped by phones yet
        CoinId::Pec => 0,
    }
}

/// How much of `most` this is, in millionths, rounded up. A swap counts for the larger of its two sides.
fn share(a: (CoinId, u64), b: (CoinId, u64)) -> u128 {
    let one = |(coin, units): (CoinId, u64)| match most(coin) {
        0 => u128::MAX / 1_000_000,
        m => (u128::from(units) * 1_000_000).div_ceil(m.into()),
    };
    one(a).max(one(b))
}

/// May a swap of these two amounts begin while swaps worth `running` (in millionths) are unfinished?
pub(crate) fn check_size(network: Network, running: u128, gives: (CoinId, u64), gets: (CoinId, u64)) -> Result<(), DexError> {
    if network != Network::Mainnet || running.saturating_add(share(gives, gets)) <= 1_000_000 {
        return Ok(());
    }
    let text = |(coin, _): (CoinId, u64)| format!("{} {coin}", Amount(most(coin)).format(coin.decimals()));
    let also = if running > 0 { ", counting the swaps that have not finished" } else { "" };
    Err(not_possible(format!("swaps from a phone are kept small while they are new: at most {} or {} at a time{also}", text(gives), text(gets))))
}

/// What the taker asks for. Coin A is the taker's here: it is locked first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Ask {
    #[serde(with = "dex_swap::bytes32")]
    swap_id: SwapId,
    #[serde(with = "dex_swap::bytes32")]
    order_id: SwapId,
    coin_a: CoinId,
    coin_b: CoinId,
    amount_a: u64,
    amount_b: u64,
}

impl Ask {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![REQ_LOCK_FIRST];
        // writing to a Vec cannot fail
        let _ = ciborium::into_writer(&(VERSION, self), &mut out);
        out
    }

    fn decode(body: &[u8]) -> Option<Ask> {
        if body.len() > MAX_LEN {
            return None;
        }
        let (v, ask): (u8, Ask) = ciborium::from_reader(body).ok()?;
        (v == VERSION && ask.coin_a != ask.coin_b && ask.amount_a > 0 && ask.amount_b > 0).then_some(ask)
    }

    /// Is this the swap that was asked for, to the unit?
    fn fits(&self, p: &Proposal) -> bool {
        (p.swap_id, p.order_id, p.coin_a, p.coin_b, p.amount_a, p.amount_b) == (self.swap_id, self.order_id, self.coin_a, self.coin_b, self.amount_a, self.amount_b)
    }
}

/// A swap we asked for and whose proposal has not come yet.
struct Expected {
    from: PeerId,
    ask: Ask,
    at: Instant,
    /// Where the outcome goes. `None` once the proposal has come or we have stopped waiting: it is good for one use.
    tell: Option<oneshot::Sender<Result<SwapInfo, DexError>>>,
}

#[derive(Default)]
pub(crate) struct LockFirstHub {
    /// Does the owner let takers of its offers lock first?
    pub(crate) allow: std::sync::atomic::AtomicBool,
    expected: Mutex<HashMap<SwapId, Expected>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn not_possible(m: impl Into<String>) -> DexError {
    DexError::new(ErrorCode::SwapNotPossible, m)
}

impl Node {
    /// Lets takers of our offers lock first (`[swaps] taker_locks_first`). Off unless called.
    pub fn allow_lock_first(&self, on: bool) {
        self.lock_first.allow.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    // ---- the taker

    /// Refuses what would put more at stake than is allowed for now, together with our swaps of this kind still running.
    pub(crate) fn check_lock_first_size(&self, gives: (CoinId, u64), gets: (CoinId, u64)) -> Result<(), DexError> {
        let mut running = 0u128;
        for (_, bytes) in self.store.list_swaps()? {
            let st = decode_record(&bytes)?.state;
            if st.role == Role::Maker && !st.phase.is_final() {
                running = running.saturating_add(share((st.proposal.coin_a, st.proposal.amount_a), (st.proposal.coin_b, st.proposal.amount_b)));
            }
        }
        check_size(self.settings.network, running, gives, gets)
    }

    /// Asks the owner of an offer for a swap in which we lock first. We give coin A.
    pub(crate) async fn take_locking_first(self: &Arc<Self>, owner: PeerId, order_id: SwapId, coin_a: CoinId, coin_b: CoinId, a: Amount, b: Amount) -> Result<SwapInfo, DexError> {
        self.check_lock_first_size((coin_a, a.0), (coin_b, b.0))?;
        // those who are to keep our refund, in case this device is lost
        self.check_watchers(coin_a, coin_b, Some(owner)).await?;
        let ask = Ask { swap_id: new_swap_id()?, order_id, coin_a, coin_b, amount_a: a.0, amount_b: b.0 };
        let id = ask.swap_id;
        let request = ask.encode();
        let (tell, mut told) = oneshot::channel();
        {
            // before asking: the proposal can arrive before the answer does
            let mut e = lock(&self.lock_first.expected);
            e.retain(|_, x| x.at.elapsed() < Duration::from_secs(3600));
            e.insert(id, Expected { from: owner, ask, at: Instant::now(), tell: Some(tell) });
        }
        self.set_swap_peer(&id, owner, None)?;
        let answer = self.p2p()?.book_request(owner, request).await;
        let refused = match answer.as_deref() {
            Ok([YES, ..]) => None,
            Ok([NO, why, ..]) => Some(match *why {
                x if x == Refusal::Off as u8 => "the owner of this offer does not let the other side lock first",
                x if x == Refusal::NoMatch as u8 => "this offer has changed or is gone: refresh the offers and try again",
                _ => "the owner of this offer cannot start a swap right now",
            }
            .to_string()),
            Ok(_) => Some("the owner of this offer runs a dexd that cannot do this kind of swap".into()),
            Err(e) => Some(format!("the owner of this offer did not answer ({e})")),
        };
        if refused.is_none()
            && let Ok(Ok(r)) = tokio::time::timeout(PROPOSAL_WAIT, &mut told).await
        {
            return r;
        }
        // stop waiting, unless the proposal is being accepted at this very moment
        let stopped = lock(&self.lock_first.expected).get_mut(&id).is_some_and(|e| e.tell.take().is_some());
        if !stopped {
            return told.await.unwrap_or_else(|_| Err(not_possible("the swap could not be started")));
        }
        lock(&self.swaps.peers).remove(&id);
        // unless it said no, it may have begun on the owner's side: say that we are not coming, so its offer is free again
        // at once
        let said_no = matches!(answer.as_deref(), Ok([NO, ..] | []));
        if !said_no
            && let (Ok(p2p), Ok(bytes)) = (self.p2p(), msg::encode(&SwapMessage::Abort { swap_id: id, reason_code: 1, message: "gave up waiting".into() })) {
            let _ = tokio::time::timeout(Duration::from_secs(5), p2p.send(owner, bytes)).await;
        }
        Err(not_possible(refused.unwrap_or_else(|| "the owner of this offer agreed but then did not start the swap. Nothing was locked".into())))
    }

    /// A proposal from a peer: is it the answer to something we asked for? `None` if we never asked for this swap.
    /// Anything that differs from what was asked is refused, and so is a second or a late answer.
    pub(crate) async fn proposal_we_asked_for(self: &Arc<Self>, p: &Proposal, from: PeerId) -> Option<Result<SwapInfo, DexError>> {
        let tell = {
            let mut all = lock(&self.lock_first.expected);
            let e = all.get_mut(&p.swap_id)?;
            if e.from != from || !e.ask.fits(p) {
                return Some(Err(DexError::new(ErrorCode::InvalidSwapMessage, "the proposal is not the swap that was asked for")));
            }
            match e.tell.take() {
                Some(t) => t,
                None => return Some(Err(DexError::new(ErrorCode::InvalidSwapMessage, "the proposal came too late"))),
            }
        };
        let r = self.start_locking_first(p).await;
        let _ = tell.send(r.clone());
        Some(r)
    }

    async fn start_locking_first(self: &Arc<Self>, p: &Proposal) -> Result<SwapInfo, DexError> {
        let env = self.swap_env(p.coin_a, p.coin_b)?;
        let conf = |c| dex_chain::params(c, self.settings.network).map(|x| x.min_confirmations).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, "coin not supported"));
        let (na, nb) = (conf(p.coin_a)?, conf(p.coin_b)?);
        // held until the swap is listed, so an answer to our first message cannot arrive before that
        let mut active = self.swaps.active.lock().await;
        let swap = when_wallet_free(|| Swap::accept_as(env.clone(), p.clone(), na, nb, true)).await?;
        Ok(self.list_swap(&mut active, swap))
    }

    // ---- the offer's owner

    pub(crate) async fn handle_lock_first(self: Arc<Self>, r: BookRequest) {
        let answer = match Ask::decode(r.data.get(1..).unwrap_or_default()) {
            None => vec![NO, Refusal::NoMatch as u8],
            Some(ask) => {
                let short = hex::encode(&ask.swap_id[..4]);
                let ours = self.is_own_order(ask.order_id);
                match self.answer_ask(r.peer, ask).await {
                    Ok(()) => vec![YES],
                    Err((why, text)) => {
                        if why == Refusal::NotNow && ours && self.wallet.lock().await.wallet.is_none() {
                            self.missed_take();
                        }
                        tracing::info!("swap {short}: {} asked to lock first; refused: {text}", r.peer);
                        vec![NO, why as u8]
                    }
                }
            }
        };
        let _ = r.reply.send(answer);
    }

    /// Checks an ask against our own offer and, if everything is in order, proposes the swap to the asker. As with an
    /// ordinary take, the offer itself is our consent, limited to its amount.
    async fn answer_ask(self: &Arc<Self>, from: PeerId, ask: Ask) -> Result<(), (Refusal, String)> {
        use Refusal::*;
        let not_now = |e: DexError| (NotNow, e.message);
        if !self.lock_first.allow.load(std::sync::atomic::Ordering::Relaxed) {
            return Err((Off, "it is not switched on".into()));
        }
        check_size(self.settings.network, 0, (ask.coin_a, ask.amount_a), (ask.coin_b, ask.amount_b)).map_err(not_now)?;
        // we will lock second, so the same rule about watchers holds as for any swap in which we do
        tokio::time::timeout(ANSWER_WITHIN, self.check_watchers(ask.coin_a, ask.coin_b, Some(from))).await.map_err(|_| (NotNow, "no watchers were found in time".to_string()))?.map_err(not_now)?;
        let env = self.swap_env(ask.coin_a, ask.coin_b).map_err(not_now)?;

        let _turn = self.orders.replacing.lock().await;
        if self.store.load_swap(&ask.swap_id).map_err(not_now)?.is_some() {
            return Err((NoMatch, "a swap with this id exists".into()));
        }
        // the other side locks first and trusts us to follow: never agree to what we could not pay
        self.require_wallet_read(ask.coin_b).map_err(not_now)?;
        let have = self.wallet_balance(Some(ask.coin_b)).map_err(not_now)?.first().map_or(0, |x| x.confirmed_units);
        let promised = self.promised_to_swaps(ask.coin_b).map_err(not_now)?;
        let fee = self.fund_fee(ask.coin_b);
        if have < promised.saturating_add(ask.amount_b).saturating_add(fee) {
            return Err((NotNow, format!("{} {} are spendable, which is not enough", Amount(have).format(ask.coin_b.decimals()), ask.coin_b)));
        }
        let order_id = self.current_order_id(ask.order_id);
        let taken = self.reserve_from_order(order_id, (ask.coin_b, ask.amount_b), (ask.coin_a, ask.amount_a)).ok_or((NoMatch, "it matches none of our offers exactly".to_string()))?;
        let started = async {
            // saved first: if we stop here, the amount goes back on offer when the swap is seen to have ended
            self.save_fill(&ask.swap_id, order_id, taken);
            self.set_swap_peer(&ask.swap_id, from, None)?;
            let mut active = self.swaps.active.lock().await;
            let swap = when_wallet_free(|| Swap::propose_as(env.clone(), ask.swap_id, ask.order_id, (ask.coin_a, ask.amount_a), (ask.coin_b, ask.amount_b), true)).await?;
            Ok::<_, DexError>(self.list_swap(&mut active, swap))
        }
        .await;
        match started {
            Ok(_) => {
                tracing::info!("swap {}: {from} takes our offer {} and locks first", hex::encode(&ask.swap_id[..4]), hex::encode(&order_id[..4]));
                self.after_fill(order_id).await;
                Ok(())
            }
            Err(e) => {
                self.unreserve(&ask.swap_id, order_id, taken);
                lock(&self.swaps.peers).remove(&ask.swap_id);
                Err(not_now(e))
            }
        }
    }

    /// What running swaps will still take from the wallet: agreed, but not sent yet.
    fn promised_to_swaps(&self, coin: CoinId) -> Result<u64, DexError> {
        let mut sum = 0u64;
        for (_, bytes) in self.store.list_swaps()? {
            let Ok(rec) = decode_record(&bytes) else { continue };
            let (st, p) = (&rec.state, &rec.state.proposal);
            let (gives, amount) = if st.role == Role::Maker { (p.coin_a, p.amount_a) } else { (p.coin_b, p.amount_b) };
            let waiting = matches!(st.phase, Phase::Accepted | Phase::Proposed | Phase::WaitingForA) || (matches!(st.phase, Phase::FundingA { .. } | Phase::FundingB { .. }) && !st.broadcast_started);
            if gives == coin && waiting {
                sum = sum.saturating_add(amount).saturating_add(self.fund_fee(coin));
            }
        }
        Ok(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask() -> Ask {
        Ask { swap_id: [1; 32], order_id: [2; 32], coin_a: CoinId::Rdd, coin_b: CoinId::Ltc, amount_a: 50, amount_b: 7 }
    }

    #[test]
    fn asks_round_trip_and_bad_ones_are_refused() {
        let bytes = ask().encode();
        assert_eq!((bytes[0], bytes.len() < 200), (REQ_LOCK_FIRST, true));
        assert_eq!(Ask::decode(&bytes[1..]), Some(ask()));
        assert_eq!(Ask::decode(&bytes[1..bytes.len() - 1]), None);
        assert_eq!(Ask::decode(&[]), None);
        assert_eq!(Ask::decode(&vec![0; 5000]), None);
        for bad in [Ask { coin_b: CoinId::Rdd, ..ask() }, Ask { amount_a: 0, ..ask() }, Ask { amount_b: 0, ..ask() }] {
            assert_eq!(Ask::decode(&bad.encode()[1..]), None);
        }
        let mut other = vec![];
        ciborium::into_writer(&(2u8, ask()), &mut other).unwrap();
        assert_eq!(Ask::decode(&other), None, "another version");
    }

    #[test]
    fn a_proposal_must_be_exactly_what_was_asked_for() {
        let k = dex_swap::Key33([2; 33]);
        let good = Proposal { swap_id: [1; 32], order_id: [2; 32], coin_a: CoinId::Rdd, coin_b: CoinId::Ltc, amount_a: 50, amount_b: 7, taker_recipient_pk_a: k, taker_refund_pk_b: k };
        assert!(ask().fits(&good));
        for bad in [
            Proposal { amount_a: 51, ..good.clone() },
            Proposal { amount_b: 6, ..good.clone() },
            Proposal { order_id: [3; 32], ..good.clone() },
            Proposal { swap_id: [3; 32], ..good.clone() },
            Proposal { coin_b: CoinId::Btc, ..good.clone() },
        ] {
            assert!(!ask().fits(&bad));
        }
    }

    #[test]
    fn real_swaps_are_kept_small_together() {
        use CoinId::*;
        let ok = |running, a, b| check_size(Network::Mainnet, running, a, b).is_ok();
        assert!(ok(0, (Ltc, most(Ltc)), (Rdd, most(Rdd))), "the limit itself is allowed");
        assert!(!ok(0, (Ltc, most(Ltc) + 1), (Rdd, 1)), "one unit more given");
        assert!(!ok(0, (Ltc, 1), (Rdd, most(Rdd) + 1)), "or received");
        assert!(!ok(0, (Ltc, u64::MAX), (Btc, u64::MAX)));
        let half = share((Ltc, most(Ltc) / 2), (Divi, 1));
        assert!(ok(half, (Rdd, most(Rdd) / 2), (Ltc, 1)));
        assert!(!ok(half, (Rdd, most(Rdd) / 2 + most(Rdd) / 1000), (Ltc, 1)), "with one of another coin running");
        assert!(check_size(Network::Regtest, u128::MAX, (Ltc, u64::MAX), (Rdd, 1)).is_ok(), "test coins have no limit");
        let e = check_size(Network::Mainnet, 0, (Ltc, u64::MAX), (Rdd, 1)).unwrap_err().message;
        assert!(e.contains("1.18 LTC") && e.contains("2870000"), "{e}");
    }
}
