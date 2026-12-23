//! Watching someone else's swap for them.
//!
//! Whoever locks second in a swap must claim once the secret appears, and must do so before the first locker can refund.
//! If their dexd is off all that time they lose their coins. So before locking they leave a **watch job** with other
//! dexds that stay on: the claim, and the refund of what they are about to lock, already signed. The job holds no key and
//! no secret, and every spend in it pays the owner's own address, so a watcher can only send it or not send it.
//!
//! The watcher reads the secret from the chain like anyone can, finishes the claim and sends it until it is confirmed deep
//! enough; or, if nobody claims, sends the refund once its time has come. See `docs/spec/10-swap-watchers.md`.
//!
//! Whoever locks first can leave a job too (`WatchJob::first`), for a device that may be lost for good, such as a phone:
//! the refund of what it is about to lock, and, once the other side has locked, its claim. Only its owner can start that
//! claim, because only the owner knows the secret; a watcher finishes a claim the chain has already shown.

use crate::timing::{HOUR, LEAST_GAP};
use crate::trade::bytes;
use bitcoin::ScriptBuf;
use bitcoin::hashes::{Hash, HashEngine, sha256};
use dex_chain::htlc::{HtlcParams, check_presigned, complete_presigned, extract_secret, parse_redeem_script, script_pubkey};
use dex_chain::{ChainParams, OutPoint, Tx, Txid};
use dex_spv::ChainBackend;
use dex_spv::SpvError;
use dex_types::{Amount, CoinId, DexError, ErrorCode, Network};
use serde::{Deserialize, Serialize};

/// Version of the job's encoding.
pub const VERSION: u8 = 1;
/// The version of a job left by whoever locks first.
pub const VERSION_FIRST: u8 = 2;
/// A job is about 3 KB; anything near this size is not one.
pub const MAX_LEN: usize = 24 * 1024;
/// The most versions (at rising fees) of the claim.
const MAX_CLAIMS: usize = 8;
/// The most refunds: versions at rising fees, for up to three funding transactions (one can be changed before it is mined).
const MAX_REFUNDS: usize = 24;
/// A job whose swap ends later than this is refused.
const MAX_AHEAD: u32 = 14 * 24 * HOUR;
/// A job is let go this long after the first locker's refund time, whatever happened.
const KEEP_AFTER: u32 = 14 * 24 * HOUR;
/// The owner's own dexd goes first: a watcher waits this long before it sends anything...
const OWNER_FIRST: u32 = 900;
/// ...unless the first locker could refund this soon.
const URGENT: u32 = 6 * HOUR;
/// The same for the claim of whoever locks first, which has to be in a block before the other side's refund time.
const URGENT_FIRST: u32 = 3 * HOUR;
/// Whoever locks first leaves its job before its coins are sent. If they are not seen in this time the job is let go
/// (an owner who is still there leaves it again).
const UNSEEN_FOR: u32 = 24 * HOUR;
/// How often the same transaction is sent again.
const RESEND: u32 = 600;

/// A spend signed ahead: without its unlock script, plus the signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSpend {
    #[serde(with = "bytes")]
    pub tx: Vec<u8>,
    #[serde(with = "bytes")]
    pub sig: Vec<u8>,
}

/// What a watcher is given. Coin A is always the one the first locker put in. Usually the owner locks second: it claims A
/// and refunds B. With `first` the owner locks first: it claims B and refunds A.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchJob {
    pub version: u8,
    pub network: Network,
    pub coin_a: CoinId,
    pub coin_b: CoinId,
    /// The two contracts.
    #[serde(with = "bytes")]
    pub redeem_a: Vec<u8>,
    #[serde(with = "bytes")]
    pub redeem_b: Vec<u8>,
    /// The first locker's funding: the coins the claim spends, or with `first` those the refund spends.
    #[serde(with = "bytes")]
    pub txid_a: Vec<u8>,
    pub vout_a: u32,
    pub value_a: u64,
    /// What the second locker locks.
    pub value_b: u64,
    /// The first block each contract could be in.
    pub from: [u32; 2],
    /// The owner's claim of the other side's coins, at rising fees. With `first` it is added once those are locked.
    pub claims: Vec<SignedSpend>,
    /// The refund of the owner's own coins, at rising fees.
    pub refunds: Vec<SignedSpend>,
    /// The owner is the one who locks first.
    #[serde(default)]
    pub first: bool,
}

