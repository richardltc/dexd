//! The verified trade feed: a live list of swaps that finished on the network (docs/decisions.md, "Verified trade feed").
//!
//! A finished swap is announced as a *report*: transactions and merkle proofs, nothing signed or trusted (`dex_swap::trade`).
//! Every dexd that receives one checks it against its own copy of the two chains and only then shows it or passes it on. So
//! a trade in the feed happened on both chains, and a made-up one is dropped. What is shown: the pair, the two amounts and
//! the time, all read from the chains.

use crate::{Node, unix_now};
use dex_chain::OutPoint;
use dex_chain::params::Hash32;
use dex_net::order::{pair_of, parse_pair};
use dex_net::{PeerId, Verdict};
use dex_spv::SyncHandle;
use dex_swap::exec::decode_record;
use dex_swap::trade::{self, HeaderView, MIN_DEPTH, Refusal, SideProof, TradeReport, VerifiedTrade};
use dex_swap::{HtlcObs, Phase};
use dex_types::{CoinId, DexError};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How many trades are kept, and for how long.
const KEEP: usize = 1000;
const KEEP_SECS: u64 = 90 * 86_400;
/// A report about a trade older than this is not news: it is not added (a real one stays real, but the feed is "live").
const ACCEPT_SECS: u64 = 7 * 86_400;
/// Both amounts must be at least this many of the coin's smallest units; dust trades tell nobody anything.
/// Provisional (docs/decisions.md): the real limit on spam is that every trade costs fees on two chains.
const MIN_UNITS: u64 = 10_000;
/// Reports a peer, and all peers together, may send per window before the rest are dropped unread.
const PEER_LIMIT: usize = 30;
const GLOBAL_LIMIT: usize = 120;
const WINDOW: u64 = 600;
/// How long a finished swap of ours is retried (its claims must be deep enough, and its blocks reachable) before it is given up.
const GIVE_UP: u64 = 12 * 3600;

const FEED_KEY: &str = "trades.feed";
const ANNOUNCED_KEY: &str = "trades.announced";
const ANNOUNCE_KEY: &str = "trades.announce";

/// The gossip topic of the feed on a network.
pub fn topic(network: dex_types::Network) -> String {
    format!("dex/{}/trades/1", network.name())
}

#[derive(Default)]
pub struct Feed {
    /// Newest first.
    list: Vec<VerifiedTrade>,
    seen: HashSet<[u8; 32]>,
    peers: HashMap<PeerId, (u64, usize)>,
    global: (u64, usize),
    dirty: bool,
    /// Changes when the list does.
    version: u64,
}

impl Feed {
    /// May one more report from `from` be looked at now?
    fn allow(&mut self, from: Option<PeerId>, now: u64) -> bool {
        if self.global.0 + WINDOW <= now {
            self.global = (now, 0);
        }
        if self.global.1 >= GLOBAL_LIMIT {
            return false;
        }
        if let Some(p) = from {
            if self.peers.len() > 1000 {
                self.peers.retain(|_, (t, _)| *t + WINDOW > now);
            }
            let e = self.peers.entry(p).or_insert((now, 0));
            if e.0 + WINDOW <= now {
                *e = (now, 0);
            }
            if e.1 >= PEER_LIMIT {
                return false;
            }
            e.1 += 1;
        }
        self.global.1 += 1;
        true
    }

    /// Adds a trade that checked out. `false` if it is not added (already known, dust, or too old).
    fn insert(&mut self, t: VerifiedTrade, now: u64) -> bool {
        if t.amount_a < MIN_UNITS || t.amount_b < MIN_UNITS || u64::from(t.time) + ACCEPT_SECS < now || self.seen.contains(&t.secret_hash) {
            return false;
        }
        self.seen.insert(t.secret_hash);
        let at = self.list.iter().position(|x| x.time < t.time).unwrap_or(self.list.len());
        self.list.insert(at, t);
        self.prune(now);
        self.dirty = true;
        self.version += 1;
        true
    }

