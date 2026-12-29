//! The host's script sandbox, as the agent's [`ScriptSandbox`].
//!
//! The component cannot run a program itself: the engine is the host's. Each
//! run is a host resource the agent steps through, answering every request
//! the program pauses on under the turn's own policy. Cancelling the turn
//! cancels the run on the host, so a program never outlives the call that
//! started it.

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::{Either, select};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::script_sandbox::{
    PausedRun, PendingRequest, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest, ScriptSandbox,
    ScriptStartError, ScriptStep, ScriptStopError, SearchDetail, ToolAnswer, ToolRequest, ToolSearch,
};

use crate::bindings::trogonstack::trogonai::script_runs as wit;

/// Whether the host offers a sandbox to run programs in.
pub(crate) fn available() -> bool {
    wit::available()
}

/// Runs programs in the host's sandbox.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WitScriptSandbox;

#[async_trait]
impl ScriptSandbox for WitScriptSandbox {
    async fn start(
        &self,
        program: &str,
        limits: ScriptLimits,
        // `script-runs` carries no clock or seed, so the host that runs the
        // program chooses them; a run here is not replayable from its answers.
        _inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError> {
        if cancel.is_cancelled() {
            return Ok(ScriptStep::stopped(ScriptStopError::Cancelled));
        }
        let run = wit::start(program, limits_to_wit(limits)).map_err(start_error)?;
        Ok(step(run, None, cancel).await)
    }
}

/// A run paused on the host, waiting for the agent's answer.
///
/// Its deadline is the host's, and `script-runs` has no way to move it, so
/// nothing is excused here. What the agent would excuse is time spent on
/// commands, and a component has no process to run one in.
struct WitPausedRun {
    run: wit::Run,
    cancel: CancelToken,
}

#[async_trait]
impl PausedRun for WitPausedRun {
    async fn resume(self: Box<Self>, answer: ToolAnswer) -> ScriptStep {
        step(self.run, Some(answer_to_wit(answer)), self.cancel).await
    }
}

/// Moves `run` one step, unless the turn is cancelled first.
async fn step(run: wit::Run, answer: Option<wit::ToolAnswer>, cancel: CancelToken) -> ScriptStep {
    // An answer given after the cancel would let the program run on to its next
    // request, because the race below asks the host first.
    if cancel.is_cancelled() {
        run.cancel();
        return ScriptStep::stopped(ScriptStopError::Cancelled);
    }
    let next = {
        let moving = Box::pin(run.next(answer).fuse());
        let cancelled = Box::pin(cancel.cancelled().fuse());
        match select(moving, cancelled).await {
            Either::Left((next, _)) => Some(next),
            Either::Right(_) => None,
        }
    };
    let Some(next) = next else {
        run.cancel();
        return ScriptStep::stopped(ScriptStopError::Cancelled);
    };
    match next {
        Ok(wit::ScriptStep::Paused(request)) => ScriptStep::Paused(PendingRequest::new(
            request_from_wit(request),
            Box::new(WitPausedRun { run, cancel }),
        )),
        // The host bounds the console it sends, but the bound is this side's
        // to keep, so it is applied again here.
        Ok(wit::ScriptStep::Finished(finished)) => ScriptStep::Finished {
            result: finished.value,
            console: ScriptConsole::new(finished.console),
        },
        Ok(wit::ScriptStep::Stopped(stopped)) => ScriptStep::Stopped {
            stop: stop_from_wit(stopped.stop),
            console: ScriptConsole::new(stopped.console),
        },
        Err(wit::RunError::Abandoned) => ScriptStep::stopped(ScriptStopError::Cancelled),
        Err(wit::RunError::NotPaused) => {
            ScriptStep::stopped(ScriptStopError::Engine("the host lost track of the run".to_owned()))
        }
    }
}

fn limits_to_wit(limits: ScriptLimits) -> wit::ScriptLimits {
    wit::ScriptLimits {
        deadline_ms: u64::try_from(limits.deadline().as_millis()).unwrap_or(u64::MAX),
        fuel: limits.fuel(),
        memory_bytes: u64::try_from(limits.memory_bytes()).unwrap_or(u64::MAX),
    }
}

fn start_error(error: wit::StartError) -> ScriptStartError {
    match error {
        wit::StartError::Unavailable(reason) | wit::StartError::InvalidLimits(reason) => {
            ScriptStartError::Unavailable(reason)
        }
    }
}

fn answer_to_wit(answer: ToolAnswer) -> wit::ToolAnswer {
    match answer {
        ToolAnswer::Value(value) => wit::ToolAnswer::Value(value),
        ToolAnswer::Refused(reason) => wit::ToolAnswer::Refused(reason),
    }
}

fn request_from_wit(request: wit::ScriptRequest) -> ScriptRequest {
    match request {
        wit::ScriptRequest::CallTool(call) => ScriptRequest::CallTool(ToolRequest::new(call.name, call.arguments_json)),
        wit::ScriptRequest::ListServers => ScriptRequest::ListServers,
        wit::ScriptRequest::SearchTools(search) => ScriptRequest::SearchTools(ToolSearch {
            query: search.query,
            server: search.server,
            limit: search.limit,
            detail: match search.detail {
                wit::SearchDetail::Name => SearchDetail::Name,
                wit::SearchDetail::Description => SearchDetail::Description,
                wit::SearchDetail::Schema => SearchDetail::Schema,
            },
        }),
        wit::ScriptRequest::DescribeTool(name) => ScriptRequest::DescribeTool(name),
    }
}

fn stop_from_wit(stop: wit::ScriptStop) -> ScriptStopError {
    match stop {
        wit::ScriptStop::Threw(message) => ScriptStopError::Threw(message),
        wit::ScriptStop::OutOfFuel => ScriptStopError::OutOfFuel,
        wit::ScriptStop::OutOfMemory => ScriptStopError::OutOfMemory,
        wit::ScriptStop::DeadlineExceeded => ScriptStopError::DeadlineExceeded,
        wit::ScriptStop::Cancelled => ScriptStopError::Cancelled,
        wit::ScriptStop::InvalidResult => ScriptStopError::InvalidResult,
        wit::ScriptStop::Engine(message) => ScriptStopError::Engine(message),
    }
}

#[cfg(test)]
mod tests;
