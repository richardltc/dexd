//! The swap state machine. Pure: `step` reads a state, an event and a context, and returns the next state and
//! the actions to perform. The executor must **save the returned state before running any action**.
//!
//! How the executor works with it:
//! * It turns the outside world into events: messages from the counterparty, `Observed` (what the chain
//!   shows for both HTLC outputs, looked up by the exact script rebuilt from the agreed terms), results of
//!   `Build` requests (`TxBuilt`, `BuildFailed`), and `Tick`s. Ticking every few seconds is enough.
//! * It runs the actions: send a message, watch a coin's HTLC script, build and sign a transaction (funding
//!   needs the wallet's coins, claims and refunds need the swap keys; all of that is outside the machine) and
//!   broadcast a signed transaction. Every action is idempotent, so re-running them after a crash is safe.
//! * Signed transactions come back as raw bytes in `TxBuilt` and are stored in the state, so a restart
//!   rebroadcasts the very same transaction.

use crate::timing::{self, HOUR};
use crate::types::*;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::PublicKey;
use serde::{Deserialize, Serialize};

/// A transaction the machine asks the executor to build and sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildPurpose {
    FundA,
    FundB,
    ClaimA,
    ClaimB,
    RefundA,
    RefundB,
}

impl BuildPurpose {
    pub fn side(self) -> Side {
        match self {
            BuildPurpose::FundA | BuildPurpose::ClaimA | BuildPurpose::RefundA => Side::A,
            _ => Side::B,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Message(SwapMessage),
    /// The latest view of both HTLC outputs. `None` means no output with the agreed script is visible.
    Observed { a: Option<HtlcObs>, b: Option<HtlcObs> },
    /// A transaction the machine asked for, signed, as raw bytes.
    TxBuilt { purpose: BuildPurpose, raw: Vec<u8> },
    /// The executor could not build it. `permanent` means retrying cannot help (for example no funds).
    BuildFailed { purpose: BuildPurpose, reason: String, permanent: bool },
    Tick,
    /// The user cancels. Only honoured while nothing of ours is locked.
    UserAbort,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Send(SwapMessage),
    /// Watch this side's HTLC script (it is rebuilt from the terms).
    Watch { side: Side },
    /// Build and sign a transaction. `attempt` counts rebuilds of the same transaction: raise the fee by 50% for
    /// each one. `secret` is set when the machine knows the secret (the taker's claim); for the maker's claim it
    /// is `None` and the executor derives the secret from its swap key.
    Build { purpose: BuildPurpose, attempt: u32, secret: Option<[u8; 32]> },
    /// Send a signed transaction to the network.
    Broadcast { side: Side, raw: Vec<u8> },
}

/// Facts about one coin at the time of a step.
#[derive(Clone, Copy, Debug)]
pub struct SideCtx {
    /// The chain's time for timelocks (median time past).
    pub chain_time: u32,
    pub min_conf: u32,
    pub target_secs: u32,
    /// The light client has a warning about this coin (peers disagree, or it is not synced): do nothing irreversible.
    pub paused: bool,
    /// Every block up to the tip has been read, so a contract that is not seen is really not there.
    pub caught_up: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct StepContext {
    /// The local clock.
    pub now: u32,
    pub a: SideCtx,
    pub b: SideCtx,
    /// We must not lock our coins yet: no other dexd has taken on watching this swap so far.
    pub hold_lock: bool,
}

impl StepContext {
    fn side(&self, s: Side) -> &SideCtx {
        match s {
            Side::A => &self.a,
            Side::B => &self.b,
        }
    }
    /// The time to use for "must still be early enough" checks: the later of the local clock and the chain.
    fn act_time(&self, s: Side) -> u32 {
        self.now.max(self.side(s).chain_time)
    }
    fn conf_time(&self, s: Side) -> u32 {
        let c = self.side(s);
        c.min_conf.saturating_mul(c.target_secs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    // maker
    Accepted,
    FundingA { tx: Option<Vec<u8>> },
    WaitingForB,
    ClaimingB { tx: Option<Vec<u8>> },
    WaitingToRefundA,
    RefundingA { tx: Option<Vec<u8>> },
    // taker
    Proposed,
    WaitingForA,
    FundingB { tx: Option<Vec<u8>> },
    WaitingForSecret,
    ClaimingA { secret: [u8; 32], tx: Option<Vec<u8>> },
    WaitingToRefundB,
    RefundingB { tx: Option<Vec<u8>> },
    // both
    Completed,
    Refunded,
    /// Nothing of ours was ever locked.
    Aborted,
    /// Something that should be impossible happened and coins may be lost. Never reached when the margins hold.
    Failed,
}

impl Phase {
    /// A short fixed name for logs and the journal (never includes transaction bytes or the secret).
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Accepted => "accepted",
            Phase::FundingA { .. } => "funding_a",
            Phase::WaitingForB => "waiting_for_b",
            Phase::ClaimingB { .. } => "claiming_b",
            Phase::WaitingToRefundA => "waiting_to_refund_a",
            Phase::RefundingA { .. } => "refunding_a",
            Phase::Proposed => "proposed",
            Phase::WaitingForA => "waiting_for_a",
            Phase::FundingB { .. } => "funding_b",
            Phase::WaitingForSecret => "waiting_for_secret",
            Phase::ClaimingA { .. } => "claiming_a",
            Phase::WaitingToRefundB => "waiting_to_refund_b",
            Phase::RefundingB { .. } => "refunding_b",
            Phase::Completed => "completed",
            Phase::Refunded => "refunded",
            Phase::Aborted => "aborted",
            Phase::Failed => "failed",
        }
    }

    pub fn is_final(&self) -> bool {
        matches!(self, Phase::Completed | Phase::Refunded | Phase::Aborted | Phase::Failed)
    }
}

/// What is known about whether the current phase's transaction left this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Delivery {
    /// It reached nobody.
    #[default]
    No,
    /// It may have: we were stopped, or cut off, while sending it.
    Maybe,
    /// A peer took it.
    Yes,
}

/// Swaps saved before this was recorded are taken to have sent what they began to send.
fn delivered() -> Delivery {
    Delivery::Yes
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapState {
    pub role: Role,
    pub proposal: Proposal,
    /// Known to the maker from the start and to the taker once `Accept` arrives.
    pub terms: Option<Terms>,
    pub phase: Phase,
    /// The latest observations of the two HTLC outputs.
    pub a: Option<HtlcObs>,
    pub b: Option<HtlcObs>,
    /// Why the last transition happened (for logs and for users).
    pub reason: Option<String>,
    pub created_at: u32,
    /// When the current phase last asked for a build or a broadcast (throttles repeats).
    pub last_action_at: Option<u32>,
    /// Rebuilds of the current transaction (fee bumps).
    pub attempt: u32,
    /// The current phase's transaction has been broadcast at least once, or is about to be (this is saved first).
    pub broadcast_started: bool,
    /// Did it get out? For the claim that shows the secret, this decides whether the secret is known.
    #[serde(default = "delivered")]
    pub delivery: Delivery,
    /// A build has been requested and not answered yet.
    pub build_pending: bool,
    /// When the current transaction was first sent. A fee bump waits on this clock, not on `last_action_at`, which
    /// every rebroadcast restarts (on a coin with slow blocks the bump would otherwise never come).
    #[serde(default)]
    pub tx_first_sent: Option<u32>,
}

const REBUILD_WAIT: u32 = 60;
const REBROADCAST: u32 = 600;
/// How long past T1 a funding that never appeared is waited for before giving up.
const NEVER_FUNDED_GRACE: u32 = 24 * HOUR;
/// How long a swap waits for the other side's `Accept` or `Ack` before it is dropped (nothing is locked yet).
const HANDSHAKE_TIMEOUT: u32 = HOUR;

fn hash_of(secret: &[u8; 32]) -> [u8; 32] {
    sha256::Hash::hash(secret).to_byte_array()
}

fn valid_key(k: &Key33) -> bool {
    PublicKey::from_slice(&k.0).is_ok()
}

/// The taker's checks of the maker's terms (docs/spec/04-swap-engine.md). `Err` carries a plain-English reason.
pub fn validate_terms(p: &Proposal, t: &Terms, ctx: &StepContext) -> Result<(), String> {
    if !valid_key(&t.maker_refund_pk_a) || !valid_key(&t.maker_recipient_pk_b) {
        return Err("the other side sent an invalid public key".into());
    }
    if t.t1 < 500_000_000 || t.t2 < 500_000_000 {
        return Err("a locktime is not a timestamp".into());
    }
    if t.n_a < ctx.a.min_conf || t.n_b < ctx.b.min_conf || t.n_a > 1000 || t.n_b > 1000 {
        return Err("the other side's confirmation counts are outside the allowed range".into());
    }
    let ct_b = ctx.conf_time(Side::B);
    let Some(deadline) = timing::taker_lock_deadline(t.t1, t.t2, ct_b) else {
        return Err("the two locktimes are less than 12 hours apart".into());
    };
    if ctx.act_time(Side::B) >= deadline {
        return Err("there is not enough time left to lock coins safely".into());
    }
    // the taker's coins stay locked until T2 at worst: refuse an absurdly distant T2
    let (_, expected_t2) = timing::propose_timelocks(ctx.now, ctx.conf_time(Side::A), ct_b);
    let allowed = (ctx.now as u64) + (24 * HOUR as u64).max(2 * (expected_t2.saturating_sub(ctx.now)) as u64);
    if t.t2 as u64 > allowed {
        return Err("the other side's refund time is too far in the future".into());
    }
    if p.amount_a == 0 || p.amount_b == 0 {
        return Err("an amount is zero".into());
    }
    Ok(())
}

impl SwapState {
    fn base(role: Role, proposal: Proposal, terms: Option<Terms>, phase: Phase, now: u32) -> SwapState {
        SwapState { role, proposal, terms, phase, a: None, b: None, reason: None, created_at: now, last_action_at: None, attempt: 0, broadcast_started: false, delivery: Delivery::No, build_pending: false, tx_first_sent: None }
    }

    /// The taker starts by sending its proposal.
    pub fn new_taker(proposal: Proposal, now: u32) -> (SwapState, Vec<Action>) {
        let msg = SwapMessage::Propose(proposal.clone());
        (SwapState::base(Role::Taker, proposal, None, Phase::Proposed, now), vec![Action::Send(msg)])
    }

    /// The maker has checked the proposal against its order, chosen the terms and derived its keys. It answers
    /// with `Accept` and waits for `Ack`.
    pub fn new_maker(proposal: Proposal, terms: Terms, now: u32) -> (SwapState, Vec<Action>) {
        let accept = SwapMessage::Accept { swap_id: proposal.swap_id, terms: terms.clone() };
        let st = SwapState::base(Role::Maker, proposal, Some(terms), Phase::Accepted, now);
        (st, vec![Action::Watch { side: Side::A }, Action::Watch { side: Side::B }, Action::Send(accept)])
    }

    pub fn swap_id(&self) -> [u8; 32] {
        self.proposal.swap_id
    }

    fn go(&mut self, phase: Phase, why: impl Into<String>) {
        self.phase = phase;
        self.reason = Some(why.into());
        self.last_action_at = None;
        self.attempt = 0;
        self.broadcast_started = false;
        self.delivery = Delivery::No;
        self.build_pending = false;
        self.tx_first_sent = None;
    }

    /// The outcome of sending the current phase's transaction. If it certainly reached nobody, and never did before, it
    /// is as if it had not been sent: the deadline before showing the secret counts again.
    pub fn note_send(&mut self, outcome: Delivery) {
        self.delivery = self.delivery.max(outcome);
        if self.delivery == Delivery::No {
            self.broadcast_started = false;
            self.tx_first_sent = None;
        }
        if outcome != Delivery::Yes {
            // try again on the next tick instead of waiting out the rebroadcast timer
            self.last_action_at = None;
        }
    }

    /// Call after loading a saved swap: if it was stopped between saving "about to send" and learning the outcome, the
    /// transaction may have got out. If it is still right to send it, that is done at once, not at the next resend.
    pub fn after_load(&mut self) {
        if self.broadcast_started && self.delivery == Delivery::No {
            self.delivery = Delivery::Maybe;
        }
        if self.delivery == Delivery::Maybe {
            self.last_action_at = None;
        }
    }

    /// Our own claim of B has shown the secret after all, or the other side has used it: finish the claim.
    fn back_to_claiming(&mut self, now: u32, why: &str) {
        self.go(Phase::ClaimingB { tx: None }, why);
        // the secret is out: no deadline may hold the claim back now
        self.broadcast_started = true;
        self.delivery = Delivery::Yes;
        self.tx_first_sent = Some(now);
    }

    fn terms(&self) -> Option<&Terms> {
        self.terms.as_ref()
    }

    /// An observation counts as a funded HTLC if it holds at least the agreed amount.
    fn funded(&self, side: Side) -> Option<&HtlcObs> {
        let (obs, need) = match side {
            Side::A => (self.a.as_ref(), self.proposal.amount_a),
            Side::B => (self.b.as_ref(), self.proposal.amount_b),
        };
        obs.filter(|o| o.value >= need)
    }

    fn unspent_and_confirmed(&self, side: Side, n: u32) -> bool {
        self.funded(side).is_some_and(|o| o.spend.is_none() && o.confirmations >= n)
    }
}

/// Applies one event. See the module documentation for the contract.
pub fn step(state: &SwapState, event: &Event, ctx: &StepContext) -> (SwapState, Vec<Action>) {
    let mut st = state.clone();
    let mut actions = Vec::new();
    if st.phase.is_final() {
        return (st, actions);
    }
    match event {
        Event::Message(m) => on_message(&mut st, m, ctx, &mut actions),
        Event::Observed { a, b } => {
            st.a = a.clone();
            st.b = b.clone();
        }
        Event::TxBuilt { purpose, raw } => on_tx_built(&mut st, *purpose, raw),
        Event::BuildFailed { purpose, reason, permanent } => on_build_failed(&mut st, *purpose, reason, *permanent, &mut actions),
        Event::Tick => {}
        Event::UserAbort => on_user_abort(&mut st, &mut actions),
    }
    // follow every transition that is now due (bounded: each pass moves forward or stops)
    for _ in 0..8 {
        let before = st.phase.clone();
        advance(&mut st, ctx, &mut actions);
        if st.phase == before || st.phase.is_final() {
            break;
        }
    }
    (st, actions)
}

fn abort(st: &mut SwapState, actions: &mut Vec<Action>, why: &str, send: bool) {
    if send {
        actions.push(Action::Send(SwapMessage::Abort { swap_id: st.swap_id(), reason_code: 1, message: why.into() }));
    }
    st.go(Phase::Aborted, why);
}

fn on_user_abort(st: &mut SwapState, actions: &mut Vec<Action>) {
    if matches!(st.phase, Phase::Accepted | Phase::Proposed | Phase::WaitingForA) {
        abort(st, actions, "cancelled by the user", true);
    }
}

fn on_message(st: &mut SwapState, m: &SwapMessage, ctx: &StepContext, actions: &mut Vec<Action>) {
    if m.swap_id() != st.swap_id() {
        return;
    }
    match (st.role, &st.phase, m) {
        (Role::Taker, Phase::Proposed, SwapMessage::Accept { terms, .. }) => match validate_terms(&st.proposal, terms, ctx) {
            Ok(()) => {
                st.terms = Some(terms.clone());
                st.go(Phase::WaitingForA, "terms accepted");
                // watching starts before the Ack leaves, so the maker's funding can never be missed
                actions.push(Action::Watch { side: Side::A });
                actions.push(Action::Watch { side: Side::B });
                actions.push(Action::Send(SwapMessage::Ack { swap_id: st.swap_id() }));
            }
            Err(why) => abort(st, actions, &format!("the terms were refused: {why}"), true),
        },
        (Role::Taker, Phase::Proposed, SwapMessage::Reject { message, .. }) => st.go(Phase::Aborted, format!("the other side rejected the swap: {message}")),
        (Role::Maker, Phase::Accepted, SwapMessage::Ack { .. }) => {
            st.go(Phase::FundingA { tx: None }, "the other side confirmed the terms");
        }
        // an abort is only valid before the sender has locked funds
        (Role::Maker, Phase::Accepted, SwapMessage::Abort { message, .. }) => st.go(Phase::Aborted, format!("the other side cancelled: {message}")),
        (Role::Taker, Phase::Proposed | Phase::WaitingForA, SwapMessage::Abort { message, .. }) => st.go(Phase::Aborted, format!("the other side cancelled: {message}")),
        _ => {}
    }
}

fn on_tx_built(st: &mut SwapState, purpose: BuildPurpose, raw: &[u8]) {
    let slot = match (&mut st.phase, purpose) {
        (Phase::FundingA { tx }, BuildPurpose::FundA) => tx,
        (Phase::ClaimingB { tx }, BuildPurpose::ClaimB) => tx,
        (Phase::RefundingA { tx }, BuildPurpose::RefundA) => tx,
        (Phase::FundingB { tx }, BuildPurpose::FundB) => tx,
        (Phase::ClaimingA { tx, .. }, BuildPurpose::ClaimA) => tx,
        (Phase::RefundingB { tx }, BuildPurpose::RefundB) => tx,
        _ => return, // an answer to a request from an earlier phase: ignore
    };
    *slot = Some(raw.to_vec());
    st.build_pending = false;
    // a rebuilt (fee-bumped) transaction is broadcast straight away, and its own bump clock starts then
    st.last_action_at = None;
    st.tx_first_sent = None;
}

fn on_build_failed(st: &mut SwapState, purpose: BuildPurpose, reason: &str, permanent: bool, actions: &mut Vec<Action>) {
    let current = matches!(
        (&st.phase, purpose),
        (Phase::FundingA { .. }, BuildPurpose::FundA)
            | (Phase::ClaimingB { .. }, BuildPurpose::ClaimB)
            | (Phase::RefundingA { .. }, BuildPurpose::RefundA)
            | (Phase::FundingB { .. }, BuildPurpose::FundB)
            | (Phase::ClaimingA { .. }, BuildPurpose::ClaimA)
            | (Phase::RefundingB { .. }, BuildPurpose::RefundB)
    );
    if !current {
        return;
    }
    st.build_pending = false;
    st.reason = Some(format!("could not build the transaction: {reason}"));
    // Funding that cannot be built means nothing was locked: cancel. Claims and refunds are never given up.
    if permanent && matches!(purpose, BuildPurpose::FundA | BuildPurpose::FundB) && !st.broadcast_started {
        abort(st, actions, &format!("could not fund the swap: {reason}"), true);
    }
}

/// Requests a build once per `REBUILD_WAIT` seconds while no answer has arrived.
fn want_build(st: &mut SwapState, ctx: &StepContext, purpose: BuildPurpose, secret: Option<[u8; 32]>, actions: &mut Vec<Action>) {
    let due = st.last_action_at.is_none_or(|t| ctx.now.saturating_sub(t) >= REBUILD_WAIT);
    if !st.build_pending || due {
        st.build_pending = true;
        st.last_action_at = Some(ctx.now);
        actions.push(Action::Build { purpose, attempt: st.attempt, secret });
    }
}

/// Broadcasts a held transaction the first time and then every `REBROADCAST` seconds. Returns true when it was sent.
fn want_broadcast(st: &mut SwapState, ctx: &StepContext, side: Side, raw: &[u8], actions: &mut Vec<Action>) -> bool {
    let due = st.last_action_at.is_none_or(|t| ctx.now.saturating_sub(t) >= REBROADCAST);
    if due {
        st.last_action_at = Some(ctx.now);
        st.broadcast_started = true;
        st.tx_first_sent.get_or_insert(ctx.now);
        actions.push(Action::Broadcast { side, raw: raw.to_vec() });
    }
    due
}

/// If a spend transaction has not confirmed three block intervals after it was first sent, ask for a rebuild with a
/// higher fee. (Timed from the first send: a rebroadcast every 10 minutes must not postpone it.)
fn maybe_bump(st: &mut SwapState, ctx: &StepContext, side: Side, spend_confirmed: bool) -> bool {
    if spend_confirmed || !st.broadcast_started {
        return false;
    }
    let wait = ctx.side(side).target_secs.saturating_mul(3).max(1);
    if st.tx_first_sent.is_some_and(|t| ctx.now.saturating_sub(t) >= wait) {
        st.attempt += 1;
        st.build_pending = false; // allow a fresh build request
        st.last_action_at = None;
        st.tx_first_sent = None;
        return true;
    }
    false
}

fn advance(st: &mut SwapState, ctx: &StepContext, actions: &mut Vec<Action>) {
    if st.phase == Phase::Proposed && ctx.now.saturating_sub(st.created_at) >= HANDSHAKE_TIMEOUT {
        abort(st, actions, "the other side did not answer in time", true);
        return;
    }
    let Some(terms) = st.terms().cloned() else { return };
    let ct_b = ctx.conf_time(Side::B);
    let lock_deadline = timing::taker_lock_deadline(terms.t1, terms.t2, ct_b);
    let claim_deadline = timing::maker_claim_deadline(terms.t2, ct_b);
    // A refund's lock time is the contract's refund time, and nodes take a time-locked transaction only once the median
    // time of the last 11 blocks is past it (BIP113: MTP > nLockTime). At exactly the refund time it would be refused.
    let a_refundable = ctx.a.chain_time > terms.t1;
    let b_refundable = ctx.b.chain_time > terms.t2;
    let phase = st.phase.clone();
    match phase {
        // ---------------- maker ----------------
        Phase::Accepted | Phase::Proposed => {
            if ctx.now.saturating_sub(st.created_at) >= HANDSHAKE_TIMEOUT {
                abort(st, actions, "the other side did not answer in time", true);
            }
        }
        Phase::FundingA { tx } => {
            if st.funded(Side::A).is_some() {
                st.go(Phase::WaitingForB, "our coins are locked on the chain");
            } else if a_refundable {
                st.go(Phase::WaitingToRefundA, "the refund time came before our funding appeared");
            } else if !st.broadcast_started && lock_deadline.is_none_or(|d| ctx.act_time(Side::B).saturating_add(ctx.conf_time(Side::A)) >= d) {
                // the taker would no longer answer in time (the wallet stayed locked, or dexd was off): our coins would
                // only sit in the contract until the refund time
                abort(st, actions, "too late to lock our coins: the other side could no longer lock theirs in time", true);
            } else if let Some(raw) = tx {
                // the same as for the second locker below; once it may have been sent, it is always sent again
                if !ctx.hold_lock || st.broadcast_started {
                    want_broadcast(st, ctx, Side::A, &raw, actions);
                }
            } else {
                want_build(st, ctx, BuildPurpose::FundA, None, actions);
            }
        }
        Phase::WaitingForB => {
            if a_refundable {
                st.go(Phase::WaitingToRefundA, "the refund time has come");
            } else if ctx.act_time(Side::B) >= claim_deadline {
                st.go(Phase::WaitingToRefundA, "too late to claim safely: not revealing the secret; refunding instead");
            } else if st.unspent_and_confirmed(Side::B, terms.n_b) && !ctx.b.paused && !ctx.a.paused {
                st.go(Phase::ClaimingB { tx: None }, "the other side's coins are locked: claiming them");
            }
        }
        Phase::ClaimingB { tx } => {
            let spend = st.b.as_ref().and_then(|o| o.spend.clone());
            match spend {
                Some(sp) if sp.secret.is_some_and(|s| hash_of(&s) == terms.secret_hash) => {
                    if sp.confirmations >= terms.n_b.max(1) {
                        st.go(Phase::Completed, "our claim is confirmed");
                    } else if sp.confirmations == 0 {
                        // Our claim is seen but unconfirmed. Keep it going: bump the fee when it is stuck, and send
                        // what we hold (the rebuilt claim, replacing the stuck one, or the same one again), which also
                        // starts the next bump's clock. Otherwise a stuck claim could reach T2 and let the taker
                        // refund B after learning the secret.
                        if maybe_bump(st, ctx, Side::B, false) {
                            want_build(st, ctx, BuildPurpose::ClaimB, None, actions);
                        } else if let Some(raw) = tx {
                            want_broadcast(st, ctx, Side::B, &raw, actions);
                        }
                    }
                }
                // Our coins on A are not lost while they can still be refunded, so this is never the end by itself. A
                // refund that is not in a block yet can still be beaten by our claim, if the claim is out.
                Some(sp) if sp.confirmations > 0 || st.delivery != Delivery::Yes => st.go(Phase::WaitingToRefundA, "the other side took its coins back before our claim was confirmed"),
                _ => {
                    // Showing the secret cannot be undone. Past the deadline it is shown only if it is known to be out
                    // already: if we may have been cut off while sending, a claim that did get out can still confirm by
                    // itself (see `WaitingToRefundA`), and one that did not must not be sent now.
                    if st.delivery != Delivery::Yes && ctx.act_time(Side::B) >= claim_deadline {
                        st.go(Phase::WaitingToRefundA, "too late to claim safely: not revealing the secret; refunding instead");
                        return;
                    }
                    match tx {
                        None => want_build(st, ctx, BuildPurpose::ClaimB, None, actions),
                        Some(raw) => {
                            if maybe_bump(st, ctx, Side::B, false) {
                                want_build(st, ctx, BuildPurpose::ClaimB, None, actions);
                            } else {
                                want_broadcast(st, ctx, Side::B, &raw, actions);
                            }
                        }
                    }
                }
            }
        }
        Phase::WaitingToRefundA | Phase::RefundingA { .. } => {
            let secret_shown = |o: &Option<HtlcObs>| o.as_ref().and_then(|o| o.spend.as_ref()).is_some_and(|s| s.confirmations > 0 && s.secret.is_some_and(|x| hash_of(&x) == terms.secret_hash));
            // a claim we did not know had got out was mined
            if secret_shown(&st.b) {
                st.back_to_claiming(ctx.now, "our claim is on the chain after all");
                return;
            }
            let b_refunded = st.b.as_ref().and_then(|o| o.spend.as_ref()).is_some_and(|s| s.confirmations > 0);
            if secret_shown(&st.a) {
                if b_refunded {
                    st.go(Phase::Failed, "our coins on A were claimed with the secret while we were refunding");
                } else {
                    st.back_to_claiming(ctx.now, "the other side used the secret: claiming its coins");
                }
                return;
            }
            // a spend with the secret that is not in a block yet can still be beaten by our refund
            let refund = st.a.as_ref().and_then(|o| o.spend.clone()).filter(|s| s.secret.is_none());
            match (&phase, refund) {
                (_, Some(sp)) if sp.confirmations >= terms.n_a.max(1) => st.go(Phase::Refunded, "our refund is confirmed"),
                (Phase::RefundingA { .. }, Some(sp)) => {
                    if sp.confirmations == 0 && maybe_bump(st, ctx, Side::A, false) {
                        want_build(st, ctx, BuildPurpose::RefundA, None, actions);
                    }
                }
                (_, Some(_)) => {}
                (Phase::RefundingA { tx: Some(raw) }, None) => {
                    if maybe_bump(st, ctx, Side::A, false) {
                        want_build(st, ctx, BuildPurpose::RefundA, None, actions);
                    } else {
                        want_broadcast(st, ctx, Side::A, raw, actions);
                    }
                }
                (Phase::RefundingA { tx: None }, None) => want_build(st, ctx, BuildPurpose::RefundA, None, actions),
                (_, None) => {
                    if st.funded(Side::A).is_some() && a_refundable {
                        st.go(Phase::RefundingA { tx: None }, "the refund time has come");
                    } else if st.a.is_none() && ctx.a.caught_up && ctx.a.chain_time as u64 >= terms.t1 as u64 + NEVER_FUNDED_GRACE as u64 {
                        st.go(Phase::Aborted, "our funding never appeared on the chain");
                    }
                }
            }
        }
        // ---------------- taker ----------------
        Phase::WaitingForA => match lock_deadline {
            None => abort(st, actions, "the locktimes are too close together", true),
            Some(d) if ctx.act_time(Side::B) >= d => abort(st, actions, "too late to lock our coins safely", true),
            Some(_) => {
                if st.unspent_and_confirmed(Side::A, terms.n_a) && !ctx.a.paused && !ctx.b.paused {
                    st.go(Phase::FundingB { tx: None }, "the other side's coins are locked: locking ours");
                }
            }
        },
        Phase::FundingB { tx } => {
            let a_still_good = st.unspent_and_confirmed(Side::A, terms.n_a) && !ctx.a.paused && !ctx.b.paused;
            if st.funded(Side::B).is_some() {
                st.go(Phase::WaitingForSecret, "our coins are locked on the chain");
            } else if st.broadcast_started {
                // already out in the world: keep it going, and refund if the time comes
                if b_refundable {
                    st.go(Phase::WaitingToRefundB, "the refund time came before our funding appeared");
                } else if let Some(raw) = tx {
                    want_broadcast(st, ctx, Side::B, &raw, actions);
                }
            } else {
                // not broadcast yet: every irreversible-step check must still hold
                let late = lock_deadline.is_none_or(|d| ctx.act_time(Side::B) >= d);
                if late {
                    abort(st, actions, "too late to lock our coins safely", true);
                } else if !a_still_good {
                    abort(st, actions, "the other side's coins are no longer safely locked", true);
                } else if let Some(raw) = tx {
                    // signed and saved, but it only leaves once the swap's watchers have what they need
                    if !ctx.hold_lock {
                        want_broadcast(st, ctx, Side::B, &raw, actions);
                    }
                } else {
                    want_build(st, ctx, BuildPurpose::FundB, None, actions);
                }
            }
        }
        Phase::WaitingForSecret => {
            let secret = st.b.as_ref().and_then(|o| o.spend.as_ref()).and_then(|s| s.secret).filter(|s| hash_of(s) == terms.secret_hash);
            if let Some(s) = secret {
                st.go(Phase::ClaimingA { secret: s, tx: None }, "the secret was revealed: claiming the other side's coins");
            } else if b_refundable {
                st.go(Phase::WaitingToRefundB, "the refund time has come");
            }
        }
        Phase::ClaimingA { secret, tx } => {
            let spend = st.a.as_ref().and_then(|o| o.spend.clone());
            match spend {
                Some(sp) if sp.secret.is_some() => {
                    if sp.confirmations >= terms.n_a.max(1) {
                        st.go(Phase::Completed, "our claim is confirmed");
                    } else if sp.confirmations == 0 && maybe_bump(st, ctx, Side::A, false) {
                        want_build(st, ctx, BuildPurpose::ClaimA, Some(secret), actions);
                    }
                }
                Some(_) => st.go(Phase::Failed, "the other side refunded its coins after revealing the secret"),
                None => match tx {
                    None => want_build(st, ctx, BuildPurpose::ClaimA, Some(secret), actions),
                    Some(raw) => {
                        if maybe_bump(st, ctx, Side::A, false) {
                            want_build(st, ctx, BuildPurpose::ClaimA, Some(secret), actions);
                        } else {
                            want_broadcast(st, ctx, Side::A, &raw, actions);
                        }
                    }
                },
            }
        }
        Phase::WaitingToRefundB | Phase::RefundingB { .. } => {
            // the secret may still show up: claiming the other side's coins always comes first
            let secret = st.b.as_ref().and_then(|o| o.spend.as_ref()).and_then(|s| s.secret).filter(|s| hash_of(s) == terms.secret_hash);
            if let Some(s) = secret {
                st.go(Phase::ClaimingA { secret: s, tx: None }, "the secret was revealed: claiming the other side's coins");
                return;
            }
            let spend = st.b.as_ref().and_then(|o| o.spend.clone());
            let tx = if let Phase::RefundingB { tx } = &phase { tx.clone() } else { None };
            match (&phase, spend) {
                (_, Some(sp)) => {
                    if sp.confirmations >= terms.n_b.max(1) {
                        st.go(Phase::Refunded, "our refund is confirmed");
                    } else if sp.confirmations == 0 && matches!(phase, Phase::RefundingB { .. }) && maybe_bump(st, ctx, Side::B, false) {
                        want_build(st, ctx, BuildPurpose::RefundB, None, actions);
                    }
                }
                (Phase::WaitingToRefundB, None) => {
                    if st.funded(Side::B).is_some() && b_refundable {
                        st.go(Phase::RefundingB { tx: None }, "the refund time has come");
                    } else if st.b.is_none() && ctx.b.caught_up && ctx.b.chain_time as u64 >= terms.t2 as u64 + NEVER_FUNDED_GRACE as u64 {
                        st.go(Phase::Aborted, "our funding never appeared on the chain");
                    }
                }
                (_, None) => match tx {
                    None => want_build(st, ctx, BuildPurpose::RefundB, None, actions),
                    Some(raw) => {
                        if maybe_bump(st, ctx, Side::B, false) {
                            want_build(st, ctx, BuildPurpose::RefundB, None, actions);
                        } else {
                            want_broadcast(st, ctx, Side::B, &raw, actions);
                        }
                    }
                },
            }
        }
        Phase::Completed | Phase::Refunded | Phase::Aborted | Phase::Failed => {}
    }
}

/// Plain-English progress for the user.
pub fn status(st: &SwapState) -> Status {
    let terms = st.terms.as_ref();
    let (coin_a, coin_b) = (st.proposal.coin_a.ticker(), st.proposal.coin_b.ticker());
    let t = |text: &str, pct: u8, deadline: Option<u32>, action: Option<&str>| Status {
        step_text: text.to_string(),
        progress_percent: pct,
        deadline,
        user_action: action.map(str::to_string),
        finished: st.phase.is_final(),
    };
    let (t1, t2) = terms.map_or((None, None), |x| (Some(x.t1), Some(x.t2)));
    let keep = Some("Keep dexd running and the wallet unlocked.");
    match (&st.role, &st.phase) {
        (_, Phase::Completed) => t("Swap complete: you received your coins.", 100, None, None),
        (_, Phase::Refunded) => t("Swap cancelled: your own coins were returned.", 100, None, None),
        (_, Phase::Aborted) => t("Swap cancelled before any coins were locked.", 100, None, None),
        (_, Phase::Failed) => t("Something went wrong with this swap. Please contact support with the log.", 100, None, Some("Contact support")),
        (Role::Maker, Phase::Accepted) => t("Waiting for the other side to confirm the terms.", 5, None, None),
        (Role::Maker, Phase::FundingA { .. }) => t(&format!("Locking your {coin_a}."), 20, t1, keep),
        (Role::Maker, Phase::WaitingForB) => t(&format!("Waiting for the other side to lock their {coin_b}."), 40, t1, keep),
        (Role::Maker, Phase::ClaimingB { .. }) => t(&format!("Claiming the other side's {coin_b}."), 75, t2, keep),
        (Role::Maker, Phase::WaitingToRefundA) => t(&format!("Waiting to take your {coin_a} back."), 80, t1, keep),
        (Role::Maker, Phase::RefundingA { .. }) => t(&format!("Taking your {coin_a} back."), 90, t1, keep),
        (Role::Taker, Phase::Proposed) => t("Waiting for the other side to accept.", 5, None, None),
        (Role::Taker, Phase::WaitingForA) => t(&format!("Waiting for the other side to lock their {coin_a}."), 20, t2, None),
        (Role::Taker, Phase::FundingB { .. }) => t(&format!("Locking your {coin_b}."), 40, t2, keep),
        (Role::Taker, Phase::WaitingForSecret) => t(&format!("Waiting for the other side to claim your {coin_b}."), 55, t2, keep),
        (Role::Taker, Phase::ClaimingA { .. }) => t(&format!("Claiming your {coin_a}."), 80, t1, keep),
        (Role::Taker, Phase::WaitingToRefundB) => t(&format!("Waiting to take your {coin_b} back."), 80, t2, keep),
        (Role::Taker, Phase::RefundingB { .. }) => t(&format!("Taking your {coin_b} back."), 90, t2, keep),
        _ => t("Working.", 0, None, None),
    }
}
