//! Running a guest's code-mode programs in a sandbox the host owns.
//!
//! The guest agent hands the host a program and then answers each request the
//! program pauses on. The host only runs the program: it never calls a tool or
//! reads the catalogue for it, so everything the program reaches still goes
//! through the guest's own policy.
//!
//! Runs live behind a shared handle rather than in the store, because a run is
//! awaited outside the store and its next pause has to be put back afterwards.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::script_sandbox::{
    PendingRequest, ScriptInputs, ScriptLimits, ScriptRequest, ScriptSandbox, ScriptStartError, ScriptStep,
    ScriptStopError, SearchDetail, ToolAnswer,
};

use crate::core::trogonstack::trogonai::script_runs as wit;

/// The runs one guest has open, and the sandbox they run in.
#[derive(Clone, Default)]
pub(crate) struct ScriptRuns {
    inner: Arc<Mutex<Runs>>,
}

#[derive(Default)]
struct Runs {
    sandbox: Option<Arc<dyn ScriptSandbox>>,
    cap: ScriptLimits,
    next: u32,
    open: BTreeMap<u32, Run>,
}

/// One program, from the guest's `start` until it drops the handle.
struct Run {
    cancel: CancelToken,
    state: RunState,
}

enum RunState {
    /// Started but not yet run to its first step.
    Ready { program: String, limits: ScriptLimits },
    /// Waiting for the guest's answer to this request.
    Paused(PendingRequest),
    /// A `next` call holds it.
    Running,
    /// It returned, stopped or was cancelled; nothing more can happen.
    Done,
}

/// What one `next` call goes on to do once it has let go of the runs.
enum Work {
    Start {
        sandbox: Arc<dyn ScriptSandbox>,
        program: String,
        limits: ScriptLimits,
    },
    Answer(PendingRequest, ToolAnswer),
}

impl ScriptRuns {
    /// Runs programs in `sandbox`, never under looser limits than `cap`.
    pub(crate) fn install(&self, sandbox: Arc<dyn ScriptSandbox>, cap: ScriptLimits) {
        let mut runs = self.lock();
        runs.sandbox = Some(sandbox);
        runs.cap = cap;
    }

    /// Whether this host can run programs at all.
    pub(crate) fn available(&self) -> bool {
        self.lock().sandbox.is_some()
    }

    /// Opens a run of `program`, without running it yet.
    ///
    /// The guest's limits are only ever lowered to the host's: a guest that
    /// asked for more memory or fuel than the host allows gets the host's.
    pub(crate) fn start(&self, program: String, limits: &wit::ScriptLimits) -> Result<u32, wit::StartError> {
        let mut runs = self.lock();
        if runs.sandbox.is_none() {
            return Err(wit::StartError::Unavailable(
                "this host has no script sandbox".to_owned(),
            ));
        }
        let limits = clamped(limits, runs.cap)?;
        runs.next = runs.next.wrapping_add(1);
        let rep = runs.next;
        runs.open.insert(
            rep,
            Run {
                cancel: CancelToken::new(),
                state: RunState::Ready { program, limits },
            },
        );
        Ok(rep)
    }

