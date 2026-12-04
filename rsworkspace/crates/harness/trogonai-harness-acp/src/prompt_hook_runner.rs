//! Running a session's prompt hooks at steering boundaries and on wake.
//!
//! [`PromptHookBoundary`] is the steering source a turn reads when the session
//! configured prompt hooks: before each model call and before the turn
//! closes it calls the hooks for that point and queues new context as
//! steering, which the boundary that follows hands to the model.

use std::rc::Rc;
use std::time::Duration;

use futures_util::future::{Either, LocalBoxFuture, select};
use thiserror::Error;
use trogonai_harness_agent::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use trogonai_harness_agent::steering_guidance::{ModelCallInterrupt, SteeringBoundarySource};
use trogonai_harness_contracts::OperationId;
use trogonai_harness_host::{Clock, Timer, Tracer, trace_log};

use crate::prompt_hooks::{HookPoint, HookToolResult, HookVariables, PromptHooks, map_result, render_arguments};
use crate::steering::{SessionSteering, SessionSteeringBoundary, SteerAdmission};

mod constants;
use constants::HOOK_OPERATION;
pub use constants::TRACE_SCOPE;

/// Why one hook call produced no result.
#[derive(Debug, Error)]
pub enum HookCallError {
    /// The session's MCP servers publish no such tool.
    #[error("no MCP tool {tool} on server {server}")]
    NoSuchTool {
        /// The configured server.
        server: String,
        /// The configured tool.
        tool: String,
    },
    /// The call did not complete.
    #[error("call failed: {0}")]
    Failed(String),
    /// The tool answered with an error result.
    #[error("the tool reported an error")]
    ToolError,
    /// The call took longer than the hook's timeout.
    #[error("timed out after {0:?}")]
    TimedOut(Duration),
}

/// Calls one MCP tool for the host, outside the model's reach.
pub trait HookToolCaller {
    /// Calls `tool` on `server` with the JSON `arguments`.
    fn call_hook_tool<'call>(
        &'call self,
        server: &'call str,
        tool: &'call str,
        arguments: String,
    ) -> LocalBoxFuture<'call, Result<HookToolResult, HookCallError>>;
}

/// Everything one round of hook calls needs.
pub struct HookRun<'run> {
    /// The session's hooks and what they delivered before.
    pub hooks: Rc<PromptHooks>,
    /// Who carries the call to the MCP server.
    pub caller: &'run dyn HookToolCaller,
    /// What bounds each call.
    pub timer: &'run dyn Timer,
    /// What times each call for the trace.
    pub clock: &'run dyn Clock,
    /// Where calls are recorded.
    pub tracer: &'run Tracer,
    /// The ACP session the hooks belong to.
    pub session_id: &'run str,
}

impl HookRun<'_> {
    /// Calls every hook configured at `point`, in order, and returns the
    /// context none of them delivered before.
    ///
    /// A call that fails, times out or maps to nothing is traced and skipped.
    pub async fn run(&self, turn_id: Option<u64>, point: HookPoint) -> Vec<String> {
        let mut found = Vec::new();
        for (index, hook) in self.hooks.at(point) {
            let prompt_id = self.hooks.next_prompt_id(turn_id, point);
            let arguments = render_arguments(
                &hook.arguments,
                &HookVariables {
                    session_id: self.session_id,
                    turn_id,
                    prompt_id: &prompt_id,
                    point,
                },
            );
            let started = self.clock.elapsed();
            let call = self
                .caller
                .call_hook_tool(&hook.server, &hook.tool, arguments.to_string());
            let outcome = match select(call, self.timer.sleep(hook.timeout)).await {
                Either::Left((outcome, _)) => outcome,
                Either::Right(_) => Err(HookCallError::TimedOut(hook.timeout)),
            };
            let millis = self.clock.elapsed().saturating_sub(started).as_millis();
            let mapped = match outcome {
                Ok(result) => map_result(hook, &result),
                Err(error) => {
                    trace_log!(
                        self.tracer,
                        TRACE_SCOPE,
                        "{}/{} at {} failed after {millis}ms: {error}",
                        hook.server,
                        hook.tool,
                        point.name()
                    );
                    continue;
                }
            };
            let verdict = match &mapped {
                None => "empty",
                Some(context) if self.hooks.first_delivery(index, context) => {
                    found.push(context.text.clone());
                    "delivered"
                }
                Some(_) => "already delivered",
            };
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "{}/{} at {} took {millis}ms: {verdict}",
                hook.server,
                hook.tool,
                point.name()
            );
        }
        found
    }
}

