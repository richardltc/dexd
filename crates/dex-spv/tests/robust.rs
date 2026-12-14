//! Whatever a coin peer sends, dexd must refuse it politely and carry on. Real messages are damaged in thousands
//! of ways (and random bytes thrown in); parsers may accept or refuse, never panic. Deterministic, so a failure can
//! be reproduced: it prints the exact bytes.

use dex_chain::{Tx, params};
use dex_spv::header::{self, Block, BlockHeader, merkle_root};
use dex_spv::wire::{self, Cursor};
use dex_spv::HeaderChain;
use dex_types::{CoinId, Network};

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

fn run(name: &str, input: &[u8], f: impl Fn(&[u8]) + std::panic::RefUnwindSafe) {
    if std::panic::catch_unwind(|| f(input)).is_err() {
        panic!("{name} panicked on input {}", hex::encode(input));
    }
}

fn random_bytes(rng: &mut Rng, max: usize) -> Vec<u8> {
    let len = rng.below(max);
    (0..len).map(|_| rng.next() as u8).collect()
}

fn header(i: u32, prev: [u8; 32], root: [u8; 32], version: i32) -> BlockHeader {
    BlockHeader { version, prev, merkle_root: root, time: 1_700_000_000 + i, bits: 0x207fffff, nonce: i, accumulator: (version > 3).then_some([7; 32]) }
}

fn a_real_tx() -> Vec<u8> {
    let v: serde_json::Value = serde_json::from_str(include_str!("../../dex-chain/tests/vectors/ltc.json")).unwrap();
    hex::decode(v["claim"]["hex"].as_str().unwrap()).unwrap()
}

#[test]
fn damaged_payloads_never_crash_the_parsers() {
    let mut rng = Rng(0xC0FF_EE00_1234_5678);
    for coin in [CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
        let p = params(coin, Network::Regtest).unwrap();
        let tx_bytes = a_real_tx();
        let txid = Tx::deserialize(&tx_bytes, params(CoinId::Ltc, Network::Regtest).unwrap()).unwrap().txid(params(CoinId::Ltc, Network::Regtest).unwrap()).0;
        let root = merkle_root(&[txid]).unwrap();
        let v = if coin == CoinId::Divi { 4 } else { 1 };
        let hdr = |i| header(i, [i as u8; 32], root, v);
        let mut headers = vec![];
        wire::put_varint(&mut headers, 3);
        for i in 0..3 {
            headers.extend_from_slice(&hdr(i).serialize());
            headers.push(0);
        }
        let mut block = hdr(1).serialize();
        wire::put_varint(&mut block, 1);
        block.extend_from_slice(&tx_bytes);
        block.extend_from_slice(&[0xAA; 70]); // a block signature
        let version = wire::version_payload(p, 42, 1_700_000_000, "/dexd:test/", true);
        let inv = wire::inv_payload(&[(wire::MSG_TX, [1; 32]), (wire::MSG_BLOCK, [2; 32])]);
        let getheaders = wire::getheaders_payload(70015, &[[3; 32], [4; 32]], &[0; 32]);
        for _ in 0..8000 {
            for seed in [&headers, &block, &version, &inv, &getheaders] {
                let input = mutate(&mut rng, seed);
                run("payload parsers", &input, |b| {
                    let _ = header::parse_headers(b, p);
                    let _ = Block::parse(b, p);
                    let _ = wire::parse_version(b);
                    let _ = wire::parse_inv(b);
                    let mut c = Cursor::new(b);
                    let _ = c.varint();
                    let _ = c.count(1);
                });
            }
        }
        for _ in 0..30_000 {
            let input = random_bytes(&mut rng, 400);
            run("payload parsers (random)", &input, |b| {
                let _ = header::parse_headers(b, p);
                let _ = Block::parse(b, p);
                let _ = wire::parse_version(b);
                let _ = wire::parse_inv(b);
            });
        }
        // the undamaged samples really are accepted, so the test is exercising the deep paths
        assert_eq!(header::parse_headers(&headers, p).map(|h| h.len()).unwrap_or(0), 3);
        if coin == CoinId::Ltc {
            assert!(Block::parse(&block, p).is_ok());
        }
        assert!(wire::parse_inv(&inv).is_ok());
        assert!(wire::parse_version(&version).is_ok());
    }
}

#[test]
fn damaged_message_frames_never_crash_the_reader() {
    let mut rng = Rng(0xABCD_EF01_2345_6789);
    let magic = [0xfa, 0xbf, 0xb5, 0xda];
    let good = wire::frame(magic, "inv", &wire::inv_payload(&[(wire::MSG_TX, [9; 32])]));
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut ok = 0;
    for _ in 0..30_000 {
        let input = mutate(&mut rng, &good);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(wire::read_message(&mut &input[..], magic))));
        match r {
            Ok(Ok(_)) => ok += 1,
            Ok(Err(_)) => {}
            Err(_) => panic!("read_message panicked on input {}", hex::encode(&input)),
        }
    }
    assert!(ok > 0 && ok < 30_000);
    // a header that promises a huge payload is refused before anything is allocated
    let mut huge = good[..16].to_vec();
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    huge.extend_from_slice(&[0; 4]);
    assert!(rt.block_on(wire::read_message(&mut &huge[..], magic)).is_err());
}

#[test]
fn headers_of_any_shape_never_crash_the_chain() {
    let mut rng = Rng(0x1357_9BDF_0246_8ACE);
    for coin in [CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
        let p = params(coin, Network::Regtest).unwrap();
        let mut chain = HeaderChain::from_genesis(p);
        let mut prev = chain.tip_hash();
        for i in 0..3000u32 {
            let mut h = header(i, if rng.below(3) == 0 { [rng.next() as u8; 32] } else { prev }, [rng.next() as u8; 32], [1, 4, -1, i32::MAX, 0x20000000][rng.below(5)]);
            h.time = [h.time, 0, u32::MAX, rng.next() as u32][rng.below(4)];
            h.bits = [h.bits, 0, u32::MAX, rng.next() as u32, 0x1d00ffff][rng.below(5)];
            let batch = vec![h.clone(), header(i + 1, h.hash(), [0; 32], 4)];
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| chain.add_headers(&batch, 1_700_000_000)));
            assert!(r.is_ok(), "add_headers panicked on {}", hex::encode(h.serialize()));
            if rng.below(2) == 0 {
                prev = chain.tip_hash();
            }
        }
    }
}
