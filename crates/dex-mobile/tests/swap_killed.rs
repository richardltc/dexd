//! Swaps run by the phone app's core, killed the way Android kills an app: without warning, at any moment. The "phone" is
//! a separate process that uses only what the app itself can call; the offer's owner is an ordinary dexd node. Real
//! litecoind and reddcoind, regtest.
//!
//!   LITECOIND=~/.boxwallet/litecoind REDDCOIND=~/.boxwallet/reddcoind \
//!     cargo test -p dex-mobile --test swap_killed -- --ignored --nocapture --test-threads=1

use dex_mobile::{chains, peers, swaps};
use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_testnodes::Node as Daemon;
use dex_types::{CoinId, Network};
use dex_wallet::{KdfParams, Keystore};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const OWNER_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const PHONE_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

/// Not a test: the body of the phone's process. It passes each line it is given to the core, and prints the answer.
#[test]
#[ignore = "run by the tests below"]
fn phone_process() {
    let Ok(setup) = std::env::var("DEX_TEST_PHONE") else { return };
    let setup: Value = serde_json::from_str(&setup).unwrap();
    let dir = setup["dir"].as_str().unwrap();
    let at = |k: &str| vec![([127, 0, 0, 1], setup[k].as_u64().unwrap() as u16).into()];
    peers::use_test_net(peers::TestNet { coins: HashMap::from([(CoinId::Ltc, at("ltc")), (CoinId::Rdd, at("rdd"))]), dexds: vec![setup["owner"].as_str().unwrap().into()] });
    chains::init(dir, "regtest").unwrap();
    let ahead = setup["ahead"].as_u64().unwrap() as u32;
    if ahead > 0 {
        swaps::advance_clocks(Path::new(dir), Network::Regtest, ahead).unwrap();
    }
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let answer = match line.as_str() {
            "offers" => serde_json::to_string(&chains::peer_offers().unwrap()).unwrap(),
            "background" => {
                chains::stop();
                "{}".into()
            }
            request => chains::swaps(request),
        };
        println!("\nANSWER {answer}");
    }
}

struct Phone {
    child: Child,
    input: ChildStdin,
    answers: Receiver<String>,
}

impl Phone {
    fn start(w: &World, ahead: u32) -> Phone {
        let setup = json!({ "dir": w.phone_dir.path(), "ltc": w.ltc.p2p_port, "rdd": w.rdd.p2p_port, "owner": w.owner_at, "ahead": ahead });
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["phone_process", "--exact", "--ignored", "--nocapture"])
            .env("DEX_TEST_PHONE", setup.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (tell, answers) = std::sync::mpsc::channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                if let Some(a) = line.strip_prefix("ANSWER ") {
                    let _ = tell.send(a.to_string());
                }
            }
        });
        let mut phone = Phone { input: child.stdin.take().unwrap(), child, answers };
        let r = phone.ask("wallet.use", json!({ "words": PHONE_WORDS }));
        assert_eq!(r["result"]["unlocked"], true, "{r}");
        phone
    }

    fn line(&mut self, line: &str) -> Value {
        writeln!(self.input, "{line}").unwrap();
        serde_json::from_str(&self.answers.recv_timeout(Duration::from_secs(90)).expect("the phone answers")).unwrap()
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.line(&json!({ "method": method, "params": params }).to_string())
    }

    fn state(&mut self, id: &str) -> String {
        self.ask("swaps.get", json!({ "swap_id": id }))["result"]["state"].as_str().unwrap_or("?").to_string()
    }

    fn balance(&mut self, coin: &str) -> u64 {
        self.ask("wallet.balance", json!({ "coin": coin }))["result"][0]["confirmed_units"].as_u64().unwrap_or(0)
    }

    /// SIGKILL: nothing in the process gets to run again.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

struct World {
    ltc: Daemon,
    rdd: Daemon,
    owner: Arc<Node>,
    owner_at: String,
    /// Who blocks are mined to when they are only there to confirm things: nobody in the test.
    nobody: [String; 2],
    /// What the phone held in LTC and the owner in RDD before the swap.
    before: (u64, u64),
    phone_dir: tempfile::TempDir,
    _owner_dir: tempfile::TempDir,
}

fn confirmed(node: &Node, coin: CoinId) -> u64 {
    node.wallet_balance(Some(coin)).ok().and_then(|v| v.first().map(|b| b.confirmed_units)).unwrap_or(0)
}

fn owner_state(w: &World, id: &str) -> String {
    w.owner.swaps_get(id.into()).map(|i| i.state).unwrap_or_default()
}

fn mine(d: &Daemon, n: u32, to: &str) {
    d.rpc("generatetoaddress", json!([n, to]));
}

