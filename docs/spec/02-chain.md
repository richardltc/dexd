# M2 Chain layer (`dex-chain`) and `dex-node`

**Prerequisites:** M0 is complete for at least LTC and RDD (their chain files are marked SWAPPABLE, with vectors), plus M1.
**Goal:** pure, well-tested code to describe each chain, build and sign transactions, and handle the HTLC. No networking. This stage also moves the shared daemon state out of `dex-rpc` and adds network selection.

Build order: LTC → RDD → DIVI → PEC. A coin is added only once its chain file is SWAPPABLE and its HTLC regtest spike has passed (the spikes were **not** run in M0 for lack of daemon binaries; see `docs/chains/*.md`).

## Part A: `dex-node` refactor and network selection

1. Create `crates/dex-node`, and move `Node`, `NodeSettings` and the wallet slot logic out of `dex-rpc/src/node.rs` into it. `dex-node` owns the services (wallet, store, and later the chains, swaps and network). `dex-rpc` only maps RPC methods to `dex-node` calls and converts errors.
   - Keep every existing RPC method and test behaving identically. The 21 existing tests must pass unchanged, apart from import paths.
2. Add `Network` and `CoinId` to `dex-types` (see shared.md). Add `network` to `dexd.toml` and `--network` to `dexd` and `dex-cli`. Non-mainnet data goes in `~/.dexd/<network>/`. `dex-cli --network regtest` finds the right cookie.
3. Add `Amount` and `Price` to `dex-types`, with parsing and formatting (see shared.md), and property tests: `parse(format(x)) == x`; parsing rejects bad input; the arithmetic never panics.
4. Add the error codes this stage needs, in the 1200 range (e.g. `CoinNotSupported`, `InvalidAddress`, `InsufficientFunds`, `FeeTooHigh`).

## Part B: `crates/dex-chain`

Dependencies: `bitcoin` (for script, hashes, secp256k1, bip32, base58 and bech32 only), `dex-types`. **Do not** use `bitcoin::Transaction` as the model, because it cannot represent chains with extra fields.

### Chain parameters
```rust
pub struct ChainParams {
    pub coin: CoinId,
    pub network: Network,
    pub magic: [u8; 4],
    pub default_port: u16,
    pub protocol_version: u32,
    pub p2pkh_prefix: u8,      // or Vec<u8> if M0 finds multi-byte prefixes
    pub p2sh_prefix: u8,
    pub wif_prefix: u8,
    pub bech32_hrp: Option<&'static str>,
    pub bip44_coin_type: u32,
    pub decimals: u8,
    pub tx_format: TxFormat,              // Bitcoin (LTC, DIVI: DIVI has no witness), BitcoinSegwit (LTC, PEC), BitcoinWithTime (RDD: nTime after nLockTime when version > 1)
    pub sighash: SighashAlgo,             // Legacy (LTC/RDD/DIVI P2SH inputs), Bip143 (PEC P2WSH, LTC segwit)
    pub htlc_wrapper: HtlcWrapper,        // P2sh (LTC, RDD, DIVI) | P2wsh (PEC)
    pub tx_version: i32,                  // version dexd creates: 2 on RDD (required for nTime), 1 or 2 elsewhere (see chain files)
    pub header_format: HeaderFormat,      // enum, from M0
    pub pow: Option<PowAlgo>,             // None for PoS-only chains
    pub locktime_rule: LocktimeRule,      // MedianTimePast | TipTime
    pub target_block_secs: u32,
    pub min_confirmations: u32,           // for swaps; from M0
    pub min_relay_fee_per_kb: Amount,
    pub dust_limit: Amount,
    pub default_fee_per_kb: Amount,       // used until the light client can estimate
    pub checkpoints: &'static [(u32, [u8; 32])],
    pub dns_seeds: &'static [&'static str],
    pub fixed_seeds: &'static [SocketAddr],
    pub genesis_hash: [u8; 32],
}
pub fn params(coin: CoinId, network: Network) -> &'static ChainParams;
```
Every value is copied from `docs/chains/<coin>.md`, with a comment giving the source line. Regtest values are used in tests.

### Transactions
```rust
pub struct Tx { pub version: i32, pub time: Option<u32>, pub inputs: Vec<TxIn>, pub outputs: Vec<TxOut>, pub lock_time: u32 }
pub struct TxIn { pub prev: OutPoint, pub script_sig: ScriptBuf, pub sequence: u32 }
pub struct TxOut { pub value: Amount, pub script_pubkey: ScriptBuf }
impl Tx {
    pub fn serialize(&self, p: &ChainParams) -> Vec<u8>;
    pub fn deserialize(bytes: &[u8], p: &ChainParams) -> Result<Tx, ChainError>;  // strict; rejects trailing bytes
    pub fn txid(&self, p: &ChainParams) -> Txid;
    pub fn sighash(&self, input: usize, script_code: &Script, p: &ChainParams) -> [u8; 32];
}
```
- Support the segwit marker to **parse** transactions seen on chain, and to **build** PEC's P2WSH funding, claim and refund transactions (witness data, BIP143 sighash). On LTC, RDD and DIVI, dexd creates non-segwit transactions only.
- RDD: `Tx::time` is set to the current time on creation, and is not covered by the signature. Tests must show that changing `time` changes the txid but not the validity of signatures.
- LTC: transactions with MWEB data must parse, or be skipped with a typed error, never a panic.

