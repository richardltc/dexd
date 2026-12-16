//! Chain parameters (BTC, LTC, RDD, DIVI). Every value is copied from `docs/chains/<coin>.md`, which cites the coin's source line.
//! Values marked DERIVED or DEFAULT are not in a chain file; they are listed in `docs/decisions.md`.

use dex_types::{Amount, CoinId, Network};

/// A 32-byte hash in internal (wire) byte order. Written in source as the usual display hex.
pub type Hash32 = [u8; 32];

/// Decode a display-order (big-endian) hex string into internal order, at compile time.
pub const fn hash32(s: &str) -> Hash32 {
    let b = s.as_bytes();
    assert!(b.len() == 64);
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[31 - i] = (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("bad hex digit"),
    }
}

/// The oldest peer software dexd will follow, read from the peer's user agent (`/Name:a.b.c.d/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerSoftware {
    pub name: &'static str,
    pub min: [u32; 4],
}

impl PeerSoftware {
    /// True if the user agent names this software at the minimum version or newer. A missing part counts as 0
    /// (`4.22.9` is `4.22.9.0`). An agent that does not parse is refused.
    pub fn accepts(&self, user_agent: &str) -> bool {
        let Some(rest) = user_agent.trim_matches('/').strip_prefix(self.name).and_then(|r| r.strip_prefix(':')) else { return false };
        let version = rest.split('/').next().unwrap_or("");
        let mut have = [0u32; 4];
        for (i, part) in version.split('.').enumerate() {
            if i >= 4 {
                break;
            }
            let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            match digits.parse() {
                Ok(n) => have[i] = n,
                Err(_) => return false,
            }
        }
        have >= self.min
    }
}

/// How transactions are laid out on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxFormat {
    /// Plain pre-segwit Bitcoin layout (DIVI).
    Bitcoin,
    /// Bitcoin layout with the segwit marker and flag allowed (LTC).
    BitcoinSegwit,
    /// Bitcoin layout with a `u32 nTime` after `nLockTime` when `version > 1` (RDD). No witness data.
    BitcoinWithTime,
}

/// How block headers are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderFormat {
    /// The 80-byte Bitcoin header.
    Bitcoin80,
    /// 80 bytes, plus a 32-byte accumulator checkpoint when `nVersion > 3` (Divi, primitives/block.h:44-55).
    DiviAccumulator,
    /// 80 bytes; in `headers` messages a header with `nVersion > 2` is followed by an (empty) block signature,
    /// because peers send `CBlock`s (RDD, primitives/block.h:110-116).
    BitcoinPosSig,
    /// Pectara: 116 bytes, RandomX proof of work (not checked by a light client); a staked block's header is followed by
    /// its signature in `headers` messages (docs/chains/pec.md). The light client does not read these yet.
    PecRandomX,
}

/// Which wrapper holds the HTLC redeem script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtlcWrapper {
    /// The redeem script is hashed into a P2SH output and revealed in the scriptSig (BTC, LTC, RDD, DIVI).
    P2sh,
    /// The redeem script is a native segwit v0 witness script: a P2WSH output, spent with a BIP143 signature (PEC).
    P2wsh,
}

/// Which clock a transaction's `nLockTime` is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocktimeRule {
    MedianTimePast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowAlgo {
    /// Litecoin: scrypt hash, and Litecoin's corrected retarget window with its one-bit overflow shift.
    Scrypt,
    /// Bitcoin: double SHA-256, and Bitcoin's retarget rule, which measures 2015 block gaps per 2016-block window.
    Sha256d,
}

