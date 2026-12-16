//! A full order book (the most it will ever hold) must stay quick to fill, read, clean and reload, and must refuse
//! more without growing. Strangers can fill it, so none of these may get slower by the square of the book's size.
//! Prints how long each step takes. Ignored by default because a debug build is far too slow at signatures; run with
//! `cargo test --release -p dex-net --test book_load -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use dex_net::book::{BookError, MAX_PER_MAKER, MAX_TOTAL, OrderBook};
use dex_net::order::{OrderBody, Side, SignedOrder};
use libp2p::identity::Keypair;

const NOW: u64 = 1_800_000_000;
const PAIRS: [&str; 6] = ["BTC-LTC", "BTC-RDD", "LTC-RDD", "DIVI-LTC", "DIVI-RDD", "BTC-DIVI"];

fn order(k: &Keypair, nonce: u64, pair: &str) -> SignedOrder {
    // created a little before NOW (never in the future), each one a second apart
    let body = OrderBody { maker: vec![], pair: pair.into(), side: if nonce % 2 == 0 { Side::Sell } else { Side::Buy }, base_amount: 10_000_000 + nonce, min_base_amount: 100_000, price_num: 50 + nonce, price_den: 1, created_at: NOW - 3000 + nonce % 1000, expires_at: NOW + 3600, nonce };
    SignedOrder::sign(k, body).unwrap()
}

/// Makes `MAX_TOTAL` orders from makers with `MAX_PER_MAKER` each, spread over six pairs.
fn full_set() -> Vec<SignedOrder> {
    let makers = MAX_TOTAL / MAX_PER_MAKER;
    let mut v = Vec::with_capacity(MAX_TOTAL);
    for m in 0..makers {
        let k = Keypair::generate_ed25519();
        for n in 0..MAX_PER_MAKER as u64 {
            v.push(order(&k, n, PAIRS[(m + n as usize) % PAIRS.len()]));
        }
    }
    v
}

fn timed<T>(what: &str, f: impl FnOnce() -> T) -> (T, Duration) {
    let t = Instant::now();
    let r = f();
    let d = t.elapsed();
    println!("{what}: {d:?}");
    (r, d)
}

#[test]
#[ignore = "slow in a debug build: run with --release"]
fn a_full_book_stays_quick_and_refuses_more() {
    let (set, _) = timed(&format!("sign {MAX_TOTAL} orders"), full_set);
    assert_eq!(set.len(), MAX_TOTAL);

    let (_, check_t) = timed("check 1,000 signatures", || {
        for o in set.iter().take(1000) {
            o.check(NOW + 10).unwrap();
        }
    });
    let mut book = OrderBook::new();
    let (_, fill) = timed("fill the book (checks every signature)", || {
        for o in &set {
            book.insert(o.clone(), NOW + 10).unwrap();
        }
    });
    assert_eq!(book.len(), MAX_TOTAL);

    // one more from a new maker, and one more from a full maker: both refused, nothing grows
    let k = Keypair::generate_ed25519();
    let (r, refuse) = timed("refuse one more when full", || book.insert(order(&k, 1, "LTC-RDD"), NOW + 10));
    assert_eq!(r, Err(BookError::Full));
    assert_eq!(book.len(), MAX_TOTAL);

    // a flood of 2,000 more is all refused, and fast
    let extra: Vec<SignedOrder> = (0..2000).map(|n| order(&k, 1000 + n, "LTC-RDD")).collect();
    let (_, flood) = timed("refuse 2,000 more", || {
        for o in &extra {
            assert_eq!(book.insert(o.clone(), NOW + 10), Err(BookError::Full));
        }
    });
    assert_eq!(book.len(), MAX_TOTAL);

    // the same orders again (a renewal from every peer) only refresh
    let (_, again) = timed("receive all of them again", || {
        for o in &set {
            book.insert(o.clone(), NOW + 20).unwrap();
        }
    });

    let (top, top_t) = timed("by_pair top 20", || book.by_pair("LTC-RDD", 20));
    assert_eq!(top.len(), 20);
    let (_, pairs_t) = timed("pairs()", || book.pairs());
    let maker = set[0].maker_id().unwrap();
    let (mine, maker_t) = timed("by_maker", || book.by_maker(&maker));
    assert_eq!(mine.len(), MAX_PER_MAKER);

    let (saved, export_t) = timed("export", || book.export());
    let mut fresh = OrderBook::new();
    let (_, restore_t) = timed("restore all into a new book (a restart)", || {
        for o in saved.0 {
            fresh.restore(o, NOW + 30).unwrap();
        }
    });
    assert_eq!(fresh.len(), MAX_TOTAL);

    let (gone, expire_t) = timed("expire everything", || book.expire(NOW + 7200));
    assert_eq!(gone, MAX_TOTAL);
    assert!(book.is_empty());

    // generous limits: they catch a step that grows with the square of the book, not ordinary slowness
    assert!(fill < Duration::from_secs(60), "filling took {fill:?} (1,000 signature checks took {check_t:?})");
    assert!(refuse < Duration::from_millis(50) && flood < Duration::from_secs(10), "refusing took {refuse:?} / {flood:?}");
    assert!(again < Duration::from_secs(60), "renewals took {again:?}");
    assert!(top_t < Duration::from_millis(500) && pairs_t < Duration::from_millis(500) && maker_t < Duration::from_millis(500), "reads took {top_t:?} {pairs_t:?} {maker_t:?}");
    assert!(export_t < Duration::from_secs(2) && expire_t < Duration::from_secs(2), "export {export_t:?} expire {expire_t:?}");
    assert!(restore_t < Duration::from_secs(60), "restore took {restore_t:?}");
}