### Addresses
`Address::parse(s, params)` and `Display` for P2PKH and P2SH, plus bech32 P2WPKH where the chain has segwit (receive-only, for user convenience). The parser rejects an address that belongs to another coin or network, with a plain-English error such as "this is a Litecoin testnet address, but dexd is on mainnet".

### HTLC module (`dex_chain::htlc`)
```rust
pub struct HtlcParams { pub secret_hash: [u8; 32], pub recipient: PublicKey, pub refund: PublicKey, pub locktime: u32 }
pub fn redeem_script(h: &HtlcParams) -> ScriptBuf;                    // exactly as shared.md
pub fn parse_redeem_script(s: &Script) -> Option<HtlcParams>;         // strict template match
pub fn p2sh_script_pubkey(h: &HtlcParams) -> ScriptBuf;
pub fn build_claim(p: &ChainParams, utxo: (OutPoint, Amount), h: &HtlcParams, secret: &[u8; 32],
                   key: &SecretKey, to: &ScriptBuf, fee: Amount) -> Result<Tx, ChainError>;
pub fn build_refund(p: &ChainParams, utxo: (OutPoint, Amount), h: &HtlcParams,
                    key: &SecretKey, to: &ScriptBuf, fee: Amount) -> Result<Tx, ChainError>;
pub fn extract_secret(spend: &Tx, htlc_outpoint: &OutPoint, h: &HtlcParams) -> Option<[u8; 32]>;  // verifies SHA256
```
- `build_*` refuse an output below dust, or a fee above 10% of the amount (`FeeTooHigh`), unless the caller passes an explicit override.
- Signing uses low-S, `SIGHASH_ALL`, and RFC 6979 deterministic nonces (the secp256k1 default).

### Funding transactions and coin selection
```rust
pub fn build_payment(p: &ChainParams, utxos: &[WalletUtxo], outputs: &[(ScriptBuf, Amount)],
                     change: ScriptBuf, fee_per_kb: Amount, keys: &dyn KeySource) -> Result<Tx, ChainError>;
```
- Coin selection **[default]**: largest-first until the amount plus the fee is covered. Change below dust is added to the fee, but never more than `dust_limit`. The choice is deterministic for the same input, which keeps it testable.
- Fees are calculated from the exact signed size (sign once, measure, re-sign if needed) and are never below `min_relay_fee_per_kb`.

### Wallet key helpers (in `dex-wallet`, using `dex-chain` params)
- `Wallet::receive_key(coin, index)`, `change_key(coin, index)`, `swap_key(coin, swap_index)` (the paths in shared.md).
- `Wallet::swap_secret(coin, swap_index, swap_id) -> Zeroizing<[u8; 32]>` (the derivation in shared.md).

## Tests (acceptance)
- [ ] `Amount` formatting and parsing are right for PEC's 6 decimals as well as the 8 of the others.
- [ ] For each enabled coin: every M0 vector from `tools/spikes/<coin>/vectors.json` round-trips (deserialize → serialize gives the same bytes; txid matches), and the claim and refund transactions rebuilt by `dex-chain` from the same inputs are **byte-identical** to the spike's.
- [ ] HTLC: build/parse round trip; `parse` rejects every one-byte mutation of a valid script; `extract_secret` rejects a wrong-length or wrong-hash secret.
- [ ] Address vectors (at least 3 per coin and network, taken from the chain's own tests or a node), plus wrong-network rejection.
- [ ] Known BIP44 address per coin from the "abandon … about" phrase, checked against an independent wallet or the coin's own node (`importprivkey`/`dumpprivkey` or the equivalent), with the source cited.
- [ ] Property tests (`proptest`): `Tx` serialization round trip; coin selection never overspends, never creates dust change, and the fee is always ≥ the minimum.
- [ ] Ignored integration test per coin (needs `LITECOIND` etc.): start a regtest node; mine; fund an HTLC built by dex-chain; claim it; check the node accepted it. Do the same for a refund after the locktime.
- [ ] The existing M1 tests pass after the `dex-node` refactor.

## Out of scope
Networking, chain syncing, balances (M3); swap logic (M4).