/// The owner has RDD and wants 1 LTC for 5 of them; the phone has LTC.
async fn world(port: u16, name: &str) -> Option<(World, Phone, String)> {
    let (Ok(lb), Ok(rb)) = (std::env::var("LITECOIND"), std::env::var("REDDCOIND")) else {
        eprintln!("LITECOIND and REDDCOIND are not set: skipping");
        return None;
    };
    let ltc = Daemon::start(&lb, &format!("{name}L"), port, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=mweb:-2:-2"]);
    let rdd = Daemon::start(&rb, &format!("{name}R"), port + 10, &["-listen=1", "-bind=127.0.0.1", "-disablewallet", "-vbparams=cltv:-1:-1"]);
    let owner_dir = tempfile::tempdir().unwrap();
    let dir: PathBuf = owner_dir.path().into();
    let store = Arc::new(Store::open(&dir.join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.join("wallet.dexw"), KdfParams::insecure_for_tests());
    let owner = Node::new(NodeSettings { data_dir: dir.clone(), rpc_listen: String::new(), network: Network::Regtest }, keystore, store);
    let connect = HashMap::from([(CoinId::Ltc, vec![([127, 0, 0, 1], ltc.p2p_port).into()]), (CoinId::Rdd, vec![([127, 0, 0, 1], rdd.p2p_port).into()])]);
    owner.start_chains(&[CoinId::Ltc, CoinId::Rdd], &connect);
    let mut net = dex_net::NetConfig::new(Network::Regtest, vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()], dir.join("p2p.key"));
    net.target_peers = 0;
    net.mdns = false;
    owner.start_p2p(net).unwrap();
    owner.wallet_restore("a-test-password".into(), OWNER_WORDS.into()).await.unwrap();
    owner.start_swaps().await;
    owner.start_orders().await;
    owner.allow_lock_first(true);
    let mut owner_at = String::new();
    while owner_at.is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
        owner_at = owner.net_info().await.unwrap().listen_addrs.first().cloned().unwrap_or_default();
    }
    let addr = |words: &str, coin: CoinId, i: u32| dex_wallet::Wallet::from_words(words).unwrap().receive_address(coin, Network::Regtest, i).unwrap();
    let nobody_words = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";
    let nobody = [addr(nobody_words, CoinId::Ltc, 0), addr(nobody_words, CoinId::Rdd, 0)];
    mine(&ltc, 1, &addr(PHONE_WORDS, CoinId::Ltc, 0));
    mine(&ltc, 105, &nobody[0]);
    mine(&rdd, 1, &owner.wallet_new_address(CoinId::Rdd).await.unwrap().address);
    mine(&rdd, 61, &nobody[1]);
    let mut w = World { before: (0, 0), ltc, rdd, owner, owner_at, nobody, phone_dir: tempfile::tempdir().unwrap(), _owner_dir: owner_dir };
    let mut phone = Phone::start(&w, 0);
    let t = Instant::now();
    while confirmed(&w.owner, CoinId::Rdd) == 0 || phone.balance("LTC") == 0 {
        assert!(t.elapsed() < Duration::from_secs(90), "the coins never arrived: {} {}", phone.ask("coins.list", json!({})), phone.ask("wallet.balance", json!({})));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    w.before = (phone.balance("LTC"), confirmed(&w.owner, CoinId::Rdd));
    w.owner.orders_create("LTC-RDD".into(), "buy".into(), "1".into(), "5".into(), None, None).await.unwrap();
    let order = loop {
        let offers = phone.line("offers");
        if let Some(o) = offers["offers"].as_array().and_then(|a| a.first()) {
            break o["order_id"].as_str().unwrap().to_string();
        }
        assert!(t.elapsed() < Duration::from_secs(150), "the phone never saw the offer: {offers}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let r = phone.ask("swaps.take", json!({ "order_id": order, "amount": "1" }));
    assert_eq!((&r["result"]["locks_first"], &r["result"]["role"], &r["result"]["coin_a"]), (&json!(true), &json!("taker"), &json!("LTC")), "{r}");
    let id = r["result"]["swap_id"].as_str().unwrap().to_string();
    Some((w, phone, id))
}

fn waiting(d: &Daemon) -> bool {
    d.rpc("getrawmempool", json!([])).as_array().is_some_and(|m| !m.is_empty())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_swap_completes_though_the_app_is_killed_again_and_again() {
    let Some((w, mut phone, id)) = world(29100, "PHA").await else { return };
    let (phone_rdd, owner_ltc) = (phone.balance("RDD"), confirmed(&w.owner, CoinId::Ltc));
    let (mut killed_in, mut kills) = (HashSet::new(), 0);
    let (t, mut started) = (Instant::now(), Instant::now());
    // RDD regtest can mine only to about height 89, so its blocks are counted out: some for the owner's lock, some for the
    // phone's claim
    let (mut for_lock, mut for_claim) = (9, 9);
    let (mut last, mut for_claim_begun) = (String::new(), false);
    loop {
        let (p, o) = (phone.state(&id), owner_state(&w, &id));
        if last != format!("{p}/{o}") {
            last = format!("{p}/{o}");
            println!("{:>3} s: phone {p} / owner {o}", t.elapsed().as_secs());
        }
        if p == "completed" && o == "completed" {
            break;
        }
        assert!(!matches!(p.as_str(), "?" | "failed" | "aborted" | "refunded"), "the phone's swap went wrong: {last}");
        assert!(t.elapsed() < Duration::from_secs(150), "never finished: {last}, {for_lock}/{for_claim} RDD blocks left, LTC waiting: {}, {}", waiting(&w.ltc), phone.ask("swaps.get", json!({ "swap_id": id })));
        // killed as soon as each stage is seen, and every 12 seconds besides
        if killed_in.insert(p.clone()) || started.elapsed() > Duration::from_secs(12) {
            phone.kill();
            kills += 1;
            phone = Phone::start(&w, 0);
            started = Instant::now();
        }
        mine(&w.ltc, 1, &w.nobody[0]);
        let blocks = match o.as_str() {
            "funding_b" | "waiting_for_secret" if p != "claiming_b" => &mut for_lock,
            _ => &mut for_claim,
        };
        if *blocks > 0 && (waiting(&w.rdd) || (o == "waiting_for_secret" && p == "waiting_for_b") || (p == "claiming_b" && for_claim_begun)) {
            mine(&w.rdd, 1, &w.nobody[1]);
            for_claim_begun |= p == "claiming_b";
            *blocks -= 1;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("killed {kills} times, in {killed_in:?}");
    assert!(killed_in.contains("waiting_for_b") && killed_in.contains("claiming_b") && kills >= 4, "{killed_in:?}");
    let t = Instant::now();
    while phone.balance("RDD") <= phone_rdd || confirmed(&w.owner, CoinId::Ltc) <= owner_ltc {
        assert!(t.elapsed() < Duration::from_secs(60), "the coins never arrived");
        mine(&w.ltc, 1, &w.nobody[0]);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(phone.balance("RDD") - phone_rdd > 400_000_000 && confirmed(&w.owner, CoinId::Ltc) - owner_ltc > 99_000_000);
    // with nothing left to finish, the app's core stops at once in the background, and starts again when asked
    phone.line("background");
    assert_eq!(phone.state(&id), "completed");
    phone.kill();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LITECOIND and REDDCOIND"]
async fn a_phone_switched_off_for_three_days_gets_its_coins_back_and_so_does_the_owner() {
    const JUMP: u32 = 72 * 3600;
    let Some((w, mut phone, id)) = world(29130, "PHB").await else { return };
    let (phone_ltc, owner_rdd) = w.before;
    let t = Instant::now();
    // the owner locks too, but its lock gets one block only: too few for the phone to claim
    let mut one = true;
    while owner_state(&w, &id) != "waiting_for_secret" {
        assert!(t.elapsed() < Duration::from_secs(120), "the owner never locked: {} / {}", phone.state(&id), owner_state(&w, &id));
        mine(&w.ltc, 1, &w.nobody[0]);
        if one && waiting(&w.rdd) {
            mine(&w.rdd, 1, &w.nobody[1]);
            one = false;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(phone.state(&id), "waiting_for_b");
    // going to the background does not drop an unfinished swap
    phone.line("background");
    assert_eq!(phone.state(&id), "waiting_for_b");
    phone.kill();
    println!("both have locked; the phone is off for three days");

    let base = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + u64::from(JUMP);
    let started = Instant::now();
    let set_clocks = || {
        for d in [&w.ltc, &w.rdd] {
            d.rpc("setmocktime", json!([base + started.elapsed().as_secs()]));
        }
    };
    set_clocks();
    w.owner.advance_clocks(JUMP);
    mine(&w.ltc, 12, &w.nobody[0]);
    mine(&w.rdd, 12, &w.nobody[1]);
    let mut rdd_blocks = 12;
    while owner_state(&w, &id) != "refunded" {
        assert!(started.elapsed() < Duration::from_secs(120), "the owner was not refunded: {}", owner_state(&w, &id));
        set_clocks();
        if owner_state(&w, &id) == "refunding_b" && started.elapsed() > Duration::from_secs(6) && rdd_blocks > 0 {
            mine(&w.rdd, 1, &w.nobody[1]);
            rdd_blocks -= 1;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    println!("the owner has its coins back; the phone is switched on again");
    let mut phone = Phone::start(&w, JUMP);
    let t = Instant::now();
    while phone.state(&id) != "refunded" {
        let s = phone.state(&id);
        assert!(t.elapsed() < Duration::from_secs(120) && s != "failed", "the phone was not refunded: {s}");
        set_clocks();
        mine(&w.ltc, 1, &w.nobody[0]);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let t = Instant::now();
    while phone_ltc.abs_diff(phone.balance("LTC")) > 1_000_000 || owner_rdd.abs_diff(confirmed(&w.owner, CoinId::Rdd)) > 100_000_000 {
        assert!(t.elapsed() < Duration::from_secs(60), "not all back: phone {phone_ltc} -> {}, owner {owner_rdd} -> {}", phone.balance("LTC"), confirmed(&w.owner, CoinId::Rdd));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    phone.kill();
}