#[derive(Debug)]
pub struct ChainParams {
    pub coin: CoinId,
    pub network: Network,
    pub magic: [u8; 4],
    pub default_port: u16,
    pub protocol_version: u32,
    pub p2pkh_prefix: u8,
    /// Prefix used when dexd writes a P2SH address.
    pub p2sh_prefix: u8,
    /// An older P2SH prefix that is still accepted when reading an address (LTC mainnet: 5).
    pub p2sh_prefix_alt: Option<u8>,
    pub wif_prefix: u8,
    pub bech32_hrp: Option<&'static str>,
    /// True when the chain has no Base58 addresses at all (PEC: native segwit only). The `p2pkh_prefix`, `p2sh_prefix` and
    /// `wif_prefix` are then unused and are set to 0.
    pub segwit_only: bool,
    pub bip44_coin_type: u32,
    pub tx_format: TxFormat,
    pub htlc_wrapper: HtlcWrapper,
    pub header_format: HeaderFormat,
    /// Version of the transactions dexd creates.
    pub tx_version: i32,
    pub pow: Option<PowAlgo>,
    pub locktime_rule: LocktimeRule,
    pub target_block_secs: u32,
    /// Proof-of-work chains only (all zero/false otherwise): the easiest allowed target in compact form,
    /// the retarget window in seconds, and the test-network switches (litecoin chainparams.cpp:85-89,210-214,309-313).
    pub pow_limit_bits: u32,
    pub pow_retarget_timespan_secs: u32,
    pub pow_allow_min_difficulty: bool,
    pub pow_no_retargeting: bool,
    /// Confirmations before a swap step counts as done (decided 2026-12-10).
    pub min_confirmations: u32,
    /// Blocks before a coinbase/coinstake output can be spent (the chain's own rule, from its chainparams.cpp).
    /// Where a chain's value is lower than dexd's old flat 100 it is used; Divi keeps the conservative 100 until checked.
    pub coinbase_maturity: u32,
    pub min_relay_fee_per_kb: Amount,
    /// Relay fee used to decide what is dust.
    pub dust_relay_fee_per_kb: Amount,
    /// DEFAULT: used until the light client can estimate fees (M3). Proposed, not from a chain file.
    pub default_fee_per_kb: Amount,
    /// Candidates fetched 2026-12-10 (`docs/decisions.md`); to be refreshed and independently checked before a release.
    pub checkpoints: &'static [(u32, Hash32)],
    /// Blocks that break the chain's rules but that older nodes accepted (height, hash). dexd refuses a header with one of
    /// these hashes, so a chain built on it can never connect (RDD, 2026-12: see `docs/decisions.md`).
    pub invalid_blocks: &'static [(u32, Hash32)],
    /// Peers older than this software version are not used: they follow a chain the current rules reject.
    pub min_peer_software: Option<PeerSoftware>,
    pub dns_seeds: &'static [&'static str],
    pub genesis_hash: Hash32,
}

/// Bytes of network fee, at the coin's fee rate, that one side of a swap typically pays: locking the coins (about 250),
/// and claiming or refunding them (about 400, at the 2.25 times the normal rate that the fixed claim fee uses).
pub const SWAP_FEE_VBYTES: u64 = 250 + 900;
/// A trade is warned about when the network fees of a swap would be more than this share of it, in percent...
pub const FEE_SHARE_WARN_PERCENT: u64 = 5;
/// ... and refused when they would be more than this share.
pub const FEE_SHARE_BLOCK_PERCENT: u64 = 10;

impl ChainParams {
    /// About what one side of a swap pays in network fees on this coin, at `fee_per_kb`.
    pub fn swap_fee(&self, fee_per_kb: Amount) -> Amount {
        Amount(fee_per_kb.0.saturating_mul(SWAP_FEE_VBYTES) / 1000)
    }

    /// The least this coin may be traded for: the amount at which the swap fee, at this coin's default rate, is the
    /// blocking share of it. The same on every dexd, so every dexd agrees which offers are valid. Never below dust.
    pub fn minimum_trade(&self) -> Amount {
        let by_fee = self.swap_fee(self.default_fee_per_kb).0.saturating_mul(100).div_ceil(FEE_SHARE_BLOCK_PERCENT);
        Amount(by_fee.max(self.dust_limit().0))
    }

    /// The share, in percent (rounded up), of `amount` that a swap's network fees on this coin would be at `fee_per_kb`.
    pub fn fee_share_percent(&self, fee_per_kb: Amount, amount: u64) -> u64 {
        if amount == 0 {
            return u64::MAX;
        }
        let fee = u128::from(self.swap_fee(fee_per_kb).0) * 100;
        u64::try_from(fee.div_ceil(u128::from(amount))).unwrap_or(u64::MAX)
    }

    /// Dust limit for an ordinary output, DERIVED with Bitcoin Core's rule: an output is dust if it
    /// costs more than a third of its value to spend at the dust relay fee. Spending a P2PKH/P2SH output
    /// costs 148 input bytes, and the output itself is 34 bytes (P2PKH) or 32 (P2SH); 182 bytes covers both.
    pub fn dust_limit(&self) -> Amount {
        Amount(182 * self.dust_relay_fee_per_kb.0 / 1000)
    }

    pub fn has_ntime(&self) -> bool {
        self.tx_format == TxFormat::BitcoinWithTime
    }
}

