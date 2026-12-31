#![cfg_attr(
    any(test, feature = "test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "`Decision::Act` holds an `Act` whose steps each produce a `Decision`, so the two types are mutually recursive"
    )
)]
//! Typed decider primitives for event-sourced workflows.
//!
//! A *decider* turns a command into events against a prior state. This crate provides:
//!
//! - The [`Decider`] trait, which ties together a command, its [`State`](Decider::State),
//!   [`Event`](Decider::Event), and the rules for producing new events.
//! - [`DeciderState`], which defines the state's lifetime, and [`Evolve`], which replays events.
//! - [`Decision`], the outcome of `decide`: either a batch of events directly, or a
//!   multi-step plan ([`Decision::act`]) whose later steps observe the state that would
//!   result from earlier steps.
//! - [`Events`], a non-empty ordered batch, [`WritePrecondition`], the concurrency guard a
//!   command declares for persisting its events, and [`SnapshotCadence`], how often it asks for
//!   its state to be snapshotted.
//!
//! # Example
//!
//! ```
//! use trogon_decider::{
//!     Active, Decider, Decision, DecisionError, Evolve, Terminal, WritePrecondition, evaluate_decision,
//! };
//!
//! struct PlaceOrder {
//!     order_id: String,
//!     customer_id: String,
//! }
//!
//! #[derive(Debug, PartialEq, Eq)]
//! enum OrderEvent {
//!     Placed { order_id: String, customer_id: String },
//! }
//!
//! #[derive(Debug, PartialEq, Eq)]
//! enum OrderState {
//!     New,
//!     Finished(OrderOutcome),
//! }
//!
//! #[derive(Clone, Debug, PartialEq, Eq)]
//! enum OrderOutcome {
//!     Placed { customer_id: String },
//! }
//!
//! #[derive(thiserror::Error, Debug, PartialEq, Eq)]
//! #[error("invalid order event")]
//! struct PlaceOrderEvolveError;
//!
//! impl Default for OrderState {
//!     fn default() -> Self { Self::New }
//! }
//!
//! impl Evolve<OrderEvent> for OrderState {
//!     type Error = PlaceOrderEvolveError;
//!
//!     fn evolve(self, event: &OrderEvent) -> Result<Self, Self::Error> {
//!         match event {
//!             OrderEvent::Placed { customer_id, .. } => Ok(Self::Finished(OrderOutcome::Placed {
//!                 customer_id: customer_id.clone(),
//!             })),
//!         }
//!     }
//! }
//!
//! impl Terminal for OrderState {
//!     type Outcome = OrderOutcome;
//!
//!     fn terminal_outcome(&self) -> Option<&Self::Outcome> {
//!         match self {
//!             Self::New => None,
//!             Self::Finished(outcome) => Some(outcome),
//!         }
//!     }
//! }
//!
//! impl Decider for PlaceOrder {
//!     type StreamId = str;
//!     type State = OrderState;
//!     type Event = OrderEvent;
//!     type DecideError = std::convert::Infallible;
//!
//!     const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
//!
//!     fn stream_id(&self) -> &Self::StreamId { &self.order_id }
//!
//!     fn decide(_: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
//!         Ok(Decision::event(OrderEvent::Placed {
//!             order_id: command.order_id.clone(),
//!             customer_id: command.customer_id.clone(),
//!         }))
//!     }
//! }
//!
//! let command = PlaceOrder {
//!     order_id: "order-42".into(),
//!     customer_id: "alice".into(),
//! };
//! let state = OrderState::default();
//! let (placed, _) = evaluate_decision(state, &command).unwrap();
//! let outcome = OrderOutcome::Placed { customer_id: "alice".into() };
//! assert_eq!(placed.terminal_outcome(), Some(&outcome));
//! assert_eq!(evaluate_decision(placed, &command), Err(DecisionError::Terminal(outcome)));
//! ```

mod act;
mod decider_state;
mod decision;
pub mod event;
mod events;
mod snapshot_cadence;
mod state_snapshot;
#[cfg(feature = "test-support")]
pub mod testing;
mod write_precondition;

pub use act::{Act, ActBuilder};
#[doc(hidden)]
pub use act::{ActChain, ActRun, First, Steps, Then};
pub use decider_state::{Active, DeciderState, Terminal};
pub use decision::{Decision, DecisionError, DecisionResult, evaluate_decision};
pub use event::{EventData, EventDecode, EventEncode, EventPayloadError, EventType};
pub use events::Events;
pub use snapshot_cadence::SnapshotCadence;
pub use state_snapshot::{SnapshotRestoreError, StateSnapshot};
#[cfg(feature = "test-support")]
pub use testing::{History, TestCase, ThenError, ThenEvents, ThenExpectation};
pub use write_precondition::WritePrecondition;

/// Replays an event into the state selected by a decider.
pub trait Evolve<Event>: Sized {
    /// Error returned when an event cannot be applied to state.
    type Error: std::error::Error;

    /// Applies one recorded or proposed event. Return an error here if
    /// the transition would leave state invalid for the next decision.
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
    /// recorded history belong to [`Evolve`] or [`StateSnapshot`].
    type DecideError: std::error::Error;

    /// Concurrency guard applied when persisting the resulting events.
    ///
    /// Required, with no default, so every command states what its meaning needs at the point it
    /// is defined. [`WritePrecondition::StreamUnchanged`] is the optimistic-concurrency choice for
    /// an ordinary state transition; [`WritePrecondition::NoStream`] for a creation command.
    const WRITE_PRECONDITION: WritePrecondition;

    /// Snapshot cadence applied after this command's events are appended.
    ///
    /// Defaults to [`SnapshotCadence::Never`]: unlike the write precondition, an omitted cadence
    /// costs replay time rather than correctness. Declared here, at the command, so the native and
    /// sandboxed execution paths cannot drift apart on it.
    const SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::Never;

    /// Returns the stream identifier this command targets.
    fn stream_id(&self) -> &Self::StreamId;

    /// Decides which events an admitted command produces.
    /// Call [`evaluate_decision`] to run this command against a state.
    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError>;
}

#[cfg(test)]
mod tests;
