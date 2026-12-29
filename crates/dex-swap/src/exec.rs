//! The executor: the only place where a swap meets the outside world. It looks at both chains, feeds events to
//! the pure machine, **saves the new state first**, and only then performs the actions (send a message, watch a
//! script, build and sign a transaction, broadcast). Everything it needs comes in through traits, so tests run it
//! against `MockBackend` and a fake wallet.

use crate::machine::*;
use crate::timing::propose_timelocks;
use crate::types::*;
use crate::watch::{SignedSpend, WatchJob};
use async_trait::async_trait;
use bitcoin::ScriptBuf;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use dex_chain::htlc::{HtlcParams, SpendOptions, build_claim, build_refund, complete_presigned, extract_secret, presign_spend, script_pubkey};
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_spv::{ChainBackend, SpvError};
use dex_store::Store;
use dex_types::{Amount, CoinId, DexError, ErrorCode, Network};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;
use zeroize::Zeroizing;

/// What the executor needs from the wallet. The swap keys are re-derived from the recovery words on demand and
/// are never stored by the swap engine.
#[async_trait]
pub trait SwapWallet: Send + Sync {
    /// A fresh swap index from a persistent counter, never reused.
    fn next_swap_index(&self) -> Result<u32, DexError>;
    fn swap_key(&self, coin: CoinId, index: u32) -> Result<Zeroizing<[u8; 32]>, DexError>;
    fn swap_secret(&self, coin: CoinId, index: u32, swap_id: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DexError>;
    /// A receive address never handed out before, moved past (and saved) before it is returned, so nothing else is given
    /// it. A swap asks once for its claim (and for its refund only when the funding had no change), and keeps it.
    fn new_receive_script(&self, coin: CoinId) -> Result<ScriptBuf, DexError>;
    /// Is this one of the wallet's own scripts (to recognise the change of a funding transaction)?
    fn owns(&self, coin: CoinId, script: &ScriptBuf) -> bool;
    fn fee_per_kb(&self, coin: CoinId) -> Amount;
    /// Builds and signs a transaction paying exactly `amount` to `script` from the wallet's coins, and reserves
    /// the inputs it spends. Returns `InsufficientFunds` when the wallet cannot pay.
    async fn fund(&self, coin: CoinId, script: ScriptBuf, amount: Amount) -> Result<Tx, DexError>;
}

#[async_trait]
pub trait SwapTransport: Send + Sync {
    /// Sends a message to the counterparty. Delivery is best effort: the machine never depends on it.
    async fn send(&self, swap_id: &[u8; 32], msg: SwapMessage);
}

/// Finds other dexds to watch a swap (see `watch`): one in which we lock second, or in which we took the offer and lock
/// first.
#[async_trait]
pub trait SwapGuard: Send + Sync {
    /// Called every round from when our funding is signed, before it is sent, until the swap ends. `job` is the encoded
    /// `WatchJob` to leave with them (`None` when none could be signed). Returns whether the coins may be locked. Must
    /// answer at once: the asking goes on in the background.
    async fn cover(&self, swap_id: &[u8; 32], job: Option<&[u8]>) -> bool;

    /// Must every swap of ours be watched, also one that began with our own offer and in which we lock first?
    fn always(&self) -> bool {
        false
    }
}

pub struct Env {
    pub store: Arc<Store>,
    pub network: Network,
    pub a: Arc<dyn ChainBackend>,
    pub b: Arc<dyn ChainBackend>,
    pub wallet: Arc<dyn SwapWallet>,
    pub transport: Arc<dyn SwapTransport>,
    /// The local clock, in Unix seconds.
    pub clock: Arc<dyn Fn() -> u32 + Send + Sync>,
    /// Where a plain-JSON second copy of each swap is written after every save (no secrets), as a way back if the
    /// database is lost. `None` writes no copies.
    pub copy_dir: Option<std::path::PathBuf>,
    /// Who looks for watchers. `None` locks without any.
    pub guard: Option<Arc<dyn SwapGuard>>,
}

/// A funding output seen on a chain; kept so that a spend can still be found after the output is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fund {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value: u64,
    pub confirmations: u32,
}

/// Everything saved for one swap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub state: SwapState,
    pub swap_index: u32,
    pub network: Network,
    pub fund_a: Option<Fund>,
    pub fund_b: Option<Fund>,
    /// Where the light client starts looking for each HTLC.
    pub watch_from: [u32; 2],
    /// Spends signed ahead of time, while the wallet was unlocked, so that a claim or refund still goes out if dexd
    /// restarts and nobody unlocks the wallet in time. Keyed by `purpose_key`.
    #[serde(default)]
    pub presigned: BTreeMap<String, Presigned>,
    /// Where each of our spends pays, keyed by `purpose_key`, chosen once and kept: every rebuild, fee bump and spend
    /// signed ahead pays the same address. A refund goes back to the funding's own change address (already used, and
    /// already linked to this swap on the chain); a claim gets a fresh address. Never the next address the Wallet page
    /// would hand out, and never one another swap uses. (Records saved before this choose on first use.)
    #[serde(default)]
    pub payout: BTreeMap<String, Vec<u8>>,
    /// Only when this swap is watched (`Swap::watched`): what is left with the dexds that watch this swap (an encoded `WatchJob`; no key, no secret).
    /// Signed together with our funding, so it can be handed out again after a restart with the wallet locked.
    #[serde(default)]
    pub watch_job: Option<Vec<u8>>,
    /// The one who took the offer locks first, and the offer's owner second. The engine's roles are about who locks first
    /// (`Role::Maker`), so in such a swap they are not about who made the offer.
    #[serde(default)]
    pub taker_first: bool,
    /// Random bytes of our own that go into the swap's secret (only for whoever holds it). The other side may choose the
    /// swap's id, and a wallet restored from its words counts its swaps from the start again: without this it could make
    /// us use a secret it already knows. No secret by itself: the key is needed too. `None` in records saved before this.
    #[serde(default)]
    pub secret_salt: Option<Vec<u8>>,
}

/// What stands for the swap in the making of its secret (`SwapWallet::swap_secret`): its id, mixed with our own random
/// bytes. Records without those used the id itself.
pub fn secret_id(swap_id: &[u8; 32], salt: Option<&[u8]>) -> [u8; 32] {
    let Some(salt) = salt else { return *swap_id };
    let mut data = b"dex/swap-secret-id/v1".to_vec();
    data.extend_from_slice(swap_id);
    data.extend_from_slice(salt);
    sha256::Hash::hash(&data).to_byte_array()
}

