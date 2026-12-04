//! Waiting out one legacy URL interaction.
//!
//! The `2025-11-25` legacy wire answers a URL question in two steps: a person
//! is asked whether to go, and then the interaction finishes, either because
//! the server said so or because the person came back and said so. This module
//! is that wait, from the moment the requests are known to the moment there is
//! a decision about whether to try the call again.
//!
//! The waiter this raises borrows from the parsed requests, which the caller
//! owns for as long as the wait runs, so the register it goes on is the
//! caller's for that stretch rather than something the runtime keeps forever.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trogonai_harness_host::Clock;
use trogonai_harness_host::UrlOpener;

use crate::call_result::{
    InputOrigin, InputRequired, LegacyUrlCompletionSignal, LegacyUrlCompletionStatus, LegacyUrlPhase,
};
use crate::elicitation::{
    self, Binding, LEGACY_URL_REQUIRED_ERROR_CODE, LegacyUrlCompletionProof, LegacyUrlConsent, LegacyUrlRetryDecision,
    Mode, Operation, Scope, Wire, decide_legacy_url_retry, parse_legacy_url_required,
    render_legacy_url_required_requests,
};
use crate::legacy_url_completion::Waiter;
use crate::mrtr::{self, InputRequest, RequestPayload};
use crate::runtime::{InputResponder, RuntimeError};
use crate::server_runtime::catalog::{FeatureIdentitySnapshot, ToolCallSnapshot};
use crate::server_runtime::catalog_identity::server_serves_snapshot;
use crate::server_runtime::handshake::legacy_wire_for_server;
use crate::server_runtime::identity_snapshot::CatalogIdentity;
use crate::server_runtime::legacy_url_registry::{LegacyUrlRegistry, RegisterError, RuntimeStatus, Waiters};
use crate::server_runtime::server::McpServer;
use crate::stdio::elapsed_millis;
use crate::stdio_dispatcher::Dispatcher;

/// Which catalog a legacy URL interaction was raised out of.
///
/// A URL question is asked in the middle of some other call, and that call was
/// planned against something the server published. Coming back to it is only
/// worth doing while that same something is still published, so the wait keeps
/// hold of whichever of the two it was.
#[derive(Clone, Copy, Debug)]
pub enum CatalogGuard<'call> {
    /// The interaction was raised from a tool call.
    Tool(&'call ToolCallSnapshot),
    /// The interaction was raised from a resource read or a prompt fetch.
    Feature(&'call FeatureIdentitySnapshot),
}

/// Everything needed to judge whether a question is still about anything.
///
/// They travel together here so that no caller can judge a binding against a server other than
/// the one the runtime currently has under its name.
#[derive(Clone, Copy, Debug)]
pub struct BindingCheck<'call> {
    /// The server the binding names, when the runtime still has one.
    pub server: Option<&'call McpServer>,
    /// The runtime generation legacy URL work is being done under.
    pub runtime_generation: u64,
    /// What the interrupted call was planned against.
    pub guard: CatalogGuard<'call>,
    /// Whether whoever reads frames off the connection saw the catalog change.
    pub subscription_invalidated: bool,
}

/// Whether the question a waiter is waiting on is still worth an answer.
///
/// Every generation has to agree, because a server name repeats across
/// reconnects and coming back to a call planned on a connection that has since
/// been replaced would be coming back to a different call. The wire is checked
/// too: only `2025-11-25` finishes a URL interaction by notification, so a
/// server that has settled on anything else cannot be the one being waited on.
#[must_use]
pub fn binding_current(check: &BindingCheck<'_>, binding: &Binding<'_>) -> bool {
    let Some(server) = check.server else {
        return false;
    };
    if server.config.name != binding.server_name
        || check.runtime_generation != binding.runtime_generation
        || server.connection_generation != binding.connection_generation
        || server.auth_generation != binding.auth_generation
    {
        return false;
    }
    let client_generation = server
        .connection
        .transport
        .stdio()
        .map_or(server.connection_generation, Dispatcher::connection_generation);
    if client_generation != binding.client_generation || legacy_wire_for_server(server) != Some(Wire::LegacyMcp202511) {
        return false;
    }
    match check.guard {
        CatalogGuard::Tool(snapshot) => server_serves_snapshot(server, snapshot, check.subscription_invalidated),
        CatalogGuard::Feature(snapshot) => server.connection.features.snapshot_is_current(
            CatalogIdentity {
                server_name: &server.config.name,
                connection_generation: server.connection_generation,
                auth_generation: server.auth_generation,
            },
            snapshot,
        ),
    }
}