// ---- Bitcoin (docs/chains/btc.md) ----
// Values written from Bitcoin Core's chainparams.cpp as remembered, then checked against the real network
// (genesis blocks rebuilt from their fields, a full header sync from genesis, and a version handshake with live peers).
const BTC_DNS_MAIN: &[&str] = &[
    "seed.bitcoin.sipa.be",
    "dnsseed.bluematt.me",
    "dnsseed.bitcoin.dashjr-list-of-p2p-nodes.us",
    "seed.bitcoin.jonasschnelli.ch",
    "seed.btc.petertodd.net",
    "seed.bitcoin.sprovoost.nl",
    "dnsseed.emzy.de",
    "seed.bitcoin.wiz.biz",
];

static BTC_MAIN: ChainParams = ChainParams {
    coin: CoinId::Btc,
    network: Network::Mainnet,
    magic: [0xf9, 0xbe, 0xb4, 0xd9],
    default_port: 8333,
    protocol_version: 70016,
    p2pkh_prefix: 0,
    p2sh_prefix: 5,
    p2sh_prefix_alt: None,
    wif_prefix: 128,
    bech32_hrp: Some("bc"),
    segwit_only: false,
    bip44_coin_type: 0,                                    // SLIP-44
    tx_format: TxFormat::BitcoinSegwit,
    htlc_wrapper: HtlcWrapper::P2sh,
    header_format: HeaderFormat::Bitcoin80,
    tx_version: 2,
    pow: Some(PowAlgo::Sha256d),
    locktime_rule: LocktimeRule::MedianTimePast,           // BIP113
    target_block_secs: 600,
    pow_limit_bits: 0x1d00_ffff,
    pow_retarget_timespan_secs: 1_209_600,                 // 2 weeks
    pow_allow_min_difficulty: false,
    pow_no_retargeting: false,
    coinbase_maturity: 100,
    min_confirmations: 6,                                  // PROPOSED: the usual for Bitcoin; same as LTC
    min_relay_fee_per_kb: Amount(1_000),                   // 1 sat/vB
    dust_relay_fee_per_kb: Amount(3_000),                  // 3 sat/vB, which gives the familiar 546 sat dust limit
    default_fee_per_kb: Amount(20_000),                    // DEFAULT: 20 sat/vB. Fixed, so fees above it can delay a claim or refund (docs/chains/btc.md)
    checkpoints: &[(979_450, hash32("0000000000000000000058b80be3b92cea8b110fa432bbaf543d2614ffe1096d"))], // CANDIDATE: 11 of 12 peers in 11 netgroups, and two block explorers (2026-12-11)
    invalid_blocks: &[],
    min_peer_software: None,
    dns_seeds: BTC_DNS_MAIN,
    genesis_hash: hash32("000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f"),
};

static BTC_REG: ChainParams = ChainParams {
    network: Network::Regtest,
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    default_port: 18444,
    p2pkh_prefix: 111,
    p2sh_prefix: 196,
    wif_prefix: 239,
    bech32_hrp: Some("bcrt"),
    bip44_coin_type: 1,
    pow_limit_bits: 0x207f_ffff,
    pow_allow_min_difficulty: true,
    pow_no_retargeting: true,
    checkpoints: &[],
    dns_seeds: &[],
    genesis_hash: hash32("0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206"),
    ..BTC_MAIN
};

// ---- Litecoin (docs/chains/ltc.md) ----
const LTC_DNS_MAIN: &[&str] = &[ // chainparams.cpp:139-143
    "seed-a.litecoin.loshan.co.uk",
    "dnsseed.thrasher.io",
    "dnsseed.litecointools.com",
    "dnsseed.ltcpool.org",
    "dnsseed.koin-project.com",
];
const LTC_DNS_TEST: &[&str] = &["testnet-seed.litecointools.com", "seed-b.litecoin.loshan.co.uk", "dnsseed-testnet.thrasher.io"]; // :253-255