/// A job whose every part has been checked.
struct Parsed {
    pa: &'static ChainParams,
    pb: &'static ChainParams,
    ha: HtlcParams,
    hb: HtlcParams,
    op_a: OutPoint,
    claims: Vec<(Tx, Vec<u8>)>,
    refunds: Vec<(Tx, Vec<u8>)>,
}

impl WatchJob {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // writing to a Vec cannot fail
        let _ = ciborium::into_writer(self, &mut out);
        out
    }

    pub fn decode(data: &[u8]) -> Result<WatchJob, &'static str> {
        if data.len() > MAX_LEN {
            return Err("the job is too large");
        }
        ciborium::from_reader(data).map_err(|_| "the job could not be read")
    }

    /// Names the swap a job is about: two jobs with one key can be merged. The amounts are part of it, because not every
    /// coin's signatures cover them: otherwise someone who has seen a job could leave a copy with a false amount, and the
    /// true one would no longer fit.
    pub fn key(&self) -> [u8; 32] {
        let mut e = sha256::Hash::engine();
        for part in [&self.redeem_a, &self.redeem_b] {
            e.input(&(part.len() as u32).to_be_bytes());
            e.input(part);
        }
        e.input(&self.value_a.to_be_bytes());
        e.input(&self.value_b.to_be_bytes());
        e.input(&[self.first as u8]);
        if !self.first {
            // (the first locker's own funding can still get another id; that must not make it another job)
            e.input(&self.txid_a);
            e.input(&self.vout_a.to_be_bytes());
        }
        sha256::Hash::from_engine(e).to_byte_array()
    }

    fn parse(&self) -> Result<Parsed, &'static str> {
        if self.version != if self.first { VERSION_FIRST } else { VERSION } {
            return Err("the job is of another version");
        }
        if self.coin_a == self.coin_b {
            return Err("both sides are the same coin");
        }
        let (Some(pa), Some(pb)) = (dex_chain::params(self.coin_a, self.network), dex_chain::params(self.coin_b, self.network)) else { return Err("a coin is not supported") };
        let contract = |b: &[u8]| parse_redeem_script(bitcoin::Script::from_bytes(b));
        let (Some(ha), Some(hb)) = (contract(&self.redeem_a), contract(&self.redeem_b)) else { return Err("a contract is not a dexd contract") };
        if ha.secret_hash != hb.secret_hash {
            return Err("the two contracts do not share a secret");
        }
        if (ha.locktime as u64) < hb.locktime as u64 + LEAST_GAP as u64 {
            return Err("the two refund times are too close together");
        }
        let txid_a = <[u8; 32]>::try_from(self.txid_a.as_slice()).map_err(|_| "a transaction id is not valid")?;
        // each side must have what protects it from the start: the second locker its claim, the first its refund
        let (needed, most_claims) = if self.first { (&self.refunds, MAX_REFUNDS) } else { (&self.claims, MAX_CLAIMS) };
        if needed.is_empty() || self.claims.len() > most_claims || self.refunds.len() > MAX_REFUNDS {
            return Err("the job holds too few or too many transactions");
        }
        let op_a = OutPoint { txid: Txid(txid_a), vout: self.vout_a };
        let read = |list: &[SignedSpend], p: &'static ChainParams, h: &HtlcParams, value: u64, claim: bool| {
            list.iter()
                .map(|s| {
                    let tx = Tx::deserialize(&s.tx, p).map_err(|_| "a signed transaction could not be read")?;
                    check_presigned(p, &tx, Amount(value), &s.sig, h, claim).map_err(|_| "a signature does not fit its contract")?;
                    Ok((tx, s.sig.clone()))
                })
                .collect::<Result<Vec<_>, &'static str>>()
        };
        let (side_a, side_b) = ((pa, &ha, self.value_a), (pb, &hb, self.value_b));
        let (theirs, own) = if self.first { (side_b, side_a) } else { (side_a, side_b) };
        let claims = read(&self.claims, theirs.0, theirs.1, theirs.2, true)?;
        if claims.iter().any(|(t, _)| t.lock_time != 0 || (!self.first && t.inputs[0].prev != op_a)) {
            return Err("a claim spends something else");
        }
        let refunds = read(&self.refunds, own.0, own.1, own.2, false)?;
        if refunds.iter().any(|(t, _)| t.lock_time != own.1.locktime) {
            return Err("a refund has the wrong time");
        }
        Ok(Parsed { pa, pb, ha, hb, op_a, claims, refunds })
    }

    /// Everything that can be checked without looking at the chains.
    pub fn check(&self, network: Network, now: u32) -> Result<(), &'static str> {
        if self.network != network {
            return Err("the job is for another network");
        }
        let p = self.parse()?;
        if p.ha.locktime <= now || p.ha.locktime - now > MAX_AHEAD {
            return Err("the swap's times are out of range");
        }
        Ok(())
    }

    /// Adds what a newer job for the same contract holds and this one does not. Nothing is ever taken away, so sending an
    /// old job again, by anyone, does no harm. Returns whether something was new.
    fn merge(&mut self, newer: &WatchJob) -> bool {
        fn add(to: &mut Vec<SignedSpend>, from: &[SignedSpend], most: usize) -> bool {
            let before = to.len();
            for s in from {
                if to.len() < most && !to.contains(s) {
                    to.push(s.clone());
                }
            }
            to.len() > before
        }
        if self.key() != newer.key() {
            return false;
        }
        let claims = add(&mut self.claims, &newer.claims, if self.first { MAX_REFUNDS } else { MAX_CLAIMS });
        add(&mut self.refunds, &newer.refunds, MAX_REFUNDS) || claims
    }
}

