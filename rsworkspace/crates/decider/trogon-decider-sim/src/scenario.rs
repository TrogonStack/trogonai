use trogon_decider_wit::host;

use crate::host::SimInstance;

/// A guest's [`host::CommandDiagnostic`] with the full cause chain in its display text.
/// The enclosing [`ScenarioError`] identifies the failed expectation.
#[derive(Debug, Clone)]
pub struct GuestCommandDiagnostic(host::CommandDiagnostic);

impl std::fmt::Display for GuestCommandDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {}{}",
            self.code(),
            self.message(),
            format_details(self.details())
        )
    }
}

impl GuestCommandDiagnostic {
    /// The stable, machine-readable command code.
    pub fn code(&self) -> &str {
        &self.0.code
    }

    /// The guest's human-readable message.
    pub fn message(&self) -> &str {
        &self.0.diagnostic.message
    }

    /// Ordered key/value pairs with the most specific cause last.
    pub fn details(&self) -> &[(String, String)] {
        &self.0.diagnostic.details
    }
}

impl From<host::CommandDiagnostic> for GuestCommandDiagnostic {
    fn from(value: host::CommandDiagnostic) -> Self {
        Self(value)
    }
}

/// Renders a guest error's source chain as a trailing ` (key: value)` sequence.
fn format_details(details: &[(String, String)]) -> String {
    details
        .iter()
        .map(|(key, value)| format!(" ({key}: {value})"))
        .collect()
}

