//! Input from other people must never crash dexd. Transactions, scripts and addresses are fed thousands of
//! damaged variants of real ones, plus plain random bytes; the only acceptable outcomes are "parsed" or "refused".
//! (Deterministic: the same inputs every run. A failure prints the exact bytes.)

use bitcoin::ScriptBuf;
use dex_chain::address::Address;
use dex_chain::htlc::{parse_redeem_script, redeem_script};
use dex_chain::{Tx, params};
use dex_types::{CoinId, Network};
use serde_json::Value;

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

fn hex_strings(v: &Value, min: usize, out: &mut Vec<Vec<u8>>) {
    match v {
        Value::String(s) if s.len() >= min && s.len() % 2 == 0 => {
            if let Ok(b) = hex::decode(s) {
                out.push(b);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| hex_strings(x, min, out)),
        Value::Object(o) => o.values().for_each(|x| hex_strings(x, min, out)),
        _ => {}
    }
}

fn seeds(coin: &str) -> Vec<Vec<u8>> {
    let text = match coin {
        "ltc" => include_str!("vectors/ltc.json"),
        "rdd" => include_str!("vectors/rdd.json"),
        _ => include_str!("vectors/divi.json"),
    };
    let mut out = vec![];
    hex_strings(&serde_json::from_str(text).unwrap(), 100, &mut out);
    out
}

#[test]
fn damaged_transactions_never_crash_the_parser() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (coin, name) in [(CoinId::Ltc, "ltc"), (CoinId::Rdd, "rdd"), (CoinId::Divi, "divi")] {
        let p = params(coin, Network::Regtest).unwrap();
        let seeds = seeds(name);
        assert!(seeds.len() >= 5);
        let mut parsed = 0;
        for seed in &seeds {
            for _ in 0..4000 {
                let input = mutate(&mut rng, seed);
                run("Tx::deserialize", &input, |b| {
                    if let Ok(tx) = Tx::deserialize(b, p) {
                        // whatever parses must also serialise and hash without trouble
                        let _ = tx.serialize(p);
                        let _ = tx.txid(p);
                    }
                });
                if Tx::deserialize(&input, p).is_ok() {
                    parsed += 1;
                }
            }
        }
        // the mutator really does reach the deep code: some variants still parse
        assert!(parsed > 0, "{name}: no mutated transaction parsed, the test is not reaching the parser");
        for _ in 0..20_000 {
            let len = rng.below(300);
            let input: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            run("Tx::deserialize (random)", &input, |b| {
                let _ = Tx::parse(b, p);
            });
        }
    }
}

#[test]
fn damaged_scripts_never_crash_the_htlc_parser() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    let mut seeds = vec![];
    for name in ["ltc", "rdd", "divi"] {
        let v: Value = serde_json::from_str(match name {
            "ltc" => include_str!("vectors/ltc.json"),
            "rdd" => include_str!("vectors/rdd.json"),
            _ => include_str!("vectors/divi.json"),
        })
        .unwrap();
        seeds.push(hex::decode(v["redeem_script_hex"].as_str().unwrap()).unwrap());
    }
    let mut accepted = 0;
    for seed in &seeds {
        assert!(parse_redeem_script(&ScriptBuf::from_bytes(seed.clone())).is_some(), "the real script must parse");
        for _ in 0..30_000 {
            let input = mutate(&mut rng, seed);
            run("parse_redeem_script", &input, |b| {
                let _ = parse_redeem_script(&ScriptBuf::from_bytes(b.to_vec()));
            });
            if let Some(h) = parse_redeem_script(&ScriptBuf::from_bytes(input.clone())) {
                // anything taken must rebuild to exactly the same bytes: no second spelling of a contract
                assert_eq!(redeem_script(&h).as_bytes(), &input[..], "accepted a script that is not the canonical form");
                accepted += 1;
            }
        }
    }
    // changing a byte of the secret hash or a key can leave a valid script, but most mutations must be refused
    assert!(accepted < 20_000, "{accepted} mutated scripts were accepted");
}

#[test]
fn strange_addresses_never_crash_the_address_parser() {
    let mut rng = Rng(0x0123_4567_89AB_CDEF);
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ1 \xc3\xa9\x00:/";
    for coin in [CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
        for net in [Network::Mainnet, Network::Regtest] {
            let Some(p) = params(coin, net) else { continue };
            for _ in 0..20_000 {
                let len = rng.below(90);
                let bytes: Vec<u8> = (0..len).map(|_| alphabet[rng.below(alphabet.len())]).collect();
                let s = String::from_utf8_lossy(&bytes).to_string();
                run("Address::parse", s.as_bytes(), |b| {
                    let _ = Address::parse(&String::from_utf8_lossy(b), p);
                });
            }
        }
    }
}
