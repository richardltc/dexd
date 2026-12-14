//! Swap messages come from the other side of a trade, who may be hostile. Damaged copies of every kind of message,
//! and random bytes, must be refused or understood, never crash the daemon. Deterministic.

use dex_swap::msg::{decode, encode};
use dex_swap::types::*;
use dex_types::CoinId;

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

#[test]
fn damaged_swap_messages_never_crash_the_decoder() {
    let mut rng = Rng(0x7A11_0BAD_C0DE_5EED);
    let k = Key33([2; 33]);
    let msgs = vec![
        SwapMessage::Propose(Proposal { swap_id: [1; 32], order_id: [2; 32], coin_a: CoinId::Ltc, coin_b: CoinId::Rdd, amount_a: 5, amount_b: 7, taker_recipient_pk_a: k, taker_refund_pk_b: k }),
        SwapMessage::Accept { swap_id: [1; 32], terms: Terms { secret_hash: [3; 32], maker_refund_pk_a: k, maker_recipient_pk_b: k, t1: 9, t2: 8, n_a: 6, n_b: 30 } },
        SwapMessage::Reject { swap_id: [1; 32], reason_code: 3, message: "no".into() },
        SwapMessage::Ack { swap_id: [0xAB; 32] },
        SwapMessage::FundingNotice { swap_id: [1; 32], coin: CoinId::Ltc, txid: [4; 32], vout: 1 },
        SwapMessage::Abort { swap_id: [1; 32], reason_code: 1, message: "bye".into() },
    ];
    let (mut understood, mut changed) = (0, 0);
    for m in &msgs {
        let seed = encode(m).unwrap();
        assert_eq!(&decode(&seed).unwrap(), m);
        for _ in 0..20_000 {
            let input = mutate(&mut rng, &seed);
            let r = std::panic::catch_unwind(|| decode(&input));
            match r {
                Ok(Ok(out)) => {
                    understood += 1;
                    // whatever is understood must survive being written out and read back unchanged
                    changed += usize::from(out != *m);
                    assert_eq!(decode(&encode(&out).unwrap()).unwrap(), out);
                }
                Ok(Err(_)) => {}
                Err(_) => panic!("decode panicked on input {}", hexs(&input)),
            }
        }
    }
    assert!(understood > 100, "too few damaged messages were understood ({understood}): the test is not reaching the decoder");
    assert!(changed > 0);
    for _ in 0..50_000 {
        let len = rng.below(200);
        let input: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        assert!(std::panic::catch_unwind(|| decode(&input)).is_ok(), "panicked on random input {}", hexs(&input));
    }
    // nested and oversized input is refused cheaply
    assert!(decode(&vec![0x81u8; 60_000]).is_err());
    assert!(decode(&vec![0u8; 1 << 20]).is_err());
}
