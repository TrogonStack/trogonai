//! A script sandbox that plays a fixed list of steps instead of running code.
//!
//! Core tests need to drive the code-mode loop through the real dispatcher
//! without an engine. This sandbox ignores the program text and walks its
//! actions in order, so a test states exactly which calls a program
//! makes and sees exactly which answers came back.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::script_sandbox::{
    DeferrableRun, Deferred, PausedRun, PendingRequest, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest,
    ScriptSandbox, ScriptStartError, ScriptStep, ScriptStopError, ToolAnswer, ToolRequest, WaitingOn, WaitingRun,
};

/// One thing a scripted program does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptedAction {
    /// Asks for a tool call and waits for its answer.
    Call(ToolRequest),
    /// Asks the core anything else, such as a catalogue search, and waits
    /// for its answer.
    Ask(ScriptRequest),
    /// Asks for every one of these calls before waiting for any answer, as
    /// `Promise.all` over tool calls does. Each pause may be deferred; the
    /// answers are kept in the order the calls were asked.
    Concurrently(Vec<ToolRequest>),
    /// Asks for every one of these calls and goes on with the first answer, as
    /// `Promise.race` over tool calls does, never reading the others.
    Race(Vec<ToolRequest>),
    /// Returns every answer it received, as a JSON array of
    /// `{"value": ...}` and `{"refused": "..."}` objects.
    ReturnAnswers,
    /// Returns this JSON.
    Return(String),
    /// Returns the inputs the run was started with, as
    /// `{"startedAtMs": <number>, "seed": "<decimal>"}`. The seed is a string
    /// because a JSON number cannot hold every `u64`.
    ReturnInputs,
    /// Ends this way.
    Stop(ScriptStopError),
    /// Writes this text to `console`, as `console.log` does with a line.
    /// The run keeps going.
    Print(String),
}

/// A sandbox whose programs follow a fixed list of actions.
#[derive(Clone, Default)]
pub struct ScriptedSandbox {
    actions: Vec<ScriptedAction>,
    clock: Option<Arc<dyn Clock>>,
}

impl std::fmt::Debug for ScriptedSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedSandbox")
            .field("actions", &self.actions)
            .field("timed", &self.clock.is_some())
            .finish()
    }
}

impl ScriptedSandbox {
    /// A sandbox whose every run performs `actions` in order.
    #[must_use]
    pub fn new(actions: Vec<ScriptedAction>) -> Self {
        Self { actions, clock: None }
    }

    /// The same sandbox, holding each run to its deadline by `clock`. Without
    /// one a run has all the time there is.
    #[must_use]
    pub fn timed_by(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }
}

#[async_trait]
impl ScriptSandbox for ScriptedSandbox {
    async fn start(
        &self,
        _program: &str,
        limits: ScriptLimits,
        inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError> {
        let run = ScriptedRun {
            actions: self.actions.iter().cloned().collect(),
            answers: Vec::new(),
            inputs,
            cancel,
            group: None,
            console: String::new(),
            deadline: self
                .clock
                .as_ref()
                .map(|clock| (Arc::clone(clock), clock.elapsed() + limits.deadline())),
        };
        Ok(run.advance())
    }
}

struct ScriptedRun {
    actions: VecDeque<ScriptedAction>,
    answers: Vec<ToolAnswer>,
    inputs: ScriptInputs,
    cancel: CancelToken,
    group: Option<Group>,
    /// What [`ScriptedAction::Print`] wrote so far.
    console: String,
    /// When the run's time is up, on the clock that says so.
    deadline: Option<(Arc<dyn Clock>, Duration)>,
}

/// The calls of one [`ScriptedAction::Concurrently`] while they are open.
struct Group {
    /// Calls not asked yet.
    unasked: VecDeque<ToolRequest>,
    /// One answer per call, in the order they were asked.
    slots: Vec<Option<ToolAnswer>>,
    /// The slot of the call the run is paused on right now.
    asking: Option<usize>,
    /// Which slot each deferred request fills.
    deferred: HashMap<u64, usize>,
    /// Whether one answer is enough to go on.
    first_wins: bool,
}

impl ScriptedRun {
    fn advance(mut self) -> ScriptStep {
        if self.cancel.is_cancelled() {
            return ScriptStep::stopped(ScriptStopError::Cancelled);
        }
        if self.deadline.as_ref().is_some_and(|(clock, at)| clock.elapsed() >= *at) {
            return ScriptStep::stopped(ScriptStopError::DeadlineExceeded);
        }
        if let Some(group) = self.group.as_mut() {
            if let Some(request) = group.unasked.pop_front() {
                group.asking = Some(group.slots.len());
                group.slots.push(None);
                return ScriptStep::Paused(PendingRequest::deferrable(
                    ScriptRequest::CallTool(request),
                    Box::new(self),
                ));
            }
            let won = group.first_wins && group.slots.iter().any(Option::is_some);
            if !won && !group.deferred.is_empty() {
                return ScriptStep::Waiting(WaitingRun::new(Box::new(self)));
            }
            let finished = self.group.take().map(|group| group.slots).unwrap_or_default();
            self.answers.extend(finished.into_iter().flatten());
        }
        match self.actions.pop_front() {
            Some(ScriptedAction::Call(request)) => self.pause(ScriptRequest::CallTool(request)),
            Some(ScriptedAction::Ask(request)) => self.pause(request),
            Some(ScriptedAction::Concurrently(requests)) => self.open(requests, false),
            Some(ScriptedAction::Race(requests)) => self.open(requests, true),
            Some(ScriptedAction::Print(text)) => {
                self.console.push_str(&text);
                self.console.push('\n');
                self.advance()
            }
            Some(ScriptedAction::ReturnAnswers) => {
                let result = answers_json(&self.answers);
                self.finish(result)
            }
            Some(ScriptedAction::Return(json)) => self.finish(json),
            Some(ScriptedAction::ReturnInputs) => {
                let result = inputs_json(self.inputs);
                self.finish(result)
            }
            Some(ScriptedAction::Stop(stop)) => ScriptStep::Stopped {
                stop,
                console: ScriptConsole::new(self.console),
            },
            // A program that runs off the end of its actions returns nothing,
            // as a JavaScript function without a return statement does.
            None => self.finish("null".to_owned()),
        }
    }