static LTC_MAIN: ChainParams = ChainParams {
    coin: CoinId::Ltc,
    network: Network::Mainnet,
    magic: [0xfb, 0xc0, 0xb6, 0xdb],                       // chainparams.cpp:120
    default_port: 9333,                                    // :124
    protocol_version: 70017,                               // version.h:12
    p2pkh_prefix: 48,                                      // :145-153
    p2sh_prefix: 50,                                       // 'M...' addresses, confirmed by litecoind v0.21.5.5 (createmultisig)
    p2sh_prefix_alt: Some(5),                              // chainparams.cpp:146; older '3...' addresses are still valid
    wif_prefix: 176,
    bech32_hrp: Some("ltc"),
    segwit_only: false,
    bip44_coin_type: 2,                                    // SLIP-44
    tx_format: TxFormat::BitcoinSegwit,
    htlc_wrapper: HtlcWrapper::P2sh,
    header_format: HeaderFormat::Bitcoin80,
    tx_version: 2,                                         // used by the M0 spike
    pow: Some(PowAlgo::Scrypt),
    locktime_rule: LocktimeRule::MedianTimePast,           // BIP113 active since 1201536 (ltc.md)
    target_block_secs: 150,                                // chainparams.cpp:87
    pow_limit_bits: 0x1e0f_ffff,                           // powLimit 00000fff…, chainparams.cpp:85
    pow_retarget_timespan_secs: 302_400,                   // 3.5 days, chainparams.cpp:86
    pow_allow_min_difficulty: false,
    pow_no_retargeting: false,
    coinbase_maturity: 100,                                // litecoin consensus.h COINBASE_MATURITY
    min_confirmations: 6,                                  // decided 2026-12-10
    min_relay_fee_per_kb: Amount(1_000),                   // validation.h:56
    dust_relay_fee_per_kb: Amount(30_000),                 // policy.h:52
    default_fee_per_kb: Amount(10_000),                    // DEFAULT (10x the minimum)
    checkpoints: &[(3_227_350, hash32("3d75d757792588f5d78fa707a726fe08367e28148e89387fc62eba00089207c2"))], // CANDIDATE
    invalid_blocks: &[],
    min_peer_software: None,
    dns_seeds: LTC_DNS_MAIN,
    genesis_hash: hash32("12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2"), // :131
};

static LTC_TEST: ChainParams = ChainParams {
    network: Network::Testnet,
    magic: [0xfd, 0xd2, 0xc8, 0xf1],
    default_port: 19335,
    p2pkh_prefix: 111,
    p2sh_prefix: 58,                                       // 'Q...' addresses, confirmed by litecoind (createmultisig)
    p2sh_prefix_alt: Some(196),                            // the older prefix is still valid
    wif_prefix: 239,
    bech32_hrp: Some("tltc"),
    bip44_coin_type: 1,
    pow_allow_min_difficulty: true,                        // chainparams.cpp:213
    checkpoints: &[],
    dns_seeds: LTC_DNS_TEST,
    genesis_hash: hash32("4966625a4b2851d9fdee139e56211a0d88575f59ed816ff5e6a63deb4e3e29a0"),
    ..LTC_MAIN
};

static LTC_REG: ChainParams = ChainParams {
    network: Network::Regtest,
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    default_port: 19444,
    p2pkh_prefix: 111, // regtest shares the testnet prefixes (the M0 spike assumes this; the HRP is unverified)
    p2sh_prefix: 58,                                       // 'Q...' addresses, confirmed by litecoind (createmultisig)
    p2sh_prefix_alt: Some(196),                            // the older prefix is still valid
    wif_prefix: 239,
    bech32_hrp: None,
    bip44_coin_type: 1,
    pow_limit_bits: 0x207f_ffff,                           // powLimit 7fff…, chainparams.cpp:309
    pow_allow_min_difficulty: true,
    pow_no_retargeting: true,                              // chainparams.cpp:313
    checkpoints: &[],
    dns_seeds: &[],
    genesis_hash: hash32("530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9"),
    ..LTC_MAIN
};