/// How far the sending of one spend has come.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Sending {
    /// When there was first something to do (Unix seconds; 0 = not yet).
    due: u32,
    /// Which fee version is being sent.
    level: usize,
    /// When this version was first and last sent (0 = not yet).
    first: u32,
    last: u32,
}

/// A job and how far it has come. This is what the watcher saves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watched {
    pub job: WatchJob,
    pub added: u32,
    /// The swap's secret once the chain has shown it (public by then). Kept, because the claim that showed it can still
    /// be dropped or replaced while it is unconfirmed.
    secret: Option<[u8; 32]>,
    claim: Sending,
    refund: Sending,
    /// Only for a `first` job: the owner's coins have been seen on their way to the contract.
    #[serde(default)]
    seen: bool,
}

/// How a job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The owner has the other side's coins.
    Claimed,
    /// The owner has their own coins back.
    Refunded,
    /// The owner never locked anything.
    NeverLocked,
    /// The other side took both coins: the claim did not make it in time.
    Lost,
    /// Neither claim nor refund could be brought to an end in all this time.
    GaveUp,
}

/// Is the job's claim worth keeping: does the chain show the coins it would spend?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The coins are locked, in a block and unspent.
    Locked,
    /// The blocks have not all been read yet, or the coins are not in a block yet.
    NotYet,
    /// They were spent already.
    Spent,
}

fn chain(e: SpvError) -> DexError {
    DexError::new(ErrorCode::Internal, format!("light client: {e}"))
}

fn damaged(e: &str) -> DexError {
    DexError::new(ErrorCode::Storage, format!("a saved watch job is damaged: {e}"))
}

