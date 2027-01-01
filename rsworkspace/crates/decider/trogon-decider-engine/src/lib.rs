//! Internal command admission and decision logic shared by the native runtime and WIT guest.
//! Domain crates implement the traits exported by `trogon-decider`.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![warn(missing_docs)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "`Decision::Act` holds an `Act` whose steps each produce a `Decision`, so the two types are mutually recursive"
    )
)]

mod act;
mod decider_state;
mod decision;
mod events;
mod write_precondition;

pub use act::{Act, ActBuilder};
#[doc(hidden)]
pub use act::{ActChain, First, Steps, Then};
pub use decider_state::{Active, DeciderState, Terminal, TerminalCheck, terminal_outcome};
pub use decision::{Decision, DecisionError, DecisionResult, evaluate_decision};
pub use events::Events;
pub use write_precondition::WritePrecondition;

/// Replays an event into the state selected by a decider.
pub trait Evolve<Event>: Sized {
    /// Error returned when an event cannot be applied to state.
    type Error: std::error::Error;

    /// Consumes the current state and returns the state after one event.
    /// Use `let mut state = self;` when updating fields in place. This moves
    /// the state and preserves its buffers. Reject invalid transitions here.
    fn evolve(self, event: &Event) -> Result<Self, Self::Error>;
}

/// Replay error selected by a decider's state type.
pub type EvolveError<C> = <<C as Decider>::State as Evolve<<C as Decider>::Event>>::Error;

/// Domain outcome selected by a decider's state type.
pub type TerminalOutcome<C> = <<C as Decider>::State as Terminal>::Outcome;

/// Decision-making for a typed command.
///
/// [`DeciderState`] defines the initial state, event replay, and terminal states.
/// The command decides which new events to produce.
pub trait Decider: Sized {
    /// Stream identifier type. Usually `str` so commands return a borrowed slice.
    type StreamId: ?Sized;

    /// State rebuilt from prior events.
    type State: DeciderState<Self::Event>;

    /// Domain event appended to the stream.
    type Event;

    /// The reason a command was rejected against valid state. Errors in
    /// recorded history belong to [`Evolve`] or `StateSnapshot`.
    type DecideError: std::error::Error;

    /// Concurrency guard applied when persisting the resulting events.
    ///
    /// Required, with no default, so every command states what its meaning needs at the point it
    /// is defined. [`WritePrecondition::StreamUnchanged`] is the optimistic-concurrency choice for
    /// an ordinary state transition; [`WritePrecondition::NoStream`] for a creation command.
    const WRITE_PRECONDITION: WritePrecondition;

    /// Returns the stream identifier this command targets.
    fn stream_id(&self) -> &Self::StreamId;

    /// Decides which events an admitted command produces.
    /// The runtime supplies the checked state.
    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError>;
}

#[cfg(test)]
mod tests;
