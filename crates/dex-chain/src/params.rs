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

    /// The checkpoint the light client starts from when nothing else is asked: the newest one (the genesis block if
    /// there are none).
    pub fn newest_checkpoint(&self) -> (u32, Hash32) {
        self.checkpoints.last().copied().unwrap_or((0, self.genesis_hash))
    }

    /// The newest checkpoint at or below `height`, so that reading from it covers `height`. The genesis block when
    /// every checkpoint is higher.
    pub fn checkpoint_at_or_below(&self, height: u32) -> (u32, Hash32) {
        self.checkpoints.iter().rev().find(|(h, _)| *h <= height).copied().unwrap_or((0, self.genesis_hash))
    }

    /// A block height that is certainly at or before the block mined on `date` (seconds since 1970), counting back from
    /// the chain's tip. Block times wander, so the estimate is moved a twentieth of the span (and a day) further back:
    /// reading a little too much is fine, missing the first coins is not.
    pub fn height_before_date(&self, tip_height: u32, now: u64, date: u64) -> u32 {
        let span = now.saturating_sub(date);
        let blocks = span / u64::from(self.target_block_secs.max(1));
        let slack = blocks / 20 + 86_400 / u64::from(self.target_block_secs.max(1));
        u32::try_from(blocks.saturating_add(slack)).map_or(0, |b| tip_height.saturating_sub(b))
    }

    /// About when block `height` was mined (seconds since 1970), counting back from the tip at the chain's target
    /// block time. For telling the user a date; never used to decide anything.
    pub fn date_of_height(&self, tip_height: u32, now: u64, height: u32) -> u64 {
        now.saturating_sub(u64::from(tip_height.saturating_sub(height)) * u64::from(self.target_block_secs))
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
    // about every three months back to the first block, found over P2P on 2026-12-17 (tools/spikes/walk_headers.py): each hash
    // is known to at least 5 peers in distinct /16 networks. They only let a wallet be read from an earlier date;
    // the last one is where dexd starts when nothing else is asked.
    checkpoints: &[
        (12_960, hash32("00000000ef9cf5b5a7f5ebaf1e2b7d9aeae628b3bab248e0b0cbdf613b75ced8")),
        (25_920, hash32("00000000824d6fdf52e6c7a35c9317485b979f21dff5e6f3dc8d66e76b95aa1c")),
        (38_880, hash32("000000005f855f773317a0863c7d9c2d166b722c8b33b9054cb3002db5de5fe2")),
        (51_840, hash32("000000000db3127247096658a12622206f62f08929d8f43435ca69a149440383")),
        (64_800, hash32("000000000322fc0c08c85ae62ea54184d049bf995c18c99eff9f21825226b4fb")),
        (77_760, hash32("0000000000241ada1bef1eb541c87f73ef18afc6be31550313ddb5989d44db08")),
        (90_720, hash32("0000000000042751f341ee2dde050240cd8330401063dfdea21be270495bf360")),
        (103_680, hash32("000000000000c2b0ed94529fde2f38359325477858d6069ffc43b996d054210a")),
        (116_640, hash32("000000000000f06902d6e01be64ba51644bbc9973da7910f7884f86ddc343346")),
        (129_600, hash32("000000000000103517ac0e423f881bcb09bd67968c1ea0ac258a9a7dcb0d3132")),
        (142_560, hash32("00000000000002c1549acb6353ee45a1d5d43311c24993d6534ba08174521bf1")),
        (155_520, hash32("0000000000000d95fcc66319279673f2a798449b417514418b7da26902d2e660")),
        (168_480, hash32("000000000000044c4062993dde65682871077272f3fcd693a28a7bcc93574c88")),
        (181_440, hash32("00000000000000e527fc19df0992d58c12b98ef5a17544696bbba67812ef0e64")),
        (194_400, hash32("000000000000072d9a416b711243a46c4c9b9255bbdacc7ea6d625bb943cbaa8")),
        (207_360, hash32("000000000000041085ebba556925ee59ab9c37be7270370e7515d83441a2ee59")),
        (220_320, hash32("00000000000000b15cd0e7f91f6039a2c5eaee29040ed3c525f1c78f08d72fbd")),
        (233_280, hash32("00000000000001501fb1784bbf996553ea0143277657cd45fe96f1489aa1f93d")),
        (246_240, hash32("000000000000002da9a8c12e70a4c7e37ba4a51dd9133b7d8fb77f96850afe41")),
        (259_200, hash32("000000000000001a87a1b4e6e55f7e3225e6a98ff33d3543a8733ee8f0ff9145")),
        (272_160, hash32("00000000000000028465cbaff46f250aad462c42ea663c7084f8e311e3db8301")),
        (285_120, hash32("000000000000000009d105791570520629d73074703365a5121640b76ba46fe7")),
        (298_080, hash32("000000000000000041e279661f1de9f5c408fa295ebd10bbdfd29d2f24c710e4")),
        (311_040, hash32("00000000000000001c74cadedcafacf26af2abf70c39b05ab2e2dcd5ddcf1801")),
        (324_000, hash32("00000000000000000b9880c40075d763b2a5f04fc01444a6278c5d2d442cda0b")),
        (336_960, hash32("000000000000000013924c46192b0fc9fab37692fb3b8cf0c96b755beb8263a8")),
        (349_920, hash32("000000000000000015d6d73ca8ee41338ee746b7a1b2dccd2593bb296737e267")),
        (362_880, hash32("000000000000000014898b8e6538392702ffb9450f904c80ebf9d82b519a77d5")),
        (375_840, hash32("00000000000000000fbd815227747c1fe1712f31706ad220a7c515d1147563a9")),
        (388_800, hash32("00000000000000000b1b29a572af3a51a1088fb21004f7191af88af79d622c62")),
        (401_760, hash32("0000000000000000037a8d7bfb8e4c9258c96c8ddf8c75f6a9fbffe6f4cbd4b8")),
        (414_720, hash32("0000000000000000016e0f1ff3e8ebcaf1d556fbf8bf603b52015a057c5ab1a0")),
        (427_680, hash32("000000000000000002676503ee9e42e494808e57e4d88fda284f3014407604c9")),
        (440_640, hash32("000000000000000002532ac0d720f8176c28daad1ec1a92c0c542c726cb9cd62")),
        (453_600, hash32("000000000000000001b550160c047005c24f8e41bfccfc07d4f0b9d7bb5a9492")),
        (466_560, hash32("0000000000000000000da823559a41decf7fe1cb36355fed0403048fd8c2d178")),
        (479_520, hash32("000000000000000000f03ea24b1b1bda063777fa66bc7a5f2a9cf53fd2e21f7b")),
        (492_480, hash32("0000000000000000000ffed280f3424da497bfa647ebddf710054930b84b45ab")),
        (505_440, hash32("0000000000000000001e6e2af6dc1995301a1e2efab6e26d61f84783baee7ddc")),
        (518_400, hash32("0000000000000000002f4e9c859623a731f323774cde1ce1679c827709070d78")),
        (531_360, hash32("00000000000000000024cc9b1a541e336adb54dc2ce1e1a36d33ada63be5e490")),
        (544_320, hash32("0000000000000000000a5e9b5e4fbee51f3d53f31f40cd26b8e59ef86acb2ebd")),
        (557_280, hash32("0000000000000000001dfa6845579f366ebe0c76abbf920cc7ef8971129e9280")),
        (570_240, hash32("00000000000000000027b68db9d26885fec8dd3e785013f2355271b3ed991829")),
        (583_200, hash32("000000000000000000197b7a35e7cfb66c4eb3d8f502fefbfdb367e909c71892")),
        (596_160, hash32("0000000000000000000c10e0e5b32441f99b634952bdc48e9839c6a3b8c43603")),
        (609_120, hash32("00000000000000000008848436be9f73294d132bb29412007b746e653b20f2c2")),
        (622_080, hash32("00000000000000000002ecf54d4826d350803ee52566ad57caeba9eccdb0a974")),
        (635_040, hash32("0000000000000000000e0862a184c9cabd17392661b46124203899707bf93b2b")),
        (648_000, hash32("0000000000000000000f1418bf941254bb3413bf571aae9204deedc7fbc9bfa8")),
        (660_960, hash32("00000000000000000002de8db3218a441c33217555453e545e20ead1b825fa5f")),
        (673_920, hash32("0000000000000000000adc819f42252108433ad7329dd66794ba754922dc9c19")),
        (686_880, hash32("0000000000000000000b5273f5d443d38c3ce380a468eba5209d3317c126762c")),
        (699_840, hash32("0000000000000000000830702bece738df8d511e7790559aa5ed3e6c196f2304")),
        (712_800, hash32("00000000000000000001617d2aecf49d86b9093de91ff33832d186618bb20e0d")),
        (725_760, hash32("0000000000000000000907143bf272e051dd1596a343d445fdc39e159be80030")),
        (738_720, hash32("000000000000000000018b7b0a2950af261367628a56458ccaffa083d760efc3")),
        (751_680, hash32("000000000000000000096932fe1c456a715f6505053e224e58b0ad3d44779669")),
        (764_640, hash32("00000000000000000006a5a3e35fb1feef4804e35a61570756cf9285bfd0e847")),
        (777_600, hash32("00000000000000000006c873eb7c7554518cfe7a3bdb0448527fafa962d4ac70")),
        (790_560, hash32("000000000000000000036223e16716b18e6957c0a1fbc1836fbe6f8c8c2aa85a")),
        (803_520, hash32("0000000000000000000259a5fee057b0488a10938a8b3d36775c5dea6ea83f0b")),
        (816_480, hash32("0000000000000000000140f2c0090174230e2b409ce894efbbd6babfa04d6996")),
        (829_440, hash32("00000000000000000001026879226a8ded0dcbcd813f14be9e15ce37b1097351")),
        (842_400, hash32("00000000000000000001a1905d4d993db9105af59dc0801ab7f8914c3a5af9bf")),
        (855_360, hash32("000000000000000000031700e4ab7030c3e8ffeec948ad0692309b3179d94595")),
        (868_320, hash32("0000000000000000000216822afbbf072fb805eca95303f686c1e8dd7ccce31a")),
        (881_280, hash32("00000000000000000000b6097f22ed9c6ed881a876025f582220252b8c56cdd1")),
        (894_240, hash32("0000000000000000000109f12492a7e0a15d002a9af45e5be7596e415c4530ff")),
        (907_200, hash32("00000000000000000000ff0d4891e68cbfdd855050140eb359aec80231b6644d")),
        (920_160, hash32("000000000000000000007e8b582f0cf7d66f9680221b8a968d2414bc857114d0")),
        (933_120, hash32("0000000000000000000165e9732ea105effe7d62f2626786fc43364ae655d957")),
        (946_080, hash32("00000000000000000000136a3d7d16b39ea797f40cd60ffcb546b9232d1c8747")),
        (959_040, hash32("0000000000000000000205aa1dc48fc5adfeb70183fc61437f3e179287acc0b3")),
        (972_000, hash32("00000000000000000001f09a6919251b4c3dd5261ee68c8a17ec718667d35f20")),
        (979_450, hash32("0000000000000000000058b80be3b92cea8b110fa432bbaf543d2614ffe1096d")), // CANDIDATE: 11 of 12 peers in 11 netgroups, and two block explorers (2026-12-11)
    ],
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
    // about every three months back to the first block, found over P2P on 2026-12-17 (tools/spikes/walk_headers.py): each hash
    // is known to at least 5 peers in distinct /16 networks. They only let a wallet be read from an earlier date;
    // the last one is where dexd starts when nothing else is asked.
    checkpoints: &[
        (51_840, hash32("940fc64d7db72fc8791f194715cfaa804c1c4dd4f6cabb150750bd7ff6f87529")),
        (103_680, hash32("8d77a41edcf1389cb228e2ce2c3cbf064fbcb820d27dbccb12166636ea5cfa25")),
        (155_520, hash32("4602217f7edc55a9cb54578f0a3573d4aa4496f7bcdd3ea071f4796a8413cf8f")),
        (207_360, hash32("bb0eb162eb3f81e4817317ada0641232d7b2f4174f51cc855d1f965469622db2")),
        (259_200, hash32("53ef1d932d3f0d33cbb3e5160539ed6db7f9462152bd3b85939e4976094f8296")),
        (311_040, hash32("2627500913f76eb82e2884b89df10faa620c076f3a1d2c8f49d9a80bd58a189a")),
        (362_880, hash32("77a4b194e8c7f6600ed622b8f60cb9d96eeb0a0b837201e605de14016edfda39")),
        (414_720, hash32("43c7193d6473608b55e8689e44cb4cdcef78fc9d6c33fc2e69fa17d05aabdf5d")),
        (466_560, hash32("2777476385dfcab962958b4e0c43d79b0dd9e81ebd5205a326b006281187e974")),
        (518_400, hash32("cd5b6971db0c13fcc470e98f610ce2649cea7d7791878b370a2783264e749797")),
        (570_240, hash32("7c25565b71d35f3c49d6f17e15527a8de080d5d0cd913503e27627c88d0d3d01")),
        (622_080, hash32("8eb1b3e0f6b011ca52138294275f4de52ceef20cfdcf403536f0c3431c581a60")),
        (673_920, hash32("7b8faafe11a7e32727d0092f4515b876456ced83a2553de83b46965eff969184")),
        (725_760, hash32("6b2ac7ffb71fc5056c00fee8404813d7ea98e5f303a5ddb26c09fb397b51b7e7")),
        (777_600, hash32("2cbd78384be8f482a2fd2be10495ff7c59d0590f3999be0fb03c93f7bb3e3748")),
        (829_440, hash32("e0cf8a9ab72e574194f018e46388cc7b4ae9a43e4905568866ec507733a1cf95")),
        (881_280, hash32("2e0097ba577fb8cca49602483116af01f4a5ec5b94782bba611582042221da4f")),
        (933_120, hash32("7fb726fadd71e2ee598cf92e6faf17afaa1c5e3dc52b9e26a0c3221a8c90d896")),
        (984_960, hash32("b139c5337f649204660d1f173d4f4e1ad0430bd5b07ad8800d0cf37fd81ef599")),
        (1_036_800, hash32("ffe01a216a382f3f45c9399b957fac67fa81be54932e6c9ba309f8550d768cf9")),
        (1_088_640, hash32("da1a1f2ade1f1857ccbefef9de92510e1a1933db08f2c7c2beb760ed917eec08")),
        (1_140_480, hash32("0295936f96b34b69f783f11123f88a739399e2189362cde5508dcc7dfd10af66")),
        (1_192_320, hash32("28ab71c8f60a330793ada09eae708cdb16e972bc7c841ff22017cddf02107049")),
        (1_244_160, hash32("82697967d4c8d68073690886061152b45c8a8f8cc0e4b2a369d44a849d1b34d5")),
        (1_296_000, hash32("cf78b156fa637731b3b716b7c9ebf061094492f256b88fc4cc35918644c0fcd9")),
        (1_347_840, hash32("a5827ea59970da3ca14cf02733f62d8d91f9be5466d67feee57bcde0a3d77b94")),
        (1_399_680, hash32("5de890c4030c96c2c7af59d31926a0896b19bc1cc32da9b572025461cc1725b1")),
        (1_451_520, hash32("175c9f77ce667b80a3467974560b8b0c601c29593b772836509e53b311f5b765")),
        (1_503_360, hash32("439ee1422b364129b4e5313d8f537ea040d9ced5f7e3130e9e31bcd1621c934d")),
        (1_555_200, hash32("c4ff8ca33b4d52446482f6d9523db1312333371cb8939e68aba776941a7e120b")),
        (1_607_040, hash32("15197ae58e3dc19bb6ea392461eab5341d5042323fd0b6a375db51e3e0c197fe")),
        (1_658_880, hash32("71e7ecf0e69ed663d740c6d50125f99fa0f53e4a366b9c0c80ddb3b0972e5815")),
        (1_710_720, hash32("7b53a6f801f5da5c0081f2820669826c4d15cb6ed8e35cf75612836a13fd31c1")),
        (1_762_560, hash32("0033e87c8e679f01609baa6a9af1122dfc49032a1f536ea2ad86b893417502ad")),
        (1_814_400, hash32("e6869446f389dede0fffb15c56903bf9f1428b22708af8812d486fdba9fd745b")),
        (1_866_240, hash32("61a38cb08689bf4bb73c54d192db671622dc48fe0b864cb7208b9257ee4e756c")),
        (1_918_080, hash32("c9fc1fb4492048cb1fa7b2f9dc9ac8d7c2b8fd9231123e17aad0e946bfe8ee9f")),
        (1_969_920, hash32("4bfb035ea576bd0708d1a6b233bc45cce30f559b1bee92817e81dcef1025ed7f")),
        (2_021_760, hash32("16407645751eeba3bf409cbef800167a1c0f18747f8fb6f8f20740f41497339a")),
        (2_073_600, hash32("1d868999a6bd4509103d23ba88aeaea0520a9ee56f820957d0f8a28529ef1702")),
        (2_125_440, hash32("51b19466a32f9dd7da62ca3be1edeb31fe940c082a0f6274d0b335cfd32fe6d9")),
        (2_177_280, hash32("441a9a2394a62b3b55ff5d68d51b86829978a9cf40d6266399b5205ebabf56aa")),
        (2_229_120, hash32("95f659836a2ad78df2197756272c1c3915ff8b7b990ee31e8e21244f9336dea6")),
        (2_280_960, hash32("460aa7dadecad32700bfa9ae7875a7d1e87ad1720ebbd85ab87d22c1b5d2bd6d")),
        (2_332_800, hash32("6405e2c584dbb21c9d1d140c803d01d3e9635b6b043b61147a5268476ef58a33")),
        (2_384_640, hash32("7298bfbf30e86dfc8f5ee93b6b539ebe0187077921d1148ac2a165f9fdeca2ca")),
        (2_436_480, hash32("d2ebe504fc940a10daf8959de4a6acaca7c768c386f85ade1212c034fc0a5d04")),
        (2_488_320, hash32("629471c0e826ce1c4a1c605fbd4f899b73204ca657483d3c92c4226dc6641dfa")),
        (2_540_160, hash32("515f20320e2377db8dc0e4926d36500e896b3fbf14636a0eda6649c16960ab6a")),
        (2_592_000, hash32("18c9e6484cbf97ea3d745d0fffd95e86e44c3da03444dcce5087472eaa488612")),
        (2_643_840, hash32("594ea250bb0deb2e72d790e549d5b6a06fdca55ab5f6b541a6bf935a03bd57d0")),
        (2_695_680, hash32("2196a83a886004e4667802a289ba0ba07a69e4502a7db802b688af95441d2c3a")),
        (2_747_520, hash32("6b1dedd057d089a407236a1f48ab1a5ee5aff17e18722ed83979c0f72136646d")),
        (2_799_360, hash32("3e20efa3e5e48c031f773520a0ec7f0136190e7ca35029d804671bca0bf3fde6")),
        (2_851_200, hash32("7d146413f9e5627773066d4105964d62cda6ebaa0d678862edd6803ab1a462df")),
        (2_903_040, hash32("5eb71c5eee117de214b9c18057677bf9ed8e4da18993b528932016e05e8fc9c4")),
        (2_954_880, hash32("3a671fc111bdb67ba28188d519248859076b8b02a77eb0bd80367eb495874f44")),
        (3_006_720, hash32("db5a4e9dad58a0f1b38b5eb77b4c90b2c84669cbb02c2605ec2ec42b21d7497d")),
        (3_058_560, hash32("50a30bd53413d38670a30e2031033e1ccf49762f9913a4a39cf6dfa4ca64d83e")),
        (3_110_400, hash32("ccab9f024741c7308beebbcc0a636d57ea529879771be8297b6e4429b30df808")),
        (3_162_240, hash32("a3f3e1598438cf28b5bab2577532435da33b8ec63fce6360997d44166febb34c")),
        (3_214_080, hash32("30a2803693c4bc15289d97dd9dd06ad13f9974ce59ac4b201f8bb13545456516")),
        (3_227_350, hash32("3d75d757792588f5d78fa707a726fe08367e28148e89387fc62eba00089207c2")), // CANDIDATE
    ],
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
    // about every three months back to the first block, found over P2P on 2026-12-17 (tools/spikes/walk_headers.py): each hash
    // is known to at least 5 peers in distinct /16 networks. They only let a wallet be read from an earlier date;
    // the last one is where dexd starts when nothing else is asked.
    checkpoints: &[
        (129_600, hash32("264cb246d54d4ae2053d86bcee36bab351a51b4f51633cb80d015892e7c0f3c8")),
        (259_200, hash32("f69982a16fdd6e7047e1b185199f3b0b4d2ee3f387b2890c77f81661b25e97ba")),
        (388_800, hash32("62332eab258f4b7ca676b2587326c96cb1fab0f6d5d5d076ceb9fc1fa2a7ce75")),
        (518_400, hash32("814ef015357e246ae05c70bd782133874e2308215e07d5bb05019cdb31f2f73f")),
        (648_000, hash32("28d470567dd844e40fbd1f85e1ca1e0a3282ba562d8c5a030148b2ccb3b5af68")),
        (777_600, hash32("0ae7fa0cb65d5537bad8a09ecf6bb490386ba4c1525dd50949e7ea57ce3e7b3b")),
        (907_200, hash32("7e701dd853f5abc24b5826d61447ea5f1b8dbd87a6b12c79121911d43d013686")),
        (1_036_800, hash32("352857749b372c00721527bf612a99191ca96d4c5cf788764324a962af2acb1e")),
        (1_166_400, hash32("7f771574e5f9ef3573b0321627c968d91318c24a06e9a13597aad285a902f685")),
        (1_296_000, hash32("5d5f391ca38039c9fab05776ac369521bbad119df48cfc22d55306602d99ab43")),
        (1_425_600, hash32("d770becfe8261ba93547426bc3baac316d6afc9598c3f6357bbc40f8f1de9fce")),
        (1_555_200, hash32("eb84c38a30cd03db7a9bb9249ab6b60a6f0c40d402ee1119bae730f7feb1363f")),
        (1_684_800, hash32("6adc5bb0f73421ff35b3f4938ef0ac9c5f8b36e67940d13539f8a67134d78e5d")),
        (1_814_400, hash32("1104d780af7f8db7fb5567eeb09704a4ce687ffe09cb03014f4280b13f9765d8")),
        (1_944_000, hash32("cac8e976171f7a57fb551080e0a40937d90d0301467d2705036ba6af4579e48e")),
        (2_073_600, hash32("1e868c0a7f35ec3544302e6f147f0405ed1dd2f4b2553a5ce772c9ffa98668f4")),
        (2_203_200, hash32("5794733133f6cc5fab03f1331ee2c0c9382dd28f1af66cf3cf3bfeec7c0fca07")),
        (2_332_800, hash32("1ee847d435676b4966737a3de501c3bbef183c32e2c1d1f8f52c9b0044a9ebe9")),
        (2_462_400, hash32("c0b62650d895c061d0c73e5564bec9128afda6e4030e8763f04d08f9ddfafa9a")),
        (2_592_000, hash32("9dc6600caabf4b3c795f8de43feb2ef1d170eb63136f27656efeccaced3e8cae")),
        (2_721_600, hash32("6b0f7f13971a08c9380a740c41bd617ffa3e44a021e60caae14614832eaa311e")),
        (2_851_200, hash32("6022343ff500352b54ed3bf2407029976041916051fed0625a1f17ae1be19e83")),
        (2_980_800, hash32("eec4b4a71ac963b899d60a60978110aa6925bff50e6d507c964f0b6329d5b90b")),
        (3_110_400, hash32("97c0ba4864c0bffd64dd664c09a7de1b6134fc1501ee517c4229a5bbce73b564")),
        (3_240_000, hash32("9cc62dd3c790a81ada89e4a3cddef0efc632192b1638212c78bc46205b4d6c00")),
        (3_369_600, hash32("29d42d518bcca15baeed363d533808c6918150e18fc2cc45e20c78f29e283c21")),
        (3_499_200, hash32("ba140ae73ec41c00ff0edeaa81fae698123a3a1cce1332ccf9b5e979172708e0")),
        (3_628_800, hash32("19f64d0de0f88d33ca51ae92cc81940ca5ba846488730a6abe5ae3b3bbaea575")),
        (3_758_400, hash32("0d33fa12627674c7d364e623606423725f4c543f5d47a58064c99428f9b0c990")),
        (3_888_000, hash32("863ed37dfa16ec8090f4518d894cd60bf5fa67743ab642299a2f72eb25c40959")),
        (4_017_600, hash32("657fd6f0046f6ce7af667414b3df9cb8b8510b9dbaf9dc2d6fba53b448c892bd")),
        (4_147_200, hash32("6cd78272b91abeb808c4e0f44561a0fcd2ecd9195bdbada2039eb5373d56a3e0")),
        (4_276_800, hash32("dd53327de1671c16145ccdae54b20775ec5f25983e0bf433b294920610d46940")),
        (4_406_400, hash32("c67020acca234a858a585cb35c68484469a43fac199e3c2aa56d6d62bdd09f04")),
        (4_536_000, hash32("df28a9658ba2f18009dc0c0527ca312b1796fb031d831405fe4813f8b8382648")),
        (4_665_600, hash32("77eaba4ae4ad67857d7433df36873e1b696ef49a47fbfd204f38f5b0e5404140")),
        (4_795_200, hash32("f6db313d47839cae99698fb633cbab564e5b9ad5100304f59afea0ba817c02f7")),
        (4_924_800, hash32("0c4417c521646459c7971e2d72c8e72d970785d73bce578760075e4491833673")),
        (5_054_400, hash32("219a1937d62ecb38891e1bfecd827cbd81e69e82f125daab252f08348970f1fe")),
        (5_184_000, hash32("92882cfbb3b4f01753a22da9c83a5ec0e6b3d1788a06116110750f7f08b35f83")),
        (5_313_600, hash32("60322dbbc5a7d6cb948a77cf868ab006d4a3a94ac58feefb22b87abe3a8cc140")),
        (5_443_200, hash32("a0a4250a3057a18854ea84037662cf5e37bb68a25b82006832a3787c419665ff")),
        (5_572_800, hash32("17b12728fb6e6f0cce5de3861fb65e9053465e03084c4048124e1e9a28030544")),
        (5_702_400, hash32("7eefbdfc781b936b8974f4c577cca1a486a18de9e7b88cd04a89d45ece132110")),
        (5_832_000, hash32("7497043123ac8050562da6ad57c9b0c26f7368d4fe84150a74fe570e0f1a5680")),
        (5_961_600, hash32("7066a4139a4c92b3a400733e07f1d988ba7b4e5a92b8d63ecc45f2461e3101a0")),
        (6_091_200, hash32("b29907ceaab43ca43f6c34704cc7d7e2dc1b1fa3dace4b770bb2134ad0a46cdf")),
        (6_220_800, hash32("f3116319b0d0095857291a23b9cd6294e42dbf05161a8f90bf1f0db564578857")),
        (6_350_400, hash32("33038de10f113597d78ddfa85da608046d57f43567efaef84ba345772cc72bc7")),
        (6_480_000, hash32("48c5536b293e0e8f6ab1e9cb6e5eed80ac9dadaa1ee3bf54b358ea6e0d75e166")),
        (6_609_600, hash32("bdf5f1c5ed91a6c21ece4f11b22d122bb91dc6e8e36b977ff67c6b88f043a039")),
        (6_728_501, hash32("c77f19bcd4126cc42ca1e87c8fd0ada5e817bb374a0ba675869c6d0c1e206782")), // CANDIDATE: below the 2026-12 split (block 6,728,799), so old and new nodes share it; 24 of 24 peers in 24 netgroups confirmed it (2026-12-12)
    ],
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
    // about every three months back to the first block, found over P2P on 2026-12-17 (tools/spikes/walk_headers.py): each hash
    // is known to at least 5 peers in distinct /16 networks. They only let a wallet be read from an earlier date;
    // the last one is where dexd starts when nothing else is asked.
    checkpoints: &[
        (129_600, hash32("981a83944eb99a1c0df114d30dc57215573daa8e08110576257042c1e9406152")),
        (259_200, hash32("ef5727aa6417207b9d7c7141dfe57ba05254b721fce67c463244dd21fd72c807")),
        (388_800, hash32("2fd40c7b2e8ec111eaa16bcfe2615a39092ba3a7a7408f28264047fd1d4250a1")),
        (518_400, hash32("bea5abcef8419955c3aa1bab919a0d68ed7bed412c21cc1a6fb7f1ebc9aa8f51")),
        (648_000, hash32("ae39d273e63dda9ccf3a7ee27c39bf561444d1a584f79ec81bfe20d927b7c44d")),
        (777_600, hash32("81aeac0cbcc8cf10fb7c2d9025f029c18c71b86c56c74dd63e935b4fd50812f8")),
        (907_200, hash32("ea50292cafc65217ac53165ccd14aa7d28df2f80cab83f0329f415ab76eeae4b")),
        (1_036_800, hash32("42b61be85aab1ba0ff105a08b60a30d3f67d2447f974aaa3f3166c7061e529a4")),
        (1_166_400, hash32("6a4032d11cffd2f0c97d466ba63b2fe80971a6dc147e5e95962a62b6fdd27efb")),
        (1_296_000, hash32("72a432ad9ed37bdba02f8fe1e8e9f2e4a49e4344287e649e62b2fdb9f832a947")),
        (1_425_600, hash32("0423405359e8a2b13ca6ae07e91047a5ecdd0e543ed51dff98c659f81bc75eec")),
        (1_555_200, hash32("ce60bbfe20f1e6ac647a7d46ac09746b6a0cbc022e16a77d636d82f8b2af3eac")),
        (1_684_800, hash32("ac8f40214fd26bedd935dcf5b2c70c3f01071615aab61a031e298bfc36ef8146")),
        (1_814_400, hash32("2ac3dfd2fdc2939cfa956672e1ba03b689de62d7ba81964c5808c9ef2a869a3f")),
        (1_944_000, hash32("8f0755c0dec48a5c0cb4ef26caea2bfd8f9da7ea7664c17e8f8657313ed99f83")),
        (2_073_600, hash32("5192725ea9a5943c3fcb0b432cea91ae70fa8211ffedc4716db48b7f13855a73")),
        (2_203_200, hash32("0ce0a9c421e239c7c5fd5f7286d1b0c47c303b11ae30db1af561d69834bc3af9")),
        (2_332_800, hash32("b28b1a8a7a8d60b7bb66f78bcc4e2ad91b35fb2f482d17abc2901f72b31e71ee")),
        (2_462_400, hash32("830d9c333c2b8d81bdbb5605da832dac2ed6ecef797a155a44c0a9e8cd45faf9")),
        (2_592_000, hash32("2d2ed793a68f3bd48ec5d6e923ab8073b7f6037ef76f49c29678dfbe3a73aeb4")),
        (2_721_600, hash32("88d67437e54c853002635ba624b70cd1995614378ca640430388f7e056628026")),
        (2_851_200, hash32("18389295724783761bebe47f0e268a350ce54483166d638af88eedc8aeed3874")),
        (2_980_800, hash32("3459604319f1a6b20f3c970c449e87f0f9942b1f79433829d017c40ba63a9569")),
        (3_110_400, hash32("2e4d1831a8a64795264d2792e5ae4df733e04e767f4edcf3b5a3acab3ec1fa29")),
        (3_240_000, hash32("7ef9befe8c935d9fbdfcb897dad201af42ef95687f53dbd51d11c305582a0244")),
        (3_369_600, hash32("9075f94463a17b22bd937c7664537b1f31701f318ff0e8a267f381c2f49c9862")),
        (3_499_200, hash32("cb400ea9c7725d2a3c887acd23eb6cb5cdc721cf4f13d6665df98e0ae740d274")),
        (3_628_800, hash32("9e65a92947197b879f33af52c365fdac3da3caa95b921a0eb778d58700fdd549")),
        (3_758_400, hash32("5bff76db259cd882581638dd0090028043ca1e530935e3e7d9049a606928b409")),
        (3_888_000, hash32("f7f28e471ad9738b9cc9a279f8af3b4f009d0a5d32001690060cb982e921c7da")),
        (4_017_600, hash32("b3f1183863b7f32620eb892d49c08af6eb637edddc65bdd9adcbeaedd7c174c6")),
        (4_147_200, hash32("de563c93cf4fc5746294c50bd15d4fcf4c0c48c1d4097e1a5fc2ed3cb4d585c6")),
        (4_276_800, hash32("064ebf55c03f6bd698d907343b4d54b44e5939b70929e36949e1fccd59a74f94")),
        (4_340_412, hash32("53ed912889032e6e516db365169c46c0f383a14b3b57d2319993fe8aad2b6528")), // CANDIDATE
    ],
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
    fn checkpoints_rise_and_the_start_covers_the_height_asked_for() {
        for c in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
            let p = params(c, Network::Mainnet).unwrap();
            assert!(p.checkpoints.windows(2).all(|w| w[0].0 < w[1].0), "{c:?}: checkpoints must rise");
            assert_eq!(p.newest_checkpoint(), *p.checkpoints.last().unwrap());
            // every height is covered by the checkpoint chosen for it, and nothing newer would do
            for h in [0, 1, p.checkpoints[0].0, p.checkpoints[0].0 + 1, p.checkpoints.last().unwrap().0, u32::MAX] {
                let (cp, _) = p.checkpoint_at_or_below(h);
                assert!(cp <= h, "{c:?} height {h}");
                assert!(p.checkpoints.iter().all(|(x, _)| *x <= cp || *x > h), "{c:?} height {h}");
            }
            assert_eq!(p.checkpoint_at_or_below(0), (0, p.genesis_hash), "{c:?}: asking for everything starts at the genesis block");
        }
    }

    #[test]
    fn a_date_becomes_a_height_that_errs_towards_reading_too_much() {
        let p = params(CoinId::Rdd, Network::Mainnet).unwrap(); // 60-second blocks
        let tip = 6_740_000u32;
        let now = 1_800_000_000u64;
        // 100 days back is 144,000 blocks; the estimate goes a twentieth and a day further
        let h = p.height_before_date(tip, now, now - 100 * 86_400);
        assert_eq!(h, tip - 144_000 - 7_200 - 1_440);
        assert_eq!(p.height_before_date(tip, now, now), tip - 1_440, "even today steps back a day");
        assert_eq!(p.height_before_date(tip, now, 0), 0, "a date before the chain started: from the start");
        assert_eq!(p.height_before_date(tip, now, now + 86_400), tip - 1_440, "a date in the future counts as today");
        assert_eq!(p.date_of_height(tip, now, tip - 1_440), now - 86_400);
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