/// The steering source of every turn; with a [`HookRun`] its boundaries
/// first gather context from the session's prompt hooks.
pub struct PromptHookBoundary<'run> {
    steering: SessionSteering,
    boundary: SessionSteeringBoundary,
    run: Option<HookRun<'run>>,
    model_boundaries: u32,
    admitted: u32,
}

impl<'run> PromptHookBoundary<'run> {
    /// Wraps `steering` so its boundaries first run `run`'s hooks, if any.
    #[must_use]
    pub fn new(steering: &SessionSteering, run: Option<HookRun<'run>>) -> Self {
        Self {
            boundary: steering.boundary_source(),
            steering: steering.clone(),
            run,
            model_boundaries: 0,
            admitted: 0,
        }
    }

    fn point(&mut self, kind: SteeringBoundaryKind) -> Option<HookPoint> {
        match kind {
            SteeringBoundaryKind::Model => {
                self.model_boundaries = self.model_boundaries.saturating_add(1);
                Some(if self.model_boundaries == 1 {
                    HookPoint::TurnStart
                } else {
                    HookPoint::ToolResult
                })
            }
            SteeringBoundaryKind::Finalizing => Some(HookPoint::Stop),
            SteeringBoundaryKind::Cancelled => None,
        }
    }

    async fn gather(&mut self, turn_id: u64, point: HookPoint) {
        let Some(run) = &self.run else {
            return;
        };
        let (hooks, tracer) = (Rc::clone(&run.hooks), run.tracer);
        let mut found = if point == HookPoint::TurnStart {
            hooks.take_held()
        } else {
            Vec::new()
        };
        if point == HookPoint::Stop && hooks.stop_continued(turn_id) {
            return;
        }
        found.extend(run.run(Some(turn_id), point).await);
        if found.is_empty() {
            return;
        }
        if point == HookPoint::Stop {
            hooks.mark_stop_continued(turn_id);
        }
        for text in found {
            self.admit(tracer, turn_id, text);
        }
    }

    fn admit(&mut self, tracer: &Tracer, turn_id: u64, text: String) {
        self.admitted = self.admitted.saturating_add(1);
        let (Ok(operation), Ok(message)) = (
            OperationId::new(HOOK_OPERATION),
            OperationId::new(format!("{HOOK_OPERATION}.{turn_id}.{}", self.admitted)),
        ) else {
            return;
        };
        let admission = self.steering.admit(
            operation,
            message,
            trogonai_harness_agent::runtime_execution_memory::hook_context_message(&text),
        );
        if !matches!(admission, SteerAdmission::Queued { .. }) {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "hook context for turn {turn_id} not queued: {admission:?}"
            );
        }
    }
}

impl SteeringBoundarySource for PromptHookBoundary<'_> {
    fn take_steering_boundary(&mut self, turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        self.boundary.take_steering_boundary(turn_id, kind)
    }

    fn prepare_steering_boundary(&mut self, turn_id: u64, kind: SteeringBoundaryKind) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            if self.run.is_some()
                && let Some(point) = self.point(kind)
            {
                self.gather(turn_id, point).await;
            }
        })
    }

    fn open_model_call(&mut self, turn_id: u64) -> Option<ModelCallInterrupt> {
        self.boundary.open_model_call(turn_id)
    }

    fn tool_call_announced(&mut self) {
        self.boundary.tool_call_announced();
    }

    fn close_model_call(&mut self) {
        self.boundary.close_model_call();
    }
}

/// What a `_libtrogonai/wake` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeOutcome {
    /// A turn is running; its own boundaries pull new context.
    Running,
    /// The hooks returned nothing new.
    Empty,
    /// New context is held for the next turn; the client should start one.
    Pending,
}

impl WakeOutcome {
    /// The name the outcome goes by on the wire.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Empty => "empty",
            Self::Pending => "pending",
        }
    }
}

/// Runs the wake hooks of an idle session and holds what they find for the
/// session's next turn.
pub async fn wake(run: &HookRun<'_>) -> WakeOutcome {
    hold_wake_context(run).await;
    if run.hooks.has_held() {
        WakeOutcome::Pending
    } else {
        WakeOutcome::Empty
    }
}

/// Runs the wake hooks of an idle session and holds what they find for the
/// session's next turn; `true` when they found context no earlier call had.
///
/// The host's own idle wake uses this to tell the client once per arrival,
/// where `_libtrogonai/wake` answers whether anything is held at all.
pub async fn hold_wake_context(run: &HookRun<'_>) -> bool {
    let found = run.run(None, HookPoint::Wake).await;
    let arrived = !found.is_empty();
    for text in found {
        run.hooks.hold(text);
    }
    arrived
}

#[cfg(test)]
mod tests;