    fn open(mut self, requests: Vec<ToolRequest>, first_wins: bool) -> ScriptStep {
        self.group = Some(Group {
            unasked: requests.into(),
            slots: Vec::new(),
            asking: None,
            deferred: HashMap::new(),
            first_wins,
        });
        self.advance()
    }

    fn finish(self, result: String) -> ScriptStep {
        ScriptStep::Finished {
            result,
            console: ScriptConsole::new(self.console),
        }
    }
}

impl ScriptedRun {
    fn extend(&mut self, by: Duration) {
        if let Some((_, at)) = &mut self.deadline {
            *at += by;
        }
    }

    fn pause(self, request: ScriptRequest) -> ScriptStep {
        ScriptStep::Paused(PendingRequest::new(request, Box::new(self)))
    }
}

#[async_trait]
impl PausedRun for ScriptedRun {
    fn extend_deadline(&mut self, by: Duration) {
        self.extend(by);
    }

    async fn resume(mut self: Box<Self>, answer: ToolAnswer) -> ScriptStep {
        match self
            .group
            .as_mut()
            .and_then(|group| group.asking.take().map(|slot| (group, slot)))
        {
            Some((group, slot)) => group.slots[slot] = Some(answer),
            None => self.answers.push(answer),
        }
        self.advance()
    }
}

#[async_trait]
impl DeferrableRun for ScriptedRun {
    async fn defer(mut self: Box<Self>) -> (Deferred, ScriptStep) {
        let slot = self
            .group
            .as_mut()
            .and_then(|group| group.asking.take().map(|slot| (group, slot)));
        let Some((group, slot)) = slot else {
            // Only a concurrent call is ever offered as deferrable.
            unreachable!("a scripted run deferred a call it was not asking");
        };
        let id = u64::try_from(slot).unwrap_or(u64::MAX);
        group.deferred.insert(id, slot);
        (Deferred::new(id), self.advance())
    }
}

#[async_trait]
impl WaitingOn for ScriptedRun {
    fn extend_deadline(&mut self, by: Duration) {
        self.extend(by);
    }

    async fn answer(mut self: Box<Self>, deferred: Deferred, answer: ToolAnswer) -> ScriptStep {
        let slot = self
            .group
            .as_mut()
            .and_then(|group| group.deferred.remove(&deferred.id()).map(|slot| (group, slot)));
        let Some((group, slot)) = slot else {
            return ScriptStep::stopped(ScriptStopError::Engine(
                "an answer arrived for a request this run never deferred".to_owned(),
            ));
        };
        group.slots[slot] = Some(answer);
        self.advance()
    }
}

/// The shape `ReturnInputs` hands back; field order is output order.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct InputsPayload {
    started_at_ms: u64,
    seed: String,
}

/// One entry of the array `ReturnAnswers` hands back.
#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum AnswerPayload<'a> {
    Value(serde_json::Value),
    Refused(&'a str),
}

#[expect(
    clippy::expect_used,
    reason = "serializing strings, numbers and JSON values into a string cannot fail"
)]
fn inputs_json(inputs: ScriptInputs) -> String {
    let started_at_ms = inputs
        .started_at()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let payload = InputsPayload {
        started_at_ms: u64::try_from(started_at_ms).unwrap_or(u64::MAX),
        seed: inputs.seed().to_string(),
    };
    serde_json::to_string(&payload).expect("a struct of plain fields serializes")
}

#[expect(
    clippy::expect_used,
    reason = "serializing strings, numbers and JSON values into a string cannot fail"
)]
fn answers_json(answers: &[ToolAnswer]) -> String {
    let items: Vec<AnswerPayload<'_>> = answers
        .iter()
        .map(|answer| match answer {
            ToolAnswer::Value(json) => AnswerPayload::Value(
                serde_json::from_str::<serde_json::Value>(json)
                    .unwrap_or_else(|_| serde_json::Value::String(json.clone())),
            ),
            ToolAnswer::Refused(message) => AnswerPayload::Refused(message),
        })
        .collect();
    serde_json::to_string(&items).expect("answer payloads serialize")
}

#[cfg(test)]
mod tests;
