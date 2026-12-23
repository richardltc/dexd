//! dexd's swap engine: the rules of an HTLC atomic swap as a **pure state machine**.
//!
//! `step(state, event, ctx)` returns the next state and a list of actions. It never touches the network, the
//! chain, the disk or the clock: whoever runs it (the executor in `dex-node`) feeds it events, **saves the new
//! state first**, and only then performs the actions. That is what lets us test every path, including crashes,
//! deterministically. See `docs/spec/04-swap-engine.md`.

pub mod exec;
pub mod machine;
pub mod msg;
pub mod timing;
pub mod trade;
pub mod types;
pub mod watch;

pub use machine::{Action, status, validate_terms, SideCtx, BuildPurpose, Delivery, Event, Phase, StepContext, SwapState, step};
pub use timing::{HOUR, maker_claim_deadline, propose_timelocks, taker_lock_deadline};
pub use types::*;
