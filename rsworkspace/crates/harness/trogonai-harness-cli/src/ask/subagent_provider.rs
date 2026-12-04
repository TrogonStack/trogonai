//! The shared [`SubagentProvider`] registered on the interactive tool registry.
//!
//! The tool calls this provider with nothing but the call id, and the provider
//! outlives every context that runs a call, so it cannot hold one. Each call's
//! work is instead sent back to the executor that bound it, which runs the work
//! against its own context while it waits for the tool to finish; see
//! [`SubagentInvocation::serve_while`].

use std::cell::Cell;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use async_trait::async_trait;
use futures_channel::mpsc;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_subagent::command::Command;
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_subagent::{Outcome, SubagentProvider};
use trogonai_harness_types::{SubagentStatus, ToolCall, ToolCallId, ToolLifecycleId};

use super::run::AskContext;
use super::subagent_progress_sink::{SubagentInvocationSlot, SubagentWork, WorkRequest};

/// Whether a turn has the host available, and the calls running under it.
struct SubagentProviderSlot {
    turn_bound: Cell<bool>,
    invocation: SubagentInvocationSlot,
}

impl SubagentProviderSlot {
    pub fn new() -> Self {
        Self {
            turn_bound: Cell::new(false),
            invocation: SubagentInvocationSlot::new(),
        }
    }
}

/// Executes subagent commands against the host of the context running each call.
///
/// `T` is the transport of the contexts that serve its calls.
pub struct AskSubagentProvider<T: HttpTransport + Clone + 'static> {
    slot: SubagentProviderSlot,
    _transport: PhantomData<fn() -> T>,
}

/// One subagent call's binding, released when the executor is done with the
/// call, however the call ends.
#[must_use = "a call is unbound as soon as its binding drops"]
pub(crate) struct SubagentInvocation<'call, T: HttpTransport + Clone + 'static> {
    provider: &'call AskSubagentProvider<T>,
    call_id: ToolCallId,
    requests: mpsc::Receiver<WorkRequest>,
}

impl<T: HttpTransport + Clone + 'static> SubagentInvocation<'_, T> {
    /// The completion status captured while the call ran, if any.
    pub(crate) fn take_completion(&self) -> Option<SubagentStatus> {
        self.provider.slot.invocation.take_completion(&self.call_id)
    }

    /// Runs `call`, the tool call this invocation was bound for, while
    /// answering the work the subagent tool sends back from inside it
    /// against `ctx`.
    pub(crate) async fn serve_while<F: Future>(&mut self, ctx: &AskContext<'_, T>, call: F) -> F::Output {
        let provider = self.provider;
        let call_id = &self.call_id;
        let requests = &mut self.requests;
        let serve = async {
            while let Some(WorkRequest {
                work,
                trace_parent,
                reply,
            }) = requests.next().await
            {
                let outcome = provider.run(ctx, call_id, work, trace_parent).await;
                // The tool stopped waiting; there is no one to answer.
                let _ = reply.send(outcome);
            }
        };
        match select(std::pin::pin!(call), std::pin::pin!(serve)).await {
            Either::Left((output, _)) => output,
            // The row was cleared, so no more work can arrive.
            Either::Right(((), call)) => call.await,
        }
    }
}

impl<T: HttpTransport + Clone + 'static> Drop for SubagentInvocation<'_, T> {
    fn drop(&mut self) {
        self.provider.slot.invocation.clear(&self.call_id);
    }
}

impl<T: HttpTransport + Clone + 'static> AskSubagentProvider<T> {
    /// A provider that refuses every call until a turn makes the host available.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: SubagentProviderSlot::new(),
            _transport: PhantomData,
        })
    }

    /// Makes the host available to calls for the duration of one prompt.
    pub(crate) fn bind_turn(&self) {
        self.slot.turn_bound.set(true);
    }

    /// Withdraws the host so a finished turn cannot answer later calls.
    pub(crate) fn clear_turn(&self) {
        self.slot.turn_bound.set(false);
        self.slot.invocation.clear_all();
    }

    /// Binds one subagent tool call, until the returned binding drops. Its
    /// work runs only inside [`SubagentInvocation::serve_while`].
    pub(crate) fn bind_invocation(&self, call: &ToolCall, lifecycle_id: ToolLifecycleId) -> SubagentInvocation<'_, T> {
        let requests = self.slot.invocation.bind(call, lifecycle_id);
        SubagentInvocation {
            provider: self,
            call_id: call.id.clone(),
            requests,
        }
    }

    /// The completion status captured while the call ran, if any.
    #[cfg(test)]
    pub(crate) fn take_completion(&self, call_id: &ToolCallId) -> Option<SubagentStatus> {
        self.slot.invocation.take_completion(call_id)
    }

    /// Runs one piece of a bound call's work against the context serving it.
    async fn run(
        &self,
        ctx: &AskContext<'_, T>,
        invocation_id: &ToolCallId,
        work: SubagentWork,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        let Some(host) = ctx.subagent_host.as_deref() else {
            return Outcome::refused(invocation_id.as_str(), "host_unavailable", false);
        };
        let sink = self.slot.invocation.progress_sink(ctx, invocation_id);
        let progress = sink.as_ref().map(|sink| sink as &dyn ProgressSink);
        let (outcome, completion) = match &work {
            SubagentWork::Command(command) => host.execute(ctx, command, invocation_id, progress, trace_parent).await,
            SubagentWork::Request(request) => {
                host.execute_managed_request(ctx, request, invocation_id, progress, trace_parent)
                    .await
            }
        };
        if let Some(status) = completion {
            self.slot.invocation.note_completion(invocation_id, status);
        }
        outcome
    }

    /// Sends `work` to the executor serving `invocation_id` and waits for its
    /// outcome.
    async fn submit(
        &self,
        work: SubagentWork,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        let unavailable = || Outcome::refused(invocation_id.as_str(), "host_unavailable", false);
        if !self.slot.turn_bound.get() {
            return unavailable();
        }
        let Some(outcome) = self.slot.invocation.submit(invocation_id, work, trace_parent) else {
            return unavailable();
        };
        outcome.await.unwrap_or_else(|_| unavailable())
    }
}

#[async_trait(?Send)]
impl<T> SubagentProvider for AskSubagentProvider<T>
where
    T: HttpTransport + Clone + 'static,
{
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        self.submit(SubagentWork::Command(command.clone()), invocation_id, trace_parent)
            .await
    }

    async fn execute_request(
        &self,
        request: &trogonai_harness_subagent::model_contract::ModelRequest,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        self.submit(SubagentWork::Request(request.clone()), invocation_id, trace_parent)
            .await
    }
}

#[cfg(test)]
mod tests;
