//! A program running commands, through the real `shell` tool and its managed
//! runtime, the real permission ladder and a person who answers what it leaves.
//!
//! The processes are played by [`Shell`], which moves the clock instead of
//! waiting, so a command that runs for minutes is tested in no time.

use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use trogonai_harness_contracts::{
    HandlerError, HandlerName, Hook, PermissionAction, PreToolUseAction, PreToolUseHandler, PreToolUseInput,
};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, ScriptedAction};
use trogonai_harness_host::{
    CancelToken, DetachedProcesses, ExitStatus, OutputCompleteness, Pipeline, PipelineEvent, PipelineEvents,
    PipelineSpawn, PipelineStream, ProcessError, ScriptStopError, ToolRequest,
};
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::rule::PermissionRule;
use trogonai_harness_tooling::managed_execution::Runtime;
use trogonai_harness_tools::shell::ShellTool;

use super::script_change_tests::{
    Commands, FullJournal, Interrupted, Session, Told, answers, cut_short, edit, file_tool_test, one, tool, turn_after,
    workspace,
};
use super::script_run_tests::Recorder;
use super::*;
use crate::portable_journal::{ChangeEnding, RecordedAnswer};
use crate::runtime_deps::{AuthorityUnreadableError, LiveToolAuthorityProvider, ResolvedLiveToolAuthority};

const SECRET: &str = "sk-live-0123456789abcdef0123456789";

/// Plays the commands of a session, and keeps what each did.
#[derive(Clone)]
struct Shell {
    files: MemoryFileSystem,
    clock: FixedClock,
    log: Arc<Mutex<Vec<String>>>,
    /// Cancelled once a command that never ends has begun.
    on_hang: CancelToken,
}

impl Shell {
    fn new(files: &MemoryFileSystem) -> Self {
        Self {
            files: files.clone(),
            clock: FixedClock::new(),
            log: Arc::default(),
            on_hang: CancelToken::new(),
        }
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().expect("the log").clone()
    }

    fn target_os() -> TargetOs {
        if cfg!(target_os = "macos") {
            TargetOs::MacOs
        } else {
            TargetOs::Linux
        }
    }

    /// A session whose only tool is this shell.
    fn session<'j>(&self, actions: Vec<ScriptedAction>) -> Session<'j> {
        let runtime = Runtime::init(
            Some(Arc::new(self.clone())),
            Arc::new(self.clock.clone()),
            Arc::new(FixedTimer::on(self.clock.clone())),
            Self::target_os(),
        );
        let tool = ShellTool::new().served_by(Arc::new(runtime)).login_shell("/bin/sh");
        let mut session = Session::new(&self.files, actions);
        session.file_tools = false;
        session.commands = Some(Commands {
            #[cfg_attr(
                unix,
                expect(clippy::arc_with_non_send_sync, reason = "the tool is not Send on a terminal host")
            )]
            tool: Arc::new(tool),
            clock: self.clock.clone(),
            target_os: Self::target_os(),
        });
        session
    }
}

#[async_trait]
impl PipelineSpawn for Shell {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        assert_eq!(
            pipeline.detached(),
            DetachedProcesses::Ended,
            "a script's command leaves nothing running"
        );
        let line = pipeline.stages[0].args.last().expect("a command line").clone();
        // A shell is told a line of its own before the command.
        let command = line.rsplit_once("; ").map_or(line.as_str(), |(_, command)| command);
        let command = command.trim_end().to_owned();
        let (after, code, output) = match command.split_once(' ') {
            Some(("wait", ms)) => (Some(ms.parse().expect("milliseconds")), 0, String::new()),
            Some(("fail", code)) => (Some(0), code.parse().expect("a status"), "one failure\n".to_owned()),
            Some(("show", path)) => (Some(0), 0, self.files.snapshot(path).expect("a file")),
            Some(("flood", bytes)) => (Some(0), 0, "x".repeat(bytes.parse().expect("bytes"))),
            Some(("hang", said)) => {
                self.on_hang.cancel();
                (None, 0, format!("{said}\n"))
            }
            Some(("missing", _)) => return Err(ProcessError::NotFound("missing".to_owned())),
            _ => (Some(0), 0, format!("API_TOKEN={SECRET}\n")),
        };
        self.log.lock().expect("the log").push(format!("begin {command}"));
        Ok(Box::pin(Playing {
            command,
            shell: self.clone(),
            started: self.clock.elapsed(),
            ends_after: after.map(Duration::from_millis),
            output: Some(output.into_bytes()),
            status: Some(ExitStatus::Code(code)),
            pipeline,
        }))
    }
}

