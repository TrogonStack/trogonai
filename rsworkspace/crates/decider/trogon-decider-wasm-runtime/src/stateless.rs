//! Stateless single-decision execution against a compiled WASM decider module.
//!
//! [`crate::WasmCommandExecution`] is the stream-backed execution path: it reads a
//! stream, replays it, decides, and appends. Some hosts — the native workflow server's
//! transition adapter is the first — already hold the full decision state as a value
//! and only want the decider to compute the next events from it, without any stream or
//! snapshot store. This module exposes exactly that much of the production host:
//! replay the supplied stored events into a fresh guest session, decide one command,
//! and return the envelopes the guest produced. The module still runs under the same
//! zero-import, fuel, epoch, and memory budgets as the stream-backed path.

use std::convert::Infallible;

use thiserror::Error;
use trogon_decider_wit::host::{AnyEnvelope, CommandEnvelope};
use wasmtime::Store;

use crate::execution::{
    GuestPhaseContext, conclude_session, create_session, decide, ensure_decided_events_are_non_empty, instantiate,
    replay_events,
};
use crate::{GuestDomainError, WasmCommandError, WasmDeciderEngine, WasmDeciderModule};

/// Failure of a stateless single-decision call against a WASM decider module.
#[derive(Debug, Error)]
pub enum StatelessDecisionError {
    /// The guest rejected the command as a domain failure.
    #[error("command rejected: {0}")]
    Rejected(#[source] GuestDomainError),
    /// The guest faulted while deciding the command (e.g. a decode failure).
    #[error("command faulted: {0}")]
    Faulted(#[source] GuestDomainError),
    /// The guest reported success but returned zero events, violating the WIT
    /// `decide` contract's non-empty invariant.
    #[error("command decided no events")]
    EmptyDecision,
    /// The guest could not evolve session state from one of the supplied events.
    #[error("command state evolution failed: {0}")]
    Evolve(#[source] GuestDomainError),
    /// A guest call trapped (fuel exhaustion, memory limit, or ABI failure).
    #[error("guest call trapped")]
    Trap(#[source] wasmtime::Error),
    /// A guest call exceeded its wall-clock epoch deadline.
    #[error("guest call exceeded its wall-clock deadline")]
    DeadlineExceeded(#[source] wasmtime::Error),
}

type InfallibleCommandError = WasmCommandError<Infallible, Infallible, Infallible>;

impl From<InfallibleCommandError> for StatelessDecisionError {
    fn from(error: InfallibleCommandError) -> Self {
        match error {
            WasmCommandError::Rejected(detail) => Self::Rejected(detail),
            WasmCommandError::Faulted(detail) => Self::Faulted(detail),
            WasmCommandError::EmptyDecision => Self::EmptyDecision,
            WasmCommandError::Evolve(detail) => Self::Evolve(detail),
            WasmCommandError::Trap(error) => Self::Trap(error),
            WasmCommandError::DeadlineExceeded(error) => Self::DeadlineExceeded(error),
            other => Self::Trap(wasmtime::Error::msg(other.to_string())),
        }
    }
}

impl WasmDeciderModule {
    /// Replays `events` into a fresh guest session and decides `command` against the
    /// resulting state, returning the guest's decided event envelopes.
    ///
    /// This is the stream-free counterpart of [`crate::WasmCommandExecution`]: the
    /// caller supplies the stored history explicitly instead of reading it from a
    /// stream store, and nothing is appended or snapshotted. The guest still runs under
    /// the module engine's fuel, epoch, and memory budgets.
    pub fn decide_from_events(
        &self,
        events: &[AnyEnvelope],
        command: &CommandEnvelope,
    ) -> Result<Vec<AnyEnvelope>, StatelessDecisionError> {
        self.decide_from_seed(None, events, command)
    }

    /// Resumes a fresh guest session from `snapshot` — a versioned snapshot frame the guest's
    /// own `session.snapshot` export produces — instead of from default state, then decides
    /// `command` against it.
    ///
    /// This is the stream-free counterpart for callers that already hold the full decision
    /// state as a snapshot rather than as a replayable event history: a state whose bindings
    /// or counters are not reproducible from the stream events alone (workflow inputs, for
    /// example) can be handed to the guest as-is. `snapshot` must match the module's state
    /// schema; a frame the guest cannot load traps in the session constructor and surfaces as
    /// [`StatelessDecisionError::Trap`]. Nothing is appended or snapshotted, and the guest still
    /// runs under the module engine's fuel, epoch, and memory budgets.
    pub fn decide_from_snapshot(
        &self,
        snapshot: &[u8],
        command: &CommandEnvelope,
    ) -> Result<Vec<AnyEnvelope>, StatelessDecisionError> {
        self.decide_from_seed(Some(snapshot), &[], command)
    }

    fn decide_from_seed(
        &self,
        snapshot: Option<&[u8]>,
        events: &[AnyEnvelope],
        command: &CommandEnvelope,
    ) -> Result<Vec<AnyEnvelope>, StatelessDecisionError> {
        let engine: &WasmDeciderEngine = self.engine();
        let context = GuestPhaseContext::new(self, command);
        let mut store: Store<crate::engine::GuestState> = engine.new_store();

        let bindings =
            instantiate::<Infallible, Infallible, Infallible>(&mut store, self.decider_pre(), engine, &context)?;
        let session =
            create_session::<_, Infallible, Infallible, Infallible>(&mut store, &bindings, engine, snapshot, &context)?;
        if let Err(error) = replay_events::<_, Infallible, Infallible, Infallible>(
            &mut store, &bindings, engine, session, events, &context,
        ) {
            conclude_session(&mut store, &bindings, engine, session, &context, Some(&error));
            return Err(error.into());
        }
        let outcome =
            decide::<_, Infallible, Infallible, Infallible>(&mut store, &bindings, engine, session, command, &context)
                .and_then(ensure_decided_events_are_non_empty);
        conclude_session(&mut store, &bindings, engine, session, &context, outcome.as_ref().err());
        outcome.map_err(StatelessDecisionError::from)
    }
}
