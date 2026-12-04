//! Reading one resource and fetching one prompt, round trips and all.
//!
//! Both calls are the same shape: ask the server, and read back one of three
//! answers. Either the server hands over what was asked for, or it answers with
//! an error, or it stops to ask something back. The last of those turns one call
//! into a run of calls, each carrying the answers to the last one's questions,
//! and the run is bounded because a server that keeps asking is a server that is
//! never going to answer.

use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::Environment;

use crate::auth_effects::AuthEffectAccess;
use crate::call_result::InputOrigin;
use crate::contract::TransportPrecommit;
use crate::elicitation::{LegacyUrlRetryDecision, Operation, Wire};
use crate::feature_cache::Digest;
use crate::features::common::{Protocol as FeatureProtocol, ProtocolError};
use crate::features::{prompts, resources};
use crate::mrtr;
use crate::operation_control::OperationControl;
use crate::runtime::{ContinuationTerminal, InputResponder, RuntimeError};
use crate::server_runtime::access_guard::{AccessError, reauthorize_operation};
use crate::server_runtime::call_precommit::{CallCommitment, FeaturePrecommit};
use crate::server_runtime::catalog::FeatureIdentitySnapshot;
use crate::server_runtime::connection::{elicitation_deadline_ms, operation_deadline_ms};
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::feature_request::ServerProtocolIdentity;
use crate::server_runtime::feature_send::{FeatureRequest, FeatureRequestError, send_feature_request};
use crate::server_runtime::legacy_elicitation::LegacyElicitationHost;
use crate::server_runtime::legacy_url_interaction::{
    FeatureInteraction, InteractionError, Requested, legacy_url_requested,
};
use crate::server_runtime::legacy_url_registry::RuntimeStatus;
use crate::server_runtime::request_ids::next_feature_request_id;
use crate::server_runtime::requests::metadata_for_responder;
use crate::server_runtime::resource_read_cache::FetchedResourceRead;
use crate::server_runtime::server::McpServer;
use crate::stdio::RequestError;
use crate::streamable_http::{PostSeams, now_ms};

use crate::server_runtime::feature_request::LegacyElicitationSpec;

mod constants;
use constants::MAX_INPUT_ROUNDS;