/// One command being played.
struct Playing {
    command: String,
    shell: Shell,
    started: Duration,
    ends_after: Option<Duration>,
    output: Option<Vec<u8>>,
    status: Option<ExitStatus>,
    pipeline: Pipeline,
}

impl Playing {
    fn note(&self, what: &str) {
        self.shell
            .log
            .lock()
            .expect("the log")
            .push(format!("{what} {}", self.command));
    }
}

impl futures_util::Stream for Playing {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, _task: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(bytes) = self.output.take().filter(|bytes| !bytes.is_empty()) {
            return Poll::Ready(Some(Ok(PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes,
            })));
        }
        if self.status.is_none() {
            return Poll::Ready(None);
        }
        let ran = self.shell.clock.elapsed().saturating_sub(self.started);
        let ended = if self.pipeline.cancel.is_cancelled() {
            self.note("kill");
            Err(ProcessError::Cancelled)
        } else if self.pipeline.deadline.is_some_and(|limit| ran >= limit) {
            self.note("kill");
            Err(ProcessError::Timeout(ran))
        } else if self.ends_after.is_some_and(|after| ran >= after) {
            self.note("end");
            Ok(PipelineEvent::Ended {
                status: self.status.expect("it has not ended"),
                completeness: OutputCompleteness::Complete,
            })
        } else {
            return Poll::Pending;
        };
        self.status = None;
        Poll::Ready(Some(ended))
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        if self.status.is_some() {
            self.note("kill");
        }
    }
}

fn run(command: &str) -> ToolRequest {
    tool("shell", serde_json::json!({ "command": command }))
}

fn alone(command: &str) -> Vec<ScriptedAction> {
    vec![one(run(command)), ScriptedAction::ReturnAnswers]
}

/// The lines of the account under a result that ran commands and nothing else.
fn commands(told: &Told) -> Vec<&str> {
    told.output()
        .split_once("[commands this script ran]\n")
        .map(|(_, rest)| rest.split_once("\n\n").map_or(rest, |(list, _)| list).lines().collect())
        .unwrap_or_default()
}

fn thrown(told: &Told) -> String {
    answers(&told.result)[0]["refused"]
        .as_str()
        .unwrap_or_else(|| panic!("nothing was thrown: {}", told.output()))
        .to_owned()
}

#[test]
fn a_command_a_person_approved_answers_with_its_exit_code_and_output() {
    let shell = Shell::new(&workspace());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let shown = Rc::clone(&seen);
    let told = shell
        .session(alone("fail 3"))
        .answering(move |call| {
            shown.borrow_mut().push(call.arguments_json.clone());
            PromptAnswer::Once
        })
        .run();

    assert_eq!(
        answers(&told.result)[0]["value"],
        serde_json::json!({ "exitCode": 3, "output": "one failure\n", "truncated": false }),
        "a status is an answer: {}",
        told.output()
    );
    assert_eq!(told.result.status, ToolExecutionStatus::Success);
    assert_eq!(commands(&told), ["- `fail 3`: exit code 3"]);
    assert!(told.output().ends_with("[run_script made 1 call: shell ok]"));
    let asked: serde_json::Value = serde_json::from_str(&seen.borrow()[0]).expect("arguments");
    assert_eq!(asked["command"], "fail 3", "the person is shown the command itself");
    assert_eq!(seen.borrow().len(), 1);
    let changes = &told.result.script_changes;
    assert!(changes.ran_commands && !changes.wrote_files(), "{changes:?}");
}

#[test]
fn a_command_a_person_denied_throws_and_does_not_run() {
    let shell = Shell::new(&workspace());
    let told = shell.session(alone("fail 1")).answering(|_| PromptAnswer::Deny).run();

    let refused = thrown(&told);
    assert!(trogonai_harness_contracts::is_permission_denied(&refused), "{refused}");
    assert!(shell.log().is_empty(), "{:?}", shell.log());
    assert_eq!(commands(&told), ["- `fail 1`: refused"]);
    assert!(told.result.script_changes.is_empty());
}

#[test]
fn the_rules_decide_a_command_as_they_do_a_direct_one() {
    for (action, runs) in [(PermissionAction::Allow, true), (PermissionAction::Deny, false)] {
        let shell = Shell::new(&workspace());
        let mut session = shell.session(alone("fail 1"));
        session.rules = vec![PermissionRule::new("bash", "fail *", action)];
        let told = session.run();
        assert!(told.asked.is_empty(), "a rule asks nobody: {}", told.output());
        assert_eq!(!shell.log().is_empty(), runs, "{}", told.output());
    }
}

