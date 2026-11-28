//! A script sandbox that plays a fixed list of steps instead of running code.
//!
//! Core tests need to drive the code-mode loop through the real dispatcher
//! without an engine. This sandbox ignores the program text and walks its
//! actions in order, so a test states exactly which calls a program
//! makes and sees exactly which answers came back.

use std::collections::{HashMap, VecDeque};

use async_trait::async_trait;

use crate::cancel::CancelToken;
use crate::script_sandbox::{
    DeferrableRun, Deferred, PausedRun, PendingRequest, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest,
    ScriptSandbox, ScriptStartError, ScriptStep, ScriptStop, ToolAnswer, ToolRequest, WaitingOn, WaitingRun,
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
    Stop(ScriptStop),
    /// Writes this text to `console`, as `console.log` does with a line.
    /// The run keeps going.
    Print(String),
}

/// A sandbox whose programs follow a fixed list of actions.
#[derive(Clone, Debug, Default)]
pub struct ScriptedSandbox {
    actions: Vec<ScriptedAction>,
}

impl ScriptedSandbox {
    /// A sandbox whose every run performs `actions` in order.
    #[must_use]
    pub fn new(actions: Vec<ScriptedAction>) -> Self {
        Self { actions }
    }
}

#[async_trait]
impl ScriptSandbox for ScriptedSandbox {
    async fn start(
        &self,
        _program: &str,
        _limits: ScriptLimits,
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
}

impl ScriptedRun {
    fn advance(mut self) -> ScriptStep {
        if self.cancel.is_cancelled() {
            return ScriptStep::stopped(ScriptStop::Cancelled);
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
            if !group.deferred.is_empty() {
                return ScriptStep::Waiting(WaitingRun::new(Box::new(self)));
            }
            let finished = self.group.take().map(|group| group.slots).unwrap_or_default();
            self.answers.extend(finished.into_iter().flatten());
        }
        match self.actions.pop_front() {
            Some(ScriptedAction::Call(request)) => self.pause(ScriptRequest::CallTool(request)),
            Some(ScriptedAction::Ask(request)) => self.pause(request),
            Some(ScriptedAction::Concurrently(requests)) => {
                self.group = Some(Group {
                    unasked: requests.into(),
                    slots: Vec::new(),
                    asking: None,
                    deferred: HashMap::new(),
                });
                self.advance()
            }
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

    fn finish(self, result: String) -> ScriptStep {
        ScriptStep::Finished {
            result,
            console: ScriptConsole::new(self.console),
        }
    }
}

impl ScriptedRun {
    fn pause(self, request: ScriptRequest) -> ScriptStep {
        ScriptStep::Paused(PendingRequest::new(request, Box::new(self)))
    }
}

#[async_trait]
impl PausedRun for ScriptedRun {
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
    async fn answer(mut self: Box<Self>, deferred: Deferred, answer: ToolAnswer) -> ScriptStep {
        let slot = self
            .group
            .as_mut()
            .and_then(|group| group.deferred.remove(&deferred.id()).map(|slot| (group, slot)));
        let Some((group, slot)) = slot else {
            return ScriptStep::stopped(ScriptStop::Engine(
                "an answer arrived for a request this run never deferred".to_owned(),
            ));
        };
        group.slots[slot] = Some(answer);
        self.advance()
    }
}

fn inputs_json(inputs: ScriptInputs) -> String {
    let started_at_ms = inputs
        .started_at()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    serde_json::json!({
        "startedAtMs": u64::try_from(started_at_ms).unwrap_or(u64::MAX),
        "seed": inputs.seed().to_string(),
    })
    .to_string()
}

fn answers_json(answers: &[ToolAnswer]) -> String {
    let items: Vec<serde_json::Value> = answers
        .iter()
        .map(|answer| match answer {
            ToolAnswer::Value(json) => serde_json::json!({
                "value": serde_json::from_str::<serde_json::Value>(json)
                    .unwrap_or_else(|_| serde_json::Value::String(json.clone())),
            }),
            ToolAnswer::Refused(message) => serde_json::json!({ "refused": message }),
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> ScriptInputs {
        ScriptInputs::new(std::time::UNIX_EPOCH, 7)
    }

    #[test]
    fn a_scripted_program_pauses_on_each_call_and_returns_the_answers_it_got() {
        let sandbox = ScriptedSandbox::new(vec![
            ScriptedAction::Call(ToolRequest::new("mcp__docs__search", r#"{"q":"a"}"#)),
            ScriptedAction::Call(ToolRequest::new("mcp__docs__get", r#"{"id":1}"#)),
            ScriptedAction::ReturnAnswers,
        ]);
        let step = futures_executor::block_on(sandbox.start(
            "return 1",
            ScriptLimits::default(),
            inputs(),
            CancelToken::new(),
        ))
        .expect("started");
        let ScriptStep::Paused(first) = step else {
            panic!("expected the first call");
        };
        assert_eq!(
            first.request(),
            &ScriptRequest::CallTool(ToolRequest::new("mcp__docs__search", r#"{"q":"a"}"#))
        );
        let step = futures_executor::block_on(first.answer(ToolAnswer::Value("[1,2]".into())));
        let ScriptStep::Paused(second) = step else {
            panic!("expected the second call");
        };
        let step = futures_executor::block_on(second.answer(ToolAnswer::Refused("denied".into())));
        let ScriptStep::Finished { result: json, .. } = step else {
            panic!("expected a result");
        };
        assert_eq!(json, r#"[{"value":[1,2]},{"refused":"denied"}]"#);
    }

    #[test]
    fn a_cancelled_run_stops_at_its_next_pause() {
        let cancel = CancelToken::new();
        let sandbox = ScriptedSandbox::new(vec![
            ScriptedAction::Call(ToolRequest::new("mcp__docs__search", "{}")),
            ScriptedAction::ReturnAnswers,
        ]);
        let step = futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), cancel.clone()))
            .expect("started");
        let ScriptStep::Paused(pending) = step else {
            panic!("expected a call");
        };
        cancel.cancel();
        let step = futures_executor::block_on(pending.answer(ToolAnswer::Value("1".into())));
        assert!(matches!(
            step,
            ScriptStep::Stopped {
                stop: ScriptStop::Cancelled,
                ..
            }
        ));
    }

    #[test]
    fn concurrent_calls_can_be_deferred_and_answered_out_of_order() {
        let sandbox = ScriptedSandbox::new(vec![
            ScriptedAction::Concurrently(vec![
                ToolRequest::new("mcp__docs__a", "{}"),
                ToolRequest::new("mcp__docs__b", "{}"),
            ]),
            ScriptedAction::ReturnAnswers,
        ]);
        let step =
            futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), CancelToken::new()))
                .expect("started");
        let ScriptStep::Paused(first) = step else {
            panic!("expected the first call");
        };
        assert!(first.can_defer());
        let (a, step) = futures_executor::block_on(first.defer()).expect("deferrable");
        let ScriptStep::Paused(second) = step else {
            panic!("expected the second call before any answer");
        };
        let (b, step) = futures_executor::block_on(second.defer()).expect("deferrable");
        let ScriptStep::Waiting(waiting) = step else {
            panic!("expected the run to wait on both");
        };
        let step = futures_executor::block_on(waiting.answer(b, ToolAnswer::Value("2".into())));
        let ScriptStep::Waiting(waiting) = step else {
            panic!("expected the run to wait on the first");
        };
        let step = futures_executor::block_on(waiting.answer(a, ToolAnswer::Value("1".into())));
        let ScriptStep::Finished { result: json, .. } = step else {
            panic!("expected a result");
        };
        assert_eq!(json, r#"[{"value":1},{"value":2}]"#);
    }

    #[test]
    fn a_plain_call_cannot_be_deferred() {
        let sandbox = ScriptedSandbox::new(vec![ScriptedAction::Call(ToolRequest::new("mcp__docs__a", "{}"))]);
        let step =
            futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), CancelToken::new()))
                .expect("started");
        let ScriptStep::Paused(pending) = step else {
            panic!("expected a call");
        };
        assert!(!pending.can_defer());
        assert!(futures_executor::block_on(pending.defer()).is_err());
    }

    #[test]
    fn a_zero_limit_is_refused_by_name() {
        let zero = ScriptLimits::new(std::time::Duration::ZERO, 1, 1);
        assert_eq!(
            zero.err().map(|e| e.to_string()),
            Some("the script deadline limit must not be zero".to_owned())
        );
    }
}
