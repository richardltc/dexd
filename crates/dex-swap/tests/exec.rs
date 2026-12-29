//! The executor against `MockBackend` chains, a fake wallet and a real redb file. The important test kills and
//! restarts both parties before every single step: a swap must finish from what was saved on disk alone.

use async_trait::async_trait;
use bitcoin::ScriptBuf;
use bitcoin::hashes::{Hash, sha256};
use dex_chain::address::p2pkh_script;
use dex_chain::{OutPoint, Tx, TxIn, TxOut, Txid};
use dex_spv::ChainBackend;
use dex_spv::testing::MockBackend;
use dex_store::Store;
use dex_swap::exec::*;
use dex_swap::*;
use dex_types::{Amount, CoinId, DexError, ErrorCode, Network};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const T0: u32 = 1_700_000_000;
const AMOUNT_A: u64 = 100_000;
const AMOUNT_B: u64 = 500_000;

struct FakeWallet {
    /// A locked wallet refuses everything that needs a key, as the real one does.
    locked: AtomicBool,
    who: u8,
    counter: AtomicU32,
    fund_nonce: AtomicU64,
    balance: AtomicU64,
    /// Fresh addresses handed out to swaps.
    handed_out: AtomicU32,
    /// Fundings carry a change output back to `change_script`.
    with_change: AtomicBool,
}

impl FakeWallet {
    fn new(who: u8) -> FakeWallet {
        FakeWallet { locked: AtomicBool::new(false), who, counter: AtomicU32::new(0), fund_nonce: AtomicU64::new(1), balance: AtomicU64::new(10_000_000), handed_out: AtomicU32::new(0), with_change: AtomicBool::new(false) }
    }
    fn change_script(&self) -> ScriptBuf {
        p2pkh_script(&[self.who | 0x80; 20])
    }
    fn check(&self) -> Result<(), DexError> {
        if self.locked.load(Ordering::SeqCst) { Err(DexError::new(ErrorCode::WalletLocked, "the wallet is locked")) } else { Ok(()) }
    }
    fn derive(&self, tag: &str, coin: CoinId, index: u32, extra: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut data = format!("{tag}/{}/{}/{index}/", self.who, coin.ticker()).into_bytes();
        data.extend_from_slice(extra);
        Zeroizing::new(sha256::Hash::hash(&data).to_byte_array())
    }
}