impl Record {
    pub fn secret_id(&self) -> [u8; 32] {
        secret_id(&self.state.swap_id(), self.secret_salt.as_deref())
    }
}

/// A claim or refund signed in advance. The signature does not cover the unlock script, so for a claim the secret
/// is put in when it is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presigned {
    /// The spend without its unlock script (serialized).
    pub skeleton: Vec<u8>,
    pub sig: Vec<u8>,
    /// Only for the maker's claim of coin B: the secret, which is derived from the recovery words and so cannot be
    /// re-derived while the wallet is locked. It is only worth something to the maker's own claim (the payout
    /// address is signed into the spend) and the maker reveals it at that claim anyway.
    pub secret: Option<Vec<u8>>,
    /// The amount of the output this spend takes (a segwit signature commits to it; 0 in records saved before PEC).
    #[serde(default)]
    pub value: u64,
}

/// The HTLC of one side as agreed in the terms.
fn htlc_of(state: &SwapState, side: Side) -> Option<HtlcParams> {
    let t = state.terms.as_ref()?;
    let p = &state.proposal;
    let pk = |k: &Key33| PublicKey::from_slice(&k.0).ok();
    Some(match side {
        Side::A => HtlcParams { secret_hash: t.secret_hash, recipient: pk(&p.taker_recipient_pk_a)?, refund: pk(&t.maker_refund_pk_a)?, locktime: t.t1 },
        Side::B => HtlcParams { secret_hash: t.secret_hash, recipient: pk(&t.maker_recipient_pk_b)?, refund: pk(&p.taker_refund_pk_b)?, locktime: t.t2 },
    })
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A swap as plain JSON: its terms, contracts, funding and the refund transaction if one was signed ahead. It never
/// holds a secret or a key (the swap's secret and keys come from the recovery words), so it is safe to keep around,
/// and everything needed to finish the swap by hand is in it.
pub fn export_json(rec: &Record) -> serde_json::Value {
    use serde_json::json;
    let st = &rec.state;
    let side_json = |side: Side, fund: &Option<Fund>| {
        let coin = if side == Side::A { st.proposal.coin_a } else { st.proposal.coin_b };
        let amount = if side == Side::A { st.proposal.amount_a } else { st.proposal.amount_b };
        let h = htlc_of(st, side);
        let p = params(coin, rec.network).ok();
        let refund = h.zip(p).and_then(|(h, p)| {
            let saved = rec.presigned.get(purpose_key(if side == Side::A { BuildPurpose::RefundA } else { BuildPurpose::RefundB }))?;
            let skeleton = Tx::deserialize(&saved.skeleton, p).ok()?;
            complete_presigned(p, &skeleton, Amount(saved.value), &saved.sig, &h, None).ok().map(|tx| hex(&tx.serialize(p)))
        });
        json!({
            "coin": coin.ticker(),
            "amount_units": amount,
            "redeem_script": h.map(|h| hex(dex_chain::htlc::redeem_script(&h).as_bytes())),
            "contract_script_pubkey": h.zip(p).map(|(h, p)| hex(script_pubkey(p, &h).as_bytes())),
            "refund_not_before_unix": h.map(|h| h.locktime),
            "funding": fund.as_ref().map(|f| json!({"txid": Txid(f.txid).to_string(), "vout": f.vout, "value_units": f.value})),
            // our own signed refund, ready to broadcast with any tool once the refund time has passed
            "signed_refund_tx": refund,
        })
    };
    json!({
        "format": 1,
        "swap_id": hex(&st.swap_id()),
        "network": rec.network.name(),
        "role": if st.role == Role::Maker { "maker" } else { "taker" },
        // `role` says who locks first (the maker's part); normally that is also who made the offer
        "taker_locks_first": rec.taker_first,
        "phase": st.phase.name(),
        "reason": st.reason,
        "created_at": st.created_at,
        "swap_index": rec.swap_index,
        // needed, with the recovery words, to work out the secret by hand
        "secret_salt": rec.secret_salt.as_deref().map(hex),
        "secret_hash": st.terms.as_ref().map(|t| hex(&t.secret_hash)),
        "confirmations_required": st.terms.as_ref().map(|t| json!({"a": t.n_a, "b": t.n_b})),
        "a": side_json(Side::A, &rec.fund_a),
        "b": side_json(Side::B, &rec.fund_b),
        "claim_signed_ahead": rec.presigned.keys().any(|k| k.starts_with("claim")),
    })
}

/// Writes `bytes` to `path` so that a crash leaves either the old file or the new one, readable by the owner only.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// The wallet's rate for `size` bytes, times 1.5 for each of `steps`.
fn scaled_fee(fee_per_kb: u64, steps: u32, size: u64) -> Amount {
    let mut fee = fee_per_kb.saturating_mul(size) / 1000;
    for _ in 0..steps.min(8) {
        fee = fee.saturating_mul(3) / 2;
    }
    Amount(fee.max(1))
}

/// The fee of a spend of `size` bytes on its `attempt`th build (0 = the first): the wallet's rate, then each rebuild half
/// as much again, and always at least the minimum relay fee for its size more than the one before. Nodes accept a
/// replacement only if it pays that much on top of what it replaces (BIP125 rule 4); on a coin whose normal rate *is* the
/// minimum (RDD, DIVI) half again would fall short.
pub fn bump_fee(fee_per_kb: u64, min_relay_per_kb: u64, attempt: u32, size: u64) -> Amount {
    let increment = min_relay_per_kb.saturating_mul(size).div_ceil(1000);
    let mut fee = fee_per_kb.saturating_mul(size) / 1000;
    for _ in 0..attempt.min(8) {
        fee = (fee.saturating_mul(3) / 2).max(fee.saturating_add(increment));
    }
    Amount(fee.max(1))
}

fn purpose_key(p: BuildPurpose) -> &'static str {
    match p {
        BuildPurpose::FundA => "fund_a",
        BuildPurpose::FundB => "fund_b",
        BuildPurpose::ClaimA => "claim_a",
        BuildPurpose::ClaimB => "claim_b",
        BuildPurpose::RefundA => "refund_a",
        BuildPurpose::RefundB => "refund_b",
    }
}

