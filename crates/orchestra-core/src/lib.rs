//! Orchestra core: a pure, deterministic reducer that supervises parallel
//! coding agents. `step(&mut State, &Config, now, &Event) -> Outcome` is the
//! whole API; every side effect is an `Effect` for an adapter to perform.
//!
//! No I/O, no clock, no randomness, no tool names. See `docs/rfc/0002`.

mod adopt;
mod config;
mod event;
mod flow;
mod model;
mod queue;
mod reducer;
mod schedule;
mod state;

pub mod invariants;
pub mod sim;
pub mod view;

pub use adopt::AdoptPhase;
pub use config::*;
pub use event::*;
pub use model::*;
pub use reducer::{admit, apply, step};
pub use state::{Pending, State, claims_overlap};