// ---- ReddCoin (docs/chains/rdd.md) ----
static RDD_MAIN: ChainParams = ChainParams {
    coin: CoinId::Rdd,
    network: Network::Mainnet,
    magic: [0xfb, 0xc0, 0xb6, 0xdb],                       // chainparams.cpp:151 (same as Litecoin's!)
    default_port: 45444,                                   // :155
    protocol_version: 80016,                               // version.h:13
    p2pkh_prefix: 61,                                      // :176-182
    p2sh_prefix: 5,
    p2sh_prefix_alt: None,
    wif_prefix: 189,
    bech32_hrp: None,                                      // segwit is never active on RDD; P2PKH/P2SH only
    segwit_only: false,
    bip44_coin_type: 4,                                    // SLIP-44
    tx_format: TxFormat::BitcoinWithTime,
    htlc_wrapper: HtlcWrapper::P2sh,
    header_format: HeaderFormat::BitcoinPosSig,
    tx_version: 2,                                         // required for nTime in the PoS era
    pow: None,                                             // PoSV from block 260 800; PoW era not needed
    locktime_rule: LocktimeRule::MedianTimePast,           // conservative choice (rdd.md)
    target_block_secs: 60,
    pow_limit_bits: 0,
    pow_retarget_timespan_secs: 0,
    pow_allow_min_difficulty: false,
    pow_no_retargeting: false,
    coinbase_maturity: 30,                                 // reddcoin chainparams.cpp:81 (testnet 50, regtest 60 below)
    min_confirmations: 10,                                 // decided 2026-12-11 (was 30 from 2026-12-10)
    min_relay_fee_per_kb: Amount(100_000),                 // validation.h:66
    dust_relay_fee_per_kb: Amount(3_000),                  // policy.h:54
    default_fee_per_kb: Amount(100_000),                   // DEFAULT (the minimum)
    checkpoints: &[(6_728_501, hash32("c77f19bcd4126cc42ca1e87c8fd0ada5e817bb374a0ba675869c6d0c1e206782"))], // CANDIDATE: below the 2026-12 split (block 6,728,799), so old and new nodes share it; 24 of 24 peers in 24 netgroups confirmed it (2026-12-12)
    // Block 6,728,799 pays a value in its proof-of-stake coinbase (a way to create coins). Reddcoin Core 4.22.9.6 rejects it
    // and everything built on it; older nodes still follow it (reddcoin commit 0ff9ed634, 2026-12-08). The two earlier
    // blocks with the same flaw (6,725,272 and 6,727,354) stay valid, so they are not listed.
    invalid_blocks: &[(6_728_799, hash32("ba9bf1fc6282738d745ac5ed199e9fbb45b3e03d316e959f4413d983a115b3c4"))],
    min_peer_software: Some(PeerSoftware { name: "Reddoshi", min: [4, 22, 9, 6] }),
    dns_seeds: &["seed.reddcoin.net", "reddcoin.com", "dnsseed01.redd.ink", "dnsseed02.redd.ink", "dnsseed03.redd.ink"], // :170-174
    genesis_hash: hash32("b868e0d95a3c3c0e0dadc67ee587aaf9dc8acbf99e3b4b3110fad4eb74c1decc"), // :162
};

static RDD_TEST: ChainParams = ChainParams {
    network: Network::Testnet,
    magic: [0xfe, 0xc3, 0xb9, 0xde],
    default_port: 55444,
    p2pkh_prefix: 111,
    p2sh_prefix: 196,
    p2sh_prefix_alt: None,
    wif_prefix: 239,
    bech32_hrp: None,
    bip44_coin_type: 1,
    checkpoints: &[],
    invalid_blocks: &[],
    min_peer_software: None,                               // a local test node is not a mainnet peer
    dns_seeds: &["seed-testnet.reddcoin.com", "dnsseed01-testnet.redd.ink"],
    genesis_hash: hash32("33a3d9c862e11c8c6b4ca39c9a742556960dbd3b5ccc7154ce2d4e81b3fba56b"),
    coinbase_maturity: 50,                                 // reddcoin chainparams.cpp:382
    ..RDD_MAIN
};

static RDD_REG: ChainParams = ChainParams {
    network: Network::Regtest,
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    default_port: 56444,
    p2pkh_prefix: 122,
    p2sh_prefix: 5,
    p2sh_prefix_alt: None,
    wif_prefix: 239,
    bech32_hrp: None,
    bip44_coin_type: 1,
    checkpoints: &[],
    invalid_blocks: &[],
    min_peer_software: None,                               // a local test node is not a mainnet peer
    dns_seeds: &[],
    genesis_hash: hash32("e817774b5fd9808e7e03a557a43ec2a37f35ea4cf38550a7ce4f414531e28ef6"),
    min_confirmations: 6,                                  // regtest only: RDD's regtest can mine proof-of-work only to about height 89, so 30 could never be reached
    coinbase_maturity: 60,                                 // reddcoin chainparams.cpp:650
    ..RDD_MAIN
};