pub struct Swap {
    env: Arc<Env>,
    pub rec: Record,
    /// Whether each chain had been read to its tip when it was last looked at (not saved: false after a restart).
    caught_up: [bool; 2],
    /// Hashes of the transactions some peer took from us since dexd started (not saved).
    sent: HashSet<[u8; 32]>,
    /// Only for a swap that needs watchers: the swap is watched, or we go on without (not saved: asked again after a restart).
    may_lock: bool,
}

fn pubkey(sk: &[u8; 32]) -> Result<Key33, DexError> {
    let sk = SecretKey::from_slice(sk).map_err(|_| DexError::new(ErrorCode::Internal, "invalid swap key"))?;
    Ok(Key33(PublicKey::from_secret_key(&Secp256k1::signing_only(), &sk).serialize()))
}

fn chain_err(e: impl std::fmt::Display) -> DexError {
    DexError::new(ErrorCode::ChainUnavailable, format!("chain error: {e}"))
}

fn params(coin: CoinId, network: Network) -> Result<&'static ChainParams, DexError> {
    dex_chain::params(coin, network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, format!("{} is not supported on {}", coin.ticker(), network.name())))
}

fn event_name(e: &Event) -> &'static str {
    match e {
        Event::Message(SwapMessage::Propose(_)) => "message:propose",
        Event::Message(SwapMessage::Accept { .. }) => "message:accept",
        Event::Message(SwapMessage::Reject { .. }) => "message:reject",
        Event::Message(SwapMessage::Ack { .. }) => "message:ack",
        Event::Message(SwapMessage::FundingNotice { .. }) => "message:funding_notice",
        Event::Message(SwapMessage::Abort { .. }) => "message:abort",
        Event::Observed { .. } => "observed",
        Event::TxBuilt { .. } => "tx_built",
        Event::BuildFailed { .. } => "build_failed",
        Event::Tick => "tick",
        Event::UserAbort => "user_abort",
    }
}

/// Bytes assumed for a claim or refund when working out its fee. Real ones are 300 to 360 bytes (one P2SH input with
/// the redeem script, one P2PKH output), so this is on the safe side: too low a fee is refused by every node.
const SPEND_SIZE_ESTIMATE: u64 = 400;

/// A fresh random swap id.
pub fn new_swap_id() -> Result<[u8; 32], DexError> {
    let mut id = [0u8; 32];
    getrandom::fill(&mut id).map_err(|e| DexError::new(ErrorCode::Internal, format!("no randomness: {e}")))?;
    Ok(id)
}

impl Swap {
    pub fn id(&self) -> [u8; 32] {
        self.rec.state.swap_id()
    }

    fn coin(&self, side: Side) -> CoinId {
        match side {
            Side::A => self.rec.state.proposal.coin_a,
            Side::B => self.rec.state.proposal.coin_b,
        }
    }

    fn backend(&self, side: Side) -> &Arc<dyn ChainBackend> {
        match side {
            Side::A => &self.env.a,
            Side::B => &self.env.b,
        }
    }

    fn fund_slot(&mut self, side: Side) -> &mut Option<Fund> {
        match side {
            Side::A => &mut self.rec.fund_a,
            Side::B => &mut self.rec.fund_b,
        }
    }

    /// The two HTLCs as agreed, once the terms are known. `None` if a key is not a valid public key.
    fn htlc(&self, side: Side) -> Option<HtlcParams> {
        htlc_of(&self.rec.state, side)
    }

    /// The maker accepts a proposal that already passed the order checks: it picks its keys, derives the secret
    /// and the timelocks, saves the swap and answers with `Accept`.
    pub async fn accept(env: Arc<Env>, proposal: Proposal, n_a: u32, n_b: u32) -> Result<Swap, DexError> {
        Swap::accept_as(env, proposal, n_a, n_b, false).await
    }

    /// `accept`, saying whether it is the one who took the offer that locks first (see `Record::taker_first`).
    pub async fn accept_as(env: Arc<Env>, proposal: Proposal, n_a: u32, n_b: u32, taker_first: bool) -> Result<Swap, DexError> {
        let idx = env.wallet.next_swap_index()?;
        let salt = new_swap_id()?;
        let secret = env.wallet.swap_secret(proposal.coin_a, idx, &secret_id(&proposal.swap_id, Some(&salt)))?;
        let secret_hash = sha256::Hash::hash(&secret[..]).to_byte_array();
        let kb = env.wallet.swap_key(proposal.coin_b, idx)?;
        let ka = env.wallet.swap_key(proposal.coin_a, idx)?;
        let (pa, pb) = (params(proposal.coin_a, env.network)?, params(proposal.coin_b, env.network)?);
        let (ta, tb) = (env.a.tip().await.map_err(chain_err)?, env.b.tip().await.map_err(chain_err)?);
        // timelocks count from the later of the local clock and each chain's time
        let t0 = (env.clock)().max(ta.chain_time).max(tb.chain_time);
        let (t1, t2) = propose_timelocks(t0, n_a.saturating_mul(pa.target_block_secs), n_b.saturating_mul(pb.target_block_secs));
        let terms = Terms { secret_hash, maker_refund_pk_a: pubkey(&ka)?, maker_recipient_pk_b: pubkey(&kb)?, t1, t2, n_a, n_b };
        let now = (env.clock)();
        let (state, actions) = SwapState::new_maker(proposal, terms, now);
        let rec = Record { state, swap_index: idx, network: env.network, fund_a: None, fund_b: None, watch_from: [ta.height.saturating_sub(6), tb.height.saturating_sub(6)], presigned: BTreeMap::new(), payout: BTreeMap::new(), watch_job: None, taker_first, secret_salt: Some(salt.to_vec()) };
        let mut swap = Swap { env, rec, caught_up: [false; 2], sent: HashSet::new(), may_lock: false };
        swap.save("created")?;
        swap.run_actions(actions).await?;
        Ok(swap)
    }

    /// The taker proposes a swap for an order.
    pub async fn propose(env: Arc<Env>, swap_id: [u8; 32], order_id: [u8; 32], coin_a: CoinId, coin_b: CoinId, amount_a: u64, amount_b: u64) -> Result<Swap, DexError> {
        Swap::propose_as(env, swap_id, order_id, (coin_a, amount_a), (coin_b, amount_b), false).await
    }