#[test]
fn a_turn_with_nobody_to_ask_runs_no_command() {
    let shell = Shell::new(&workspace());
    let mut session = shell.session(alone("fail 1"));
    session.decided = false;
    let told = session.run();
    assert!(
        thrown(&told).contains("nobody to approve a command"),
        "{}",
        told.output()
    );
    assert!(shell.log().is_empty());
}

/// Blocks one command and rewrites every other.
struct Guard(HandlerName);

impl Hook for Guard {
    fn name(&self) -> &HandlerName {
        &self.0
    }
}

#[async_trait]
impl PreToolUseHandler for Guard {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        Ok(if input.arguments_json.contains("fail 1") {
            PreToolUseAction::Block {
                reason: "not that one".to_owned(),
            }
        } else {
            PreToolUseAction::Rewrite {
                arguments_json: r#"{"command":"fail 7"}"#.to_owned(),
            }
        })
    }
}

#[test]
fn a_hook_that_guards_the_models_commands_guards_a_programs_too() {
    let shell = Shell::new(&workspace());
    let mut session = shell.session(vec![
        one(run("fail 1")),
        one(run("fail 2")),
        ScriptedAction::ReturnAnswers,
    ]);
    session.hook = Some(Arc::new(Guard(HandlerName::new("guard").expect("a name"))));
    let told = session.run();

    assert!(thrown(&told).contains("not that one"), "{}", told.output());
    assert_eq!(
        shell.log(),
        ["begin fail 7", "end fail 7"],
        "what runs is what the hook left"
    );
    assert_eq!(commands(&told), ["- `fail 1`: refused", "- `fail 7`: exit code 7"]);
}

/// An authority that has taken the shell away.
struct NoShell(Cell<usize>);

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for NoShell {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &trogonai_harness_workspace::WorkspaceRoot,
        _target: &str,
        _target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        self.0.set(self.0.get() + 1);
        Err(AuthorityUnreadableError(
            trogonai_harness_subagent::authority::ResolveError::ChildNotAttached,
        ))
    }
}

#[test]
fn the_authority_in_force_is_read_before_a_command_runs() {
    let shell = Shell::new(&workspace());
    let provider = Rc::new(NoShell(Cell::new(0)));
    let mut session = shell.session(alone("fail 1"));
    session.authority = Some(Rc::clone(&provider) as Rc<dyn LiveToolAuthorityProvider>);
    let told = session.run();
    assert_eq!(provider.0.get(), 1);
    assert!(
        thrown(&told).contains("the authority in force could not be read"),
        "{}",
        told.output()
    );
    assert!(told.asked.is_empty() && shell.log().is_empty());
}

#[test]
fn a_command_that_would_need_a_session_is_refused_and_told_what_a_script_can_do() {
    for arguments in [
        serde_json::json!({ "command": "wait 1", "yield_time_ms": 0 }),
        serde_json::json!({ "command": "wait 1", "tty": true }),
        serde_json::json!({ "action": "interact", "session_id": "shell-1" }),
        serde_json::json!({ "action": "stop", "session_id": "shell-1" }),
    ] {
        let shell = Shell::new(&workspace());
        let told = shell
            .session(vec![
                one(tool("shell", arguments.clone())),
                ScriptedAction::ReturnAnswers,
            ])
            .run();
        let refused = thrown(&told);
        assert!(
            refused.contains("tools.shell({ command, cwd, timeout_ms })"),
            "{arguments}: {refused}"
        );
        assert!(told.asked.is_empty() && shell.log().is_empty(), "{arguments}");
    }
}

#[test]
fn a_command_outlives_the_scripts_deadline_and_so_does_the_wait_for_its_approval() {
    let shell = Shell::new(&workspace());
    let clock = shell.clock.clone();
    let told = shell
        .session(alone("wait 180000"))
        .answering(move |_| {
            clock.advance(Duration::from_secs(300));
            PromptAnswer::Once
        })
        .run();
    assert_eq!(answers(&told.result)[0]["value"]["exitCode"], 0, "{}", told.output());
    assert!(shell.clock.elapsed() >= Duration::from_secs(480));
}