/// Why a feature call did not hand back what was asked for.
#[derive(Debug, thiserror::Error)]
pub enum FeatureCallError {
    /// The runtime is being retired and will not start anything more.
    #[error("Cancelled")]
    Cancelled,
    /// The authority the call was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The server has run out of request ids.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// Asking failed.
    #[error(transparent)]
    Send(Box<FeatureRequestError>),
    /// A `resources/read` answer could not be read.
    #[error(transparent)]
    Resources(resources::Error),
    /// A `prompts/get` answer could not be read.
    #[error(transparent)]
    Prompts(prompts::Error),
    /// The answers to a round trip's questions could not be read.
    #[error(transparent)]
    Responses(#[from] mrtr::Error),
    /// Putting a legacy URL question to somebody failed.
    #[error(transparent)]
    Interaction(#[from] InteractionError),
    /// The question could not be put to anybody.
    #[error(transparent)]
    Responder(#[from] RuntimeError),
    /// The server kept asking for input past what the client will carry.
    #[error("McpInputRequiredLimitExceeded")]
    InputRequiredLimitExceeded,
    /// The server asked for input and there is nobody to answer, or whoever
    /// was asked declined.
    #[error("McpInputRequired")]
    InputRequired,
    /// The server answered with an error.
    #[error("McpProtocolError")]
    Protocol(
        /// What the server said, for whoever renders the diagnostic.
        ProtocolError,
    ),
}

impl From<FeatureRequestError> for FeatureCallError {
    fn from(error: FeatureRequestError) -> Self {
        Self::Send(Box::new(error))
    }
}

/// Puts a legacy URL question raised mid-call to somebody and waits it out.
///
/// Whoever owns those answers here.
#[async_trait::async_trait(?Send)]
pub trait LegacyUrlAsk {
    /// Reports what to do about a call the server stopped to ask a URL for.
    ///
    /// # Errors
    ///
    /// Whatever putting the question or waiting on the answer failed with.
    async fn ask(
        &mut self,
        feature: &FeatureInteraction<'_>,
        requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError>;
}

/// Everything one feature call reaches that is neither the server nor what is
/// being asked for.
#[derive(Clone, Copy)]
pub struct FeatureCall<'call> {
    /// The catalog entry the call was planned against.
    pub snapshot: &'call FeatureIdentitySnapshot,
    /// Sends each round's request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the first round runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What renews the credential when the server asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the call is being made under.
    pub access: AuthEffectAccess<'call>,
    /// Where the unattended-authorization switch is read from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in each request.
    pub app_version: &'call str,
    /// Who answers a question the server asks mid-call.
    pub responder: Option<&'call dyn InputResponder>,
    /// Where the runtime's own counters and completion registry are reached.
    pub elicitation_host: Option<&'call dyn LegacyElicitationHost>,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// What the runtime is doing while a URL question is waited out.
    pub runtime: RuntimeStatus,
    /// Whether the change subscription has seen the catalog the call was
    /// planned against go out of date.
    pub catalog_invalidated: bool,
}

impl std::fmt::Debug for FeatureCall<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureCall")
            .field("snapshot", &self.snapshot)
            .field("control", &self.control)
            .field("access", &self.access)
            .field("runtime", &self.runtime)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .finish_non_exhaustive()
    }
}

/// What one round's request frame is written from.
#[derive(Clone, Copy, Debug)]
pub struct RoundRequest<'round> {
    /// The id the frame names.
    pub request_id: u64,
    /// The revision it is spelled in.
    pub protocol: FeatureProtocol,
    /// The `_meta` block a modern request carries.
    pub metadata_json: &'round str,
    /// The answers to the last round's questions, when this is a later round.
    pub input_responses_json: Option<&'round str>,
    /// The server's opaque state, carried back untouched.
    pub request_state_json: Option<&'round str>,
}

/// What a round's request carried back from the round before it.
#[derive(Clone, Copy, Debug, Default)]
pub struct RoundProvenance {
    /// Whether the request carried answers to the last round's questions.
    pub input_responses_present: bool,
    /// Whether it carried the server's opaque state back.
    pub request_state_present: bool,
}

/// Reads one round's answer into the outcome it names.
type ParseRound<'parse, T> =
    dyn Fn(&str, FeatureProtocol, RoundProvenance) -> Result<RoundOutcome<T>, FeatureCallError> + 'parse;

/// The three ways a server can answer a feature call.
enum RoundOutcome<T> {
    /// It handed over what was asked for.
    Complete(T),
    /// It wants answers first.
    InputRequired(mrtr::InputRequired),
    /// It answered with an error.
    ProtocolFailure(ProtocolError),
}

/// What a feature call came back with, before it is turned into a result.
struct Answered<T> {
    value: T,
    auth_identity: Option<Digest>,
    received_at_ms: u64,
}

/// The generations one round names itself by.
#[derive(Clone, Copy, Debug)]
struct RoundIdentity {
    wire: Wire,
    round: u8,
    client_generation: u64,
    auth_generation: u64,
    legacy_url_generation: u64,
    deadline_ms: i64,
}

/// The revision this server's feature calls are spelled in.
fn protocol_of(server: &McpServer) -> FeatureProtocol {
    ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    }
    .feature_protocol()
}

/// Which connection and credential a round was asked over.
fn round_identity(server: &McpServer, snapshot: &FeatureIdentitySnapshot) -> (u64, u64) {
    let client_generation = server
        .connection
        .transport
        .stdio()
        .map_or(snapshot.connection_generation, |dispatcher| {
            dispatcher.connection_generation()
        });
    (client_generation, server.auth_generation)
}