    /// `propose`, saying whether it is the one who took the offer that locks first (see `Record::taker_first`).
    pub async fn propose_as(env: Arc<Env>, swap_id: [u8; 32], order_id: [u8; 32], (coin_a, amount_a): (CoinId, u64), (coin_b, amount_b): (CoinId, u64), taker_first: bool) -> Result<Swap, DexError> {
        let idx = env.wallet.next_swap_index()?;
        let ka = env.wallet.swap_key(coin_a, idx)?;
        let kb = env.wallet.swap_key(coin_b, idx)?;
        let proposal = Proposal { swap_id, order_id, coin_a, coin_b, amount_a, amount_b, taker_recipient_pk_a: pubkey(&ka)?, taker_refund_pk_b: pubkey(&kb)? };
        let (ta, tb) = (env.a.tip().await.map_err(chain_err)?, env.b.tip().await.map_err(chain_err)?);
        let (state, actions) = SwapState::new_taker(proposal, (env.clock)());
        let rec = Record { state, swap_index: idx, network: env.network, fund_a: None, fund_b: None, watch_from: [ta.height.saturating_sub(6), tb.height.saturating_sub(6)], presigned: BTreeMap::new(), payout: BTreeMap::new(), watch_job: None, taker_first, secret_salt: None };
        let mut swap = Swap { env, rec, caught_up: [false; 2], sent: HashSet::new(), may_lock: false };
        swap.save("created")?;
        swap.run_actions(actions).await?;
        Ok(swap)
    }

    /// Loads every unfinished swap after a restart. The caller then ticks each one.
    pub fn load_all(env: &Arc<Env>) -> Result<Vec<Swap>, DexError> {
        let mut out = Vec::new();
        for (_, bytes) in env.store.list_swaps()? {
            match decode_record(&bytes) {
                Ok(mut rec) if !rec.state.phase.is_final() => {
                    rec.state.after_load();
                    out.push(Swap { env: env.clone(), rec, caught_up: [false; 2], sent: HashSet::new(), may_lock: false })
                }
                Ok(_) => {}
                // a record we cannot read must never be silently dropped: say so loudly
                Err(e) => tracing::error!("a saved swap could not be read: {e}"),
            }
        }
        Ok(out)
    }

    pub fn load(env: &Arc<Env>, id: &[u8; 32]) -> Result<Option<Swap>, DexError> {
        match env.store.load_swap(id)? {
            None => Ok(None),
            Some(b) => {
                let mut rec = decode_record(&b)?;
                rec.state.after_load();
                Ok(Some(Swap { env: env.clone(), rec, caught_up: [false; 2], sent: HashSet::new(), may_lock: false }))
            }
        }
    }

