//! One attempt at putting a tool call down a child process's pipe.
//!
//! A tool call over stdio is one request among many on a shared connection, so
//! it takes an id off that connection before it can be spelled, and everything
//! that happens afterwards is reported against the connection it was taken
//! from. That is why nothing here is an error: whether the id could be taken,
//! whether the bytes reached the pipe, and whether the connection is still
//! running are all things the caller has to know in order to decide whether to
//! restart the server and try again, and an error return would throw away the
//! two of them the caller needs most.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::access_policy::Target;
use crate::contract::{NotificationSink, Progress, ProgressSink, TransportPrecommit};
use crate::elicitation::Operation;
use crate::operation_control::{CancellationSources, OperationControl};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::{CallOptions, ContinuationTerminal};
use crate::server_runtime::access_guard::authorize_owned_server;
use crate::server_runtime::call_precommit::{CallCommitment, ToolPrecommit};
use crate::server_runtime::catalog::ToolCallSnapshot;
use crate::server_runtime::feature_request::LegacyDirectTerminal;
use crate::server_runtime::handshake::legacy_wire_for_server;
use crate::server_runtime::legacy_elicitation::{
    LegacyElicitation, LegacyElicitationContext, LegacyElicitationHost, LegacyRunCounters,
};
use crate::server_runtime::legacy_server_requests::{LegacyResponses, LegacyServerRequests};
use crate::server_runtime::requests::{ToolCallRequest, build_tool_call_request, responder_capabilities};
use crate::server_runtime::server::McpServer;
use crate::stdio::{Deadline, RequestError};
use crate::stdio_dispatcher::{
    Dispatcher, DispatcherSeams, PrecommitHandle, ProgressRouter, RequestControl,
    RequestOptions as StdioRequestOptions, ResponseWatcher, Routes, ServerRequestRouter,
};

/// Everything one stdio tool call reaches that is neither the server nor the
/// connection it is going down.
#[derive(Clone, Copy)]
pub struct StdioToolCall<'call> {
    /// The catalog entry the call was planned against.
    pub snapshot: &'call ToolCallSnapshot,
    /// The arguments, as the model wrote them.
    pub arguments_json: &'call str,
    /// The largest answer this call will read.
    pub max_frame_bytes: usize,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// Sends the request and watches the clock while it is in flight.
    pub seams: DispatcherSeams<'call>,
    /// The moment the call runs out of time.
    pub deadline_ms: i64,
    /// Which generation of the runtime admitted the call.
    pub runtime_generation: u64,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// Whether the change subscription has seen the tool catalog the call was
    /// planned against go out of date.
    pub catalog_invalidated: bool,
    /// Where the runtime's own counters and completion registry are reached.
    pub host: Option<&'call dyn LegacyElicitationHost>,
    /// Who the call is being made for, and what it may reach.
    pub options: CallOptions<'call>,
}

impl std::fmt::Debug for StdioToolCall<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StdioToolCall")
            .field("snapshot", &self.snapshot)
            .field("deadline_ms", &self.deadline_ms)
            .field("runtime_generation", &self.runtime_generation)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'call> StdioToolCall<'call> {
    /// What the call is reaching for, as the authority spells it.
    fn target(&self) -> Target<'call> {
        Target::Tool(self.snapshot.prefixed_name.as_str())
    }

    /// The question the server may put back, and who could answer it.
    fn operation(&self) -> Operation<'call> {
        Operation::ToolsCall(self.snapshot.original_name.as_str())
    }
}

/// Routes a progress report to a sink that does not care which request it is
/// about.
struct CallProgress<'call>(&'call dyn ProgressSink);

impl ProgressRouter for CallProgress<'_> {
    fn report(&self, _request_id: u64, update: &Progress) {
        self.0.report(update);
    }
}

/// How far one attempt at a tool call over stdio got.
#[derive(Debug)]
pub struct StdioCallOutcome {
    /// Which connection the attempt was made on.
    pub generation: u64,
    /// The revision the request was spelled in.
    pub protocol: StdioProtocol,
    /// What the server answered, when it answered.
    pub response: Option<String>,
    /// Why it did not, when it did not.
    pub failure: Option<RequestError>,
    /// The run of legacy questions the call was interrupted by, when it was.
    pub counters: Option<LegacyRunCounters>,
    /// Whether the connection was still running when the attempt ended.
    pub connection_running: bool,
    /// Whether the request's bytes reached the pipe.
    pub request_started: bool,
}

impl StdioCallOutcome {
    /// Tells whoever was asked how the run of questions ended, once.
    ///
    /// An attempt the server never interrupted owes nobody anything, and
    /// taking the counters out is what says the run has been finished.
    pub fn finish_legacy(&mut self, server: &McpServer, call: StdioToolCall<'_>, outcome: ContinuationTerminal) {
        let Some(terminal) = self.take_legacy_terminal(server, call) else {
            return;
        };
        terminal.finish(outcome);
    }

    /// Whoever has to be told how the run ended, named against the server the
    /// dispatcher has been given back to.
    fn take_legacy_terminal<'server>(
        &mut self,
        server: &'server McpServer,
        call: StdioToolCall<'server>,
    ) -> Option<LegacyDirectTerminal<'server>> {
        let counters = self.counters.take()?;
        let responder = call.options.input_responder?;
        Some(LegacyDirectTerminal {
            responder,
            origin: counters.origin(&server.config.name, call.operation(), call.retiring),
        })
    }
}

