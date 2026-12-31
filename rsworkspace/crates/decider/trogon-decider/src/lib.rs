#![cfg_attr(
    any(test, feature = "test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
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
//! - [`Events`], a non-empty ordered batch, and [`WritePrecondition`], the concurrency guard a
//!   command declares for persisting its events.
//!
//! # Example
//!
//! ```
//! use trogon_decider::{
//!     Active, Decider, Decision, Evolve, Terminal, WritePrecondition,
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
//! ```
//!
//! Run commands through `trogon_decider_runtime::CommandExecution`. Tests can
//! use `testing::TestCase` with the `test-support` feature.
//!
//! ```compile_fail,E0432
//! use trogon_decider::evaluate_decision;
//! ```

pub mod event;
#[cfg(feature = "test-support")]
pub mod testing;

pub use event::{EventData, EventDecode, EventEncode, EventPayloadError, EventType};
#[cfg(feature = "test-support")]
pub use testing::{History, TestCase, ThenError, ThenEvents, ThenExpectation};
pub use trogon_decider_codec::{SnapshotRestoreError, StateSnapshot};
pub use trogon_decider_engine::{
    Act, ActBuilder, Active, Decider, DeciderState, Decision, DecisionError, DecisionResult, Events, Evolve,
    EvolveError, Terminal, TerminalOutcome, WritePrecondition,
};