    fn prune(&mut self, now: u64) {
        while self.list.len() > KEEP || self.list.last().is_some_and(|t| u64::from(t.time) + KEEP_SECS < now) {
            if let Some(t) = self.list.pop() {
                self.seen.remove(&t.secret_hash);
            }
        }
    }
}

#[derive(Default)]
pub struct TradesHub {
    feed: Mutex<Feed>,
    /// Finished swaps of ours waiting to be announced: id and when we first tried.
    pending: Mutex<Vec<([u8; 32], u64)>>,
    /// Off by choice only: announcing is on unless the user switched it off.
    announce_off: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Our light client's view of one chain, for `trade::verify`.
struct View<'a>(&'a SyncHandle);

impl HeaderView for View<'_> {
    fn tip_height(&self) -> u32 {
        self.0.verified_tip().0
    }
    fn header(&self, height: u32) -> Option<(Hash32, u32)> {
        self.0.header_at(height).map(|h| (h.merkle_root, h.time))
    }
}

/// One trade as the front end shows it.
#[derive(Clone, Debug, Serialize)]
pub struct TradeDto {
    /// The pair in its written form, e.g. `LTC-RDD`, and the amounts of each coin as decimal text.
    pub pair: String,
    pub base: String,
    pub quote: String,
    pub base_amount: String,
    pub quote_amount: String,
    /// Unix time of the later of the two claims (from the block headers).
    pub time: u64,
    /// The swap's hash lock in hex: the same on both chains, so anyone can look the trade up there.
    pub id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TradesView {
    /// Whether this dexd announces its own finished swaps.
    pub announcing: bool,
    pub trades: Vec<TradeDto>,
}

fn dto(t: &VerifiedTrade) -> Option<TradeDto> {
    let pair = pair_of(t.coin_a, t.coin_b)?;
    let (base, _) = parse_pair(&pair)?;
    let ((bc, ba), (qc, qa)) = if base == t.coin_a { ((t.coin_a, t.amount_a), (t.coin_b, t.amount_b)) } else { ((t.coin_b, t.amount_b), (t.coin_a, t.amount_a)) };
    Some(TradeDto {
        pair,
        base: bc.ticker().into(),
        quote: qc.ticker().into(),
        base_amount: dex_types::Amount(ba).format(bc.decimals()),
        quote_amount: dex_types::Amount(qa).format(qc.decimals()),
        time: t.time.into(),
        id: hex::encode(t.secret_hash),
    })
}

/// What building the report of one of our swaps came to.
enum Built {
    Ready(Box<TradeReport>),
    /// Not yet: a block is not deep enough or not reachable. Try again later.
    Later(&'static str),
}

impl Node {
    fn trade_handle(&self, coin: CoinId) -> Option<&SyncHandle> {
        self.chains.get().and_then(|v| v.iter().find(|h| h.params.coin == coin))
    }

    /// Checks a report against our own chains. `Unknown` also covers a coin this dexd does not follow.
    fn verify_report(&self, r: &TradeReport) -> Result<VerifiedTrade, Refusal> {
        match (self.trade_handle(r.a.coin), self.trade_handle(r.b.coin)) {
            (Some(a), Some(b)) => trade::verify(r, self.settings.network, &View(a), &View(b)),
            _ => Err(Refusal::Unknown("this dexd does not follow both coins".into())),
        }
    }

    /// A report arrived (from gossip, or from our own swap with `from = None`): check it, and keep it if it is real.
    pub(crate) fn ingest_trade(&self, data: &[u8], from: Option<PeerId>) -> Verdict {
        let now = unix_now();
        if !lock(&self.trades.feed).allow(from, now) {
            return Verdict::Ignore;
        }
        let Ok(report) = trade::decode(data) else { return Verdict::Reject };
        match self.verify_report(&report) {
            Ok(t) => {
                if lock(&self.trades.feed).insert(t, now) {
                    Verdict::Accept
                } else {
                    Verdict::Ignore
                }
            }
            // our headers may simply be behind: not the sender's fault, and not passed on until we can say
            Err(Refusal::Unknown(why)) => {
                tracing::debug!("trade report: cannot tell yet ({why})");
                Verdict::Ignore
            }
            Err(Refusal::Invalid(why)) => {
                tracing::debug!("trade report refused: {why}");
                Verdict::Reject
            }
        }
    }