    fn save(&self, what: &str) -> Result<(), DexError> {
        let mut bytes = Vec::new();
        ciborium::into_writer(&self.rec, &mut bytes).map_err(|e| DexError::new(ErrorCode::Storage, format!("cannot encode swap: {e}")))?;
        let journal = format!("{what} -> {}", self.rec.state.phase.name());
        self.env.store.save_swap(&self.id(), &bytes, journal.as_bytes())?;
        // the second copy is a convenience: the database above is the truth
        if let Some(dir) = &self.env.copy_dir {
            let copy = serde_json::to_vec_pretty(&export_json(&self.rec)).unwrap_or_default();
            let path = dir.join(format!("{}.json", hex(&self.id())));
            if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| write_private(&path, &copy)) {
                tracing::warn!("cannot write the second copy of swap {}: {e}", hex_short(&self.id()));
            }
        }
        Ok(())
    }

    async fn side_ctx(&self, side: Side) -> Result<SideCtx, DexError> {
        let be = self.backend(side);
        let tip = be.tip().await.map_err(chain_err)?;
        let p = params(self.coin(side), self.rec.network)?;
        Ok(SideCtx { chain_time: tip.chain_time, min_conf: p.min_confirmations, target_secs: p.target_block_secs, paused: be.status().swaps_paused, caught_up: self.caught_up[if side == Side::A { 0 } else { 1 }] })
    }

    /// Looks at the chain: the HTLC output for each side, or its spend.
    ///
    /// Every payment to the contract is looked at, spent or not. It may have been funded and claimed while dexd was not
    /// running, and anyone can send more to the same contract (a maker could send pennies to it after claiming, so that
    /// the taker watched those and never read the secret). So, in this order:
    /// 1. a spend that reveals the secret, whichever payment it spends;
    /// 2. otherwise the best payment that has a state we can act on: one worth at least the agreed amount before a
    ///    smaller one, the one seen before ahead of another, then the larger.
    async fn observe_side(&mut self, side: Side) -> Result<Option<HtlcObs>, DexError> {
        let Some(h) = self.htlc(side) else { return Ok(None) };
        let p = params(self.coin(side), self.rec.network)?;
        let script = script_pubkey(p, &h);
        let be = self.backend(side).clone();
        let i = if side == Side::A { 0 } else { 1 };
        be.watch(std::slice::from_ref(&script), self.rec.watch_from[i]).await.map_err(chain_err)?;
        // asked before looking, so it can never vouch for a look made before the blocks were read
        self.caught_up[i] = be.caught_up();
        let unspent = be.utxos(std::slice::from_ref(&script)).await.map_err(chain_err)?;
        let in_blocks = be.outputs(std::slice::from_ref(&script)).await.map_err(chain_err)?;

        let known = match side {
            Side::A => self.rec.fund_a.clone(),
            Side::B => self.rec.fund_b.clone(),
        };
        let need = if side == Side::A { self.rec.state.proposal.amount_a } else { self.rec.state.proposal.amount_b };
        // (payment, is it unspent)
        let mut found: Vec<(Fund, bool)> = Vec::new();
        let live = unspent.iter().map(|u| (u, true));
        for (u, is_unspent) in live.chain(in_blocks.iter().map(|u| (u, false))).filter(|(u, _)| u.script_pubkey == script) {
            if !found.iter().any(|(f, _)| f.txid == u.outpoint.txid.0 && f.vout == u.outpoint.vout) {
                found.push((Fund { txid: u.outpoint.txid.0, vout: u.outpoint.vout, value: u.value.0, confirmations: u.confirmations }, is_unspent));
            }
        }
        let is_known = |f: &Fund| known.as_ref().is_some_and(|k| k.txid == f.txid && k.vout == f.vout);
        if let Some(k) = &known
            && !found.iter().any(|(f, _)| is_known(f))
        {
            found.push((k.clone(), false));
        }
        found.sort_by_key(|(f, _)| std::cmp::Reverse((f.value >= need, is_known(f), f.value)));

        let mut fallback: Option<(Fund, Option<SpendObs>)> = None;
        for (f, is_unspent) in found {
            let op = OutPoint { txid: Txid(f.txid), vout: f.vout };
            let mut state = None;
            if let Some(seen) = be.spend_of(&op).await.map_err(chain_err)? {
                let mut secret = extract_secret(p, &seen.tx, &op, &h);
                // Unconfirmed spends are not checked by anyone: a peer can announce junk spending the same output. If
                // the one we were shown reveals nothing, look at the others for the real claim.
                if secret.is_none() && seen.height.is_none() {
                    secret = be.mempool_spends_of(&op).await.map_err(chain_err)?.iter().find_map(|tx| extract_secret(p, tx, &op, &h));
                }
                // An unconfirmed spend can still be replaced or dropped. Only one kind is acted on at once: a claim of B
                // that shows the secret (the taker can then claim A without waiting for a block). Everything else
                // waits until it is mined.
                if seen.height.is_some() || (side == Side::B && secret.is_some()) {
                    let spend = SpendObs { confirmations: seen.confirmations, secret };
                    if secret.is_some() {
                        if f.value >= need {
                            *self.fund_slot(side) = Some(f.clone());
                        }
                        return Ok(Some(HtlcObs { txid: f.txid, vout: f.vout, value: f.value, confirmations: f.confirmations, spend: Some(spend) }));
                    }
                    state = Some(spend);
                }
            }
            if fallback.is_none() && (is_unspent || state.is_some()) {
                fallback = Some((f, state));
            }
        }
        Ok(fallback.map(|(f, spend)| {
            *self.fund_slot(side) = Some(f.clone());
            HtlcObs { txid: f.txid, vout: f.vout, value: f.value, confirmations: f.confirmations, spend }
        }))
    }

    /// The claim and the refund this party can make: the maker claims B and refunds A, the taker claims A and refunds B.
    fn own_spends(&self) -> [BuildPurpose; 2] {
        match self.rec.state.role {
            Role::Maker => [BuildPurpose::ClaimB, BuildPurpose::RefundA],
            Role::Taker => [BuildPurpose::ClaimA, BuildPurpose::RefundB],
        }
    }

    /// Signs one spend ahead of time and keeps it in the record (the caller saves). Quietly does nothing if the wallet
    /// is locked or the spend cannot be built; the normal path then applies. Returns whether something was stored.
    ///
    /// A spend already stored is kept only while it spends `utxo`. Our own refund is signed before the funding is sent,
    /// from the funding's txid; a legacy funding can be malleated before it is mined, and the one that confirms then has
    /// another txid. The stored refund would spend an output that never existed, so it is signed again for the real one.
    /// (If the wallet is locked just then, the old one stays and the next round tries again.)
    fn presign(&mut self, purpose: BuildPurpose, utxo: (OutPoint, Amount)) -> bool {
        let name = purpose_key(purpose);
        let side = purpose.side();
        let coin = self.coin(side);
        let stale = match self.rec.presigned.get(name) {
            Some(saved) => {
                let spends = params(coin, self.rec.network).ok().and_then(|p| Tx::deserialize(&saved.skeleton, p).ok()).and_then(|t| t.inputs.first().map(|i| i.prev));
                // records saved before PEC hold no amount (0)
                if spends == Some(utxo.0) && (saved.value == utxo.1.0 || saved.value == 0) {
                    return false;
                }
                true
            }
            None => false,
        };
        let claim = matches!(purpose, BuildPurpose::ClaimA | BuildPurpose::ClaimB);
        let (Ok(p), Some(h)) = (params(coin, self.rec.network), self.htlc(side)) else { return false };
        let Ok(key) = self.env.wallet.swap_key(coin, self.rec.swap_index) else { return false };
        let Ok(sk) = SecretKey::from_slice(&key[..]) else { return false };
        let Ok(to) = self.payout_script(purpose) else { return false };
        // a fixed fee, set well above the normal rate (2.25 times for a claim, 3.375 for a refund) because it cannot be
        // raised later without the key. Not a rebuild of anything, so the steps between rebuilds (`bump_fee`) do not apply.
        let fee = scaled_fee(self.env.wallet.fee_per_kb(coin).0, if claim { 2 } else { 3 }, SPEND_SIZE_ESTIMATE);
        let (skeleton, sig) = match presign_spend(p, utxo, &h, &sk, &to, fee, (self.env.clock)(), Self::spend_options(0), claim) {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("swap {}: cannot sign the {name} ahead of time: {e}", hex_short(&self.id()));
                return false;
            }
        };
        let secret = if purpose == BuildPurpose::ClaimB {
            match self.env.wallet.swap_secret(self.coin(Side::A), self.rec.swap_index, &self.rec.secret_id()) {
                Ok(s) => Some(s.to_vec()),
                Err(_) => return false,
            }
        } else {
            None
        };
        if stale {
            tracing::warn!("swap {}: the {name} signed ahead spent an output the chain does not have (the funding's txid changed before it was mined): signed it again for the real one", hex_short(&self.id()));
        }
        self.rec.presigned.insert(name.to_string(), Presigned { skeleton: skeleton.serialize(p), sig, secret, value: utxo.1.0 });
        true
    }

    /// Does this swap want other dexds to watch it? Whoever locks second always does. Whoever locks first does when it
    /// took the offer that way, or when it says so (`SwapGuard::always`, as dexd does): its device can be lost for good.
    fn watched(&self) -> bool {
        self.env.guard.as_ref().is_some_and(|g| self.rec.state.role == Role::Taker || self.rec.taker_first || g.always())
    }

    /// Signs what other dexds need to finish this swap for us if ours is off: our refund of the funding at `own`, and our
    /// claim of the other side's coins (for the first locker only once those are locked), each at several fees, because
    /// they cannot sign again. Uses the addresses this swap already pays. `None` if nothing usable can be signed (the
    /// wallet is locked, or the amount is too small).
    fn sign_watch_job(&mut self, own: (OutPoint, Amount)) -> Option<Vec<u8>> {
        let first = self.rec.state.role == Role::Maker;
        let [claim, refund] = self.own_spends();
        let other = if first { self.rec.fund_b.clone() } else { self.rec.fund_a.clone() }.map(|f| (OutPoint { txid: Txid(f.txid), vout: f.vout }, Amount(f.value)));
        let (ha, hb) = (self.htlc(Side::A)?, self.htlc(Side::B)?);
        let mut versions = |purpose: BuildPurpose, utxo: (OutPoint, Amount), is_claim: bool| -> Option<Vec<SignedSpend>> {
            let coin = self.coin(purpose.side());
            let h = if purpose.side() == Side::A { &ha } else { &hb };
            let p = params(coin, self.rec.network).ok()?;
            let key = self.env.wallet.swap_key(coin, self.rec.swap_index).ok()?;
            let sk = SecretKey::from_slice(&key[..]).ok()?;
            let to = self.payout_script(purpose).ok()?;
            // the first is above our own first version, so it can take its place if ours is stuck; the 10% fee limit holds
            // for all of them, because a watcher is free to send the dearest one straight away
            let sign = |attempt: u32| presign_spend(p, utxo, h, &sk, &to, self.fee_for(coin, attempt, SPEND_SIZE_ESTIMATE), (self.env.clock)(), Self::spend_options(0), is_claim).ok();
            let mut out: Vec<_> = [1, 3, 5, 7].into_iter().map_while(sign).collect();
            if out.is_empty() {
                out.extend(sign(0));
            }
            Some(out.into_iter().map(|(tx, sig)| SignedSpend { tx: tx.serialize(p), sig }).collect())
        };
        let refunds = versions(refund, own, false)?;
        let claims = match other {
            Some(at) => versions(claim, at, true)?,
            None => Vec::new(),
        };
        // what this side cannot do without (see `WatchJob`)
        if if first { refunds.is_empty() } else { claims.is_empty() } {
            return None;
        }
        let (a, value_b) = if first { (own, other.map_or(self.rec.state.proposal.amount_b, |o| o.1.0)) } else { (other?, own.1.0) };
        let redeem = |h: &HtlcParams| dex_chain::htlc::redeem_script(h).to_bytes();
        let job = WatchJob {
            version: if first { crate::watch::VERSION_FIRST } else { crate::watch::VERSION },
            network: self.rec.network,
            coin_a: self.rec.state.proposal.coin_a,
            coin_b: self.rec.state.proposal.coin_b,
            redeem_a: redeem(&ha),
            redeem_b: redeem(&hb),
            txid_a: a.0.txid.0.to_vec(),
            vout_a: a.0.vout,
            value_a: a.1.0,
            value_b,
            from: self.rec.watch_from,
            claims,
            refunds,
            first,
        };
        Some(job.encode())
    }

    /// Is there something the watchers should have and do not? If so, the funding of ours to sign it for:
    /// - our funding was mined under another id, so the refund they hold does not fit;
    /// - we locked first, and the other side has now locked: they need our claim too.
    fn watch_job_outdated(&self) -> Option<(OutPoint, Amount)> {
        let job = WatchJob::decode(self.rec.watch_job.as_deref()?).ok()?;
        let fits = |list: &[SignedSpend], side: Side, op: OutPoint| params(self.coin(side), self.rec.network).is_ok_and(|p| list.iter().any(|s| Tx::deserialize(&s.tx, p).is_ok_and(|t| t.inputs.first().is_some_and(|i| i.prev == op))));
        let at = |f: &Fund| (OutPoint { txid: Txid(f.txid), vout: f.vout }, Amount(f.value));
        let first = self.rec.state.role == Role::Maker;
        let (own, own_side, other) = if first { (&self.rec.fund_a, Side::A, &self.rec.fund_b) } else { (&self.rec.fund_b, Side::B, &self.rec.fund_a) };
        let own = own.as_ref()?;
        let refund_lost = !job.refunds.is_empty() && own.confirmations > 0 && !fits(&job.refunds, own_side, at(own).0);
        let claim_missing = first && other.as_ref().is_some_and(|f| f.value >= self.rec.state.proposal.amount_b && !fits(&job.claims, Side::B, at(f).0));
        (refund_lost || claim_missing).then(|| at(own))
    }

    /// Our funding, if it is in a block and nothing was ever signed for watchers: the swap began under an older dexd, which
    /// did not ask for this kind of swap to be watched.
    fn watch_job_missing(&self) -> Option<(OutPoint, Amount)> {
        let own = if self.rec.state.role == Role::Maker { &self.rec.fund_a } else { &self.rec.fund_b };
        own.as_ref().filter(|f| self.rec.watch_job.is_none() && f.confirmations > 0).map(|f| (OutPoint { txid: Txid(f.txid), vout: f.vout }, Amount(f.value)))
    }

    /// Once our funding is signed, sees to it that other dexds watch this swap, and notes whether it may be sent.
    async fn keep_watched(&mut self) {
        let Some(guard) = self.env.guard.clone() else { return };
        if !self.watched() || matches!(self.rec.state.phase, Phase::Accepted | Phase::FundingA { tx: None } | Phase::Proposed | Phase::WaitingForA | Phase::FundingB { tx: None }) {
            return;
        }
        // (with the wallet locked nothing can be signed: the next round tries again)
        if let Some(own) = self.watch_job_outdated().or_else(|| self.watch_job_missing())
            && let Some(new) = self.sign_watch_job(own)
        {
            let before = self.rec.watch_job.replace(new);
            if self.watch_job_outdated().is_some() {
                // no better than what they have (an amount too small to sign for): do not hand it out again and again
                self.rec.watch_job = before;
            } else if let Err(e) = self.save("watch_job") {
                tracing::error!("cannot save the watch job: {e}");
            }
        }
        self.may_lock = guard.cover(&self.id(), self.rec.watch_job.as_deref()).await;
    }

    /// Where the spend `purpose` pays: the address chosen for it before, or a fresh one from the wallet, kept in the
    /// record (the caller saves) so every later build of it pays the same address.
    fn payout_script(&mut self, purpose: BuildPurpose) -> Result<ScriptBuf, DexError> {
        let key = purpose_key(purpose);
        if let Some(s) = self.rec.payout.get(key) {
            return Ok(ScriptBuf::from_bytes(s.clone()));
        }
        let s = self.env.wallet.new_receive_script(self.coin(purpose.side()))?;
        self.rec.payout.insert(key.to_string(), s.to_bytes());
        Ok(s)
    }

    /// Signs ahead every spend of ours whose funding output is known and that is not signed yet.
    fn presign_known(&mut self) {
        let mut stored = false;
        for purpose in self.own_spends() {
            let fund = match purpose.side() {
                Side::A => self.rec.fund_a.clone(),
                Side::B => self.rec.fund_b.clone(),
            };
            if let Some(f) = fund {
                stored |= self.presign(purpose, (OutPoint { txid: Txid(f.txid), vout: f.vout }, Amount(f.value)));
            }
        }
        if stored && let Err(e) = self.save("presigned") {
            tracing::error!("cannot save the pre-signed spends: {e}");
        }
    }

    /// The spend signed ahead of time, finished with the secret when it is a claim. Used when the wallet is locked.
    fn finish_presigned(&self, purpose: BuildPurpose, secret: Option<[u8; 32]>) -> Result<Vec<u8>, (String, bool)> {
        let locked = || ("the wallet is locked and this spend was not signed ahead of time: unlock the wallet".to_string(), false);
        let side = purpose.side();
        let (p, h) = (params(self.coin(side), self.rec.network).map_err(|e| (e.message, false))?, self.htlc(side).ok_or_else(locked)?);
        let saved = self.rec.presigned.get(purpose_key(purpose)).ok_or_else(locked)?;
        let skeleton = Tx::deserialize(&saved.skeleton, p).map_err(|e| (format!("the saved spend is unreadable: {e}"), false))?;
        let claim = matches!(purpose, BuildPurpose::ClaimA | BuildPurpose::ClaimB);
        let secret = if claim {
            match secret.or_else(|| saved.secret.as_deref().and_then(|s| <[u8; 32]>::try_from(s).ok())) {
                Some(s) => Some(s),
                None => return Err(("the secret is not known yet".to_string(), false)),
            }
        } else {
            None
        };
        let tx = complete_presigned(p, &skeleton, Amount(saved.value), &saved.sig, &h, secret.as_ref()).map_err(|e| (e.to_string(), false))?;
        Ok(tx.serialize(p))
    }

    /// One round: look at the chains, then let the machine act. Call this every few seconds and after a restart.
    pub async fn tick(&mut self) -> Result<(), DexError> {
        if self.rec.state.phase.is_final() {
            return Ok(());
        }
        let a = self.observe_side(Side::A).await?;
        let b = self.observe_side(Side::B).await?;
        self.presign_known();
        self.keep_watched().await;
        self.handle(Event::Observed { a, b }).await?;
        self.handle(Event::Tick).await
    }

    /// A message from the counterparty.
    pub async fn on_message(&mut self, m: SwapMessage) -> Result<(), DexError> {
        self.handle(Event::Message(m)).await
    }

    pub async fn abort(&mut self) -> Result<(), DexError> {
        self.handle(Event::UserAbort).await
    }

    pub async fn handle(&mut self, first: Event) -> Result<(), DexError> {
        let mut queue = VecDeque::from([first]);
        let mut rounds = 0;
        while let Some(ev) = queue.pop_front() {
            rounds += 1;
            if rounds > 32 {
                break;
            }
            let ctx = StepContext { now: (self.env.clock)(), a: self.side_ctx(Side::A).await?, b: self.side_ctx(Side::B).await?, hold_lock: self.watched() && !self.may_lock };
            let (next, actions) = step(&self.rec.state, &ev, &ctx);
            if next != self.rec.state {
                if next.phase.name() != self.rec.state.phase.name() {
                    let id = self.id();
                    tracing::info!("swap {}: {} -> {}{}", hex_short(&id), self.rec.state.phase.name(), next.phase.name(), next.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default());
                }
                self.rec.state = next;
                // saved BEFORE any action runs
                self.save(event_name(&ev))?;
            }
            for follow_up in self.run_actions(actions).await? {
                queue.push_back(follow_up);
            }
        }
        self.release_contracts().await;
        Ok(())
    }

    /// Once a swap has ended well, the light clients need not read whole blocks for its contracts any more. Not after a
    /// failure: someone may still have to look at what happens to those coins.
    async fn release_contracts(&self) {
        if !matches!(self.rec.state.phase, Phase::Completed | Phase::Refunded | Phase::Aborted) {
            return;
        }
        for side in [Side::A, Side::B] {
            if let (Some(h), Ok(p)) = (self.htlc(side), params(self.coin(side), self.rec.network)) {
                self.backend(side).release(&[script_pubkey(p, &h)]).await;
            }
        }
    }

    /// Performs actions; returns the events they produce (the results of builds).
    async fn run_actions(&mut self, actions: Vec<Action>) -> Result<Vec<Event>, DexError> {
        let mut out = Vec::new();
        for action in actions {
            match action {
                Action::Send(m) => self.env.transport.send(&self.id(), m).await,
                Action::Watch { side } => {
                    if let (Some(h), Ok(p)) = (self.htlc(side), params(self.coin(side), self.rec.network)) {
                        let from = self.rec.watch_from[if side == Side::A { 0 } else { 1 }];
                        if let Err(e) = self.backend(side).watch(&[script_pubkey(p, &h)], from).await {
                            tracing::warn!("cannot watch the swap's contract yet: {e}");
                        }
                    }
                }
                Action::Build { purpose, attempt, secret } => out.push(self.build(purpose, attempt, secret).await),
                Action::Broadcast { side, raw } => self.broadcast(side, &raw).await?,
            }
        }
        Ok(out)
    }

    async fn broadcast(&mut self, side: Side, raw: &[u8]) -> Result<(), DexError> {
        let p = params(self.coin(side), self.rec.network)?;
        let sent = match Tx::deserialize(raw, p) {
            Ok(tx) => self.backend(side).broadcast(&tx).await.map(|_| ()),
            Err(e) => Err(SpvError::Invalid(format!("saved transaction is unreadable: {e}"))),
        };
        let id = sha256::Hash::hash(raw).to_byte_array();
        let outcome = match &sent {
            Ok(()) => Delivery::Yes,
            Err(SpvError::NoPeers(_) | SpvError::NotSent(_)) => Delivery::No,
            Err(_) => Delivery::Maybe,
        };
        if let Err(e) = sent {
            // Peers do not ask for a transaction they already have, so sending one again often goes unanswered. That is
            // not a failure: the next send is due at the usual time.
            if self.sent.contains(&id) {
                tracing::debug!("swap {}: no peer asked for the transaction again: {e}", hex_short(&self.id()));
                return Ok(());
            }
            tracing::warn!("broadcast failed, will retry: {e}");
            self.rec.state.note_send(outcome);
            self.save("broadcast_failed")?;
        } else {
            self.sent.insert(id);
            if self.rec.state.delivery != Delivery::Yes {
                self.rec.state.note_send(outcome);
                self.save("sent")?;
            }
        }
        Ok(())
    }

    /// How claims and refunds are built. They allow replacement (so a fee bump can take the place of an earlier
    /// version even on nodes that only replace transactions which ask for it). The 10% fee limit holds for the first
    /// version; once a version has failed to confirm, a higher fee is better than none, up to half of the contract.
    fn spend_options(attempt: u32) -> SpendOptions {
        SpendOptions { rbf: true, allow_high_fee: attempt >= 1 }
    }

    fn fee_for(&self, coin: CoinId, attempt: u32, size: u64) -> Amount {
        let min_relay = params(coin, self.rec.network).map(|p| p.min_relay_fee_per_kb.0).unwrap_or(0);
        bump_fee(self.env.wallet.fee_per_kb(coin).0, min_relay, attempt, size)
    }

    async fn build(&mut self, purpose: BuildPurpose, attempt: u32, secret: Option<[u8; 32]>) -> Event {
        match self.try_build(purpose, attempt, secret).await {
            Ok(raw) => Event::TxBuilt { purpose, raw },
            Err((reason, permanent)) => Event::BuildFailed { purpose, reason, permanent },
        }
    }

    async fn try_build(&mut self, purpose: BuildPurpose, attempt: u32, secret: Option<[u8; 32]>) -> Result<Vec<u8>, (String, bool)> {
        let soft = |e: DexError| (e.message, false);
        let side = purpose.side();
        let coin = self.coin(side);
        let p = params(coin, self.rec.network).map_err(soft)?;
        let h = self.htlc(side).ok_or_else(|| ("the contract is not known yet".to_string(), false))?;
        match purpose {
            BuildPurpose::FundA | BuildPurpose::FundB => {
                let amount = if side == Side::A { self.rec.state.proposal.amount_a } else { self.rec.state.proposal.amount_b };
                let tx = self.env.wallet.fund(coin, script_pubkey(p, &h), Amount(amount)).await.map_err(|e| (e.message.clone(), e.code == ErrorCode::InsufficientFunds))?;
                // never trust the wallet blindly: the funding must pay exactly the contract
                let pays = tx.outputs.iter().any(|o| o.script_pubkey == script_pubkey(p, &h) && o.value.0 == amount);
                if !pays {
                    return Err(("the funding transaction does not pay the contract".into(), true));
                }
                // the refund goes back to this funding's change address, if it has one of ours
                let refund = if side == Side::A { BuildPurpose::RefundA } else { BuildPurpose::RefundB };
                let mut change = tx.outputs.iter().filter(|o| o.script_pubkey != script_pubkey(p, &h) && self.env.wallet.owns(coin, &o.script_pubkey));
                if let (Some(c), None) = (change.next(), change.next()) {
                    self.rec.payout.insert(purpose_key(refund).to_string(), c.script_pubkey.to_bytes());
                }
                // sign our refund of this funding now, before it is even broadcast, while the wallet is surely unlocked
                if let Some(vout) = tx.outputs.iter().position(|o| o.script_pubkey == script_pubkey(p, &h) && o.value.0 == amount) {
                    let at = (OutPoint { txid: tx.txid(p), vout: vout as u32 }, Amount(amount));
                    self.presign(refund, at);
                    if self.watched() {
                        self.rec.watch_job = self.sign_watch_job(at);
                    }
                }
                Ok(tx.serialize(p))
            }
            _ => {
                let claim = matches!(purpose, BuildPurpose::ClaimA | BuildPurpose::ClaimB);
                let fund = match side {
                    Side::A => self.rec.fund_a.clone(),
                    Side::B => self.rec.fund_b.clone(),
                }
                .ok_or_else(|| ("the contract's funding has not been seen yet".to_string(), false))?;
                let key = match self.env.wallet.swap_key(coin, self.rec.swap_index) {
                    Ok(k) => k,
                    // locked (for instance after a restart nobody has unlocked yet): use what was signed ahead
                    Err(e) if e.code == ErrorCode::WalletLocked => return self.finish_presigned(purpose, secret),
                    Err(e) => return Err(soft(e)),
                };
                let sk = SecretKey::from_slice(&key[..]).map_err(|_| ("invalid swap key".to_string(), true))?;
                let to = self.payout_script(purpose).map_err(soft)?;
                // never more than half of what the contract holds: a high fee is better than losing everything, but not
                // better than keeping half
                let fee = Amount(self.fee_for(coin, attempt, SPEND_SIZE_ESTIMATE).0.min(fund.value / 2));
                let utxo = (OutPoint { txid: Txid(fund.txid), vout: fund.vout }, Amount(fund.value));
                let now = (self.env.clock)();
                let tx = if claim {
                    // the maker's claim has no secret in the action: it is re-derived from the wallet, never stored
                    let s = match secret {
                        Some(s) => s,
                        None => {
                            let d = self.env.wallet.swap_secret(self.rec.state.proposal.coin_a, self.rec.swap_index, &self.rec.secret_id()).map_err(soft)?;
                            *d
                        }
                    };
                    build_claim(p, utxo, &h, &s, &sk, &to, fee, now, Self::spend_options(attempt))
                } else {
                    build_refund(p, utxo, &h, &sk, &to, fee, now, Self::spend_options(attempt))
                }
                .map_err(|e| (e.to_string(), false))?;
                Ok(tx.serialize(p))
            }
        }
    }
}

pub fn decode_record(bytes: &[u8]) -> Result<Record, DexError> {
    ciborium::from_reader(bytes).map_err(|e| DexError::new(ErrorCode::Storage, format!("saved swap is damaged: {e}")))
}

fn hex_short(id: &[u8; 32]) -> String {
    id[..4].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_a_secret_is_made_from() {
        // a swap saved by an older dexd must go on with the secret it began with
        assert_eq!(secret_id(&[7; 32], None), [7; 32]);
        // sha256("dex/swap-secret-id/v1" || 07 x 32 || 09 x 32), worked out with Python's hashlib
        assert_eq!(hex(&secret_id(&[7; 32], Some(&[9; 32]))), "4eb4932bf00b0f3e6d32f60e3acbe4d2ac306e81d233973ee75be0e716db214e");
    }
}