#[test]
fn a_command_past_its_own_time_throws_what_it_had_printed_and_is_ended() {
    let shell = Shell::new(&workspace());
    let request = tool(
        "shell",
        serde_json::json!({ "command": "hang here", "timeout_ms": 5_000 }),
    );
    let told = shell.session(vec![one(request), ScriptedAction::ReturnAnswers]).run();
    let reason = thrown(&told);
    assert!(reason.starts_with("the command timed out after 5 seconds"), "{reason}");
    assert!(reason.contains("here"), "{reason}");
    assert_eq!(shell.log(), ["begin hang here", "kill hang here"]);
    assert_eq!(commands(&told), ["- `hang here`: timed out, and may have taken effect"]);

    // One nobody gave a time still ends.
    let shell = Shell::new(&workspace());
    let told = shell.session(alone("hang on")).run();
    assert!(
        thrown(&told).contains("timed out after 600 seconds"),
        "{}",
        told.output()
    );
}

#[test]
fn a_command_that_could_not_start_throws_and_changed_nothing() {
    let shell = Shell::new(&workspace());
    let told = shell.session(alone("missing now")).run();
    assert!(
        thrown(&told).starts_with("the command could not start"),
        "{}",
        told.output()
    );
    let listed = commands(&told);
    assert!(listed[0].starts_with("- `missing now`: never started: "), "{listed:?}");
    assert!(told.result.script_changes.is_empty());
}

#[test]
fn commands_asked_for_together_run_one_at_a_time_in_order() {
    let shell = Shell::new(&workspace());
    let together = vec![run("wait 50"), run("fail 2"), run("wait 10")];
    let told = shell
        .session(vec![
            ScriptedAction::Concurrently(together),
            ScriptedAction::ReturnAnswers,
        ])
        .run();
    assert_eq!(
        shell.log(),
        [
            "begin wait 50",
            "end wait 50",
            "begin fail 2",
            "end fail 2",
            "begin wait 10",
            "end wait 10"
        ],
        "{}",
        told.output()
    );
    assert_eq!(
        commands(&told),
        [
            "- `wait 50`: exit code 0",
            "- `fail 2`: exit code 2",
            "- `wait 10`: exit code 0"
        ]
    );
}

file_tool_test! {
    fn an_edit_followed_by_a_command_is_there_for_the_command() {
        let shell = Shell::new(&workspace());
        let mut session = shell.session(vec![
            ScriptedAction::Concurrently(vec![edit("two", "2"), run("show /w/a.txt")]),
            ScriptedAction::ReturnAnswers,
        ]);
        session.file_tools = true;
        let told = session.run();
        assert_eq!(answers(&told.result)[1]["value"]["output"], "one\n2\n", "{}", told.output());
        assert!(
            told.output().contains(
                "[files this script changed and commands it ran, in order]\n- edited a.txt\n- `show /w/a.txt`: exit code 0"
            ),
            "{}",
            told.output()
        );
        assert!(told.result.script_changes.wrote_files() && told.result.script_changes.ran_commands);
    }
}

#[test]
fn the_result_lists_every_command_however_the_program_ends() {
    for (stop, said) in [
        (ScriptStopError::Threw("boom".to_owned()), "the script failed: boom"),
        (
            ScriptStopError::OutOfFuel,
            "the script used its whole instruction budget",
        ),
        (ScriptStopError::DeadlineExceeded, "the script ran past its deadline"),
    ] {
        let shell = Shell::new(&workspace());
        let told = shell
            .session(vec![one(run("fail 4")), ScriptedAction::Stop(stop.clone())])
            .run();
        assert_eq!(commands(&told), ["- `fail 4`: exit code 4"], "{stop:?}");
        assert!(told.output().starts_with(said), "{}", told.output());
        assert_eq!(told.result.status, ToolExecutionStatus::Failure);
    }

    // However little room the result has, the commands keep theirs.
    let shell = Shell::new(&workspace());
    let told = shell
        .session(vec![
            one(run("fail 4")),
            ScriptedAction::Return(serde_json::json!("r".repeat(100_000)).to_string()),
        ])
        .run();
    assert_eq!(commands(&told), ["- `fail 4`: exit code 4"]);
}

