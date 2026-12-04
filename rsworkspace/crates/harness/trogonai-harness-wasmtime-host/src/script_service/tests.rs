//! Unit tests.

use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{ScriptedAction, ScriptedSandbox};
use trogonai_harness_host::script_sandbox::ToolRequest;

use super::*;

/// A scripted sandbox that also remembers the limits each run started under.
struct Recording {
    inner: ScriptedSandbox,
    started_under: Mutex<Vec<ScriptLimits>>,
}

#[async_trait]
impl ScriptSandbox for Recording {
    async fn start(
        &self,
        program: &str,
        limits: ScriptLimits,
        inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError> {
        self.started_under.lock().expect("uncontended in a test").push(limits);
        self.inner.start(program, limits, inputs, cancel).await
    }
}

fn runs_with(actions: Vec<ScriptedAction>) -> (ScriptRuns, Arc<Recording>) {
    let sandbox = Arc::new(Recording {
        inner: ScriptedSandbox::new(actions),
        started_under: Mutex::new(Vec::new()),
    });
    let runs = ScriptRuns::default();
    runs.install(
        Arc::clone(&sandbox) as Arc<dyn ScriptSandbox>,
        ScriptLimits::new(Duration::from_secs(5), 1_000, 4 << 20).expect("non-zero limits"),
    );
    (runs, sandbox)
}

fn generous() -> wit::ScriptLimits {
    wit::ScriptLimits {
        deadline_ms: 60_000,
        fuel: u64::MAX,
        memory_bytes: u64::MAX,
    }
}

fn a_call() -> ScriptedAction {
    ScriptedAction::Call(ToolRequest::new("mcp__docs__list", "{}"))
}

#[test]
fn a_program_pauses_on_its_call_and_finishes_with_the_answer() {
    let (runs, _) = runs_with(vec![a_call(), ScriptedAction::ReturnAnswers]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");

    let first = block_on(runs.clone().next(rep, None)).expect("a step");
    assert!(matches!(
        first,
        wit::ScriptStep::Paused(wit::ScriptRequest::CallTool(wit::ToolRequest { ref name, .. }))
            if name == "mcp__docs__list"
    ));
    let second = block_on(runs.clone().next(rep, Some(wit::ToolAnswer::Value("[1]".to_owned())))).expect("a step");
    assert!(matches!(second, wit::ScriptStep::Finished(ref finished) if finished.value == r#"[{"value":[1]}]"#));
}

#[test]
fn what_a_program_printed_reaches_the_guest_whether_it_returned_or_stopped() {
    let (runs, _) = runs_with(vec![
        ScriptedAction::Print("one".to_owned()),
        ScriptedAction::Return("1".to_owned()),
    ]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");
    let step = block_on(runs.clone().next(rep, None)).expect("a step");
    assert!(
        matches!(step, wit::ScriptStep::Finished(ref finished) if finished.value == "1" && finished.console == "one\n"),
        "{step:?}"
    );

    let (runs, _) = runs_with(vec![
        ScriptedAction::Print("two".to_owned()),
        ScriptedAction::Stop(ScriptStopError::OutOfFuel),
    ]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");
    let step = block_on(runs.clone().next(rep, None)).expect("a step");
    assert!(
        matches!(
            step,
            wit::ScriptStep::Stopped(wit::ScriptStopped { stop: wit::ScriptStop::OutOfFuel, ref console })
                if console == "two\n"
        ),
        "{step:?}"
    );
}

#[test]
fn an_answer_without_a_pause_is_refused_as_not_paused() {
    let (runs, _) = runs_with(vec![a_call()]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");

    let answered_early = block_on(runs.clone().next(rep, Some(wit::ToolAnswer::Value("1".to_owned()))));
    assert!(matches!(answered_early, Err(wit::RunError::NotPaused)));

    // The refusal left the run where it was.
    let first = block_on(runs.clone().next(rep, None)).expect("a step");
    assert!(matches!(first, wit::ScriptStep::Paused(_)));
    assert!(
        matches!(block_on(runs.next(rep, None)), Err(wit::RunError::NotPaused)),
        "a pause needs an answer"
    );
}

#[test]
fn a_cancelled_run_cannot_go_on() {
    let (runs, _) = runs_with(vec![a_call(), ScriptedAction::ReturnAnswers]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");
    block_on(runs.clone().next(rep, None)).expect("a step");

    runs.cancel(rep);

    assert!(matches!(
        block_on(runs.clone().next(rep, Some(wit::ToolAnswer::Value("1".to_owned())))),
        Err(wit::RunError::Abandoned)
    ));
    runs.close(rep);
    assert!(matches!(block_on(runs.next(rep, None)), Err(wit::RunError::Abandoned)));
}

#[test]
fn guest_limits_above_the_host_cap_are_lowered_to_it() {
    let (runs, sandbox) = runs_with(vec![ScriptedAction::Return("1".to_owned())]);
    let rep = runs.start("ignored".to_owned(), &generous()).expect("a sandbox");
    block_on(runs.next(rep, None)).expect("a step");

    assert_eq!(
        sandbox.started_under.lock().expect("uncontended in a test").as_slice(),
        [ScriptLimits::new(Duration::from_secs(5), 1_000, 4 << 20).expect("non-zero")]
    );
}

#[test]
fn a_zero_limit_is_refused_before_anything_runs() {
    let (runs, _) = runs_with(Vec::new());
    let zero_fuel = wit::ScriptLimits { fuel: 0, ..generous() };

    assert!(matches!(
        runs.start("ignored".to_owned(), &zero_fuel),
        Err(wit::StartError::InvalidLimits(_))
    ));
}

#[test]
fn start_without_a_sandbox_is_unavailable() {
    let runs = ScriptRuns::default();

    assert!(!runs.available());
    assert!(matches!(
        runs.start("ignored".to_owned(), &generous()),
        Err(wit::StartError::Unavailable(_))
    ));
}