    /// The feed, newest first.
    pub fn trades_recent(&self, limit: Option<usize>) -> TradesView {
        let feed = lock(&self.trades.feed);
        let n = limit.unwrap_or(50).clamp(1, KEEP);
        TradesView { announcing: !self.trades.announce_off.load(Ordering::Relaxed), trades: feed.list.iter().filter_map(dto).take(n).collect() }
    }

    /// Switches announcing our own finished swaps on or off (saved). Trades are still shown either way.
    pub fn trades_set_announce(&self, enabled: bool) -> Result<TradesView, DexError> {
        self.store.set_meta(ANNOUNCE_KEY, &[u8::from(enabled)])?;
        self.trades.announce_off.store(!enabled, Ordering::Relaxed);
        Ok(self.trades_recent(None))
    }

    /// Changes whenever the feed does (for `events.subscribe`).
    pub(crate) fn trades_mark(&self) -> String {
        lock(&self.trades.feed).version.to_string()
    }

    /// Finished swaps of ours: report them once their claims are deep enough.
    pub(crate) fn trades_queue(&self, ids: &[[u8; 32]]) {
        let now = unix_now();
        let announced = self.trades_announced();
        let mut p = lock(&self.trades.pending);
        for id in ids {
            if !announced.contains(id) && !p.iter().any(|(i, _)| i == id) {
                p.push((*id, now));
            }
        }
    }

    fn trades_announced(&self) -> Vec<[u8; 32]> {
        self.store.get_meta(ANNOUNCED_KEY).ok().flatten().and_then(|b| ciborium::from_reader(&b[..]).ok()).unwrap_or_default()
    }

    fn trades_mark_announced(&self, id: [u8; 32]) {
        let mut v = self.trades_announced();
        v.push(id);
        let skip = v.len().saturating_sub(500);
        let v = &v[skip..];
        let mut out = Vec::new();
        if ciborium::into_writer(v, &mut out).is_ok() {
            let _ = self.store.set_meta(ANNOUNCED_KEY, &out);
        }
    }

    /// The proof of one side: the contract's funding transaction and the transaction that claimed it, each with its block.
    async fn side_proof(&self, coin: CoinId, obs: &HtlcObs) -> Result<Option<SideProof>, String> {
        let h = self.trade_handle(coin).ok_or_else(|| format!("{coin} is not followed"))?;
        let op = OutPoint { txid: dex_chain::Txid(obs.txid), vout: obs.vout };
        let (Some(fund_h), Some((claim, claim_h))) = (h.output_height(&op), h.spend_of(&op)) else { return Ok(None) };
        if h.verified_tip().0 + 1 < claim_h + MIN_DEPTH {
            return Ok(None);
        }
        let p = h.params;
        let fund_block = h.fetch_block(fund_h).await.map_err(|e| e.to_string())?;
        let claim_block = if claim_h == fund_h { fund_block.clone() } else { h.fetch_block(claim_h).await.map_err(|e| e.to_string())? };
        let fund = trade::proof_from_block(&fund_block, fund_h, &obs.txid, p).ok_or("the funding transaction is not in its block")?;
        let claim = trade::proof_from_block(&claim_block, claim_h, &claim.txid(p).0, p).ok_or("the claim is not in its block")?;
        Ok(Some(SideProof { coin, vout: obs.vout, fund, claim }))
    }

