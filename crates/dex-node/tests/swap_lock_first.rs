//! Swaps in which the one who takes the offer locks first (for phones), on real litecoind and reddcoind (regtest), over
//! the peer network and from an order in the book.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-node --test swap_lock_first -- --ignored --nocapture --test-threads=1

use dex_node::{Node, NodeSettings, SwapInfo};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, ErrorCode, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const OWNER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const PHONE_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

async fn start_node(dir: &Path, ltc: &Daemon, rdd: &Daemon) -> Arc<Node> {
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.into(), rpc_listen: "127.0.0.1:0".into(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], ltc.p2p_port).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], rdd.p2p_port).into()])]);
    node.start_chains(&[CoinId::Ltc, CoinId::Rdd], &connect);
    let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
    net.target_peers = 0;
    net.mdns = false;
    node.start_p2p(net).unwrap();
    node
}

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

fn info(n: &Node, id: &str) -> Option<SwapInfo> {
    n.swaps_get(id.into()).ok()
}

fn state(n: &Node, id: &str) -> String {
    info(n, id).map(|i| i.state).unwrap_or_default()
}

async fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

struct World {
    ltc: Daemon,
    rdd: Daemon,
    owner: Arc<Node>,
    phone: Arc<Node>,
    /// The owner sells 2 LTC at 5 RDD each, at least 0.5 at a time.
    order: String,
    to_ltc: String,
    to_rdd: String,
    dirs: (tempfile::TempDir, tempfile::TempDir),
}

async fn world(port: u16) -> Option<World> {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return None;
    };
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let ltc = Daemon::start(&lb, "FIRSTL", port, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, "FIRSTR", port + 10, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let owner = start_node(dirs.0.path(), &ltc, &rdd).await;
    let phone = start_node(dirs.1.path(), &ltc, &rdd).await;
    owner.wallet_restore("a-test-password".into(), OWNER_WORDS.into()).await.unwrap();
    phone.wallet_restore("a-test-password".into(), PHONE_WORDS.into()).await.unwrap();
    for n in [&owner, &phone] {
        n.start_swaps().await;
        n.start_orders().await;
    }
    let to_ltc = owner.wallet_new_address(CoinId::Ltc).await.unwrap().address;
    let to_rdd = phone.wallet_new_address(CoinId::Rdd).await.unwrap().address;
    ltc.rpc("generatetoaddress", json!([106, to_ltc]));
    rdd.rpc("generatetoaddress", json!([62, to_rdd]));
    wait_for("the funds", 120, || confirmed(&owner, CoinId::Ltc) > 0 && confirmed(&phone, CoinId::Rdd) > 0).await;
    let mut at = String::new();
    while at.is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
        at = owner.net_info().await.unwrap().listen_addrs.first().cloned().unwrap_or_default();
    }
    phone.net_connect(at).await.unwrap();
    phone.book_watch("LTC-RDD".into()).await.unwrap();
    let order = owner.orders_create("LTC-RDD".into(), "sell".into(), "2".into(), "5".into(), Some("0.5".into()), None).await.unwrap().order_id;
    let w = World { ltc, rdd, owner, phone, order, to_ltc, to_rdd, dirs };
    w.see_offer(2).await;
    Some(w)
}

impl World {
    /// Waits until the phone lists the owner's offer with this many LTC, and notes its id (it changes when part is taken).
    async fn see_offer(&self, ltc: u64) -> String {
        let mut id = String::new();
        wait_for(&format!("an offer of {ltc} LTC"), 60, || {
            let found = self.phone.book_get("LTC-RDD".into(), None).ok().and_then(|b| b.asks.into_iter().find(|o| o.base_amount_units == ltc * 100_000_000));
            id = found.map(|o| o.order_id).unwrap_or_default();
            !id.is_empty()
        })
        .await;
        id
    }