/// Puts one tool call down a child process's pipe and waits for the answer.
///
/// Nothing here fails outright. An attempt that could not take an id, could not
/// get its bytes out, or ran out of time comes back saying so, because what the
/// caller does next turns on which of those it was.
pub async fn call_stdio_tool_once(
    server: &McpServer,
    dispatcher: &mut Dispatcher,
    call: StdioToolCall<'_>,
) -> StdioCallOutcome {
    call_stdio_tool_once_with_notifications(server, dispatcher, call, None).await
}

/// Keeps connection change notifications observed while awaiting a tool reply.
pub async fn call_stdio_tool_once_with_notifications(
    server: &McpServer,
    dispatcher: &mut Dispatcher,
    call: StdioToolCall<'_>,
    notifications: Option<&dyn NotificationSink>,
) -> StdioCallOutcome {
    let generation = dispatcher.connection_generation();
    let protocol = server.stdio_protocol;
    let request_id = match authorize_owned_server(call.options.access, call.runtime_generation, server)
        .map_err(|_| RequestError::PrecommitRefused)
        .and_then(|()| dispatcher.reserve_request_id())
    {
        Ok(request_id) => {
            if let Some(requests) = call.options.requests {
                requests.sent(request_id);
            }
            request_id
        }
        Err(refusal) => {
            return StdioCallOutcome {
                generation,
                protocol,
                response: None,
                failure: Some(refusal),
                counters: None,
                connection_running: dispatcher.is_running(),
                request_started: false,
            };
        }
    };
    let body = build_tool_call_request(&ToolCallRequest {
        request_id,
        original_name: call.snapshot.original_name.as_str(),
        arguments_json: call.arguments_json,
        protocol,
        progress_token: call.options.progress.map(|_| request_id),
        continuation: call.options.continuation,
        capabilities: responder_capabilities(call.options.input_responder),
        app_version: call.app_version,
        traceparent: call.options.traceparent,
    });

    let guard = ToolPrecommit::new(CallCommitment {
        access: call.options.access,
        runtime_generation: call.runtime_generation,
        target: call.target(),
        retiring: call.retiring,
        control: OperationControl {
            sources: CancellationSources {
                caller: call.options.cancel_flag,
                runtime: call.retiring,
            },
            deadline_ms: call.deadline_ms,
        },
        clock: call.seams.clock,
        invalidated: call.catalog_invalidated,
    });
    let mut precommit = TransportPrecommit::new(&guard);

    let context = legacy_context(server, dispatcher, call);
    let router = context
        .as_ref()
        .filter(|context| context.takes_server_requests())
        .map(|context| LegacyServerRequests::new(context, call.seams.clock));
    let watcher = context
        .as_ref()
        .filter(|context| context.watches_responses())
        .map(LegacyResponses::new);
    let progress = call.options.progress.map(CallProgress);
    let mut request_started = false;
    let timeout = Duration::from_millis(server.config.operation_timeout_ms.into());
    let answer = dispatcher
        .request(
            call.seams,
            StdioRequestOptions {
                control: RequestControl {
                    deadline: Some(Deadline::at_millis(call.deadline_ms)),
                    cancel_flag: call.options.cancel_flag,
                    lifecycle_cancel_flag: call.retiring,
                    deadline_gate: context.as_ref().map(LegacyElicitationContext::deadline_gate),
                    ..RequestControl::default()
                },
                precommit: Some(&mut precommit as &mut dyn PrecommitHandle),
                started: Some(&mut request_started),
                routes: Routes {
                    notifications,
                    progress: progress.as_ref().map(|progress| progress as &dyn ProgressRouter),
                    responses: watcher.as_ref().map(|watcher| watcher as &dyn ResponseWatcher),
                    server_requests: router.as_ref().map(|router| router as &dyn ServerRequestRouter),
                },
                ..StdioRequestOptions::new(request_id, &body, call.max_frame_bytes).within(timeout)
            },
        )
        .await;
    let counters = context.as_ref().and_then(LegacyElicitationContext::run_counters);
    match answer {
        Ok(response) => StdioCallOutcome {
            generation,
            protocol,
            response: Some(response),
            failure: None,
            counters,
            connection_running: true,
            request_started: true,
        },
        Err(refusal) => StdioCallOutcome {
            generation,
            protocol,
            response: None,
            failure: Some(refusal),
            counters,
            connection_running: dispatcher.is_running(),
            request_started,
        },
    }
}

/// The context a legacy server would put its questions on, when it may.
fn legacy_context<'ctx>(
    server: &'ctx McpServer,
    dispatcher: &Dispatcher,
    call: StdioToolCall<'ctx>,
) -> Option<LegacyElicitationContext<'ctx>> {
    if server.stdio_protocol != StdioProtocol::Legacy {
        return None;
    }
    let wire = legacy_wire_for_server(server)?;
    Some(LegacyElicitationContext::for_stdio(
        LegacyElicitation {
            server,
            wire,
            responder: call.options.input_responder,
            operation: call.operation(),
            deadline_ms: call.deadline_ms,
            cancel_flag: call.options.cancel_flag,
        },
        dispatcher,
        call.host,
    ))
}

#[cfg(test)]
mod tests;