// ---- Divi (docs/chains/divi.md; paths in divi/src/) ----
static DIVI_MAIN: ChainParams = ChainParams {
    coin: CoinId::Divi,
    network: Network::Mainnet,
    magic: [0xdf, 0xa0, 0x8d, 0x8f],                       // chainparams.cpp:170-173
    default_port: 51472,                                   // :177
    protocol_version: 70915,                               // version.h:21
    p2pkh_prefix: 30,                                      // 'D...'
    p2sh_prefix: 13,
    p2sh_prefix_alt: None,
    wif_prefix: 212,
    bech32_hrp: None,                                      // no segwit
    segwit_only: false,
    bip44_coin_type: 301,                                  // SLIP-44; the code's 119 is PIVX's (decided 2026-12-10)
    tx_format: TxFormat::Bitcoin,
    htlc_wrapper: HtlcWrapper::P2sh,
    header_format: HeaderFormat::DiviAccumulator,
    tx_version: 1,                                         // CURRENT_VERSION = 1; used by the M0 spike
    pow: None,                                             // effectively all proof-of-stake (nLastPOWBlock = 100)
    locktime_rule: LocktimeRule::MedianTimePast,           // conservative: the clock is unverified (divi.md)
    target_block_secs: 60,                                 // chainparams.cpp:183
    pow_limit_bits: 0,
    pow_retarget_timespan_secs: 0,
    pow_allow_min_difficulty: false,
    pow_no_retargeting: false,
    coinbase_maturity: 20,                                 // chainparams.cpp:184 nMaturity (main); testnet 1 (:400), regtest 20 (:479)
    min_confirmations: 10,                                 // decided 2026-12-11 (was 30 from 2026-12-10)
    min_relay_fee_per_kb: Amount(10_000),                  // DEFAULT_TX_RELAY_FEE_PER_KILOBYTE; getinfo relayfee 0.0001
    dust_relay_fee_per_kb: Amount(30_000),                 // Divi's dust is 3 x the relay fee for a 182-byte spend (FeeAndPriorityCalculator.cpp:30-47) = 5,460
    default_fee_per_kb: Amount(10_000),                    // DEFAULT (the minimum)
    checkpoints: &[(4_340_412, hash32("53ed912889032e6e516db365169c46c0f383a14b3b57d2319993fe8aad2b6528"))], // CANDIDATE
    invalid_blocks: &[],
    min_peer_software: None,
    dns_seeds: &["autoseeds.diviseed.diviproject.org", "178.62.195.16", "178.62.221.33", "178.128.251.20"], // :230-233
    genesis_hash: hash32("00000e258596876664989374c7ee36445cf5f4f80889af415cc32478214394ea"), // :227
};

static DIVI_TEST: ChainParams = ChainParams {
    network: Network::Testnet,
    magic: [0xdf, 0xa0, 0x8d, 0x78],                       // :386-389
    default_port: 51474,                                   // :393
    p2pkh_prefix: 139,                                     // 'x'/'y'
    p2sh_prefix: 19,
    wif_prefix: 239,
    bip44_coin_type: 1,
    coinbase_maturity: 1,                                  // :400 nMaturity (testnet)
    checkpoints: &[],
    dns_seeds: &["autoseeds.tiviseed.diviproject.org"],    // :424
    genesis_hash: hash32("00000f43b54bbcae395d815b255ac4ed0693bca7987d72b873d5d4b68d73a6bd"), // :420
    ..DIVI_MAIN
};

static DIVI_REG: ChainParams = ChainParams {
    network: Network::Regtest,
    magic: [0xa1, 0xcf, 0x7e, 0xac],                       // :464-467
    default_port: 51476,                                   // :505
    coinbase_maturity: 20,                                 // :479 nMaturity (regtest)
    dns_seeds: &[],
    genesis_hash: hash32("0000000b3f9980dcf71f5f52d69e30d3b02f807e0a77b91b6091701e4ae51a6f"), // :508
    ..DIVI_TEST
};