/// What the wait needs from the runtime that is holding it.
///
/// They are one trait because a runtime that can answer one can answer the other, and nothing
/// that can answer only half of it could run a wait at all.
pub trait LegacyUrlHost {
    /// Whether the question is still about anything, judged now.
    ///
    /// Asked again after the wait rather than remembered from before it,
    /// because the whole point of waiting is that things move while it happens.
    fn binding_is_current(&self, binding: &Binding<'_>, guard: &CatalogGuard<'_>) -> bool;

    /// Pauses before the next look at the signal.
    fn wait_slice(&self);
}

/// One legacy URL interaction, as far as waiting on it is concerned.
pub struct Interaction<'call> {
    /// Where the question came from.
    pub origin: InputOrigin<'call>,
    /// The questions being asked, already parsed.
    pub requests: &'call [InputRequest],
    /// The same questions as the JSON the responder is handed.
    pub requests_json: &'call str,
    /// Who puts the questions to whoever can answer them.
    pub responder: &'call dyn InputResponder,
    /// What the runtime is doing while the wait runs.
    pub runtime: RuntimeStatus,
    /// The server that asked, when the runtime still has one.
    pub server: Option<&'call McpServer>,
    /// What the interrupted call was planned against.
    pub guard: CatalogGuard<'call>,
}

impl std::fmt::Debug for Interaction<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Interaction")
            .field("origin", &self.origin)
            .field("requests", &self.requests)
            .field("runtime", &self.runtime)
            .field("guard", &self.guard)
            .finish_non_exhaustive()
    }
}

/// Why waiting out a legacy URL interaction did not reach a decision.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InteractionError {
    /// A request was not a URL elicitation carrying an elicitation id.
    #[error("a legacy URL interaction was raised without URL elicitations")]
    InvalidInputRequired,
    /// What came back could not be read as an answer to what was asked.
    #[error("a legacy URL interaction was answered with unreadable responses")]
    InvalidInputResponses,
    /// Nobody could be put down as waiting on it.
    #[error("a legacy URL interaction could not be waited on: {0}")]
    Register(#[source] RegisterError),
    /// The operation ran out of time or was given up on while waiting.
    #[error("a legacy URL interaction stopped before it finished: {0}")]
    Halted(#[source] crate::operation_control::OperationHaltedError),
    /// The question could not be put to anybody.
    #[error("a legacy URL interaction could not be put to anybody: {0}")]
    Responder(#[source] RuntimeError),
    /// The server said a URL was required but did not say which.
    #[error("a legacy URL error carried no readable requests")]
    Protocol,
}

/// Opens every URL elicitation in `requests` and retries the interrupted call
/// when at least one browser launch succeeded.
pub async fn retry_after_opening_urls(opener: &dyn UrlOpener, requests: &[InputRequest]) -> LegacyUrlRetryDecision {
    let mut opened = false;
    for request in requests {
        let RequestPayload::ElicitationCreate(elicitation) = &request.payload else {
            continue;
        };
        if elicitation.mode != Mode::Url {
            continue;
        }
        let Some(url) = elicitation.url.as_deref() else {
            continue;
        };
        if opener.open(url).await {
            opened = true;
        }
    }
    if opened {
        LegacyUrlRetryDecision::Retry
    } else {
        LegacyUrlRetryDecision::Declined
    }
}

fn elicitation_ids(requests: &[InputRequest]) -> Option<Vec<&str>> {
    requests
        .iter()
        .map(|request| match &request.payload {
            RequestPayload::ElicitationCreate(elicitation) if elicitation.mode == Mode::Url => {
                elicitation.elicitation_id.as_deref()
            }
            _ => None,
        })
        .collect()
}

fn binding_for<'call>(origin: &InputOrigin<'call>) -> Binding<'call> {
    Binding {
        server_name: origin.server_name,
        scope: Scope::Operation(origin.operation),
        runtime_generation: origin.runtime_generation,
        connection_generation: origin.connection_generation,
        client_generation: origin.client_generation,
        catalog_generation: origin.catalog_generation,
        request_generation: origin.request_generation,
        auth_generation: origin.auth_generation,
        user_identity: None,
        deadline_ms: origin.deadline_ms,
    }
}

async fn ask(
    interaction: &Interaction<'_>,
    phase: LegacyUrlPhase,
    signal: Option<&Arc<LegacyUrlCompletionSignal>>,
) -> Result<LegacyUrlConsent, InteractionError> {
    let responses = interaction
        .responder
        .respond(
            &interaction.origin,
            &InputRequired {
                input_requests_json: interaction.requests_json.to_owned(),
                request_state_json: None,
                legacy_retry_without_responses: true,
                legacy_url_phase: phase,
                legacy_url_completion_signal: signal.map(Arc::clone),
            },
        )
        .await
        .map_err(InteractionError::Responder)?;
    mrtr::legacy_url_consent(interaction.requests, &responses, &mrtr::Limits::default())
        .map_err(|_| InteractionError::InvalidInputResponses)
}