    async fn build_report(&self, id: &[u8; 32]) -> Result<Built, String> {
        let rows = self.store.list_swaps().map_err(|e| e.message)?;
        let bytes = rows.into_iter().find(|(i, _)| i == id).map(|(_, b)| b).ok_or("the swap is gone")?;
        let rec = decode_record(&bytes).map_err(|e| e.message)?;
        if rec.state.phase != Phase::Completed {
            return Err("the swap did not complete".into());
        }
        let (Some(a), Some(b)) = (&rec.state.a, &rec.state.b) else { return Err("the swap has no record of its contracts".into()) };
        let p = &rec.state.proposal;
        let Some(sa) = self.side_proof(p.coin_a, a).await? else { return Ok(Built::Later("the first claim is not deep enough yet")) };
        let Some(sb) = self.side_proof(p.coin_b, b).await? else { return Ok(Built::Later("the second claim is not deep enough yet")) };
        Ok(Built::Ready(Box::new(TradeReport { a: sa, b: sb })))
    }

    /// Reports each queued finished swap once it can be proven; shows it in our own feed and, unless switched off, tells the network.
    async fn announce_pending(&self) {
        let todo: Vec<([u8; 32], u64)> = lock(&self.trades.pending).clone();
        let now = unix_now();
        for (id, since) in todo {
            let done = match self.build_report(&id).await {
                Ok(Built::Ready(report)) => {
                    match trade::encode(&report) {
                        Ok(bytes) => {
                            // our own view must agree before anyone else is asked to
                            match self.verify_report(&report) {
                                Ok(t) => {
                                    lock(&self.trades.feed).insert(t, now);
                                    if !self.trades.announce_off.load(Ordering::Relaxed)
                                        && let Ok(p2p) = self.p2p()
                                        && let Err(e) = p2p.publish(&topic(self.settings.network), bytes).await
                                    {
                                        tracing::debug!("trade report not sent: {e}");
                                    }
                                    true
                                }
                                Err(Refusal::Unknown(why)) => {
                                    tracing::debug!("trade report waits: {why}");
                                    false
                                }
                                Err(Refusal::Invalid(why)) => {
                                    tracing::warn!("a finished swap's report does not check out ({why}); not announced");
                                    true
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!("a finished swap's report cannot be written ({e}); not announced");
                            true
                        }
                    }
                }
                Ok(Built::Later(why)) => {
                    tracing::debug!("trade report waits: {why}");
                    false
                }
                Err(why) => {
                    tracing::debug!("trade report for swap {}: {why}", hex::encode(id));
                    false
                }
            };
            if done || now.saturating_sub(since) > GIVE_UP {
                lock(&self.trades.pending).retain(|(i, _)| *i != id);
                self.trades_mark_announced(id);
            }
        }
    }

    fn save_trades(&self) {
        let (bytes, was_dirty) = {
            let mut f = lock(&self.trades.feed);
            if !f.dirty {
                return;
            }
            f.dirty = false;
            let mut out = Vec::new();
            (ciborium::into_writer(&f.list, &mut out).ok().map(|_| out), true)
        };
        if let (Some(b), true) = (bytes, was_dirty)
            && let Err(e) = self.store.set_meta(FEED_KEY, &b)
        {
            tracing::warn!("cannot save the trade feed: {e}");
            lock(&self.trades.feed).dirty = true;
        }
    }

    /// Loads the saved feed, joins the gossip topic and starts the loop that announces our finished swaps and saves the
    /// feed. Call once, after `start_p2p` and `start_swaps`.
    pub async fn start_trades(self: &std::sync::Arc<Self>) {
        let now = unix_now();
        if let Some(list) = self.store.get_meta(FEED_KEY).ok().flatten().and_then(|b| ciborium::from_reader::<Vec<VerifiedTrade>, _>(&b[..]).ok()) {
            let mut f = lock(&self.trades.feed);
            for t in list {
                if f.seen.insert(t.secret_hash) {
                    f.list.push(t);
                }
            }
            f.list.sort_by(|a, b| b.time.cmp(&a.time));
            f.prune(now);
            f.version += 1;
        }
        if self.store.get_meta(ANNOUNCE_KEY).ok().flatten().is_some_and(|b| b == [0]) {
            self.trades.announce_off.store(true, Ordering::Relaxed);
        }
        // swaps that finished while dexd was off (or before a report could be proven)
        let announced = self.trades_announced();
        let recent: Vec<[u8; 32]> = self
            .store
            .list_swaps()
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|(id, b)| decode_record(&b).ok().map(|r| (id, r)))
                    .filter(|(_, r)| r.state.phase == Phase::Completed && u64::from(r.state.created_at) + 3 * 86_400 > now)
                    .map(|(id, _)| id)
                    .collect()
            })
            .unwrap_or_default();
        let fresh: Vec<[u8; 32]> = recent.into_iter().filter(|id| !announced.contains(id)).collect();
        self.trades_queue(&fresh);
        if let Ok(p2p) = self.p2p()
            && let Err(e) = p2p.subscribe(&topic(self.settings.network)).await
        {
            tracing::warn!("cannot follow the trade feed: {e}");
        }
        let node = std::sync::Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(n) = node.upgrade() else { break };
                n.announce_pending().await;
                n.save_trades();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trade(n: u8, time: u32) -> VerifiedTrade {
        VerifiedTrade { coin_a: CoinId::Ltc, coin_b: CoinId::Rdd, amount_a: 50_000_000, amount_b: 9_000_000_000, time, secret_hash: [n; 32] }
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_trade_is_kept_once_and_the_newest_comes_first() {
        let mut f = Feed::default();
        assert!(f.insert(trade(1, 1_799_990_000), NOW));
        assert!(f.insert(trade(2, 1_799_995_000), NOW));
        assert!(!f.insert(trade(2, 1_799_995_000), NOW), "the same hash lock is one trade, however often it is reported");
        assert_eq!(f.list.iter().map(|t| t.secret_hash[0]).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn dust_and_old_news_are_not_added() {
        let mut f = Feed::default();
        let mut dust = trade(1, 1_799_999_000);
        dust.amount_b = MIN_UNITS - 1;
        assert!(!f.insert(dust, NOW));
        assert!(!f.insert(trade(2, (NOW - ACCEPT_SECS - 10) as u32), NOW));
        assert!(f.list.is_empty() && !f.dirty);
    }

    #[test]
    fn the_feed_is_capped_and_forgets_the_oldest() {
        let mut f = Feed::default();
        for i in 0..(KEEP + 20) {
            let mut t = trade(0, 1_799_500_000 + i as u32);
            t.secret_hash = [(i % 256) as u8, (i / 256) as u8, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7];
            assert!(f.insert(t, NOW));
        }
        assert_eq!(f.list.len(), KEEP);
        assert!(f.list.windows(2).all(|w| w[0].time >= w[1].time));
        assert_eq!(f.seen.len(), KEEP, "a forgotten trade can be reported again");
    }

    #[test]
    fn a_peer_that_floods_is_dropped_unread() {
        let mut f = Feed::default();
        let p = PeerId::random();
        let q = PeerId::random();
        for _ in 0..PEER_LIMIT {
            assert!(f.allow(Some(p), NOW));
        }
        assert!(!f.allow(Some(p), NOW), "over its share");
        assert!(f.allow(Some(q), NOW), "another peer is not affected");
        assert!(f.allow(Some(p), NOW + WINDOW), "a new window");
    }

    #[test]
    fn the_pair_is_written_in_its_canonical_order_with_each_amount_in_its_own_coin() {
        let mut t = trade(1, 1_799_999_000);
        let d = dto(&t).unwrap();
        assert_eq!((d.pair.as_str(), d.base.as_str(), d.base_amount.as_str(), d.quote_amount.as_str()), ("LTC-RDD", "LTC", "0.5", "90.0"));
        std::mem::swap(&mut t.coin_a, &mut t.coin_b);
        std::mem::swap(&mut t.amount_a, &mut t.amount_b);
        let d2 = dto(&t).unwrap();
        assert_eq!((d2.pair, d2.base_amount, d2.quote_amount), (d.pair, d.base_amount, d.quote_amount), "the same trade reads the same from either side");
    }
}