/// Where a question raised out of a feature call came from.
fn owed_origin<'call>(
    call: FeatureCall<'call>,
    operation: Operation<'call>,
    identity: RoundIdentity,
) -> InputOrigin<'call> {
    InputOrigin {
        wire: identity.wire,
        server_name: call.snapshot.server_name.as_str(),
        operation,
        runtime_generation: identity.legacy_url_generation,
        connection_generation: call.snapshot.connection_generation,
        client_generation: identity.client_generation,
        catalog_generation: call.snapshot.catalog_generation,
        request_generation: u64::from(identity.round) + 1,
        auth_generation: identity.auth_generation,
        deadline_ms: identity.deadline_ms,
        lifecycle_cancel_flag: call.retiring,
    }
}

/// Reads one resource, carrying the call through however many rounds of
/// questions the server puts in the way.
///
/// # Errors
///
/// Whatever asking, reading the answer, or answering the server's own questions
/// failed with.
pub async fn request_resource_read<'call>(
    server: &mut McpServer,
    uri: &'call str,
    call: FeatureCall<'call>,
    ask: &mut dyn LegacyUrlAsk,
    limits: &resources::Limits,
) -> Result<FetchedResourceRead, FeatureCallError> {
    let answered = run_rounds(
        server,
        call,
        ask,
        Operation::ResourcesRead(uri),
        &|round: RoundRequest<'_>| {
            resources::build_read_request(
                round.request_id,
                round.protocol,
                uri,
                round.metadata_json,
                round.input_responses_json,
                round.request_state_json,
            )
            .map_err(FeatureCallError::Resources)
        },
        &|body: &str, protocol, provenance: RoundProvenance| {
            let outcome = resources::parse_read_outcome_for_request(
                body,
                protocol,
                limits,
                resources::ReadRequestProvenance {
                    input_responses_present: provenance.input_responses_present,
                    request_state_present: provenance.request_state_present,
                },
            )
            .map_err(FeatureCallError::Resources)?;
            Ok(match outcome {
                resources::ReadOutcome::Complete(result) => RoundOutcome::Complete(result),
                resources::ReadOutcome::InputRequired(required) => RoundOutcome::InputRequired(required),
                resources::ReadOutcome::ProtocolFailure(failure) => RoundOutcome::ProtocolFailure(failure),
            })
        },
    )
    .await?;
    Ok(FetchedResourceRead {
        result: answered.value,
        auth_identity: answered.auth_identity,
        received_at_ms: answered.received_at_ms,
    })
}

/// Fetches one prompt, carrying the call through however many rounds of
/// questions the server puts in the way.
///
/// # Errors
///
/// Whatever asking, reading the answer, or answering the server's own questions
/// failed with.
pub async fn request_prompt_get<'call>(
    server: &mut McpServer,
    name: &'call str,
    arguments_json: &'call str,
    call: FeatureCall<'call>,
    ask: &mut dyn LegacyUrlAsk,
    limits: &prompts::Limits,
) -> Result<prompts::GetResult, FeatureCallError> {
    let answered = run_rounds(
        server,
        call,
        ask,
        Operation::PromptsGet(name),
        &|round: RoundRequest<'_>| {
            prompts::build_get_request(
                round.request_id,
                round.protocol,
                name,
                arguments_json,
                round.metadata_json,
                round.input_responses_json,
                round.request_state_json,
            )
            .map_err(FeatureCallError::Prompts)
        },
        &|body: &str, protocol, _provenance| {
            let outcome = prompts::parse_get_outcome(body, protocol, limits).map_err(FeatureCallError::Prompts)?;
            Ok(match outcome {
                prompts::GetOutcome::Complete(result) => RoundOutcome::Complete(result),
                prompts::GetOutcome::InputRequired(required) => RoundOutcome::InputRequired(required),
                prompts::GetOutcome::ProtocolFailure(failure) => RoundOutcome::ProtocolFailure(failure),
            })
        },
    )
    .await?;
    Ok(answered.value)
}