// ---- Pectara (docs/chains/pec.md; values from pectara's docs/chain-params.json, 2026-12-12) ----
// Mainnet has not launched (no genesis hash, no checkpoints, no BIP44 number), so there are no mainnet parameters yet:
// `params(Pec, Mainnet)` is `None` and dexd refuses to enable PEC on mainnet. Testnet and regtest are real.
static PEC_TEST: ChainParams = ChainParams {
    coin: CoinId::Pec,
    network: Network::Testnet,
    magic: [0xda, 0xca, 0xc5, 0xf7],                       // chain-params.json: dacac5f7
    default_port: 48334,
    protocol_version: 1,                                   // docs/chains/pec.md (min undecided)
    p2pkh_prefix: 0,                                       // no Base58 addresses
    p2sh_prefix: 0,
    p2sh_prefix_alt: None,
    wif_prefix: 0,
    bech32_hrp: Some("tpec"),
    segwit_only: true,
    bip44_coin_type: 1,                                    // testnet; mainnet has no SLIP-44 number yet
    tx_format: TxFormat::BitcoinSegwit,                    // segwit marker and flag, no nTime
    htlc_wrapper: HtlcWrapper::P2wsh,
    header_format: HeaderFormat::PecRandomX,
    tx_version: 2,
    pow: None,                                             // RandomX cannot be checked by a light client: checkpoints and peer agreement
    locktime_rule: LocktimeRule::MedianTimePast,           // BIP113, confirmed by the spike
    target_block_secs: 60,
    pow_limit_bits: 0,
    pow_retarget_timespan_secs: 0,
    pow_allow_min_difficulty: false,
    pow_no_retargeting: false,
    coinbase_maturity: 100,                                // testnet; mainnet 500
    min_confirmations: 30,                                 // decided 2026-12-10
    min_relay_fee_per_kb: Amount(1_000),                   // 1 base unit per vbyte (pectara mempool.zig min_fee_per_vb)
    dust_relay_fee_per_kb: Amount(3_000),                  // DEFAULT: pecd has no dust rule; dexd keeps outputs at 546 base units or more
    default_fee_per_kb: Amount(10_000),                    // DEFAULT: 10 base units per vbyte (0.00001 PEC)
    checkpoints: &[(4_000, hash32("b39e6ff5bae9b166910ac5770bd5961ce126bb53f52acb8cd27c2e6ccfcfd5b1"))], // from chain-params.json
    invalid_blocks: &[],
    min_peer_software: None,
    dns_seeds: &[],                                        // none: PEC has a built-in seed list instead (public_seeds)
    genesis_hash: hash32("dbd12f3da9256216d1db5ae7556c307dc7637e893b7f4cea791a48550820d69d"),
};

static PEC_REG: ChainParams = ChainParams {
    network: Network::Regtest,
    magic: [0xec, 0xd6, 0x8f, 0xfe],                       // ecd68ffe
    default_port: 48335,
    bech32_hrp: Some("rpec"),
    checkpoints: &[],
    genesis_hash: hash32("801d0a3e1545dee212182ce6570a82ef467cf7aa94430a3b995039abbbb115d0"),
    min_confirmations: 6,                                  // regtest only
    ..PEC_TEST
};

/// Parameters for a coin on a network, or `None` if the coin is not enabled yet
/// (PEC is added once its code is written and tested).
pub fn params(coin: CoinId, network: Network) -> Option<&'static ChainParams> {
    Some(match (coin, network) {
        (CoinId::Btc, Network::Mainnet) => &BTC_MAIN,
        (CoinId::Btc, Network::Regtest) => &BTC_REG,
        (CoinId::Ltc, Network::Mainnet) => &LTC_MAIN,
        (CoinId::Ltc, Network::Testnet) => &LTC_TEST,
        (CoinId::Ltc, Network::Regtest) => &LTC_REG,
        (CoinId::Rdd, Network::Mainnet) => &RDD_MAIN,
        (CoinId::Rdd, Network::Testnet) => &RDD_TEST,
        (CoinId::Rdd, Network::Regtest) => &RDD_REG,
        (CoinId::Divi, Network::Mainnet) => &DIVI_MAIN,
        (CoinId::Divi, Network::Testnet) => &DIVI_TEST,
        (CoinId::Divi, Network::Regtest) => &DIVI_REG,
        (CoinId::Pec, Network::Testnet) => &PEC_TEST,
        (CoinId::Pec, Network::Regtest) => &PEC_REG,
        _ => return None,
    })
}

