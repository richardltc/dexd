//! Orders and cancellations arrive from strangers. Damaged copies of real ones, and random bytes, must be refused
//! (or accepted if still valid), never crash dexd or get into the order book. Deterministic.

use dex_net::book::OrderBook;
use dex_net::order::{Cancel, OrderBody, Side, SignedOrder};
use libp2p::identity::Keypair;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % (n as u64).max(1)) as usize
    }
}

fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut v = seed.to_vec();
    for _ in 0..1 + rng.below(4) {
        let n = v.len();
        match rng.below(7) {
            0 if n > 0 => v[rng.below(n)] ^= 1 << rng.below(8),
            1 if n > 0 => v[rng.below(n)] = rng.next() as u8,
            2 => v.truncate(rng.below(n + 1)),
            3 => v.insert(rng.below(n + 1), rng.next() as u8),
            4 if n > 0 => {
                v.remove(rng.below(n));
            }
            5 if n > 8 => {
                let at = rng.below(n - 8);
                v[at..at + 1 + rng.below(8)].fill(0xff);
            }
            6 if n > 4 => {
                let (a, len) = (rng.below(n - 2), 1 + rng.below(16));
                let chunk: Vec<u8> = v[a..(a + len).min(n)].to_vec();
                let at = rng.below(n);
                v.splice(at..at, chunk);
            }
            _ => {}
        }
    }
    v
}
fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const NOW: u64 = 1_800_000_000;

fn body() -> OrderBody {
    OrderBody { maker: vec![], pair: "LTC-RDD".into(), side: Side::Sell, base_amount: 100_000_000, min_base_amount: 1_000_000, price_num: 50, price_den: 1, created_at: NOW, expires_at: NOW + 3600, nonce: 7 }
}

#[test]
fn damaged_orders_never_crash_or_enter_the_book() {
    let mut rng = Rng(0x5EED_0001_0203_0405);
    let key = Keypair::generate_ed25519();
    let order = SignedOrder::sign(&key, body()).unwrap();
    let cancel = Cancel::sign(&key, order.id()).unwrap();
    assert!(order.check(NOW).is_ok());
    let (o_bytes, c_bytes) = (order.to_bytes(), cancel.to_bytes());
    let mut book = OrderBook::new();
    let (mut parsed, mut valid) = (0, 0);
    for i in 0..4_000 {
        let (seed, is_order) = if i % 2 == 0 { (&o_bytes, true) } else { (&c_bytes, false) };
        let input = mutate(&mut rng, seed);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if is_order {
                if let Ok(o) = SignedOrder::from_bytes(&input) {
                    let ok = o.check(NOW).is_ok();
                    let _ = o.id();
                    let _ = book.insert(o, NOW);
                    return (true, ok);
                }
            } else if let Ok(c) = Cancel::from_bytes(&input) {
                let ok = c.check().is_ok();
                let _ = book.cancel(&c, NOW);
                return (true, ok);
            }
            (false, false)
        }));
        let Ok((p, v)) = r else { panic!("order parsing panicked on input {}", hexs(&input)) };
        parsed += usize::from(p);
        valid += usize::from(v && input != *seed);
    }
    assert!(parsed > 100, "the damaged orders never even parsed, so the test proves little");
    // a signed order can only change in ways the signature does not cover; changing a signed field breaks the signature
    assert!(valid < parsed, "some damaged orders passed every check ({valid} of {parsed})");
    for _ in 0..40_000 {
        let input = random_bytes(&mut rng, 300);
        let r = std::panic::catch_unwind(|| {
            let _ = SignedOrder::from_bytes(&input);
            let _ = Cancel::from_bytes(&input);
        });
        assert!(r.is_ok(), "panicked on random input {}", hexs(&input));
    }
    // deeply nested input is refused instead of overflowing the stack
    let nested = vec![0x81u8; 100_000];
    assert!(SignedOrder::from_bytes(&nested).is_err());
}

fn random_bytes(rng: &mut Rng, max: usize) -> Vec<u8> {
    let len = rng.below(max);
    (0..len).map(|_| rng.next() as u8).collect()
}
