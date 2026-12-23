//! Watching someone else's swap, against `MockBackend` chains: the owner's dexd is off for good as soon as its coins are
//! locked, and a watcher that holds no key brings the coins home.

use async_trait::async_trait;
use bitcoin::ScriptBuf;
use bitcoin::hashes::{Hash, sha256};
use dex_chain::address::p2pkh_script;
use dex_chain::{OutPoint, Tx, TxIn, TxOut, Txid};
use dex_spv::ChainBackend;
use dex_spv::testing::MockBackend;
use dex_store::Store;
use dex_swap::exec::*;
use dex_swap::watch::{Ended, Seen, WatchJob, Watched};
use dex_swap::*;
use dex_types::{Amount, CoinId, DexError, Network};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const T0: u32 = 1_700_000_000;
const A: u64 = 100_000;
const B: u64 = 500_000_000;

struct FakeWallet {
    who: u8,
    n: AtomicU32,
}

#[async_trait]
impl SwapWallet for FakeWallet {
    fn next_swap_index(&self) -> Result<u32, DexError> {
        Ok(self.n.fetch_add(1, Ordering::SeqCst))
    }
    fn swap_key(&self, coin: CoinId, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        Ok(Zeroizing::new(sha256::Hash::hash(format!("key/{}/{coin}/{index}", self.who).as_bytes()).to_byte_array()))
    }
    fn swap_secret(&self, _: CoinId, index: u32, id: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DexError> {
        let mut d = format!("secret/{}/{index}", self.who).into_bytes();
        d.extend_from_slice(id);
        Ok(Zeroizing::new(sha256::Hash::hash(&d).to_byte_array()))
    }
    fn new_receive_script(&self, _: CoinId) -> Result<ScriptBuf, DexError> {
        Ok(home(self.who))
    }
    fn owns(&self, _: CoinId, s: &ScriptBuf) -> bool {
        *s == home(self.who)
    }
    fn fee_per_kb(&self, _: CoinId) -> Amount {
        Amount(1000)
    }
    async fn fund(&self, coin: CoinId, script: ScriptBuf, amount: Amount) -> Result<Tx, DexError> {
        let p = dex_chain::params(coin, Network::Regtest).unwrap();
        let input = TxIn { prev: OutPoint { txid: Txid([self.who; 32]), vout: 0 }, script_sig: ScriptBuf::new(), sequence: 0xffff_fffe, witness: vec![] };
        Ok(Tx { version: p.tx_version, time: p.has_ntime().then_some(T0), inputs: vec![input], outputs: vec![TxOut { value: amount, script_pubkey: script }], lock_time: 0 })
    }
}

fn home(who: u8) -> ScriptBuf {
    p2pkh_script(&[who; 20])
}

#[derive(Clone, Default)]
struct Wire(Arc<Mutex<Vec<SwapMessage>>>);

#[async_trait]
impl SwapTransport for Wire {
    async fn send(&self, _: &[u8; 32], m: SwapMessage) {
        self.0.lock().unwrap().push(m);
    }
}

/// Stands for the search for watchers: keeps the job it was given, and lets the coins be locked when told to.
#[derive(Default)]
struct Guard {
    job: Mutex<Option<Vec<u8>>>,
    ready: AtomicBool,
}

#[async_trait]
impl SwapGuard for Guard {
    async fn cover(&self, _: &[u8; 32], job: Option<&[u8]>) -> bool {
        *self.job.lock().unwrap() = job.map(<[u8]>::to_vec);
        self.ready.load(Ordering::SeqCst)
    }
}

struct World {
    a: MockBackend,
    b: MockBackend,
    clock: Arc<AtomicU32>,
    guard: Arc<Guard>,
    maker: Swap,
    taker: Swap,
    to_maker: Wire,
    to_taker: Wire,
    _dir: std::path::PathBuf,
}

impl World {
    async fn new(name: &str) -> World {
        let dir = std::env::temp_dir().join(format!("dex-swap-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (MockBackend::new(CoinId::Ltc, T0), MockBackend::new(CoinId::Rdd, T0));
        let clock = Arc::new(AtomicU32::new(T0));
        let (to_maker, to_taker, guard) = (Wire::default(), Wire::default(), Arc::new(Guard::default()));
        let env = |who: u8, wire: &Wire, guard: Option<Arc<dyn SwapGuard>>| {
            let c = clock.clone();
            Arc::new(Env {
                store: Arc::new(Store::open(&dir.join(format!("{who}.redb"))).unwrap()),
                network: Network::Regtest,
                a: Arc::new(a.clone()),
                b: Arc::new(b.clone()),
                wallet: Arc::new(FakeWallet { who, n: AtomicU32::new(0) }),
                transport: Arc::new(wire.clone()),
                clock: Arc::new(move || c.load(Ordering::SeqCst)),
                copy_dir: None,
                guard,
            })
        };
        let taker = Swap::propose(env(2, &to_maker, Some(guard.clone())), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, A, B).await.unwrap();
        let Some(SwapMessage::Propose(p)) = to_maker.0.lock().unwrap().pop() else { panic!("no proposal") };
        let maker = Swap::accept(env(1, &to_taker, None), p, a.params().min_confirmations, b.params().min_confirmations).await.unwrap();
        World { a, b, clock, guard, maker, taker, to_maker, to_taker, _dir: dir }
    }

    fn now(&self) -> u32 {
        self.clock.load(Ordering::SeqCst)
    }

    fn pass(&self, secs: u32) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
        self.a.mine_with(secs, vec![]);
        self.b.mine_with(secs, vec![]);
    }

    async fn step(&mut self, maker: bool, taker: bool) {
        let (m, t): (Vec<_>, Vec<_>) = (std::mem::take(&mut *self.to_maker.0.lock().unwrap()), std::mem::take(&mut *self.to_taker.0.lock().unwrap()));
        if maker {
            for x in m {
                self.maker.on_message(x).await.unwrap();
            }
            self.maker.tick().await.unwrap();
        }
        if taker {
            for x in t {
                self.taker.on_message(x).await.unwrap();
            }
            self.taker.tick().await.unwrap();
        }
    }

    /// Runs until the taker's funding is signed and waits for watchers. Returns what a watcher would be given.
    async fn until_held(&mut self) -> WatchJob {
        for _ in 0..200 {
            self.step(true, true).await;
            if let Some(j) = self.guard.job.lock().unwrap().clone() {
                return WatchJob::decode(&j).unwrap();
            }
            self.pass(300);
        }
        panic!("the taker never got as far as signing: {:?}", self.taker.rec.state.phase);
    }

    /// Lets the taker lock, then it is off for good.
    async fn lock_then_off(&mut self) {
        self.guard.ready.store(true, Ordering::SeqCst);
        self.step(false, true).await;
        assert_eq!(self.b.mempool().len(), 1, "the taker's coins are on their way");
    }

    async fn holds(&self, be: &MockBackend, who: u8) -> u64 {
        be.watch(&[home(who)], 0).await.unwrap();
        be.utxos(&[home(who)]).await.unwrap().iter().filter(|u| u.confirmations > 0).map(|u| u.value.0).sum()
    }

    /// One round of the watcher, saved and loaded again as after a restart.
    async fn watch(&self, w: &mut Watched) -> Option<Ended> {
        let saved = Mutex::new(w.encode());
        let end = w.tick(&self.a, &self.b, self.now(), &|x| { *saved.lock().unwrap() = x.encode(); Ok(()) }).await.unwrap();
        *w = Watched::decode(&saved.into_inner().unwrap()).unwrap();
        end
    }
}

#[tokio::test]
async fn the_takers_coins_do_not_leave_before_the_swap_is_watched() {
    let mut w = World::new("hold").await;
    let job = w.until_held().await;
    job.check(Network::Regtest, w.now()).unwrap();
    for _ in 0..5 {
        w.pass(60);
        w.step(true, true).await;
    }
    assert!(matches!(w.taker.rec.state.phase, Phase::FundingB { tx: Some(_) }));
    assert_eq!((w.b.sends(), w.b.mempool().len()), (0, 0), "signed, but not sent");
    // nobody ever takes it on: the lock time passes and the taker has lost nothing
    for _ in 0..100 {
        w.pass(600);
        w.step(false, true).await;
    }
    assert_eq!(w.taker.rec.state.phase, Phase::Aborted);
    assert_eq!(w.b.sends(), 0);
}

#[tokio::test]
async fn what_is_handed_out_holds_no_key_and_no_secret_and_pays_only_the_owner() {
    let mut w = World::new("contents").await;
    let job = w.until_held().await;
    let bytes = job.encode();
    let holds = |s: &[u8]| bytes.windows(s.len()).any(|x| x == s);
    let wallet = |who| FakeWallet { who, n: AtomicU32::new(0) };
    for who in [1, 2] {
        for coin in [CoinId::Ltc, CoinId::Rdd] {
            assert!(!holds(&wallet(who).swap_key(coin, 0).unwrap()[..]));
        }
    }
    assert!(!holds(&wallet(1).swap_secret(CoinId::Ltc, 0, &w.taker.id()).unwrap()[..]));
    assert!(bytes.len() < 6000, "{}", bytes.len());
    assert_eq!((job.claims.len(), job.refunds.len()), (4, 4));
    let mut last = 0;
    for (list, coin, value) in [(&job.claims, CoinId::Ltc, A), (&job.refunds, CoinId::Rdd, B)] {
        for s in list {
            let t = Tx::deserialize(&s.tx, dex_chain::params(coin, Network::Regtest).unwrap()).unwrap();
            assert_eq!((t.outputs.len(), &t.outputs[0].script_pubkey), (1, &home(2)));
            let fee = value - t.outputs[0].value.0;
            assert!(fee > last && fee * 10 <= value, "each dearer than the last, none above a tenth: {fee}");
            last = fee;
        }
        last = 0;
    }
}

#[tokio::test]
async fn a_watcher_claims_for_an_owner_who_never_comes_back() {
    let mut w = World::new("claim").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    assert_eq!(seen.look(&w.a, &w.b).await.unwrap(), Seen::Locked);
    w.lock_then_off().await;
    let mut end = None;
    for _ in 0..400 {
        w.pass(300);
        w.step(true, false).await;
        end = w.watch(&mut seen).await;
        if end.is_some() {
            break;
        }
    }
    assert_eq!(end, Some(Ended::Claimed));
    assert_eq!(w.maker.rec.state.phase, Phase::Completed);
    assert!(w.holds(&w.a, 2).await >= A * 9 / 10, "the owner has the maker's coins");
    // the owner comes back much later, sees it done, and does not take its coins twice
    w.step(false, true).await;
    w.step(false, true).await;
    assert_eq!(w.taker.rec.state.phase, Phase::Completed, "{:?}", w.taker.rec.state.reason);
}

#[tokio::test]
async fn a_watcher_refunds_when_the_maker_waits_to_take_both_coins() {
    // the maker sits still until its own refund time, meaning to refund A and then claim B with the secret
    let mut w = World::new("refund").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    w.lock_then_off().await;
    let t1 = w.taker.rec.state.terms.as_ref().unwrap().t1;
    let mut end = None;
    while end.is_none() && w.now() < t1 {
        w.pass(1800);
        end = w.watch(&mut seen).await;
    }
    assert_eq!(end, Some(Ended::Refunded), "well before the maker could refund");
    assert!(w.holds(&w.b, 2).await >= B * 9 / 10, "the owner has its own coins back");
}

#[tokio::test]
async fn a_claim_that_does_not_confirm_is_raised_and_nothing_is_called_done_before_it_is_deep() {
    let mut w = World::new("raise").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    w.lock_then_off().await;
    while w.maker.rec.state.phase != Phase::Completed {
        w.pass(300);
        w.step(true, false).await;
    }
    // the network loses everything we send
    w.a.drop_broadcasts(true);
    let before = w.a.sends();
    for _ in 0..12 {
        assert_eq!(w.watch(&mut seen).await, None);
        w.pass(600);
    }
    assert!(w.a.sends() > before + 5, "it keeps sending");
    w.a.drop_broadcasts(false);
    assert_eq!(w.watch(&mut seen).await, None);
    let id = w.a.mempool()[0];
    let dearest = Tx::deserialize(&seen.job.claims[3].tx, w.a.params()).unwrap().outputs[0].value;
    w.a.mine(1);
    assert_eq!(w.watch(&mut seen).await, None, "one block is not enough");
    assert_eq!(w.holds(&w.a, 2).await, dearest.0, "the fee went all the way up");
    // that block is replaced by one without the claim: the watcher sends it again
    w.a.reorg(1, 2, &[id]);
    assert_eq!(w.holds(&w.a, 2).await, 0);
    let mut end = None;
    for _ in 0..60 {
        w.pass(300);
        end = w.watch(&mut seen).await;
        if end.is_some() {
            break;
        }
    }
    assert_eq!(end, Some(Ended::Claimed));
    assert_eq!(w.holds(&w.a, 2).await, dearest.0);
}

#[tokio::test]
async fn the_owners_own_dexd_goes_first() {
    let mut w = World::new("owner").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    w.lock_then_off().await;
    let mut end = None;
    for _ in 0..400 {
        w.pass(100);
        w.step(true, true).await;
        end = w.watch(&mut seen).await;
        if end.is_some() {
            break;
        }
    }
    assert_eq!(end, Some(Ended::Claimed));
    // only the owner's own first version, at the normal fee, was ever needed
    assert_eq!(w.holds(&w.a, 2).await, A - 400);
}

#[tokio::test]
async fn nothing_is_sent_if_it_cannot_be_saved_first() {
    let mut w = World::new("nosave").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    w.lock_then_off().await;
    while w.maker.rec.state.phase != Phase::Completed {
        w.pass(300);
        w.step(true, false).await;
    }
    w.pass(3600);
    let before = w.a.sends();
    for _ in 0..3 {
        let full = |_: &Watched| Err(DexError::new(dex_types::ErrorCode::Storage, "disk full"));
        assert!(seen.tick(&w.a, &w.b, w.now(), &full).await.is_err() || w.a.sends() == before);
        w.pass(1000);
    }
    assert_eq!(w.a.sends(), before);
}

#[tokio::test]
async fn an_owner_who_never_locks_is_let_go() {
    let mut w = World::new("never").await;
    let mut seen = Watched::new(w.until_held().await, w.now());
    let t1 = w.taker.rec.state.terms.as_ref().unwrap().t1;
    while w.now() <= t1 {
        assert_eq!(w.watch(&mut seen).await, None);
        w.pass(7200);
    }
    // blocks not read yet: seeing nothing proves nothing
    w.b.set_behind(true);
    assert_eq!(w.watch(&mut seen).await, None);
    w.b.set_behind(false);
    assert_eq!(w.watch(&mut seen).await, Some(Ended::NeverLocked));
}

#[tokio::test]
async fn jobs_that_were_tampered_with_or_do_not_exist_are_refused() {
    let mut w = World::new("bad").await;
    let good = w.until_held().await;
    let now = w.now();
    good.check(Network::Regtest, now).unwrap();
    let bad = |f: &dyn Fn(&mut WatchJob)| {
        let mut j = good.clone();
        f(&mut j);
        j.check(Network::Regtest, now)
    };
    let p = w.a.params();
    // paying someone else, taking other coins, another amount
    let redirect = |j: &mut WatchJob| {
        let mut t = Tx::deserialize(&j.claims[1].tx, p).unwrap();
        t.outputs[0].script_pubkey = home(9);
        j.claims[1].tx = t.serialize(p);
    };
    assert!(bad(&redirect).is_err());
    assert!(bad(&|j| j.txid_a[0] ^= 1).is_err());
    assert!(bad(&|j| j.txid_a.truncate(5)).is_err());
    assert!(bad(&|j| j.claims.clear()).is_err());
    assert!(bad(&|j| j.claims = vec![j.claims[0].clone(); 9]).is_err());
    assert!(bad(&|j| std::mem::swap(&mut j.claims, &mut j.refunds)).is_err());
    assert!(bad(&|j| j.redeem_a = j.redeem_b.clone()).is_err());
    assert!(bad(&|j| j.redeem_b.push(0)).is_err());
    assert!(bad(&|j| j.coin_b = j.coin_a).is_err());
    assert!(bad(&|j| j.version = 2).is_err());
    assert!(good.check(Network::Mainnet, now).is_err());
    assert!(good.check(Network::Regtest, now - 30 * 24 * 3600).is_err(), "too far ahead");
    assert!(good.check(Network::Regtest, now + 30 * 24 * 3600).is_err(), "long over");
    assert!(WatchJob::decode(&vec![0; 30_000]).is_err());
    // a contract nobody paid
    let empty = MockBackend::new(CoinId::Ltc, T0);
    assert_eq!(Watched::new(good.clone(), now).look(&empty, &w.b).await.unwrap(), Seen::NotYet);
    // an old copy sent again changes nothing; a new refund is added
    let mut seen = Watched::new(good.clone(), now);
    assert!(!seen.merge(&good));
    let mut old = good.clone();
    let newest = old.refunds.pop().unwrap();
    let mut seen = Watched::new(old.clone(), now);
    assert!(seen.merge(&good) && seen.job.refunds.contains(&newest));
    assert!(!seen.merge(&old) && seen.job.refunds.len() == 4);
    assert_eq!(old.key(), good.key());
}