/// Waits out one legacy URL interaction and says whether to try the call again.
///
/// # Errors
///
/// Returns [`InteractionError`] when the requests are not URL elicitations,
/// when nobody could be put down as waiting, when what came back could not be
/// read, when the responder failed, or when the operation stopped mid-wait.
pub async fn handle_legacy_url_required_interaction<'call>(
    interaction: &Interaction<'call>,
    registry: &mut LegacyUrlRegistry,
    waiters: &mut Waiters<'call>,
    host: &dyn LegacyUrlHost,
    control: &crate::operation_control::OperationControl<'_>,
    clock: &dyn Clock,
) -> Result<LegacyUrlRetryDecision, InteractionError> {
    let ids = elicitation_ids(interaction.requests).ok_or(InteractionError::InvalidInputRequired)?;
    let binding = binding_for(&interaction.origin);
    let token = registry
        .register_current_waiter(
            waiters,
            Waiter::new(binding, ids),
            interaction.runtime,
            interaction.server,
            elapsed_millis(clock),
        )
        .map_err(InteractionError::Register)?;
    let outcome = waiters.get(token).map_or_else(
        || Err(InteractionError::Register(RegisterError::Cancelled)),
        |waiter| Ok(Arc::clone(waiter.signal())),
    );
    let decision = match outcome {
        Err(error) => Err(error),
        Ok(signal) => waited_out(interaction, &binding, &signal, host, control, clock).await,
    };
    waiters.unregister(token);
    decision
}

async fn waited_out(
    interaction: &Interaction<'_>,
    binding: &Binding<'_>,
    signal: &Arc<LegacyUrlCompletionSignal>,
    host: &dyn LegacyUrlHost,
    control: &crate::operation_control::OperationControl<'_>,
    clock: &dyn Clock,
) -> Result<LegacyUrlRetryDecision, InteractionError> {
    let consent = ask(interaction, LegacyUrlPhase::Consent, None).await?;
    let decision = decide_legacy_url_retry(consent, LegacyUrlCompletionProof::None);
    if decision != LegacyUrlRetryDecision::AwaitCompletion {
        return Ok(decision);
    }

    if signal.status() != LegacyUrlCompletionStatus::Completed {
        if interaction.responder.legacy_url_manual_completion() {
            let consent = ask(interaction, LegacyUrlPhase::AwaitCompletion, Some(signal)).await?;
            let proof = if signal.status() == LegacyUrlCompletionStatus::Completed {
                LegacyUrlCompletionProof::Notifications
            } else {
                LegacyUrlCompletionProof::ManualRetry
            };
            let decision = decide_legacy_url_retry(consent, proof);
            if decision != LegacyUrlRetryDecision::Retry {
                return Ok(decision);
            }
        } else {
            loop {
                match signal.status() {
                    LegacyUrlCompletionStatus::Completed => break,
                    LegacyUrlCompletionStatus::Cancelled => {
                        return Ok(LegacyUrlRetryDecision::Cancelled);
                    }
                    LegacyUrlCompletionStatus::Pending => {}
                }
                control.check(elapsed_millis(clock)).map_err(InteractionError::Halted)?;
                host.wait_slice();
            }
        }
    }

    if host.binding_is_current(binding, &interaction.guard) {
        Ok(LegacyUrlRetryDecision::Retry)
    } else {
        Ok(LegacyUrlRetryDecision::Cancelled)
    }
}

/// The questions a `2025-11-25` server asked, ready to be put to somebody.
///
/// Here the three steps are one value the caller owns, because the waiter that gets registered
/// borrows from it and the register it goes on outlives no single call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requested {
    /// The questions as the JSON a responder is handed.
    pub requests_json: String,
    /// The same questions, parsed.
    pub requests: Vec<InputRequest>,
}

