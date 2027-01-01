//! Decider-agnostic scenario representation shared by every runner.
//!
//! A [`ScenarioIr`] captures a given/when/then scenario purely in wire form: type URLs and
//! encoded payload bytes, with no dependency on any specific decider's Rust types. Both the
//! wasm runner ([`ScenarioIr::to_sim_scenario`], driving a compiled component through
//! [`SimScenario`], and [`ScenarioIr::run_wasm`], capturing a component's raw outcomes) and a
//! native runner (see the `native` module, gated behind the `test-support` feature) consume the
//! same `ScenarioIr` value, so one scenario can be executed through either path without being
//! re-specified per path.

use trogon_decider_wasm_runtime::WasmEngineConfig;
use trogon_decider_wit::host;

use crate::host::SimInstance;
use crate::scenario::{ScenarioError, SimScenario, replay_session};

/// A wire-form event or command envelope: a type URL plus its encoded payload.
///
/// Commands are tagged with the full `type.googleapis.com/`-prefixed URL; events are tagged
/// with the bare protobuf message full name. Both runners interpret a `WireEnvelope`'s
/// `type_url` the same way real wire traffic would, so a codec divergence between the wasm
/// guest and a native decider shows up as a type or payload mismatch instead of being silently
/// normalized away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireEnvelope {
    /// The envelope's type URL: full for commands, bare protobuf full name for events.
    pub type_url: String,
    /// The encoded payload bytes.
    pub payload: Vec<u8>,
}

impl WireEnvelope {
    /// Creates a wire envelope from a type URL and payload bytes.
    pub fn new(type_url: impl Into<String>, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            type_url: type_url.into(),
            payload: payload.into(),
        }
    }
}

impl From<&WireEnvelope> for host::AnyEnvelope {
    fn from(value: &WireEnvelope) -> Self {
        Self {
            type_: value.type_url.clone(),
            payload: value.payload.clone(),
        }
    }
}

impl From<&WireEnvelope> for host::CommandEnvelope {
    fn from(value: &WireEnvelope) -> Self {
        Self {
            type_: value.type_url.clone(),
            payload: value.payload.clone(),
        }
    }
}

impl From<host::AnyEnvelope> for WireEnvelope {
    fn from(value: host::AnyEnvelope) -> Self {
        Self {
            type_url: value.type_,
            payload: value.payload,
        }
    }
}

impl From<host::CommandEnvelope> for WireEnvelope {
    fn from(value: host::CommandEnvelope) -> Self {
        Self {
            type_url: value.type_,
            payload: value.payload,
        }
    }
}

/// What a [`ScenarioStep`] asserts about its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepExpectation {
    /// The command must be accepted and produce exactly these events, in order.
    Events(Vec<WireEnvelope>),
    /// The command must be rejected by a business rule (not a fault).
    Rejected,
    /// The command must be accepted, without asserting which events it produces.
    Accepted,
    /// The command must fail (rejected or faulted) with this code or message.
    Error(String),
    /// The guest call must trap: a Wasmtime-level fault such as fuel exhaustion, an expired epoch
    /// deadline, or a memory ceiling, rather than a decider-level rejection or fault.
    Trap,
}

/// Fault-injection overrides layered onto a [`WasmEngineConfig`] for one scenario.
///
/// A `None` field leaves the underlying config's value untouched, so a scenario only needs to
/// name the budget it means to starve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetOverrides {
    /// Overrides the fuel budget applied before each guest export call.
    pub fuel_per_call: Option<u64>,
    /// Overrides the epoch ticks allowed for a single guest export call before it is interrupted.
    pub epoch_ticks_per_call: Option<u64>,
    /// Overrides the memory ceiling applied to each guest store, in bytes.
    pub max_memory_bytes: Option<usize>,
}

impl BudgetOverrides {
    /// Layers these overrides onto `config`, leaving any field this value leaves unset at
    /// `config`'s existing value.
    pub fn apply(&self, config: WasmEngineConfig) -> WasmEngineConfig {
        let config = match self.fuel_per_call {
            Some(fuel_per_call) => config.with_fuel_per_call(fuel_per_call),
            None => config,
        };
        let config = match self.epoch_ticks_per_call {
            Some(epoch_ticks_per_call) => config.with_epoch_ticks_per_call(epoch_ticks_per_call),
            None => config,
        };
        match self.max_memory_bytes {
            Some(max_memory_bytes) => config.with_max_memory_bytes(max_memory_bytes),
            None => config,
        }
    }
}

/// One `when`/`then` pair in a scenario's ordered step sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioStep {
    /// The command envelope decided against the state accumulated so far.
    pub when: WireEnvelope,
    /// The assertion to check after running the command.
    pub expect: StepExpectation,
}

/// The WIT `command-diagnostic` fields shared by the native and WASM runners.
///
/// [`StepOutcome`] distinguishes a rejection from a fault. Both carry the
/// same fields so the parity check can compare causes as well as messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireCommandDiagnostic {
    /// The stable, machine-readable command code.
    pub code: String,
    /// The human-readable command diagnostic.
    pub message: String,
    /// Ordered `(label, text)` pairs with the most specific cause last.
    pub details: Vec<(String, String)>,
}

impl std::fmt::Display for WireCommandDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<host::CommandDiagnostic> for WireCommandDiagnostic {
    fn from(value: host::CommandDiagnostic) -> Self {
        Self {
            code: value.code,
            message: value.diagnostic.message,
            details: value.diagnostic.details,
        }
    }
}

/// What a runner observed for one command. For example, [`StepExpectation::Accepted`]
/// permits any event batch, while [`StepOutcome::Events`] records the exact batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// The command was accepted, producing these events in order.
    Events(Vec<WireEnvelope>),
    /// The command was rejected by a business rule.
    Rejected(WireCommandDiagnostic),
    /// The command failed for a reason other than a business rule: an unknown command type, a
    /// decode failure, an encode failure, and so on.
    Faulted(WireCommandDiagnostic),
}