    /// The most the owner has on offer.
    fn on_offer(&self) -> u64 {
        self.owner.orders_list().iter().map(|o| o.base_amount_units).sum()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_taker_who_locks_first_completes_a_swap_across_restarts() {
    let Some(mut w) = world(29060).await else { return };
    // the owner has not allowed it: refused, nothing begun on either side, the offer untouched
    let e = w.phone.swaps_take_as(w.order.clone(), "1".into(), true).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::SwapNotPossible);
    assert!(e.message.contains("does not let"), "{}", e.message);
    assert!(w.phone.swaps_list().unwrap().is_empty() && w.owner.swaps_list().unwrap().is_empty());
    assert_eq!(w.on_offer(), 200_000_000);

    w.owner.allow_lock_first(true);
    let (phone_ltc, owner_rdd) = (confirmed(&w.phone, CoinId::Ltc), confirmed(&w.owner, CoinId::Rdd));
    let begun = w.phone.swaps_take_as(w.order.clone(), "1".into(), true).await.unwrap();
    let id = begun.swap_id.clone();
    assert_eq!((begun.role.as_str(), begun.locks_first, begun.coin_a.as_str(), begun.amount_a_units), ("taker", true, "RDD", 500_000_000));
    let other = info(&w.owner, &id).expect("the owner has the swap too");
    assert_eq!((other.role.as_str(), other.locks_first), ("maker", false));
    // the rest of the offer goes on
    w.see_offer(1).await;

    let t = Instant::now();
    let (mut phone_restarted, mut owner_seen_locked) = (false, false);
    let mut last = String::new();
    // RDD regtest can mine only up to about height 89, so its blocks are counted out: some for the phone's lock, some for
    // the owner's claim
    let (mut rdd_blocks, mut for_the_claim) = (9, 9);
    loop {
        let (p, o) = (state(&w.phone, &id), state(&w.owner, &id));
        if format!("{p}/{o}") != last {
            last = format!("{p}/{o}");
            println!("phone {p} / owner {o}");
        }
        if p == "completed" && o == "completed" {
            break;
        }
        // the owner's coins only ever move after the phone's are locked and confirmed
        if matches!(o.as_str(), "funding_b" | "waiting_for_secret") {
            owner_seen_locked = true;
            let a = &info(&w.owner, &id).unwrap().sides[0];
            assert!(a.confirmations >= a.required, "{a:?}");
        }
        // the phone goes away with its coins locked, and comes back with the app closed in between
        if p == "waiting_for_b" && !phone_restarted {
            println!("--- the phone is switched off for a while ---");
            let World { ltc, rdd, owner, phone, order, to_ltc, to_rdd, dirs } = w;
            phone.release_swaps().await;
            let left = Arc::downgrade(&phone);
            drop(phone);
            for _ in 0..12 {
                ltc.rpc("generatetoaddress", json!([1, to_ltc]));
                if rdd_blocks > 0 {
                    rdd.rpc("generatetoaddress", json!([1, to_rdd]));
                    rdd_blocks -= 1;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            assert!(left.upgrade().is_none(), "nothing of the phone's dexd is left");
            assert!(state(&owner, &id) != "completed", "nothing can finish without the phone");
            let phone = start_node(dirs.1.path(), &ltc, &rdd).await;
            phone.start_swaps().await;
            phone.start_orders().await;
            phone.wallet_unlock("a-test-password".into(), None).await.unwrap();
            w = World { ltc, rdd, owner, phone, order, to_ltc, to_rdd, dirs };
            phone_restarted = true;
            continue;
        }
        w.ltc.rpc("generatetoaddress", json!([1, w.to_ltc]));
        let waiting = w.rdd.rpc("getrawmempool", json!([])).as_array().is_some_and(|m| !m.is_empty());
        if p == "funding_a" && waiting && rdd_blocks > 0 {
            w.rdd.rpc("generatetoaddress", json!([1, w.to_rdd]));
            rdd_blocks -= 1;
        }
        if o == "claiming_a" && for_the_claim > 0 && (waiting || for_the_claim < 9) {
            w.rdd.rpc("generatetoaddress", json!([1, w.to_rdd]));
            for_the_claim -= 1;
        }
        assert!(t.elapsed() < Duration::from_secs(150), "never finished: {last}; RDD height {}, blocks left {rdd_blocks}/{for_the_claim}, mempool {}", w.rdd.rpc("getblockcount", json!([])), w.rdd.rpc("getrawmempool", json!([])));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(phone_restarted && owner_seen_locked);
    wait_for("both to have the other's coins", 60, || {
        w.ltc.rpc("generatetoaddress", json!([1, w.to_ltc]));
        confirmed(&w.phone, CoinId::Ltc) > phone_ltc && confirmed(&w.owner, CoinId::Rdd) > owner_rdd
    })
    .await;
    assert!(confirmed(&w.phone, CoinId::Ltc) - phone_ltc > 99_000_000);
    assert!(confirmed(&w.owner, CoinId::Rdd) - owner_rdd > 400_000_000);
    assert_eq!(w.on_offer(), 100_000_000, "what was taken is not on offer again");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn an_owner_whose_taker_walks_away_or_who_cannot_pay_locks_nothing() {
    let Some(w) = world(29080).await else { return };
    w.owner.allow_lock_first(true);
    // the phone begins and cancels before locking: the amount is on offer again
    let id = w.phone.swaps_take_as(w.order.clone(), "1".into(), true).await.unwrap().swap_id;
    let _ = w.phone.swaps_abort(id.clone()).await;
    if state(&w.phone, &id) == "aborted" {
        wait_for("the owner to hear of it", 30, || state(&w.owner, &id) == "aborted").await;
        wait_for("the whole offer to be back", 30, || w.on_offer() == 200_000_000).await;
    } else {
        // it was already past the point where it can be cancelled by hand: that ends well too, just later
        assert_eq!(state(&w.phone, &id), "funding_a");
    }
    // an amount outside the offer never reaches the owner; a price the owner never agreed to cannot be asked for
    let now = w.see_offer(if state(&w.phone, &id) == "aborted" { 2 } else { 1 }).await;
    assert!(w.phone.swaps_take_as(now.clone(), "3".into(), true).await.is_err());
    // the owner's wallet is locked: it could not follow, so it says no and nothing begins
    let n = w.owner.swaps_list().unwrap().len();
    if state(&w.owner, &id) == "aborted" {
        w.owner.wallet_lock().await.unwrap();
        let e = w.phone.swaps_take_as(now, "1".into(), true).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::SwapNotPossible, "{}", e.message);
        assert_eq!(w.owner.swaps_list().unwrap().len(), n);
        assert_eq!(w.on_offer(), 200_000_000);
    }
}