/// The questions in a failed feature call, when it failed by asking any.
///
/// Only `2025-11-25` finishes a URL interaction by notification, and only the
/// URL-required code carries questions, so anything else is not an ask and is
/// reported as such rather than as a failure.
///
/// # Errors
///
/// Returns [`InteractionError::Protocol`] when the error data claims to carry
/// questions but does not.
pub fn legacy_url_requested(
    server: &McpServer,
    code: i64,
    data_json: Option<&str>,
) -> Result<Option<Requested>, InteractionError> {
    let Some(wire) = legacy_wire_for_server(server) else {
        return Ok(None);
    };
    let Some(data_json) = data_json else {
        return Ok(None);
    };
    if wire != Wire::LegacyMcp202511 || code != LEGACY_URL_REQUIRED_ERROR_CODE {
        return Ok(None);
    }
    let limits = elicitation::Limits::default();
    let required = parse_legacy_url_required(wire, data_json, &limits).map_err(|_| InteractionError::Protocol)?;
    let requests_json =
        render_legacy_url_required_requests(&required, &limits).map_err(|_| InteractionError::Protocol)?;
    let requests = mrtr::parse_request_json_for_wire(&requests_json, wire, &mrtr::Limits::default())
        .map_err(|_| InteractionError::Protocol)?;
    Ok(Some(Requested {
        requests_json,
        requests,
    }))
}

/// One feature call that stopped to ask a person to visit a URL.
///
/// They are handed in here so that the same interaction can be run against a runtime that is
/// not holding it.
pub struct FeatureInteraction<'call> {
    /// The server that asked.
    pub server: &'call McpServer,
    /// The catalog entry the call was planned against.
    pub snapshot: &'call FeatureIdentitySnapshot,
    /// The call the question was raised from the middle of.
    pub operation: Operation<'call>,
    /// What the runtime is doing while the wait runs.
    pub runtime: RuntimeStatus,
    /// Who puts the question to whoever can answer it.
    pub responder: &'call dyn InputResponder,
    /// Which attempt at the call this is.
    pub round: u8,
    /// When the question stops being answerable.
    pub deadline_ms: i64,
    /// Set when the whole runtime is being retired.
    pub lifecycle_cancel_flag: Option<&'call AtomicBool>,
}

impl std::fmt::Debug for FeatureInteraction<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("FeatureInteraction")
            .field("snapshot", &self.snapshot)
            .field("operation", &self.operation)
            .field("runtime", &self.runtime)
            .field("round", &self.round)
            .finish_non_exhaustive()
    }
}

/// Where a question raised out of a feature call came from.
#[must_use]
pub fn legacy_url_origin<'call>(feature: &FeatureInteraction<'call>) -> InputOrigin<'call> {
    InputOrigin {
        wire: Wire::LegacyMcp202511,
        server_name: &feature.snapshot.server_name,
        operation: feature.operation,
        runtime_generation: feature.runtime.legacy_url_generation,
        connection_generation: feature.snapshot.connection_generation,
        client_generation: feature
            .server
            .connection
            .transport
            .stdio()
            .map_or(feature.snapshot.connection_generation, |dispatcher| {
                dispatcher.connection_generation()
            }),
        catalog_generation: feature.snapshot.catalog_generation,
        request_generation: u64::from(feature.round) + 1,
        auth_generation: feature.server.auth_generation,
        deadline_ms: feature.deadline_ms,
        lifecycle_cancel_flag: feature.lifecycle_cancel_flag,
    }
}

/// A legacy URL interaction that was put to somebody and came back answered.
///
/// Here the caller supplied the responder, so what comes back is what the caller did not
/// already have.
#[derive(Clone, Copy, Debug)]
pub struct Handled<'call> {
    /// Whether the call is worth trying again.
    pub decision: LegacyUrlRetryDecision,
    /// The question that was asked, for reporting how the run ended.
    pub origin: InputOrigin<'call>,
}

/// Puts a feature call's URL question to somebody and waits out the answer.
///
/// # Errors
///
/// Whatever [`handle_legacy_url_required_interaction`] reports.
pub async fn respond_to_legacy_url_required<'call>(
    feature: &FeatureInteraction<'call>,
    requested: &'call Requested,
    registry: &mut LegacyUrlRegistry,
    waiters: &mut Waiters<'call>,
    host: &dyn LegacyUrlHost,
    control: &crate::operation_control::OperationControl<'_>,
    clock: &dyn Clock,
) -> Result<Handled<'call>, InteractionError> {
    let origin = legacy_url_origin(feature);
    let interaction = Interaction {
        origin,
        requests: &requested.requests,
        requests_json: &requested.requests_json,
        responder: feature.responder,
        runtime: feature.runtime,
        server: Some(feature.server),
        guard: CatalogGuard::Feature(feature.snapshot),
    };
    let decision =
        handle_legacy_url_required_interaction(&interaction, registry, waiters, host, control, clock).await?;
    Ok(Handled { decision, origin })
}

#[cfg(test)]
mod tests;