impl Watched {
    pub fn new(job: WatchJob, now: u32) -> Watched {
        Watched { job, added: now, secret: None, claim: Sending::default(), refund: Sending::default(), seen: false }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let _ = ciborium::into_writer(self, &mut out);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Watched, DexError> {
        ciborium::from_reader(data).map_err(|e| damaged(&e.to_string()))
    }

    pub fn merge(&mut self, newer: &WatchJob) -> bool {
        self.job.merge(newer)
    }

    /// Has the chain shown the coins this job is about? (The others are only taken on once it has.)
    pub fn is_seen(&self) -> bool {
        self.seen || !self.job.first
    }

    fn scripts(p: &Parsed) -> (ScriptBuf, ScriptBuf) {
        (script_pubkey(p.pa, &p.ha), script_pubkey(p.pb, &p.hb))
    }

    /// Starts following both contracts. Safe to repeat.
    async fn follow(&self, p: &Parsed, a: &dyn ChainBackend, b: &dyn ChainBackend) -> Result<(), DexError> {
        let (sa, sb) = Self::scripts(p);
        a.watch(&[sa], self.job.from[0]).await.map_err(chain)?;
        b.watch(&[sb], self.job.from[1]).await.map_err(chain)
    }

    /// The light clients need not read whole blocks for these contracts any more.
    pub async fn release(&self, a: &dyn ChainBackend, b: &dyn ChainBackend) {
        if let Ok(p) = self.job.parse() {
            let (sa, sb) = Self::scripts(&p);
            a.release(&[sa]).await;
            b.release(&[sb]).await;
        }
    }

    /// Looks for the coins the claim would spend. A job is only taken on once they are seen, so nobody can fill a watcher
    /// with swaps that do not exist.
    pub async fn look(&self, a: &dyn ChainBackend, b: &dyn ChainBackend) -> Result<Seen, DexError> {
        let p = self.job.parse().map_err(damaged)?;
        self.follow(&p, a, b).await?;
        let (sa, _) = Self::scripts(&p);
        let found = a.utxos(std::slice::from_ref(&sa)).await.map_err(chain)?.into_iter().find(|u| u.outpoint == p.op_a);
        if let Some(u) = found {
            return Ok(if u.confirmations >= 1 && u.value.0 == self.job.value_a { Seen::Locked } else { Seen::NotYet });
        }
        if a.spend_of(&p.op_a).await.map_err(chain)?.is_some_and(|s| s.height.is_some()) {
            return Ok(Seen::Spent);
        }
        Ok(Seen::NotYet)
    }

    /// One round: look at both chains and send what is due. `save` is called before anything is sent; if it fails nothing
    /// is sent. Returns how the job ended once it has: only a spend confirmed as deep as the coin asks for counts.
    pub async fn tick(&mut self, a: &dyn ChainBackend, b: &dyn ChainBackend, now: u32, save: &(dyn Fn(&Watched) -> Result<(), DexError> + Sync)) -> Result<Option<Ended>, DexError> {
        let p = self.job.parse().map_err(damaged)?;
        self.follow(&p, a, b).await?;
        if self.job.first {
            return self.tick_first(&p, a, b, now, save).await;
        }
        // asked before looking, so it can never vouch for a look made before the blocks were read
        let (read_a, read_b) = (a.caught_up(), b.caught_up());
        let (_, sb) = Self::scripts(&p);
        let (tip_a, tip_b) = (a.tip().await.map_err(chain)?, b.tip().await.map_err(chain)?);

        let paid = payments(b, &sb, &p.refunds).await?;
        let mut refund_spend = None;
        for (op, _) in &paid {
            let seen = b.spend_of(op).await.map_err(chain)?;
            if self.secret.is_none() {
                let mut secret = seen.as_ref().and_then(|s| extract_secret(p.pb, &s.tx, op, &p.hb));
                if secret.is_none() {
                    // an unconfirmed spend may be junk that hides the real claim: look at all of them
                    secret = b.mempool_spends_of(op).await.map_err(chain)?.iter().find_map(|t| extract_secret(p.pb, t, op, &p.hb));
                }
                if secret.is_some() {
                    self.secret = secret;
                    self.claim.due = now;
                    save(self)?;
                }
            }
            let ours = p.refunds.iter().any(|(t, _)| t.inputs[0].prev == *op);
            if ours && let Some(s) = seen.filter(|s| s.height.is_some() && extract_secret(p.pb, &s.tx, op, &p.hb).is_none()) {
                refund_spend = Some(s.confirmations);
            }
        }

        if let Some(secret) = self.secret {
            if let Some(s) = a.spend_of(&p.op_a).await.map_err(chain)?.filter(|s| s.height.is_some()) {
                if s.confirmations < p.pa.min_confirmations.max(1) {
                    return Ok(None); // in a block, but not deep enough: a reorganisation can still take it out
                }
                return Ok(Some(if extract_secret(p.pa, &s.tx, &p.op_a, &p.ha).is_some() { Ended::Claimed } else { Ended::Lost }));
            }
            let urgent = tip_a.chain_time.max(now).saturating_add(URGENT) >= p.ha.locktime;
            if let Some(level) = next_send(&mut self.claim, p.claims.len(), now, p.pa.target_block_secs, urgent) {
                let (skeleton, sig) = &p.claims[level];
                let tx = complete_presigned(p.pa, skeleton, Amount(self.job.value_a), sig, &p.ha, Some(&secret)).map_err(|e| damaged(&e.to_string()))?;
                save(self)?;
                send(a, &tx, &mut self.claim, "claim").await;
            }
            return Ok(self.too_old(&p, now));
        }

        if let Some(depth) = refund_spend {
            return Ok((depth >= p.pb.min_confirmations.max(1)).then_some(Ended::Refunded));
        }
        // nodes take a time-locked transaction only once the median time is past its time, not at it
        if read_b && tip_b.chain_time > p.hb.locktime {
            // the refunds of the payment that is really there (a funding's id can change before it is mined)
            let on_chain: Vec<&(Tx, Vec<u8>)> = p.refunds.iter().filter(|(t, _)| paid.iter().any(|(o, d)| mined(d) && *o == t.inputs[0].prev)).collect();
            if !on_chain.is_empty() {
                if self.refund.due == 0 {
                    self.refund.due = now;
                    save(self)?;
                }
                if let Some(level) = next_send(&mut self.refund, on_chain.len(), now, p.pb.target_block_secs, false) {
                    let (skeleton, sig) = on_chain[level];
                    let tx = complete_presigned(p.pb, skeleton, Amount(self.job.value_b), sig, &p.hb, None).map_err(|e| damaged(&e.to_string()))?;
                    save(self)?;
                    send(b, &tx, &mut self.refund, "refund").await;
                }
            }
        }
        if read_a && read_b && !paid.iter().any(|(_, d)| mined(d)) && tip_a.chain_time > p.ha.locktime && tip_b.chain_time > p.ha.locktime {
            return Ok(Some(Ended::NeverLocked));
        }
        Ok(self.too_old(&p, now))
    }

    /// The same for an owner who locked first: its refund of A once that time has come, unless it has the other coins; and
    /// the claim of B, but only after the owner has shown the secret itself.
    async fn tick_first(&mut self, p: &Parsed, a: &dyn ChainBackend, b: &dyn ChainBackend, now: u32, save: &(dyn Fn(&Watched) -> Result<(), DexError> + Sync)) -> Result<Option<Ended>, DexError> {
        // asked before looking, so it can never vouch for a look made before the blocks were read
        let caught_up = a.caught_up() && b.caught_up();
        let (sa, sb) = Self::scripts(p);
        let (tip_a, tip_b) = (a.tip().await.map_err(chain)?, b.tip().await.map_err(chain)?);
        let (paid_a, paid_b) = (payments(a, &sa, &p.refunds).await?, payments(b, &sb, &p.claims).await?);
        let ours = |list: &[(Tx, Vec<u8>)], op: &OutPoint| list.iter().any(|(t, _)| t.inputs[0].prev == *op);

        let mut secret = self.secret;
        // how our own coins were spent: how deep, and with the secret (by the other side) or without (our refund)
        let mut own_spent = None;
        for (op, _) in &paid_a {
            let Some(s) = a.spend_of(op).await.map_err(chain)? else { continue };
            let shown = extract_secret(p.pa, &s.tx, op, &p.ha);
            secret = secret.or(shown);
            if s.height.is_some() && ours(&p.refunds, op) {
                own_spent = Some((s.confirmations, shown.is_some()));
            }
        }
        // the owner's claim: how deep in the chain, or only on its way; and whether the other side took its coins back
        let (mut claimed, mut claim_on_its_way, mut taken_back) = (None, false, None);
        for (op, _) in &paid_b {
            let seen = b.spend_of(op).await.map_err(chain)?;
            let mut shown = seen.as_ref().and_then(|s| extract_secret(p.pb, &s.tx, op, &p.hb));
            if shown.is_none() && seen.as_ref().is_none_or(|s| s.height.is_none()) {
                // an unconfirmed spend may be junk that hides the real claim: look at all of them
                shown = b.mempool_spends_of(op).await.map_err(chain)?.iter().find_map(|t| extract_secret(p.pb, t, op, &p.hb));
            }
            secret = secret.or(shown);
            match seen.filter(|s| s.height.is_some()) {
                Some(s) if shown.is_some() => claimed = claimed.max(Some(s.confirmations)),
                Some(s) if ours(&p.claims, op) => taken_back = Some(s.confirmations),
                Some(_) => {}
                None => claim_on_its_way |= shown.is_some(),
            }
        }
        let arrived = !self.seen && paid_a.iter().any(|(op, seen)| seen.is_some() && ours(&p.refunds, op));
        if arrived || secret != self.secret {
            self.seen |= arrived;
            if self.secret.is_none() && secret.is_some() {
                self.claim.due = now;
            }
            self.secret = secret;
            save(self)?;
        }

        let deep = |depth: u32, p: &ChainParams| depth >= p.min_confirmations.max(1);
        if let Some(depth) = claimed {
            return Ok(deep(depth, p.pb).then_some(Ended::Claimed));
        }
        match own_spent {
            Some((depth, false)) => return Ok(deep(depth, p.pa).then_some(Ended::Refunded)),
            Some((depth, true)) if taken_back.is_some_and(|t| deep(t, p.pb)) && deep(depth, p.pa) => return Ok(Some(Ended::Lost)),
            _ => {}
        }

        // the claims of the payment that is really there
        let on_chain = |list: &[(Tx, Vec<u8>)], paid: &[(OutPoint, Option<u32>)]| -> Vec<(Tx, Vec<u8>)> { list.iter().filter(|(t, _)| paid.iter().any(|(o, d)| mined(d) && *o == t.inputs[0].prev)).cloned().collect() };
        let claims = if taken_back.is_some() { Vec::new() } else { on_chain(&p.claims, &paid_b) };
        if let Some(secret) = self.secret
            && !claims.is_empty()
        {
            let urgent = tip_b.chain_time.max(now).saturating_add(URGENT_FIRST) >= p.hb.locktime;
            if let Some(level) = next_send(&mut self.claim, claims.len(), now, p.pb.target_block_secs, urgent) {
                let (skeleton, sig) = &claims[level];
                let tx = complete_presigned(p.pb, skeleton, Amount(self.job.value_b), sig, &p.hb, Some(&secret)).map_err(|e| damaged(&e.to_string()))?;
                save(self)?;
                send(b, &tx, &mut self.claim, "claim").await;
            }
            // never both: while the other coins can still be had, our own stay where they are
            return Ok(self.too_old(p, now));
        }

        // a claim only seen on its way may never arrive, so it does not hold the refund back for ever
        let held = claim_on_its_way && now < p.ha.locktime.saturating_add(UNSEEN_FOR);
        // nodes take a time-locked transaction only once the median time is past its time, not at it
        if caught_up && own_spent.is_none() && !held && tip_a.chain_time > p.ha.locktime {
            let refunds = on_chain(&p.refunds, &paid_a);
            if !refunds.is_empty() {
                if self.refund.due == 0 {
                    self.refund.due = now;
                    save(self)?;
                }
                if let Some(level) = next_send(&mut self.refund, refunds.len(), now, p.pa.target_block_secs, false) {
                    let (skeleton, sig) = &refunds[level];
                    let tx = complete_presigned(p.pa, skeleton, Amount(self.job.value_a), sig, &p.ha, None).map_err(|e| damaged(&e.to_string()))?;
                    save(self)?;
                    send(a, &tx, &mut self.refund, "refund").await;
                }
            }
        }
        if caught_up && !self.seen && now > self.added.saturating_add(UNSEEN_FOR) {
            return Ok(Some(Ended::NeverLocked));
        }
        Ok(self.too_old(p, now))
    }

    fn too_old(&self, p: &Parsed, now: u32) -> Option<Ended> {
        (now as u64 > p.ha.locktime as u64 + KEEP_AFTER as u64).then_some(Ended::GaveUp)
    }
}

/// Every payment to a contract, spent or not (anyone can send more to it), and those `spends` expect. With each how deep
/// it is: 0 is not in a block yet, `None` is not seen at all.
async fn payments(be: &dyn ChainBackend, script: &ScriptBuf, spends: &[(Tx, Vec<u8>)]) -> Result<Vec<(OutPoint, Option<u32>)>, DexError> {
    let mut paid: Vec<(OutPoint, Option<u32>)> = Vec::new();
    let script = std::slice::from_ref(script);
    for u in be.outputs(script).await.map_err(chain)?.into_iter().chain(be.utxos(script).await.map_err(chain)?) {
        if !paid.iter().any(|(o, _)| *o == u.outpoint) {
            paid.push((u.outpoint, Some(u.confirmations)));
        }
    }
    for (t, _) in spends {
        if !paid.iter().any(|(o, _)| *o == t.inputs[0].prev) {
            paid.push((t.inputs[0].prev, None));
        }
    }
    Ok(paid)
}

fn mined(depth: &Option<u32>) -> bool {
    depth.is_some_and(|d| d >= 1)
}

/// Which version to send now, if any: the first one after giving the owner's own dexd its turn, the same one again every
/// 10 minutes, and the next one up when three blocks' time has not been enough.
fn next_send(s: &mut Sending, versions: usize, now: u32, block_secs: u32, urgent: bool) -> Option<usize> {
    if versions == 0 || (!urgent && now.saturating_sub(s.due) < OWNER_FIRST) {
        return None;
    }
    s.level = s.level.min(versions - 1);
    if s.first == 0 {
        s.first = now;
    } else if s.level + 1 < versions && now.saturating_sub(s.first) >= block_secs.saturating_mul(3).max(1) {
        s.level += 1;
        s.first = now;
    } else if now.saturating_sub(s.last) < RESEND {
        return None;
    }
    s.last = now;
    Some(s.level)
}

async fn send(be: &dyn ChainBackend, tx: &Tx, s: &mut Sending, what: &str) {
    match be.broadcast(tx).await {
        Ok(id) => tracing::info!("watching for someone: sent their {what} {id} (fee version {})", s.level + 1),
        // peers do not ask for a transaction they already have, so this is also what a repeat looks like. It is sent again
        // soon; the round after that decides by what is on the chain, never by this answer.
        Err(e) => {
            tracing::debug!("watching for someone: no peer asked for their {what}: {e}");
            s.last = s.last.saturating_sub(RESEND.saturating_sub(60));
        }
    }
}