/// Every enabled (coin, network) pair, for address lookups.
pub fn all_params() -> impl Iterator<Item = &'static ChainParams> {
    [&BTC_MAIN, &BTC_REG, &LTC_MAIN, &LTC_TEST, &LTC_REG, &RDD_MAIN, &RDD_TEST, &RDD_REG, &DIVI_MAIN, &DIVI_TEST, &DIVI_REG, &PEC_TEST, &PEC_REG].into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash32_reverses_display_order() {
        let h = hash32("000000000000000000000000000000000000000000000000000000000000abcd");
        assert_eq!(h[0], 0xcd);
        assert_eq!(h[1], 0xab);
        assert_eq!(h[31], 0);
    }

    #[test]
    fn dust_limits() {
        assert_eq!(params(CoinId::Ltc, Network::Mainnet).unwrap().dust_limit(), Amount(5460));
        assert_eq!(params(CoinId::Rdd, Network::Mainnet).unwrap().dust_limit(), Amount(546));
        assert_eq!(params(CoinId::Divi, Network::Mainnet).unwrap().dust_limit(), Amount(5460));
    }

    #[test]
    fn same_magic_on_ltc_and_rdd_mainnet_but_different_ports() {
        let l = params(CoinId::Ltc, Network::Mainnet).unwrap();
        let r = params(CoinId::Rdd, Network::Mainnet).unwrap();
        assert_eq!(l.magic, r.magic);
        assert_ne!(l.default_port, r.default_port);
    }

    #[test]
    fn divi_networks_are_distinct() {
        let m = params(CoinId::Divi, Network::Mainnet).unwrap();
        let t = params(CoinId::Divi, Network::Testnet).unwrap();
        let r = params(CoinId::Divi, Network::Regtest).unwrap();
        assert!(m.magic != t.magic && t.magic != r.magic && m.magic != r.magic);
        assert!(m.genesis_hash != t.genesis_hash && t.genesis_hash != r.genesis_hash);
        assert_eq!((m.default_port, t.default_port, r.default_port), (51472, 51474, 51476));
        assert_eq!(r.p2pkh_prefix, 139, "regtest shares testnet's prefixes");
        assert_eq!(m.bip44_coin_type, 301);
    }

    #[test]
    fn peer_software_versions_are_compared_part_by_part() {
        let m = PeerSoftware { name: "Reddoshi", min: [4, 22, 9, 6] };
        assert!(m.accepts("/Reddoshi:4.22.9.6/"));
        assert!(m.accepts("/Reddoshi:4.22.10/"), "a later release");
        assert!(m.accepts("/Reddoshi:4.22.9.10/"), "10 is later than 6, not earlier");
        assert!(m.accepts("/Reddoshi:5.0.0/"));
        assert!(m.accepts("/Reddoshi:4.22.9.6/Foo:1/"), "extra comments after the version");
        assert!(!m.accepts("/Reddoshi:4.22.9.5/"));
        assert!(!m.accepts("/Reddoshi:4.22.9/"), "4.22.9 is 4.22.9.0");
        assert!(!m.accepts("/Reddoshi:4.22.8/"));
        assert!(!m.accepts("/Satoshi:4.22.9.6/"), "another program");
        assert!(!m.accepts(""));
        assert!(!m.accepts("/Reddoshi:abc/"));
        assert!(!m.accepts("/Reddoshi:/"));
    }

    #[test]
    fn rdd_mainnet_refuses_the_invalid_block_and_old_peers_but_regtest_does_not() {
        let m = params(CoinId::Rdd, Network::Mainnet).unwrap();
        assert_eq!(m.invalid_blocks.len(), 1);
        assert_eq!(m.invalid_blocks[0].0, 6_728_799);
        assert!(m.min_peer_software.is_some());
        for n in [Network::Testnet, Network::Regtest] {
            let p = params(CoinId::Rdd, n).unwrap();
            assert!(p.invalid_blocks.is_empty() && p.min_peer_software.is_none());
        }
        for c in [CoinId::Btc, CoinId::Ltc, CoinId::Divi] {
            let p = params(c, Network::Mainnet).unwrap();
            assert!(p.invalid_blocks.is_empty() && p.min_peer_software.is_none(), "{c:?}");
        }
    }

    #[test]
    fn disabled_coins_have_no_params() {
        assert!(params(CoinId::Pec, Network::Mainnet).is_none());
    }

    #[test]
    fn the_least_trade_keeps_fees_at_or_under_a_tenth() {
        for c in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
            let p = params(c, Network::Mainnet).unwrap();
            let least = p.minimum_trade();
            assert!(least >= p.dust_limit(), "{c:?}");
            assert!(p.fee_share_percent(p.default_fee_per_kb, least.0) <= FEE_SHARE_BLOCK_PERCENT, "{c:?}: fees at the least trade");
            // and a little less is over the share, unless dust is what sets the least
            if least > p.dust_limit() {
                assert!(p.fee_share_percent(p.default_fee_per_kb, least.0 - least.0 / 20) > FEE_SHARE_BLOCK_PERCENT, "{c:?}: a bit less is too small");
            }
        }
    }

    #[test]
    fn the_least_btc_trade_is_the_known_figure() {
        // 20 sat/vB x 1,150 bytes = 23,000 sat of fees, which is a tenth of 230,000 sat
        let p = params(CoinId::Btc, Network::Mainnet).unwrap();
        assert_eq!(p.swap_fee(p.default_fee_per_kb), Amount(23_000));
        assert_eq!(p.minimum_trade(), Amount(230_000));
        assert_eq!(p.fee_share_percent(p.default_fee_per_kb, 230_000), 10);
        assert_eq!(p.fee_share_percent(p.default_fee_per_kb, 460_000), 5);
        assert_eq!(p.fee_share_percent(p.default_fee_per_kb, 0), u64::MAX);
    }
}