#[test]
fn cancelling_the_turn_ends_the_command_and_says_it_was_running() {
    let shell = Shell::new(&workspace());
    let recorder = Recorder::default();
    let mut session = shell
        .session(vec![one(run("fail 1")), one(run("hang on")), one(run("fail 2"))])
        .recorded_by(&recorder);
    session.cancel = shell.on_hang.clone();
    let told = session.run();
    assert_eq!(
        shell.log(),
        ["begin fail 1", "end fail 1", "begin hang on", "kill hang on"],
        "{}",
        told.output()
    );
    let listed = commands(&told);
    assert_eq!(listed[0], "- `fail 1`: exit code 1");
    assert!(listed[1].starts_with("- `hang on` was stopped partway"), "{listed:?}");
    assert!(told.result.script_changes.ran_commands);
    let record = recorder.0.borrow().clone().expect("a record");
    let endings: Vec<_> = record.changes.iter().map(|change| change.ending).collect();
    assert_eq!(
        endings,
        [Some(ChangeEnding::Exited(1)), None],
        "what was stopped has no ending, so nothing can take it for finished"
    );
}

#[test]
fn a_command_the_program_stopped_waiting_for_is_ended_and_told_of() {
    // The call that wins is refused at once, while the command runs.
    let race = || {
        ScriptedAction::Race(vec![
            run("hang on"),
            run("fail 2"),
            ToolRequest::new("mcp_nothing", "{}"),
        ])
    };
    for ending in [
        ScriptedAction::Return("1".to_owned()),
        ScriptedAction::Stop(ScriptStopError::Threw("boom".to_owned())),
        ScriptedAction::Stop(ScriptStopError::OutOfFuel),
    ] {
        let shell = Shell::new(&workspace());
        let recorder = Recorder::default();
        let told = shell.session(vec![race(), ending.clone()]).recorded_by(&recorder).run();
        assert_eq!(
            shell.log(),
            ["begin hang on", "kill hang on"],
            "{ending:?}: {}",
            told.output()
        );
        let listed = commands(&told);
        assert!(listed[0].starts_with("- `hang on` was stopped partway"), "{listed:?}");
        assert_eq!(listed[1], "- 1 command it asked for never started");
        assert!(
            told.output().contains("2 calls it stopped waiting for"),
            "{}",
            told.output()
        );
        let record = recorder.0.borrow().clone().expect("a record");
        assert_eq!(record.changes[0].ending, None);
    }
}

#[test]
fn a_secret_a_command_prints_or_is_given_reaches_neither_the_program_nor_the_record() {
    let shell = Shell::new(&workspace());
    let recorder = Recorder::default();
    let told = shell
        .session(alone(&format!("env API_TOKEN={SECRET}")))
        .recorded_by(&recorder)
        .run();
    let run = &answers(&told.result)[0]["value"];
    assert_eq!(run["exitCode"], 0, "{}", told.output());
    assert!(run["output"].as_str().expect("output").starts_with("API_TOKEN="));
    assert!(!told.output().contains(SECRET), "{}", told.output());
    let record = serde_json::to_string(&recorder.0.borrow().clone().expect("a record")).expect("json");
    assert!(!record.contains(SECRET), "{record}");
    assert!(record.contains("API_TOKEN="), "{record}");
}

#[test]
fn output_a_program_cannot_hold_is_cut_and_says_so() {
    let shell = Shell::new(&workspace());
    let recorder = Recorder::default();
    shell.session(alone("flood 5000000")).recorded_by(&recorder).run();
    let record = recorder.0.borrow().clone().expect("a record");
    let RecordedAnswer::Value(json) = &record.answers[0].answer else {
        panic!("refused: {:?}", record.answers[0].answer);
    };
    let answer: serde_json::Value = serde_json::from_str(json).expect("an answer");
    assert_eq!(answer["truncated"], true);
    let kept = answer["output"].as_str().expect("output").len();
    assert!(
        kept <= trogonai_harness_tooling::script_command::SCRIPT_COMMAND_OUTPUT_BYTES && kept > 60_000,
        "{kept}"
    );
}

/// What one run of `actions` recorded before it was interrupted.
fn recorded(actions: Vec<ScriptedAction>, finished: bool) -> Recorder {
    let recorder = Recorder::default();
    Shell::new(&workspace()).session(actions).recorded_by(&recorder).run();
    cut_short(&recorder, finished);
    recorder
}

#[test]
fn a_rerun_answers_a_finished_command_from_the_record_and_goes_on() {
    let actions = || vec![one(run("fail 3")), one(run("fail 4")), ScriptedAction::ReturnAnswers];
    let recorder = recorded(vec![one(run("fail 3"))], true);
    let shell = Shell::new(&workspace());
    let told = shell.session(actions()).recorded_by(&recorder).run();
    assert_eq!(shell.log(), ["begin fail 4", "end fail 4"], "{}", told.output());
    assert_eq!(answers(&told.result)[0]["value"]["exitCode"], 3);
    assert_eq!(
        commands(&told),
        [
            "- `fail 3`: exit code 3 (by the run that was interrupted)",
            "- `fail 4`: exit code 4"
        ]
    );
}