/// A [`SimScenario`] failure retains the Wasmtime error, the guest operation's typed error,
/// or the details of the failed expectation.
#[derive(Debug, thiserror::Error)]
pub enum ScenarioError {
    /// `.run(...)` was called without ever setting a command via `.when(...)`.
    #[error("scenario missing .when(...)")]
    MissingWhen,
    /// A step's command was set via `.when(...)` but no `.then_*(...)` expectation followed it.
    #[error("scenario missing .then_events(...) or .then_rejected()")]
    MissingExpectation,
    /// Opening a guest session for the initial state or recovery failed.
    #[error("failed to open session")]
    OpenSession {
        /// The underlying wasmtime error.
        #[source]
        source: wasmtime::Error,
    },
    /// The guest refused to construct a session.
    #[error("session creation failed: {}{}", .error.diagnostic().message, format_details(&.error.diagnostic().details))]
    SessionCreation {
        /// The guest's constructor error.
        #[source]
        error: host::SnapshotRestoreError,
    },
    /// Replaying `given` or an accepted step's events via `evolve` failed at the host-call level.
    #[error("failed to call evolve")]
    EvolveCall {
        /// The underlying wasmtime error.
        #[source]
        source: wasmtime::Error,
    },
    /// Deciding a step's command failed at the host-call level.
    #[error("failed to call decide")]
    DecideCall {
        /// The underlying wasmtime error.
        #[source]
        source: wasmtime::Error,
    },
    /// Resolving a command's stream id failed at the host-call level.
    #[error("failed to call stream-id")]
    StreamIdCall {
        /// The underlying wasmtime error.
        #[source]
        source: wasmtime::Error,
    },
    /// A recorded event could not be replayed into the session.
    #[error("evolve failed: {}{}", .error.diagnostic().message, format_details(&.error.diagnostic().details))]
    Evolve {
        /// The guest's replay error.
        #[source]
        error: host::EvolveError,
    },
    /// `.then_error(...)` expected a specific error but the command was rejected with a
    /// different code or message.
    #[error("expected error '{expected}', got rejection: {error}")]
    ErrorGotRejection {
        /// The error code or message `.then_error(...)` expected.
        expected: String,
        /// The rejection the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_error(...)` expected a specific error but the command faulted with a different
    /// code or message.
    #[error("expected error '{expected}', got fault: {error}")]
    ErrorGotFault {
        /// The error code or message `.then_error(...)` expected.
        expected: String,
        /// The fault the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_error(...)` expected the command to error but it was accepted instead.
    #[error("expected error '{expected}', got {count} event(s)")]
    ErrorGotEvents {
        /// The error code or message `.then_error(...)` expected.
        expected: String,
        /// The number of events the command was accepted with instead.
        count: usize,
    },
    /// `.then_rejected()` expected the command to be rejected but it was accepted instead.
    #[error("expected rejection, got {count} event(s)")]
    RejectionGotEvents {
        /// The number of events the command was accepted with instead.
        count: usize,
    },
    /// `.then_rejected()` expected a rejection but the command faulted instead.
    #[error("expected rejection, got fault: {error}")]
    RejectionGotFault {
        /// The fault the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_accepted()` expected the command to be accepted but it was rejected instead.
    #[error("expected acceptance, got rejection: {error}")]
    AcceptanceGotRejection {
        /// The rejection the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_accepted()` expected the command to be accepted but it faulted instead.
    #[error("expected acceptance, got fault: {error}")]
    AcceptanceGotFault {
        /// The fault the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_events(...)` expected specific events but the command was rejected instead.
    #[error("rejected: {error}")]
    EventsGotRejection {
        /// The rejection the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_events(...)` expected specific events but the command faulted instead.
    #[error("faulted: {error}")]
    EventsGotFault {
        /// The fault the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_events(...)` expected a different number of events than the command produced.
    #[error("expected {expected} event(s), got {actual}")]
    EventCountMismatch {
        /// The number of events `.then_events(...)` expected.
        expected: usize,
        /// The number of events the command actually produced.
        actual: usize,
    },
    /// `.then_events(...)` expected a specific event at `index` but the command produced a
    /// different type or payload there.
    #[error(
        "event {index} mismatch: got type={got_type} payload={got_payload:?}, want type={want_type} payload={want_payload:?}"
    )]
    EventMismatch {
        /// The zero-based index of the mismatched event.
        index: usize,
        /// The type URL of the event actually produced.
        got_type: String,
        /// The payload of the event actually produced.
        got_payload: Vec<u8>,
        /// The type URL `.then_events(...)` expected at this index.
        want_type: String,
        /// The payload `.then_events(...)` expected at this index.
        want_payload: Vec<u8>,
    },
    /// `.then_trap()` expected the guest call to trap but the command was accepted instead.
    #[error("expected a trap, got {count} event(s)")]
    TrapGotEvents {
        /// The number of events the command was accepted with instead.
        count: usize,
    },
    /// `.then_trap()` expected the guest call to trap but the command was rejected instead.
    #[error("expected a trap, got rejection: {error}")]
    TrapGotRejection {
        /// The rejection the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_trap()` expected the guest call to trap but the command faulted instead.
    #[error("expected a trap, got fault: {error}")]
    TrapGotFault {
        /// The fault the guest actually reported.
        error: GuestCommandDiagnostic,
    },
    /// `.then_trap()` was declared on a step that is not the scenario's last. A trap abandons
    /// the session, so no later step could run against it.
    #[error("step {index}: .then_trap() must be the scenario's last step, but {remaining} step(s) follow it")]
    TrapNotFinalStep {
        /// The zero-based index of the trap step.
        index: usize,
        /// The number of steps declared after the trap step.
        remaining: usize,
    },
    /// A step in a multi-step scenario failed. `index` is the zero-based
    /// position of the failing step in the scenario's ordered step sequence.
    ///
    /// Only used when a scenario has more than one step; a scenario with
    /// exactly one step surfaces that step's failure unwrapped, unchanged
    /// from a scenario built with a single `.when(...)`/`.then_*(...)` pair.
    #[error("step {index}: {source}")]
    Step {
        /// The zero-based index of the failing step.
        index: usize,
        /// The failing step's own error.
        #[source]
        source: Box<ScenarioError>,
    },
}

/// The asserted outcome of a step's `decide` call.
#[derive(Debug)]
enum Expectation {
    Events(Vec<host::AnyEnvelope>),
    Rejected,
    Accepted,
    Error(String),
    Trap,
}

/// One `when`/`then` pair in a scenario's ordered step sequence.
struct ScenarioStep {
    when: host::CommandEnvelope,
    expectation: Expectation,
}

/// The step currently being built by the fluent API, before it is known
/// whether another `.when(...)` will follow it or `.run(...)` will finalize it.
#[derive(Default)]
struct PendingStep {
    when: Option<host::CommandEnvelope>,
    expectation: Option<Expectation>,
}

impl PendingStep {
    /// Moves this pending step into `steps` once both halves are present,
    /// leaving an incomplete pending step (missing `when` or `expectation`)
    /// untouched so `run` can report it as [`ScenarioError::MissingWhen`] or
    /// [`ScenarioError::MissingExpectation`].
    fn flush_into(&mut self, steps: &mut Vec<ScenarioStep>) {
        if self.when.is_none() || self.expectation.is_none() {
            return;
        }
        if let (Some(when), Some(expectation)) = (self.when.take(), self.expectation.take()) {
            steps.push(ScenarioStep { when, expectation });
        }
    }

    /// Flushes a completed pending step into `steps` and starts a new one with `command`,
    /// panicking if the pending step already has a `when` that was never paired with a
    /// `.then_*(...)` call.
    fn begin(&mut self, command: host::CommandEnvelope, steps: &mut Vec<ScenarioStep>) {
        assert!(
            self.when.is_none() || self.expectation.is_some(),
            "SimScenario::when(...) called again before the previous when(...) was completed with a then_*(...) call"
        );
        self.flush_into(steps);
        self.when = Some(command);
    }

    /// Sets this pending step's expectation, panicking if no `.when(...)` call opened the step
    /// or if a `.then_*(...)` call already set one for the same `.when(...)`.
    fn set_expectation(&mut self, expectation: Expectation) {
        assert!(
            self.when.is_some(),
            "SimScenario::then_*(...) called without a preceding when(...) call"
        );
        assert!(
            self.expectation.is_none(),
            "SimScenario::then_*(...) called twice for the same when(...) call"
        );
        self.expectation = Some(expectation);
    }
}

/// Fluent given/when/then helper over a loaded WASM decider component.
///
/// Each successful decision advances the guest session. A rejection or fault
/// invalidates that session. If another step follows, the runner restores
/// the seeded history and accepted events in a fresh session.
#[must_use = "sim scenarios must be completed with .run()"]
pub struct SimScenario {
    given: Vec<host::AnyEnvelope>,
    steps: Vec<ScenarioStep>,
    current: PendingStep,
}

impl SimScenario {
    /// Creates an empty scenario with no seeded history and no steps.
    pub fn new() -> Self {
        Self {
            given: Vec::new(),
            steps: Vec::new(),
            current: PendingStep::default(),
        }
    }

    /// Seeds the session's history, replayed via `evolve` before the first
    /// step's command is decided.
    pub fn given(mut self, events: impl IntoIterator<Item = host::AnyEnvelope>) -> Self {
        self.given.extend(events);
        self
    }

    /// Sets the command for a step.
    ///
    /// Calling this a second time after a preceding step already has both a
    /// command and a `.then_*(...)` expectation completes that step and
    /// starts the next one, building an ordered multi-step scenario. A single
    /// `.when(...)` call followed by exactly one `.then_*(...)` call behaves
    /// exactly as it always has.
    ///
    /// # Panics
    ///
    /// Panics if the preceding `.when(...)` was never completed with a `.then_*(...)` call: this
    /// is builder misuse, not a runnable scenario, so it fails loudly instead of silently
    /// dropping the preceding step.
    pub fn when(mut self, command: host::CommandEnvelope) -> Self {
        self.current.begin(command, &mut self.steps);
        self
    }

    /// Sets the current step's expectation to a specific ordered list of events, completing the
    /// step once paired with a preceding `.when(...)`.
    ///
    /// # Panics
    ///
    /// Panics if no `.when(...)` call opened the current step, or if a `.then_*(...)` call already
    /// set an expectation for it.
    pub fn then_events(mut self, events: impl IntoIterator<Item = host::AnyEnvelope>) -> Self {
        self.current
            .set_expectation(Expectation::Events(events.into_iter().collect()));
        self
    }

    /// Sets the current step's expectation to a rejection, without asserting its code or
    /// message.
    ///
    /// # Panics
    ///
    /// Panics if no `.when(...)` call opened the current step, or if a `.then_*(...)` call already
    /// set an expectation for it.
    pub fn then_rejected(mut self) -> Self {
        self.current.set_expectation(Expectation::Rejected);
        self
    }

    /// Expect the command to be accepted (decide returns events), without
    /// asserting which events. Used for scenarios that only assert "not rejected".
    ///
    /// # Panics
    ///
    /// Panics if no `.when(...)` call opened the current step, or if a `.then_*(...)` call already
    /// set an expectation for it.
    pub fn then_accepted(mut self) -> Self {
        self.current.set_expectation(Expectation::Accepted);
        self
    }

    /// Expect the command to error (rejected or faulted) with the given code or
    /// message. Matches the decode/decide outcome's `code` or `message` exactly.
    ///
    /// # Panics
    ///
    /// Panics if no `.when(...)` call opened the current step, or if a `.then_*(...)` call already
    /// set an expectation for it.
    pub fn then_error(mut self, expected: impl Into<String>) -> Self {
        self.current.set_expectation(Expectation::Error(expected.into()));
        self
    }

    /// Expect the guest call to trap (a Wasmtime-level fault such as fuel exhaustion, an expired
    /// epoch deadline, or a memory ceiling), the way a runaway or resource-starved decider would
    /// fail in production. A step whose trap is confirmed leaves the session resource in an
    /// unrecoverable state, so `.run(...)` abandons the session without tearing it down further.
    ///
    /// # Panics
    ///
    /// Panics if no `.when(...)` call opened the current step, or if a `.then_*(...)` call already
    /// set an expectation for it.
    pub fn then_trap(mut self) -> Self {
        self.current.set_expectation(Expectation::Trap);
        self
    }

    /// Runs the ordered steps against `instance`, asserting each step's expectation in turn.
    pub fn run<T>(mut self, instance: &mut SimInstance<T>) -> Result<(), ScenarioError> {
        self.current.flush_into(&mut self.steps);
        if self.current.when.is_some() {
            return Err(ScenarioError::MissingExpectation);
        }
        if self.steps.is_empty() {
            return Err(ScenarioError::MissingWhen);
        }
        check_trap_is_final(&self.steps)?;

        let step_count = self.steps.len();
        let wrap_per_step = step_count > 1;
        let mut session = replay_session(instance, [self.given.as_slice()])?;
        // Only scenarios that expect a failure before the end can need the emitted events again.
        let last_recovery = self.steps[..step_count - 1]
            .iter()
            .rposition(|step| matches!(step.expectation, Expectation::Rejected | Expectation::Error(_)));
        let mut history = Vec::new();

        for (index, step) in self.steps.into_iter().enumerate() {
            let decide_result = session.decide(&step.when);
            if matches!(step.expectation, Expectation::Trap)
                && matches!(decide_result.as_ref(), Err(source) if source.downcast_ref::<wasmtime::Trap>().is_some())
            {
                // The guest call trapped as expected. The component-model resource-borrow
                // tracker leaves the session unrecoverable after a mid-call trap, so this
                // mirrors production's `drop_session_discarding_trap`: abandon the session
                // instead of running its `Drop` teardown against a trapped store.
                std::mem::forget(session);
                return Ok(());
            }

            let outcome = decide_result
                .map_err(|source| wrap_step(index, wrap_per_step, ScenarioError::DecideCall { source }))?;
            let events =
                check_outcome(outcome, step.expectation).map_err(|error| wrap_step(index, wrap_per_step, error))?;
            match events {
                Some(batch) if last_recovery.is_some_and(|last| index < last) => history.push(batch),
                None if index + 1 < step_count => {
                    drop(session);
                    let batches = std::iter::once(self.given.as_slice()).chain(history.iter().map(Vec::as_slice));
                    session = replay_session(instance, batches)
                        .map_err(|error| wrap_step(index + 1, wrap_per_step, error))?;
                }
                _ => {}
            }
        }

        Ok(())
    }
}

impl Default for SimScenario {
    fn default() -> Self {
        Self::new()
    }
}

/// Preserve each batch's call budget when reconstructing the last accepted state.
pub(crate) fn replay_session<'i, 'e, T>(
    instance: &'i mut SimInstance<T>,
    history: impl IntoIterator<Item = &'e [host::AnyEnvelope]>,
) -> Result<crate::SimSession<'i, T>, ScenarioError> {
    let mut session = instance
        .open_session(None)
        .map_err(|source| ScenarioError::OpenSession { source })?
        .map_err(|error| ScenarioError::SessionCreation { error })?;
    for events in history {
        if !events.is_empty() {
            session
                .evolve(events)
                .map_err(|source| ScenarioError::EvolveCall { source })?
                .map_err(|error| ScenarioError::Evolve { error })?;
        }
    }
    Ok(session)
}

fn wrap_step(index: usize, wrap: bool, error: ScenarioError) -> ScenarioError {
    if wrap {
        ScenarioError::Step {
            index,
            source: Box::new(error),
        }
    } else {
        error
    }
}

/// Rejects a scenario that declares `.then_trap()` anywhere but on its last step.
///
/// A confirmed trap abandons the session, so the runner cannot execute a successor step against
/// it. Failing the whole scenario up front keeps an ill-formed scenario from passing on the
/// strength of steps that were never asserted.
fn check_trap_is_final(steps: &[ScenarioStep]) -> Result<(), ScenarioError> {
    let Some((_, preceding)) = steps.split_last() else {
        return Ok(());
    };
    match preceding
        .iter()
        .position(|step| matches!(step.expectation, Expectation::Trap))
    {
        Some(index) => Err(ScenarioError::TrapNotFinalStep {
            index,
            remaining: steps.len() - index - 1,
        }),
        None => Ok(()),
    }
}

/// Returns the accepted batch or `None` for an expected failure.
fn check_outcome(
    outcome: Result<Vec<host::AnyEnvelope>, host::DecideError>,
    expectation: Expectation,
) -> Result<Option<Vec<host::AnyEnvelope>>, ScenarioError> {
    match expectation {
        Expectation::Error(expected) => {
            let matches =
                |report: &host::CommandDiagnostic| report.code == expected || report.diagnostic.message == expected;
            match outcome {
                Err(host::DecideError::Rejected(err)) | Err(host::DecideError::Faulted(err)) if matches(&err) => {
                    Ok(None)
                }
                Err(host::DecideError::Rejected(err)) => Err(ScenarioError::ErrorGotRejection {
                    expected,
                    error: err.into(),
                }),
                Err(host::DecideError::Faulted(err)) => Err(ScenarioError::ErrorGotFault {
                    expected,
                    error: err.into(),
                }),
                Ok(events) => Err(ScenarioError::ErrorGotEvents {
                    expected,
                    count: events.len(),
                }),
            }
        }
        Expectation::Rejected => match outcome {
            Err(host::DecideError::Rejected(_)) => Ok(None),
            Ok(events) => Err(ScenarioError::RejectionGotEvents { count: events.len() }),
            Err(host::DecideError::Faulted(err)) => Err(ScenarioError::RejectionGotFault { error: err.into() }),
        },
        Expectation::Accepted => match outcome {
            Ok(events) => Ok(Some(events)),
            Err(host::DecideError::Rejected(err)) => Err(ScenarioError::AcceptanceGotRejection { error: err.into() }),
            Err(host::DecideError::Faulted(err)) => Err(ScenarioError::AcceptanceGotFault { error: err.into() }),
        },
        Expectation::Events(expected) => {
            let actual = outcome.map_err(|err| match err {
                host::DecideError::Rejected(err) => ScenarioError::EventsGotRejection { error: err.into() },
                host::DecideError::Faulted(err) => ScenarioError::EventsGotFault { error: err.into() },
            })?;
            if actual.len() != expected.len() {
                return Err(ScenarioError::EventCountMismatch {
                    expected: expected.len(),
                    actual: actual.len(),
                });
            }
            for (index, (got, want)) in actual.iter().zip(expected.iter()).enumerate() {
                if !events_match(got, want) {
                    return Err(ScenarioError::EventMismatch {
                        index,
                        got_type: got.type_.clone(),
                        got_payload: got.payload.clone(),
                        want_type: want.type_.clone(),
                        want_payload: want.payload.clone(),
                    });
                }
            }
            Ok(Some(actual))
        }
        Expectation::Trap => match outcome {
            Ok(events) => Err(ScenarioError::TrapGotEvents { count: events.len() }),
            Err(host::DecideError::Rejected(err)) => Err(ScenarioError::TrapGotRejection { error: err.into() }),
            Err(host::DecideError::Faulted(err)) => Err(ScenarioError::TrapGotFault { error: err.into() }),
        },
    }
}

/// Compares two event envelopes by meaning rather than by raw wire bytes.
///
/// Protobuf encoding is not canonical, so semantically identical events can
/// differ on the wire. When both payloads decode to known event types, compare
/// their canonical JSON; otherwise fall back to an exact byte match.
fn events_match(got: &host::AnyEnvelope, want: &host::AnyEnvelope) -> bool {
    if got.type_ != want.type_ {
        return false;
    }
    match (
        trogonai_scheduler_proto::decode_event_to_json(&got.type_, &got.payload),
        trogonai_scheduler_proto::decode_event_to_json(&want.type_, &want.payload),
    ) {
        (Ok(Some(got_json)), Ok(Some(want_json))) => got_json == want_json,
        // Both unregistered (same type was checked above) → fall back to raw bytes.
        (Ok(None), Ok(None)) => got.payload == want.payload,
        // A registered type that fails to decode is malformed output, not a match.
        _ => false,
    }
}

#[cfg(test)]
mod tests;