/// Runs a feature call until the server answers it or the rounds run out.
async fn run_rounds<'call, T>(
    server: &mut McpServer,
    call: FeatureCall<'call>,
    ask: &mut dyn LegacyUrlAsk,
    operation: Operation<'call>,
    build: &dyn Fn(RoundRequest<'_>) -> Result<String, FeatureCallError>,
    parse: &ParseRound<'_, T>,
) -> Result<Answered<T>, FeatureCallError> {
    let mut owed: Vec<InputOrigin<'call>> = Vec::new();
    let mut carried: Option<(String, Option<String>)> = None;
    let mut control = call.control;
    let mut round: u8 = 0;

    let answered = loop {
        match one_round(server, call, operation, control, carried.as_ref(), build, parse).await {
            Err(error) => break Err(error),
            Ok(Round::Answered(answered)) => break Ok(answered),
            Ok(Round::Asked(asked)) => {
                if round >= MAX_INPUT_ROUNDS {
                    break Err(FeatureCallError::InputRequiredLimitExceeded);
                }
                match continue_after(server, call, operation, ask, round, asked).await {
                    Err(error) => break Err(error),
                    Ok(Continued { origin, responses }) => {
                        owed.push(origin);
                        carried = responses;
                        round += 1;
                        control = OperationControl {
                            deadline_ms: operation_deadline_ms(server, call.seams.clock),
                            ..call.control
                        };
                    }
                }
            }
        }
    };

    let terminal = if answered.is_ok() {
        ContinuationTerminal::Completed
    } else {
        ContinuationTerminal::Abandoned
    };
    if let Some(responder) = call.responder {
        for origin in owed.iter().rev() {
            responder.continuation_terminal(origin, terminal);
        }
    }
    answered
}

/// What the server said when it did not simply answer.
enum Asked {
    /// It wants a person to visit a URL first.
    LegacyUrl(ProtocolError),
    /// It wants answers to questions first.
    Input(mrtr::InputRequired),
}

/// Where one round got to.
enum Round<T> {
    /// The server answered.
    Answered(Answered<T>),
    /// The server asked something back.
    Asked(Asked),
}

/// The question that was put, and what to carry into the next round.
struct Continued<'call> {
    origin: InputOrigin<'call>,
    responses: Option<(String, Option<String>)>,
}

/// Asks the server once and reads back what it said.
async fn one_round<'call, T>(
    server: &mut McpServer,
    call: FeatureCall<'call>,
    operation: Operation<'call>,
    control: OperationControl<'call>,
    carried: Option<&(String, Option<String>)>,
    build: &dyn Fn(RoundRequest<'_>) -> Result<String, FeatureCallError>,
    parse: &ParseRound<'_, T>,
) -> Result<Round<T>, FeatureCallError> {
    if call.retiring.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(FeatureCallError::Cancelled);
    }
    reauthorize_operation(call.access.access, call.access.runtime_generation, call.access.target).await?;

    let request_id = next_feature_request_id(server)?;
    let protocol = protocol_of(server);
    let metadata = metadata_for_responder(call.responder, call.app_version);
    let provenance = RoundProvenance {
        input_responses_present: carried.is_some(),
        request_state_present: carried.is_some_and(|(_, state)| state.is_some()),
    };
    let body = build(RoundRequest {
        request_id,
        protocol,
        metadata_json: &metadata,
        input_responses_json: carried.map(|(responses, _)| responses.as_str()),
        request_state_json: carried.and_then(|(_, state)| state.as_deref()),
    })?;

    let guard = FeaturePrecommit::new(CallCommitment {
        access: call.access.access,
        runtime_generation: call.access.runtime_generation,
        target: call.access.target,
        retiring: call.retiring,
        control,
        clock: call.seams.clock,
        invalidated: call.catalog_invalidated,
    });
    let mut precommit = TransportPrecommit::new(&guard);
    let mut response = send_feature_request(
        server,
        FeatureRequest {
            request_id,
            body: &body,
            seams: call.seams,
            control,
            lifecycle: call.lifecycle,
            access: call.access,
            environment: call.environment,
            elicitation: Some(LegacyElicitationSpec {
                responder: call.responder,
                operation,
            }),
            host: call.elicitation_host,
        },
        Some(&mut precommit),
    )
    .await?;
    let received_at_ms = now_ms(call.seams.clock).max(0).cast_unsigned();

    match parse(&response.body, protocol, provenance)? {
        RoundOutcome::Complete(value) => {
            response.finish_legacy(ContinuationTerminal::Completed);
            Ok(Round::Answered(Answered {
                value,
                auth_identity: response.auth_identity,
                received_at_ms,
            }))
        }
        RoundOutcome::ProtocolFailure(failure) => Ok(Round::Asked(Asked::LegacyUrl(failure))),
        RoundOutcome::InputRequired(required) => Ok(Round::Asked(Asked::Input(required))),
    }
}