#[test]
fn a_rerun_gives_a_timeout_and_a_refusal_again_without_running_or_asking() {
    let limited = || {
        tool(
            "shell",
            serde_json::json!({ "command": "hang on", "timeout_ms": 1_000 }),
        )
    };
    let recorder = recorded(vec![one(limited())], true);
    let shell = Shell::new(&workspace());
    let told = shell
        .session(vec![one(limited()), ScriptedAction::ReturnAnswers])
        .recorded_by(&recorder)
        .run();
    assert!(thrown(&told).contains("timed out after 1 seconds"), "{}", told.output());
    assert!(shell.log().is_empty() && told.asked.is_empty());

    let recorder = Recorder::default();
    let denied = |shell: &Shell| {
        shell
            .session(alone("fail 1"))
            .answering(|_| PromptAnswer::Deny)
            .recorded_by(&recorder)
            .run()
    };
    denied(&Shell::new(&workspace()));
    let told = denied(&Shell::new(&workspace()));
    assert!(told.asked.is_empty());
    assert_eq!(
        commands(&told),
        ["- `fail 1`: refused (by the run that was interrupted)"]
    );
}

#[test]
fn a_rerun_stops_at_a_command_nobody_can_say_the_ending_of() {
    let recorder = recorded(vec![one(run("fail 3"))], false);
    let shell = Shell::new(&workspace());
    let told = shell
        .session(vec![
            one(run("fail 3")),
            one(run("fail 4")),
            ScriptedAction::ReturnAnswers,
        ])
        .recorded_by(&recorder)
        .run();
    assert!(shell.log().is_empty(), "{:?}", shell.log());
    assert_eq!(told.result.status, ToolExecutionStatus::Failure);
    assert!(
        told.output().contains("may or may not have been made"),
        "{}",
        told.output()
    );
    let listed = commands(&told);
    assert!(listed[0].starts_with("- `fail 3` was stopped partway"), "{listed:?}");
}

#[test]
fn a_rerun_that_leaves_the_path_of_one_that_ran_a_command_stops() {
    let recorder = recorded(vec![one(run("fail 3"))], true);
    let shell = Shell::new(&workspace());
    let told = shell.session(alone("fail 4")).recorded_by(&recorder).run();
    assert!(shell.log().is_empty(), "{:?}", shell.log());
    assert!(
        told.output().contains("something other than what the interrupted run"),
        "{}",
        told.output()
    );
}

#[test]
fn a_command_whose_start_cannot_be_recorded_does_not_run() {
    let shell = Shell::new(&workspace());
    let journal = FullJournal(Recorder::default());
    let told = shell.session(alone("fail 1")).recorded_by(&journal).run();
    let refused = thrown(&told);
    assert!(
        refused.contains("did not run") && refused.contains("the disk is full"),
        "{refused}"
    );
    assert!(shell.log().is_empty());
    assert_eq!(commands(&told), ["- `fail 1`: refused"]);
}

#[test]
fn a_new_call_that_repeats_an_interrupted_script_does_not_run_its_command_again() {
    for finished in [true, false] {
        let recorder = recorded(alone("fail 3"), finished);
        let changes = recorder.0.borrow().as_ref().expect("a record").changes.clone();
        let journal = Interrupted {
            under: "c0",
            changes,
            started: Cell::new(false),
        };
        let shell = Shell::new(&workspace());
        let mut session = shell.session(alone("fail 3")).recorded_by(&journal);
        session.messages = turn_after(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT, &[]);
        let told = session.run();
        assert!(
            told.output().starts_with("This script was not run."),
            "{}",
            told.output()
        );
        assert!(commands(&told)[0].starts_with("- `fail 3`"), "{}", told.output());
        assert!(shell.log().is_empty() && !journal.started.get());
    }

    // A host with no journal knows it by what the turn was told.
    let account = format!(
        "{}\nThe script had made 1 tool call:\n- shell: finished{}\n- `fail 3`: exit code 3\nNo call was running.",
        crate::constants::HEAD,
        crate::constants::RAN_BEFORE_INTERRUPTION,
    );
    let shell = Shell::new(&workspace());
    let mut session = shell.session(alone("fail 3"));
    session.messages = turn_after(&account, &[]);
    let told = session.run();
    assert!(
        told.output().starts_with("This script was not run."),
        "{}",
        told.output()
    );
    assert!(shell.log().is_empty());
}