    /// Runs `rep` to its next step, answering its pause with `answer`.
    ///
    /// The run is taken out while it runs, so a second `next` on the same run
    /// is refused rather than answered twice. Dropping the returned future
    /// cancels the run.
    pub(crate) fn next(
        self,
        rep: u32,
        answer: Option<wit::ToolAnswer>,
    ) -> impl Future<Output = Result<wit::ScriptStep, wit::RunError>> + Send + 'static {
        let taken = self.take(rep, answer.map(answer_from_wit));
        let runs = self;
        async move {
            let (work, cancel) = taken?;
            let cancelled_if_dropped = CancelOnDrop(Some(cancel.clone()));
            let step = match work {
                Work::Start {
                    sandbox,
                    program,
                    limits,
                } => {
                    // `script-runs` gives this host no clock or seed for the
                    // run, so it picks them: now, and a seed from the program.
                    let inputs = ScriptInputs::derived(std::time::SystemTime::now(), &program);
                    match sandbox.start(&program, limits, inputs, cancel).await {
                        Ok(step) => step,
                        Err(ScriptStartError::Unavailable(reason)) => {
                            ScriptStep::stopped(ScriptStopError::Engine(reason))
                        }
                    }
                }
                Work::Answer(pending, answer) => pending.answer(answer).await,
            };
            cancelled_if_dropped.disarm();
            runs.settle(rep, step)
        }
    }

    /// Stops `rep` where it is. Its handle stays open until the guest drops it.
    pub(crate) fn cancel(&self, rep: u32) {
        if let Some(run) = self.lock().open.get_mut(&rep) {
            run.cancel.cancel();
            run.state = RunState::Done;
        }
    }

    /// Forgets `rep`, cancelling it if it is still going.
    pub(crate) fn close(&self, rep: u32) {
        if let Some(run) = self.lock().open.remove(&rep) {
            run.cancel.cancel();
        }
    }

    fn take(&self, rep: u32, answer: Option<ToolAnswer>) -> Result<(Work, CancelToken), wit::RunError> {
        let mut runs = self.lock();
        let sandbox = runs.sandbox.clone();
        let run = runs.open.get_mut(&rep).ok_or(wit::RunError::Abandoned)?;
        let work = match (std::mem::replace(&mut run.state, RunState::Running), answer) {
            (RunState::Ready { program, limits }, None) => Work::Start {
                sandbox: sandbox.ok_or(wit::RunError::Abandoned)?,
                program,
                limits,
            },
            (RunState::Paused(pending), Some(answer)) => Work::Answer(pending, answer),
            (RunState::Done, _) => {
                run.state = RunState::Done;
                return Err(wit::RunError::Abandoned);
            }
            (state, _) => {
                run.state = state;
                return Err(wit::RunError::NotPaused);
            }
        };
        Ok((work, run.cancel.clone()))
    }

    /// Puts a run back after a step, and tells the guest what it was.
    fn settle(&self, rep: u32, step: ScriptStep) -> Result<wit::ScriptStep, wit::RunError> {
        let mut runs = self.lock();
        // A run the guest dropped while it ran has nobody to answer it, so its
        // pause is dropped here, which abandons it.
        let run = runs.open.get_mut(&rep).ok_or(wit::RunError::Abandoned)?;
        Ok(match step {
            ScriptStep::Paused(pending) => {
                let request = request_to_wit(pending.request());
                run.state = RunState::Paused(pending);
                wit::ScriptStep::Paused(request)
            }
            ScriptStep::Finished { result, console } => {
                run.state = RunState::Done;
                wit::ScriptStep::Finished(wit::ScriptFinished {
                    value: result,
                    console: console.as_str().to_owned(),
                })
            }
            ScriptStep::Stopped { stop, console } => {
                run.state = RunState::Done;
                wit::ScriptStep::Stopped(wit::ScriptStopped {
                    stop: stop_to_wit(stop),
                    console: console.as_str().to_owned(),
                })
            }
            // `script-runs` answers one request at a time and this service
            // never defers one, so a run cannot be waiting on a deferred call.
            // Dropping the step abandons the run rather than leaving the guest
            // with a pause it has no request for.
            ScriptStep::Waiting(_) => {
                run.state = RunState::Done;
                wit::ScriptStep::Stopped(wit::ScriptStopped {
                    stop: wit::ScriptStop::Engine("the sandbox waited on a call this host never deferred".to_owned()),
                    console: String::new(),
                })
            }
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Runs> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Cancels a run whose `next` was dropped before it finished.
struct CancelOnDrop(Option<CancelToken>);

impl CancelOnDrop {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel.cancel();
        }
    }
}

/// The guest's limits, each lowered to the host's.
fn clamped(limits: &wit::ScriptLimits, cap: ScriptLimits) -> Result<ScriptLimits, wit::StartError> {
    let memory = usize::try_from(limits.memory_bytes).unwrap_or(usize::MAX);
    ScriptLimits::new(
        Duration::from_millis(limits.deadline_ms).min(cap.deadline()),
        limits.fuel.min(cap.fuel()),
        memory.min(cap.memory_bytes()),
    )
    .map_err(|zero| wit::StartError::InvalidLimits(zero.to_string()))
}

fn answer_from_wit(answer: wit::ToolAnswer) -> ToolAnswer {
    match answer {
        wit::ToolAnswer::Value(value) => ToolAnswer::Value(value),
        wit::ToolAnswer::Refused(reason) => ToolAnswer::Refused(reason),
    }
}

fn request_to_wit(request: &ScriptRequest) -> wit::ScriptRequest {
    match request {
        ScriptRequest::CallTool(call) => wit::ScriptRequest::CallTool(wit::ToolRequest {
            name: call.name().to_owned(),
            arguments_json: call.arguments_json().to_owned(),
        }),
        ScriptRequest::ListServers => wit::ScriptRequest::ListServers,
        ScriptRequest::SearchTools(search) => wit::ScriptRequest::SearchTools(wit::ToolSearch {
            query: search.query.clone(),
            server: search.server.clone(),
            limit: search.limit,
            detail: match search.detail {
                SearchDetail::Name => wit::SearchDetail::Name,
                SearchDetail::Description => wit::SearchDetail::Description,
                SearchDetail::Schema => wit::SearchDetail::Schema,
            },
        }),
        ScriptRequest::DescribeTool(name) => wit::ScriptRequest::DescribeTool(name.clone()),
    }
}

fn stop_to_wit(stop: ScriptStopError) -> wit::ScriptStop {
    match stop {
        ScriptStopError::Threw(message) => wit::ScriptStop::Threw(message),
        ScriptStopError::OutOfFuel => wit::ScriptStop::OutOfFuel,
        ScriptStopError::OutOfMemory => wit::ScriptStop::OutOfMemory,
        ScriptStopError::DeadlineExceeded => wit::ScriptStop::DeadlineExceeded,
        ScriptStopError::Cancelled => wit::ScriptStop::Cancelled,
        ScriptStopError::InvalidResult => wit::ScriptStop::InvalidResult,
        ScriptStopError::Engine(message) => wit::ScriptStop::Engine(message),
    }
}

#[cfg(test)]
mod tests;