/// Puts whatever the server asked to whoever can answer it.
async fn continue_after<'call>(
    server: &mut McpServer,
    call: FeatureCall<'call>,
    operation: Operation<'call>,
    ask: &mut dyn LegacyUrlAsk,
    round: u8,
    asked: Asked,
) -> Result<Continued<'call>, FeatureCallError> {
    let (client_generation, auth_generation) = round_identity(server, call.snapshot);
    match asked {
        Asked::LegacyUrl(failure) => {
            let requested = legacy_url_requested(server, failure.code, failure.data_json.as_deref())?;
            let Some(requested) = requested else {
                return Err(FeatureCallError::Protocol(failure));
            };
            let Some(responder) = call.responder else {
                return Err(FeatureCallError::InputRequired);
            };
            let deadline_ms = elicitation_deadline_ms(call.seams.clock);
            let decision = ask
                .ask(
                    &FeatureInteraction {
                        server,
                        snapshot: call.snapshot,
                        operation,
                        runtime: call.runtime,
                        responder,
                        round,
                        deadline_ms,
                        lifecycle_cancel_flag: call.retiring,
                    },
                    &requested,
                )
                .await?;
            let origin = owed_origin(
                call,
                operation,
                RoundIdentity {
                    wire: Wire::LegacyMcp202511,
                    round,
                    client_generation,
                    auth_generation,
                    legacy_url_generation: call.runtime.legacy_url_generation,
                    deadline_ms,
                },
            );
            if decision != LegacyUrlRetryDecision::Retry {
                if let Some(responder) = call.responder {
                    responder.continuation_terminal(&origin, ContinuationTerminal::Abandoned);
                }
                return Err(FeatureCallError::InputRequired);
            }
            Ok(Continued {
                origin,
                responses: None,
            })
        }
        Asked::Input(required) => {
            let Some(responder) = call.responder else {
                return Err(FeatureCallError::InputRequired);
            };
            let origin = owed_origin(
                call,
                operation,
                RoundIdentity {
                    wire: Wire::ModernMcp,
                    round,
                    client_generation: call.snapshot.connection_generation,
                    auth_generation,
                    legacy_url_generation: call.runtime.legacy_url_generation,
                    deadline_ms: elicitation_deadline_ms(call.seams.clock),
                },
            );
            let asked = crate::call_result::InputRequired {
                input_requests_json: mrtr::render_requests(&required.requests),
                request_state_json: required.request_state_json.clone(),
                ..crate::call_result::InputRequired::default()
            };
            let responses = responder.respond(&origin, &asked).await?;
            mrtr::validate_responses(&required.requests, &responses, &mrtr::Limits::default())?;
            Ok(Continued {
                origin,
                responses: Some((responses, required.request_state_json)),
            })
        }
    }
}

#[cfg(test)]
mod tests;