#[async_trait]
impl SwapWallet for FakeWallet {
    fn next_swap_index(&self) -> Result<u32, DexError> {
        Ok(self.counter.fetch_add(1, Ordering::SeqCst))
    }
    fn swap_key(&self, coin: CoinId, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.check()?;
        Ok(self.derive("key", coin, index, &[]))
    }
    fn swap_secret(&self, coin: CoinId, index: u32, swap_id: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DexError> {
        self.check()?;
        Ok(self.derive("secret", coin, index, swap_id))
    }
    fn new_receive_script(&self, _coin: CoinId) -> Result<ScriptBuf, DexError> {
        self.check()?;
        self.handed_out.fetch_add(1, Ordering::SeqCst);
        Ok(p2pkh_script(&[self.who; 20]))
    }
    fn owns(&self, _coin: CoinId, script: &ScriptBuf) -> bool {
        *script == p2pkh_script(&[self.who; 20]) || *script == self.change_script()
    }
    fn fee_per_kb(&self, _coin: CoinId) -> Amount {
        Amount(1000)
    }
    async fn fund(&self, coin: CoinId, script: ScriptBuf, amount: Amount) -> Result<Tx, DexError> {
        self.check()?;
        if self.balance.load(Ordering::SeqCst) < amount.0 {
            return Err(DexError::new(ErrorCode::InsufficientFunds, "not enough coins"));
        }
        let p = dex_chain::params(coin, Network::Regtest).unwrap();
        let n = self.fund_nonce.fetch_add(1, Ordering::SeqCst);
        let mut txid = [0u8; 32];
        txid[..8].copy_from_slice(&n.to_le_bytes());
        txid[31] = self.who;
        let mut outputs = vec![TxOut { value: amount, script_pubkey: script }];
        if self.with_change.load(Ordering::SeqCst) {
            outputs.push(TxOut { value: Amount(12_345), script_pubkey: self.change_script() });
        }
        Ok(Tx {
            version: p.tx_version,
            time: p.has_ntime().then_some(T0),
            inputs: vec![TxIn { prev: OutPoint { txid: Txid(txid), vout: 0 }, script_sig: ScriptBuf::new(), sequence: 0xffff_fffe, witness: vec![] }],
            outputs,
            lock_time: 0,
        })
    }
}

#[derive(Default, Clone)]
struct Inbox(Arc<Mutex<Vec<SwapMessage>>>);

struct Wire(Inbox);

#[async_trait]
impl SwapTransport for Wire {
    async fn send(&self, _id: &[u8; 32], msg: SwapMessage) {
        self.0.0.lock().unwrap().push(msg);
    }
}

struct World {
    a: MockBackend,
    b: MockBackend,
    clock: Arc<AtomicU32>,
    maker: Arc<Env>,
    taker: Arc<Env>,
    maker_inbox: Inbox,
    taker_inbox: Inbox,
    wallets: [Arc<FakeWallet>; 2],
    dir: std::path::PathBuf,
}

fn env(dir: &std::path::Path, who: u8, wallet: Arc<FakeWallet>, a: &MockBackend, b: &MockBackend, clock: &Arc<AtomicU32>, to: Inbox) -> Arc<Env> {
    let c = clock.clone();
    Arc::new(Env {
        store: Arc::new(Store::open(&dir.join(format!("p{who}.redb"))).unwrap()),
        network: Network::Regtest,
        a: Arc::new(a.clone()),
        b: Arc::new(b.clone()),
        wallet,
        transport: Arc::new(Wire(to)),
        clock: Arc::new(move || c.load(Ordering::SeqCst)),
        copy_dir: Some(dir.join(format!("copies{who}"))),
        guard: None,
    })
}

fn world(name: &str) -> World {
    let dir = std::env::temp_dir().join(format!("dex-swap-exec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (MockBackend::new(CoinId::Ltc, T0), MockBackend::new(CoinId::Rdd, T0));
    let clock = Arc::new(AtomicU32::new(T0));
    let (maker_inbox, taker_inbox) = (Inbox::default(), Inbox::default());
    // the maker's messages go to the taker's inbox and the other way round
    let wallets = [Arc::new(FakeWallet::new(1)), Arc::new(FakeWallet::new(2))];
    let maker = env(&dir, 1, wallets[0].clone(), &a, &b, &clock, taker_inbox.clone());
    let taker = env(&dir, 2, wallets[1].clone(), &a, &b, &clock, maker_inbox.clone());
    World { a, b, clock, maker, taker, maker_inbox, taker_inbox, wallets, dir }
}

impl World {
    /// Both chains move 5 minutes, with one block each.
    fn pass(&self, secs: u32) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
        self.a.mine_with(secs, vec![]);
        self.b.mine_with(secs, vec![]);
    }
}

fn drain(i: &Inbox) -> Vec<SwapMessage> {
    std::mem::take(&mut *i.0.lock().unwrap())
}

/// Runs the swap. When `restart` is set, both parties are rebuilt from disk before every step.
/// `taker_alive_until` stops the taker after that many steps (it has vanished).
async fn run(w: &World, restart: bool, steps: u32, taker_alive_until: u32) -> (Swap, Swap) {
    run_locking(w, restart, steps, taker_alive_until, |_, _| false).await
}

/// Like `run`, and both wallets lock for good as soon as `lock_when(maker, taker)` holds.
async fn run_locking(w: &World, restart: bool, steps: u32, taker_alive_until: u32, lock_when: impl Fn(&Swap, &Swap) -> bool) -> (Swap, Swap) {
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let propose = drain(&w.maker_inbox);
    let SwapMessage::Propose(p) = propose[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    for step in 0..steps {
        if restart {
            maker = Swap::load(&w.maker, &maker.id()).unwrap().expect("saved");
            taker = Swap::load(&w.taker, &taker.id()).unwrap().expect("saved");
        }
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        let alive = step < taker_alive_until;
        if alive {
            for m in drain(&w.taker_inbox) {
                taker.on_message(m).await.unwrap();
            }
        } else {
            drain(&w.taker_inbox);
        }
        maker.tick().await.unwrap();
        if alive {
            taker.tick().await.unwrap();
        }
        if maker.rec.state.phase.is_final() && taker.rec.state.phase.is_final() {
            break;
        }
        if lock_when(&maker, &taker) {
            for x in &w.wallets {
                x.locked.store(true, Ordering::SeqCst);
            }
        }
        w.pass(300);
    }
    (maker, taker)
}

#[tokio::test]
async fn happy_path_completes_and_the_coins_arrive() {
    let w = world("happy");
    let (maker, taker) = run(&w, false, 2000, u32::MAX).await;
    assert_eq!(maker.rec.state.phase, Phase::Completed, "{:?}", maker.rec.state.reason);
    assert_eq!(taker.rec.state.phase, Phase::Completed, "{:?}", taker.rec.state.reason);
    assert_eq!((w.a.held(), w.b.held()), (0, 0), "a finished swap lets go of its contracts");
    // the maker's claim of B pays the maker's address, the taker's claim of A pays the taker's
    let paid_to = |be: &MockBackend, who: u8| {
        let be = be.clone();
        async move {
            be.watch(&[p2pkh_script(&[who; 20])], 0).await.unwrap();
            be.utxos(&[p2pkh_script(&[who; 20])]).await.unwrap().iter().map(|u| u.value.0).sum::<u64>()
        }
    };
    assert!(paid_to(&w.b, 1).await > AMOUNT_B - 10_000, "the maker received coin B");
    assert!(paid_to(&w.a, 2).await > AMOUNT_A - 10_000, "the taker received coin A");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn a_swap_survives_a_restart_before_every_single_step() {
    let w = world("crash");
    let (maker, taker) = run(&w, true, 2000, u32::MAX).await;
    assert_eq!(maker.rec.state.phase, Phase::Completed, "{:?}", maker.rec.state.reason);
    assert_eq!(taker.rec.state.phase, Phase::Completed, "{:?}", taker.rec.state.reason);
    // the journal records the whole history and the saved state agrees with it
    let journal = w.maker.store.swap_journal(&maker.id()).unwrap();
    assert!(journal.len() >= 5);
    let text: Vec<String> = journal.iter().map(|(_, e)| String::from_utf8_lossy(e).to_string()).collect();
    assert!(text.last().unwrap().ends_with("completed"), "{text:?}");
    assert!(!text.iter().any(|t| t.contains("secret")), "the journal never holds secrets");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn a_vanished_taker_means_the_maker_gets_its_own_coins_back() {
    let w = world("refund");
    // the taker takes part in the handshake and then disappears
    let (maker, taker) = run(&w, true, 2000, 3).await;
    assert_eq!(maker.rec.state.phase, Phase::Refunded, "{:?}", maker.rec.state.reason);
    assert!(!taker.rec.state.phase.is_final() || taker.rec.state.phase == Phase::Aborted);
    w.a.watch(&[p2pkh_script(&[1; 20])], 0).await.unwrap();
    let back: u64 = w.a.utxos(&[p2pkh_script(&[1; 20])]).await.unwrap().iter().map(|u| u.value.0).sum();
    assert!(back > AMOUNT_A - 10_000, "the maker's refund arrived on chain A");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn nothing_is_locked_when_the_wallet_cannot_pay() {
    let w = world("nofunds");
    // an unfunded taker: the maker locks A, the taker cannot lock B and cancels; the maker refunds
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, u64::MAX / 2).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!() };
    let mut maker = Swap::accept(w.maker.clone(), p, 6, 30).await.unwrap();
    for _ in 0..1000 {
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        for m in drain(&w.taker_inbox) {
            taker.on_message(m).await.unwrap();
        }
        maker.tick().await.unwrap();
        taker.tick().await.unwrap();
        if maker.rec.state.phase.is_final() {
            break;
        }
        w.pass(300);
    }
    assert_eq!(taker.rec.state.phase, Phase::Aborted, "{:?}", taker.rec.state.reason);
    assert_eq!(maker.rec.state.phase, Phase::Refunded, "{:?}", maker.rec.state.reason);
    w.b.watch(&[p2pkh_script(&[2; 20])], 0).await.unwrap();
    assert!(w.b.mempool().is_empty() && w.b.utxos(&[p2pkh_script(&[2; 20])]).await.unwrap().is_empty(), "nothing of the taker was locked");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn locked_wallets_still_finish_the_swap_from_what_was_signed_ahead() {
    let w = world("locked-happy");
    // once both parties have signed their claim and refund, nobody ever unlocks again, and both restart every step
    let (maker, taker) = run_locking(&w, true, 2000, u32::MAX, |m, t| m.rec.presigned.len() == 2 && t.rec.presigned.len() == 2).await;
    assert!(w.wallets[0].locked.load(Ordering::SeqCst), "the wallets did lock mid-swap");
    assert_eq!(maker.rec.state.phase, Phase::Completed, "{:?}", maker.rec.state.reason);
    assert_eq!(taker.rec.state.phase, Phase::Completed, "{:?}", taker.rec.state.reason);
    let paid = |be: &MockBackend, who: u8| {
        let be = be.clone();
        async move {
            be.watch(&[p2pkh_script(&[who; 20])], 0).await.unwrap();
            be.utxos(&[p2pkh_script(&[who; 20])]).await.unwrap().iter().map(|u| u.value.0).sum::<u64>()
        }
    };
    assert!(paid(&w.b, 1).await > AMOUNT_B - 10_000, "the maker received coin B");
    assert!(paid(&w.a, 2).await > AMOUNT_A - 10_000, "the taker received coin A");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn a_locked_maker_is_refunded_when_the_taker_vanishes() {
    let w = world("locked-refund");
    let (maker, _taker) = run_locking(&w, true, 2000, 3, |m, _| m.rec.presigned.contains_key("refund_a")).await;
    assert!(w.wallets[0].locked.load(Ordering::SeqCst));
    assert_eq!(maker.rec.state.phase, Phase::Refunded, "{:?}", maker.rec.state.reason);
    w.a.watch(&[p2pkh_script(&[1; 20])], 0).await.unwrap();
    let back: u64 = w.a.utxos(&[p2pkh_script(&[1; 20])]).await.unwrap().iter().map(|u| u.value.0).sum();
    assert!(back > AMOUNT_A - 10_000, "the refund arrived without the wallet being unlocked");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn the_second_copy_and_export_hold_no_secret_and_the_refund_can_be_broadcast_by_hand() {
    let w = world("copy");
    // the taker vanishes: the maker ends refunded, so its record has funding and a signed refund
    let (maker, _taker) = run(&w, false, 2000, 3).await;
    assert_eq!(maker.rec.state.phase, Phase::Refunded);
    let id_hex: String = maker.id().iter().map(|b| format!("{b:02x}")).collect();
    let text = std::fs::read_to_string(w.dir.join("copies1").join(format!("{id_hex}.json"))).expect("the second copy exists");
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["phase"], "refunded");
    assert_eq!(json["role"], "maker");
    // never a secret or key
    let secret: String = w.wallets[0].swap_secret(CoinId::Ltc, 0, &maker.rec.secret_id()).unwrap().iter().map(|b| format!("{b:02x}")).collect();
    let key: String = w.wallets[0].swap_key(CoinId::Ltc, 0).unwrap().iter().map(|b| format!("{b:02x}")).collect();
    assert!(!text.contains(&secret) && !text.contains(&key), "the copy must hold no secret or key");
    // the refund transaction is whole, spends the funding output and is locked until the contract's refund time
    assert_eq!(json, export_json(&maker.rec));
    let p = dex_chain::params(CoinId::Ltc, Network::Regtest).unwrap();
    let raw = hex_to_bytes(json["a"]["signed_refund_tx"].as_str().expect("a signed refund is exported"));
    let tx = Tx::deserialize(&raw, p).unwrap();
    let funding = &json["a"]["funding"];
    assert_eq!(tx.inputs[0].prev.txid.to_string(), funding["txid"].as_str().unwrap());
    assert_eq!(u64::from(tx.lock_time), json["a"]["refund_not_before_unix"].as_u64().unwrap());
    let mode = std::fs::metadata(w.dir.join("copies1").join(format!("{id_hex}.json"))).unwrap();
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777, 0o600, "owner-only");
    let _ = mode;
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn a_refund_signed_ahead_follows_a_funding_whose_txid_changed() {
    let w = world("malleated");
    let pa = w.a.params();
    let n = (pa.min_confirmations, w.b.params().min_confirmations);
    // the maker's funding as sent never arrives: a changed copy of it (same outputs, another txid) is mined instead
    w.a.drop_broadcasts(true);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    let refund_input = |m: &Swap| Tx::deserialize(&m.rec.presigned["refund_a"].skeleton, pa).unwrap().inputs[0].prev;
    let mut real: Option<OutPoint> = None;
    for step in 0..3000 {
        // restarted from disk every step, as after a crash
        maker = Swap::load(&w.maker, &maker.id()).unwrap().expect("saved");
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        // the taker answers, then vanishes before locking anything
        if step < 3 {
            for m in drain(&w.taker_inbox) {
                taker.on_message(m).await.unwrap();
            }
            taker.tick().await.unwrap();
        }
        maker.tick().await.unwrap();
        if maker.rec.state.phase.is_final() {
            break;
        }
        if real.is_none()
            && let Phase::FundingA { tx: Some(raw) } = &maker.rec.state.phase
        {
            let sent = Tx::deserialize(raw, pa).unwrap();
            assert_eq!(refund_input(&maker).txid, sent.txid(pa), "the refund is signed for the funding as built");
            let mut changed = sent.clone();
            changed.inputs[0].script_sig = bitcoin::script::Builder::new().push_slice([7u8; 3]).into_script();
            let txid = changed.txid(pa);
            assert_ne!(txid, sent.txid(pa));
            let vout = changed.outputs.iter().position(|o| o.value.0 == AMOUNT_A).unwrap() as u32;
            real = Some(OutPoint { txid, vout });
            w.a.drop_broadcasts(false);
            w.a.mine_with(1, vec![changed]);
        }
        // once the refund signed ahead spends the real funding, nobody unlocks the wallet again
        if let Some(op) = real
            && maker.rec.presigned.contains_key("refund_a")
            && refund_input(&maker) == op
        {
            w.wallets[0].locked.store(true, Ordering::SeqCst);
        }
        w.pass(300);
    }
    let real = real.expect("the funding was built");
    assert!(w.wallets[0].locked.load(Ordering::SeqCst), "the refund was signed again for the real funding, and the wallet then locked");
    assert_eq!(maker.rec.state.phase, Phase::Refunded, "{:?}", maker.rec.state.reason);
    let spend = w.a.spend_of(&real).await.unwrap().expect("the real funding was refunded");
    assert!(spend.height.is_some(), "the refund was mined");
    w.a.watch(&[p2pkh_script(&[1; 20])], 0).await.unwrap();
    let back: u64 = w.a.utxos(&[p2pkh_script(&[1; 20])]).await.unwrap().iter().map(|u| u.value.0).sum();
    assert!(back > AMOUNT_A - 10_000, "the coins came back without the wallet being unlocked");
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn each_spend_pays_one_address_chosen_once_however_often_it_is_built() {
    let w = world("payout-once");
    // both parties restart from disk before every step: the addresses must come from the record, not be asked for again
    let (maker, taker) = run(&w, true, 2000, u32::MAX).await;
    assert_eq!((maker.rec.state.phase.clone(), taker.rec.state.phase.clone()), (Phase::Completed, Phase::Completed));
    // one address for the claim and one for the refund (these fundings have no change), each asked for once
    assert_eq!(w.wallets[0].handed_out.load(Ordering::SeqCst), 2, "maker");
    assert_eq!(w.wallets[1].handed_out.load(Ordering::SeqCst), 2, "taker");
    assert_eq!(maker.rec.payout.keys().map(String::as_str).collect::<Vec<_>>(), ["claim_b", "refund_a"]);
    assert_eq!(taker.rec.payout.keys().map(String::as_str).collect::<Vec<_>>(), ["claim_a", "refund_b"]);
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn a_refund_goes_back_to_the_fundings_own_change_address() {
    let w = world("payout-change");
    w.wallets[0].with_change.store(true, Ordering::SeqCst);
    let (maker, _taker) = run(&w, true, 2000, 3).await;
    assert_eq!(maker.rec.state.phase, Phase::Refunded, "{:?}", maker.rec.state.reason);
    let change = w.wallets[0].change_script();
    assert_eq!(maker.rec.payout.get("refund_a"), Some(&change.to_bytes()), "the refund pays the funding's change address");
    assert_eq!(w.wallets[0].handed_out.load(Ordering::SeqCst), 0, "no fresh address was used (the taker never locked, so there was nothing to claim)");
    let f = maker.rec.fund_a.clone().unwrap();
    let refund = w.a.spend_of(&OutPoint { txid: Txid(f.txid), vout: f.vout }).await.unwrap().expect("refunded");
    assert_eq!(refund.tx.outputs[0].script_pubkey, change);
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn swap_records_saved_before_payout_addresses_still_load() {
    let w = world("payout-old");
    let (maker, _taker) = run(&w, false, 2000, 3).await;
    // the record as an older dexd wrote it: no `payout` field
    let mut v: ciborium::Value = ciborium::Value::serialized(&maker.rec).unwrap();
    let ciborium::Value::Map(fields) = &mut v else { panic!("a record is a map") };
    let before = fields.len();
    fields.retain(|(k, _)| k.as_text() != Some("payout"));
    assert_eq!(fields.len(), before - 1);
    let mut bytes = vec![];
    ciborium::into_writer(&v, &mut bytes).unwrap();
    let back: Record = ciborium::from_reader(&bytes[..]).unwrap();
    assert!(back.payout.is_empty());
    assert_eq!(back.presigned, maker.rec.presigned);
    let _ = std::fs::remove_dir_all(&w.dir);
}

#[tokio::test]
async fn junk_ahead_of_the_makers_claim_does_not_hide_the_secret() {
    let w = world("mempool-junk");
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    for _ in 0..2000 {
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        for m in drain(&w.taker_inbox) {
            taker.on_message(m).await.unwrap();
        }
        maker.tick().await.unwrap();
        // the maker's claim of B has just gone out, unmined
        if let Some(f) = maker.rec.fund_b.clone() {
            let op = OutPoint { txid: Txid(f.txid), vout: f.vout };
            if w.b.spend_of(&op).await.unwrap().is_some_and(|s| s.height.is_none()) {
                // a peer announces a conflicting copy with no secret in it, and it is the one found first
                let junk = Tx { version: 1, time: None, inputs: vec![TxIn { prev: op, script_sig: bitcoin::script::Builder::new().push_slice([0u8; 32]).into_script(), sequence: 0, witness: vec![] }], outputs: vec![TxOut { value: Amount(1_000), script_pubkey: p2pkh_script(&[66; 20]) }], lock_time: 0 };
                w.b.put_first_in_mempool(junk);
                assert!(w.b.spend_of(&op).await.unwrap().unwrap().tx.inputs[0].script_sig.len() < 40, "the junk is what is found first");
                taker.tick().await.unwrap();
                assert!(matches!(taker.rec.state.phase, Phase::ClaimingA { .. }), "the taker learned the secret from the real claim, before any block: {:?}", taker.rec.state.phase);
                let _ = std::fs::remove_dir_all(&w.dir);
                return;
            }
        }
        taker.tick().await.unwrap();
        w.pass(300);
    }
    panic!("the maker never claimed");
}

/// The taker's dexd goes away just after sending its funding (a laptop lid closing) and comes back once the maker has
/// claimed it. It never saw the funding unspent, and must still find the claim, read the secret and take the maker's coins.
#[tokio::test]
async fn a_taker_offline_while_its_funding_is_claimed_still_gets_the_makers_coins() {
    offline_taker("offline-claim", 0).await;
}

/// The same, but it comes back days later, past the point where a funding that never appeared is given up on, while its
/// light client is still reading blocks. Seeing nothing yet must not end the swap.
#[tokio::test]
async fn a_taker_back_after_days_does_not_give_up_before_the_blocks_are_read() {
    offline_taker("offline-days", 3 * 86_400).await;
}

async fn offline_taker(name: &str, away: u32) {
    let w = world(name);
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    let mut gone = false;
    for _ in 0..200 {
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        if !gone {
            for m in drain(&w.taker_inbox) {
                taker.on_message(m).await.unwrap();
            }
            taker.tick().await.unwrap();
            gone = taker.rec.state.phase.name() == "funding_b" && taker.rec.state.broadcast_started;
        }
        maker.tick().await.unwrap();
        if maker.rec.state.phase.is_final() {
            break;
        }
        w.pass(300);
    }
    assert!(gone, "the taker sent its funding");
    assert_eq!(maker.rec.state.phase.name(), "completed", "the maker claimed while the taker was away");
    // the taker comes back, well before the maker's refund time
    let mut taker = Swap::load(&w.taker, &taker.id()).unwrap().expect("saved");
    if away > 0 {
        w.pass(away);
        w.a.set_behind(true);
        w.b.set_behind(true);
        for _ in 0..5 {
            taker.tick().await.unwrap();
            assert!(!taker.rec.state.phase.is_final(), "gave up while still reading blocks: {:?}", taker.rec.state.reason);
            w.pass(300);
        }
        w.a.set_behind(false);
        w.b.set_behind(false);
    }
    for _ in 0..40 {
        taker.tick().await.unwrap();
        if taker.rec.state.phase.is_final() {
            break;
        }
        w.pass(300);
    }
    assert_eq!(taker.rec.state.phase.name(), "completed", "{:?}", taker.rec.state.reason);
}

/// A maker claims the taker's coins and sends a few pennies to the same contract, hoping the taker watches those
/// instead and never reads the secret from the claim.
#[tokio::test]
async fn pennies_sent_to_the_contract_do_not_hide_the_makers_claim() {
    let w = world("pennies");
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    let mut sent = false;
    for _ in 0..200 {
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        for m in drain(&w.taker_inbox) {
            taker.on_message(m).await.unwrap();
        }
        maker.tick().await.unwrap();
        // the pennies arrive with the claim, before the taker looks again
        if !sent && maker.rec.state.phase.name() == "claiming_b" && maker.rec.state.broadcast_started {
            let script = hex_to_bytes(dex_swap::exec::export_json(&maker.rec)["b"]["contract_script_pubkey"].as_str().unwrap());
            let pennies = Tx {
                version: 1,
                time: None,
                inputs: vec![TxIn { prev: OutPoint { txid: Txid([9; 32]), vout: 0 }, script_sig: ScriptBuf::new(), sequence: u32::MAX, witness: Vec::new() }],
                outputs: vec![TxOut { value: Amount(1_000), script_pubkey: ScriptBuf::from_bytes(script) }],
                lock_time: 0,
            };
            w.b.mine_with(300, vec![pennies]);
            sent = true;
        }
        taker.tick().await.unwrap();
        if maker.rec.state.phase.is_final() && taker.rec.state.phase.is_final() {
            break;
        }
        w.pass(300);
    }
    assert!(sent, "the maker claimed");
    assert_eq!(taker.rec.state.phase.name(), "completed", "{:?}", taker.rec.state.reason);
}

/// The maker's wallet stays locked until the taker could no longer answer: the maker must not lock coins then.
#[tokio::test]
async fn a_maker_unlocked_too_late_does_not_lock_its_coins() {
    let w = world("late-maker");
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    for m in drain(&w.taker_inbox) {
        taker.on_message(m).await.unwrap();
    }
    w.wallets[0].locked.store(true, Ordering::SeqCst);
    for m in drain(&w.maker_inbox) {
        maker.on_message(m).await.unwrap();
    }
    assert_eq!(maker.rec.state.phase.name(), "funding_a");
    w.pass(7 * 3600);
    w.wallets[0].locked.store(false, Ordering::SeqCst);
    maker.tick().await.unwrap();
    assert_eq!(maker.rec.state.phase.name(), "aborted", "{:?}", maker.rec.state.reason);
    assert!(w.a.mempool().is_empty(), "nothing was sent");
}

/// Sending a transaction again goes unanswered when peers already hold it. That is not a failure to retry every few
/// seconds: the next send is due at the usual time.
#[tokio::test]
async fn an_unanswered_resend_waits_for_the_usual_time() {
    let w = world("resend");
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    // held back, so the funding is not seen yet, as on a real chain before it is mined
    w.a.delay_broadcasts(true);
    w.a.ignore_known(true);
    for m in drain(&w.taker_inbox) {
        taker.on_message(m).await.unwrap();
    }
    for m in drain(&w.maker_inbox) {
        maker.on_message(m).await.unwrap();
    }
    assert_eq!(w.a.sends(), 1, "the funding went out");
    // unmined, ten minutes later: sent once more, unanswered
    w.clock.fetch_add(601, Ordering::SeqCst);
    maker.tick().await.unwrap();
    assert_eq!(w.a.sends(), 2);
    for _ in 0..5 {
        w.clock.fetch_add(5, Ordering::SeqCst);
        maker.tick().await.unwrap();
    }
    assert_eq!(w.a.sends(), 2, "not again every few seconds");
}

/// Whoever locks first has no connection from the moment it wants to claim, for `away` seconds. The other side stays on.
async fn claim_without_a_connection(name: &str, away: u32) -> (World, Swap, Swap) {
    let w = world(name);
    let n = (w.a.params().min_confirmations, w.b.params().min_confirmations);
    let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!("expected a proposal") };
    let mut maker = Swap::accept(w.maker.clone(), p, n.0, n.1).await.unwrap();
    let mut cut_off_at = None;
    for _ in 0..6000 {
        for m in drain(&w.maker_inbox) {
            maker.on_message(m).await.unwrap();
        }
        for m in drain(&w.taker_inbox) {
            taker.on_message(m).await.unwrap();
        }
        let now = w.clock.load(Ordering::SeqCst);
        if cut_off_at.is_none() && matches!(taker.rec.state.phase, Phase::WaitingForSecret) {
            cut_off_at = Some(now);
        }
        // the chain is shared by both in this test, so the connection is cut only while the first locker acts
        let cut = cut_off_at.is_some_and(|t| now < t + away);
        for c in [&w.a, &w.b] {
            c.set_peers(if cut { 0 } else { 8 });
        }
        maker.tick().await.unwrap();
        for c in [&w.a, &w.b] {
            c.set_peers(8);
        }
        taker.tick().await.unwrap();
        if maker.rec.state.phase.is_final() && taker.rec.state.phase.is_final() {
            break;
        }
        w.pass(300);
    }
    assert!(cut_off_at.is_some());
    (w, maker, taker)
}

#[tokio::test]
async fn a_claim_that_never_left_the_device_does_not_cost_the_first_locker_its_coins() {
    // back in time, back too late to claim safely, back after the other side has its coins again
    for (name, hours, end) in [("cut1", 1, Phase::Completed), ("cut10", 10, Phase::Refunded), ("cut11", 11, Phase::Refunded), ("cut20", 20, Phase::Refunded), ("cut80", 80, Phase::Refunded)] {
        let (w, maker, taker) = claim_without_a_connection(name, hours * 3600).await;
        assert_eq!((&maker.rec.state.phase, &taker.rec.state.phase), (&end, &end), "{hours} h without a connection: {:?} / {:?}", maker.rec.state.reason, taker.rec.state.reason);
        let _ = std::fs::remove_dir_all(&w.dir);
    }
}

/// A dishonest first locker claims B itself, in a form the contract allows but dexd never makes. The other side must read
/// the secret from it all the same and get coin A.
#[tokio::test]
async fn a_claim_in_an_unusual_form_does_not_cost_the_second_locker_its_coins() {
    // OP_2, OP_16, OP_1NEGATE, a pushed byte; and items the contract never looks at in front (only a miner can do that)
    for (n, (front, selector)) in [(&[][..], &[0x52][..]), (&[], &[0x60]), (&[], &[0x4f]), (&[], &[0x01, 0x20]), (&[0x51, 0x00, 0x02, 0xaa, 0xbb], &[0x51])].into_iter().enumerate() {
        let w = world(&format!("unusual{n}"));
        let mut taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
        let SwapMessage::Propose(prop) = drain(&w.maker_inbox)[0].clone() else { panic!() };
        let mut maker = Swap::accept(w.maker.clone(), prop.clone(), w.a.params().min_confirmations, w.b.params().min_confirmations).await.unwrap();
        let mut claimed = false;
        for _ in 0..2000 {
            for m in drain(&w.maker_inbox) {
                maker.on_message(m).await.unwrap();
            }
            for m in drain(&w.taker_inbox) {
                taker.on_message(m).await.unwrap();
            }
            taker.tick().await.unwrap();
            if !claimed && taker.rec.state.phase == Phase::WaitingForSecret {
                let (p, t, fund) = (w.b.params(), maker.rec.state.terms.clone().unwrap(), taker.rec.fund_b.clone().unwrap());
                let pk = |k: &Key33| bitcoin::secp256k1::PublicKey::from_slice(&k.0).unwrap();
                let h = dex_chain::htlc::HtlcParams { secret_hash: t.secret_hash, recipient: pk(&t.maker_recipient_pk_b), refund: pk(&prop.taker_refund_pk_b), locktime: t.t2 };
                let key = bitcoin::secp256k1::SecretKey::from_slice(&w.wallets[0].swap_key(CoinId::Rdd, 0).unwrap()[..]).unwrap();
                let secret = w.wallets[0].swap_secret(CoinId::Ltc, 0, &maker.rec.secret_id()).unwrap();
                let at = (OutPoint { txid: Txid(fund.txid), vout: fund.vout }, Amount(fund.value));
                let mut claim = dex_chain::htlc::build_claim(p, at, &h, &secret, &key, &p2pkh_script(&[1; 20]), Amount(1000), T0, Default::default()).unwrap();
                let mut bytes = front.to_vec();
                bytes.extend(claim.inputs[0].script_sig.to_bytes());
                let sel = bytes.len() - dex_chain::htlc::redeem_script(&h).len() - 3;
                bytes.splice(sel..=sel, selector.iter().copied());
                claim.inputs[0].script_sig = ScriptBuf::from_bytes(bytes);
                w.b.broadcast(&claim).await.unwrap();
                claimed = true;
            } else if !claimed {
                maker.tick().await.unwrap();
            }
            if taker.rec.state.phase.is_final() {
                break;
            }
            w.pass(300);
        }
        assert!(claimed);
        assert_eq!(taker.rec.state.phase, Phase::Completed, "form {n}: {:?}", taker.rec.state.reason);
        let _ = std::fs::remove_dir_all(&w.dir);
    }
}

/// A wallet restored from its words counts its swaps from the start again, and the other side chooses the swap's id. It
/// must not be able to bring an old secret back that way: it would take our coins without locking its own.
#[tokio::test]
async fn an_old_swap_id_never_brings_back_an_old_secret() {
    let w = world("again");
    let _taker = Swap::propose(w.taker.clone(), new_swap_id().unwrap(), [5; 32], CoinId::Ltc, CoinId::Rdd, AMOUNT_A, AMOUNT_B).await.unwrap();
    let SwapMessage::Propose(p) = drain(&w.maker_inbox)[0].clone() else { panic!() };
    let first = Swap::accept(w.maker.clone(), p.clone(), 6, 30).await.unwrap();
    // the same words on a new computer: a new database, the counter at zero
    let again = env(&w.dir.join("copies1"), 9, Arc::new(FakeWallet::new(1)), &w.a, &w.b, &w.clock, w.taker_inbox.clone());
    let second = Swap::accept(again, p, 6, 30).await.unwrap();
    let hash = |s: &Swap| s.rec.state.terms.as_ref().unwrap().secret_hash;
    assert_ne!(hash(&first), hash(&second));
    let _ = std::fs::remove_dir_all(&w.dir);
}

fn hex_to_bytes(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}