/// The stream ID or diagnostic obtained from the scenario's first command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamIdResolution {
    /// The command's stream id resolved successfully.
    Resolved(String),
    /// Resolving the command's stream id failed.
    Failed(WireCommandDiagnostic),
}

/// Everything one runner produced from a full run of a [`ScenarioIr`]: the stream id its first
/// command resolved to (`None` if the scenario has no steps), and each step's raw
/// [`StepOutcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioRun {
    /// How the first command resolved its stream ID, or `None` for an empty scenario.
    pub stream_id: Option<StreamIdResolution>,
    /// Each step's raw outcome, in order.
    pub steps: Vec<StepOutcome>,
}

/// A decider-agnostic given/when/then scenario, expressed entirely in wire form.
///
/// `ScenarioIr` is the shared source of truth both runners execute: the CLI parses its YAML
/// `Scenario`/`Step` shapes into this IR, the wasm runner builds a [`SimScenario`] from it via
/// [`ScenarioIr::to_sim_scenario`] (or captures raw outcomes via [`ScenarioIr::run_wasm`]), and a
/// native runner (see the `native` module) executes it directly against a
/// [`trogon_decider::Decider`](https://docs.rs/trogon-decider) implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioIr {
    /// The scenario's human-readable name, used in test and CLI output.
    pub name: String,
    /// The stream id every command in this scenario targets, when known ahead of time.
    ///
    /// `assert_parity` resolves the first step's command's stream id independently through both
    /// runners (via `Decider::stream_id` natively, or the WIT `stream-id` export in wasm) and
    /// fails on any divergence between the two. When this field is `Some`, it also fails if the
    /// resolved id does not match it.
    pub stream_id: Option<String>,
    /// The session's seeded history, replayed via `evolve` before the first step's command is
    /// decided.
    pub given: Vec<WireEnvelope>,
    /// The scenario's ordered `when`/`then` steps, each starting from the last accepted state.
    pub steps: Vec<ScenarioStep>,
    /// Fault-injection overrides this scenario runs the wasm component under, when it means to
    /// exercise a resource trap rather than the component's default production budget.
    pub budget: Option<BudgetOverrides>,
}

impl ScenarioIr {
    /// Creates an empty scenario with the given name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            stream_id: None,
            given: Vec::new(),
            steps: Vec::new(),
            budget: None,
        }
    }

    /// Returns the command envelope of this scenario's first step, if any.
    pub fn first_command(&self) -> Option<&WireEnvelope> {
        self.steps.first().map(|step| &step.when)
    }

    /// Builds a [`SimScenario`] that asserts each step's declared [`StepExpectation`], ready to
    /// run against a wasm component instance via [`SimScenario::run`].
    pub fn to_sim_scenario(&self) -> SimScenario {
        let mut sim = SimScenario::new().given(self.given.iter().map(host::AnyEnvelope::from));
        for step in &self.steps {
            sim = sim.when(host::CommandEnvelope::from(&step.when));
            sim = match &step.expect {
                StepExpectation::Events(events) => sim.then_events(events.iter().map(host::AnyEnvelope::from)),
                StepExpectation::Rejected => sim.then_rejected(),
                StepExpectation::Accepted => sim.then_accepted(),
                StepExpectation::Error(expected) => sim.then_error(expected.clone()),
                StepExpectation::Trap => sim.then_trap(),
            };
        }
        sim
    }

    /// Runs this scenario against a wasm component instance, capturing the first step's resolved
    /// stream id and each step's raw [`StepOutcome`] instead of asserting it against the step's
    /// declared [`StepExpectation`].
    ///
    /// Used by the parity harness to compare the wasm runner's actual behavior against a native
    /// runner's.
    pub fn run_wasm<T>(&self, instance: &mut SimInstance<T>) -> Result<ScenarioRun, ScenarioError> {
        let stream_id = match self.first_command() {
            Some(command) => {
                let command = host::CommandEnvelope::from(command);
                let resolved = instance
                    .stream_id(&command)
                    .map_err(|source| ScenarioError::StreamIdCall { source })?;
                Some(match resolved {
                    Ok(id) => StreamIdResolution::Resolved(id),
                    Err(err) => StreamIdResolution::Failed(err.into()),
                })
            }
            None => None,
        };

        let given: Vec<_> = self.given.iter().map(host::AnyEnvelope::from).collect();
        let mut session = replay_session(instance, [given.as_slice()])?;
        let mut outcomes = Vec::with_capacity(self.steps.len());

        for step in &self.steps {
            let command = host::CommandEnvelope::from(&step.when);
            let outcome = session
                .decide(&command)
                .map_err(|source| ScenarioError::DecideCall { source })?;
            let failed = outcome.is_err();
            outcomes.push(outcome);
            if failed && outcomes.len() < self.steps.len() {
                drop(session);
                let accepted = outcomes.iter().filter_map(|outcome| outcome.as_deref().ok());
                session = replay_session(instance, std::iter::once(given.as_slice()).chain(accepted))?;
            }
        }

        let steps = outcomes
            .into_iter()
            .map(|outcome| match outcome {
                Ok(events) => StepOutcome::Events(events.into_iter().map(WireEnvelope::from).collect()),
                Err(host::DecideError::Rejected(err)) => StepOutcome::Rejected(err.into()),
                Err(host::DecideError::Faulted(err)) => StepOutcome::Faulted(err.into()),
            })
            .collect();
        Ok(ScenarioRun { stream_id, steps })
    }
}

#[cfg(test)]
mod tests;
