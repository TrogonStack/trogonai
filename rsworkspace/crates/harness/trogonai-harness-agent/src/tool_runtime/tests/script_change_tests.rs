//! A program changing files, through the real file tool components, the real
//! permission ladder and a person who answers what it leaves.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use trogonai_harness_contracts::{
    HandlerError, HandlerName, Hook, PermissionAction, PreToolUseAction, PreToolUseHandler, PreToolUseInput, Scope,
};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{ScriptedAction, ScriptedSandbox, SequentialEntropy, memory_host_on};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{FileSystem as _, ScriptRequest, ScriptStopError, ToolRequest};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::gate::RuleGate;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptFailedError, PromptResponse, Prompter};
use trogonai_harness_text::FileReview;
use trogonai_harness_tooling::call_target::{CallJudgement, DynamicToolCatalog, NoDynamicTools};
use trogonai_harness_tooling::command_admission::PermissionOutcome;
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_tooling::{AutomaticReview, HookRuntime, HostSandboxDefault};
use trogonai_harness_tools::run_script::{RunScriptTool, ScriptReach};
use trogonai_harness_types::StepId;
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use super::script_run_tests::Recorder;
use super::*;
use crate::change_admission::NestedChanges;
use crate::lifecycle::LifecycleContext;
use crate::permission_ladder::TurnCallPermission;
use crate::portable_journal::{ChangeEnding, RecordedChange, ScriptAnswer, ScriptChangeEnd, ScriptRecord, ScriptStart};
use crate::runtime_deps::{GrantPropagation, ResolvedLiveToolAuthority};
use crate::script_run::{ChangeNotRecordedError, ScriptReplayJournal};
use crate::step_run::{CallChange, CallPermission};
use crate::tool_admission::{PermissionRequestFailedError, TurnFileMutationDenials};
use crate::tool_batch::tests::{Heard, Rows, batch_recording, markers, rows};
use crate::tool_contracts::{LivePermissionRevalidation, NestedCallApprover};
use crate::tool_preparation::{NoClassification, PreparationConfig};
use crate::tool_runtime::FileMutationMachine;

const PATH: &str = "/w/a.txt";

/// What a person was asked, and what the file held while they were.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Asked {
    pub(super) tool: String,
    /// How many lines the difference they were shown adds and removes.
    difference: Option<(usize, usize)>,
    contents: Option<String>,
}

type Answer = Box<dyn Fn(&ToolCall) -> PromptAnswer>;

/// Where a session's commands run: a tool that runs them, the clock everything
/// is timed by, and the system they are said to run on.
pub(super) struct Commands {
    pub(super) tool: Arc<dyn Tool>,
    pub(super) clock: FixedClock,
    pub(super) target_os: TargetOs,
}

/// A person at the terminal.
struct Person {
    files: MemoryFileSystem,
    asked: RefCell<Vec<Asked>>,
    answer: Answer,
}

#[async_trait(?Send)]
impl Prompter for Person {
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        self.asked.borrow_mut().push(Asked {
            tool: call.name.as_str().to_owned(),
            difference: request.file().map(|file| {
                let summary = file.preview().summary();
                (summary.additions, summary.deletions)
            }),
            contents: self.files.snapshot(PATH),
        });
        Ok(PromptResponse::new((self.answer)(call), None))
    }
}

/// The ladder every host decides with, asking `person` as `ask` does.
struct AsksThePerson<'a> {
    ladder: &'a TurnCallPermission<'a>,
    judgement: &'a CallJudgement<'a>,
    person: &'a Person,
}

#[async_trait(?Send)]
impl CallPermission for AsksThePerson<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.ladder
            .decide_asking(call, change, authority, revalidation, review, Some((self.person, 1)))
            .await
    }

    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        existence: &dyn DynamicToolCatalog,
        authority: Option<&ResolvedLiveToolAuthority>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        if change.prepared().is_some() {
            return self
                .ladder
                .decide_nested_asking(call, change, existence, authority, Some((self.person, 1)))
                .await;
        }
        let settled = self.ladder.decide_nested(call, change, existence, authority).await?;
        let arguments = serde_json::from_str(&call.arguments_json).expect("JSON arguments");
        trogonai_harness_tooling::permission_prompt::permission_outcome_asking(
            settled,
            self.judgement,
            Some(self.person),
            call,
            &arguments,
            1,
            None,
        )
        .await
        .map_err(|error| PermissionRequestFailedError::Unavailable(error.to_string()))
    }
}

struct NoPropagation;

#[async_trait(?Send)]
impl GrantPropagation for NoPropagation {
    async fn retain(&self, _grant: &SessionGrant) {}
    async fn announce(&self, _grant: &SessionGrant) {}
}

/// A write tool that commits in this process, as a native one does, and may
/// reach outside the workspace.
struct NativeWrite(ToolSpec);

impl NativeWrite {
    fn new() -> Self {
        let mut spec = Probe::new("write_file").spec;
        spec.risk = ToolRisk::Reversible;
        spec.permission_target = PermissionTarget::PathCreateParent;
        Self(spec)
    }
}

#[async_trait(?Send)]
impl Tool for NativeWrite {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn declared_file_change(&self) -> Option<HostFileMutation> {
        Some(HostFileMutation::Write)
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied(
            "a native change commits through the machine".to_owned(),
        ))
    }
}

impl FileMutationTool for NativeWrite {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        trogonai_harness_tooling::mutation_arguments::write_input(arguments)
    }
}

/// One script call in a session that has the file tools and one person.
pub(super) struct Session<'j> {
    files: MemoryFileSystem,
    actions: Vec<ScriptedAction>,
    answer: Rc<dyn Fn(&ToolCall) -> PromptAnswer>,
    pub(super) rules: Vec<PermissionRule>,
    journal: Option<&'j dyn ScriptReplayJournal>,
    /// The turn so far, and the id this call has in it.
    pub(super) messages: Vec<Message>,
    pub(super) id: &'static str,
    max_result_bytes: usize,
    pub(super) cancel: CancelToken,
    /// Whether the turn has somebody who decides for it.
    pub(super) decided: bool,
    /// A handler offered each call before it runs.
    pub(super) hook: Option<Arc<dyn PreToolUseHandler>>,
    /// Who says what the turn may run, when somebody outside it does.
    pub(super) authority: Option<Rc<dyn crate::runtime_deps::LiveToolAuthorityProvider>>,
    /// What runs commands, in a session that offers that.
    pub(super) commands: Option<Commands>,
    /// Whether the session has the file tools.
    pub(super) file_tools: bool,
    /// Whether `write_file` commits in this process instead of in a component.
    native_write: bool,
}

/// The answers a `ReturnAnswers` program returned, parsed.
pub(super) fn answers(result: &ToolExecutionResult) -> Vec<serde_json::Value> {
    let json = result.model_output.split("\n\n[").next().expect("a first part");
    serde_json::from_str(json).expect("the program returned JSON")
}

pub(super) struct Told {
    pub(super) result: ToolExecutionResult,
    pub(super) asked: Vec<Asked>,
}

impl Told {
    pub(super) fn output(&self) -> &str {
        &self.result.model_output
    }

    /// The lines under the header, or nothing when the script changed nothing.
    fn changes(&self) -> Vec<&str> {
        self.output()
            .split_once("[files this script changed]\n")
            .map(|(_, rest)| rest.split_once("\n\n").map_or(rest, |(list, _)| list).lines().collect())
            .unwrap_or_default()
    }
}

impl<'j> Session<'j> {
    pub(super) fn new(files: &MemoryFileSystem, actions: Vec<ScriptedAction>) -> Self {
        Self {
            files: files.clone(),
            actions,
            answer: Rc::new(|_| PromptAnswer::Once),
            rules: Vec::new(),
            journal: None,
            messages: Vec::new(),
            id: "c1",
            max_result_bytes: 8_000,
            cancel: CancelToken::new(),
            decided: true,
            native_write: false,
            hook: None,
            authority: None,
            commands: None,
            file_tools: true,
        }
    }

    pub(super) fn answering(mut self, answer: impl Fn(&ToolCall) -> PromptAnswer + 'static) -> Self {
        self.answer = Rc::new(answer);
        self
    }

    fn writing_natively(mut self) -> Self {
        self.native_write = true;
        self
    }

    pub(super) fn recorded_by(mut self, journal: &'j dyn ScriptReplayJournal) -> Self {
        self.journal = Some(journal);
        self
    }

    fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        let served: Vec<&str> = trogonai_harness_tool_roles::test_components::FILE_TOOLS
            .into_iter()
            .filter(|name| !(self.native_write && *name == "write_file"))
            .collect();
        if self.native_write {
            registry.register(Arc::new(NativeWrite::new())).expect("a free name");
        }
        assert!(
            !self.file_tools
                || trogonai_harness_tool_roles::test_components::register_file_tools(
                    &mut registry,
                    &served,
                    Path::new("/w"),
                    Arc::new(self.files.clone()),
                    Arc::new(self.files.clone()),
                ),
            "the file tools are components; run mise run harness:file-tool-components"
        );
        if let Some(commands) = &self.commands {
            registry.register(Arc::clone(&commands.tool)).expect("a free name");
        }
        let script = RunScriptTool::reaching(&ScriptReach::of(&registry, |_| true, false)).expect("a tool to call");
        registry.register(Arc::new(script)).expect("a free name");
        registry
    }

    pub(super) fn run(self) -> Told {
        let registry = self.registry();
        let clock = self
            .commands
            .as_ref()
            .map_or_else(FixedClock::new, |commands| commands.clock.clone());
        let sandbox = ScriptedSandbox::new(self.actions).timed_by(Arc::new(clock.clone()));
        let host = memory_host_on(Arc::new(clock.clone()), self.files.clone())
            .build()
            .with_script_sandbox(Arc::new(sandbox));
        let mut script = call("run_script", r#"{"code":"return 1"}"#);
        script.id = ToolCallId::new(self.id).expect("a call id");
        let context = ToolContext {
            host,
            cancel: self.cancel.clone(),
            trace_parent: None,
            session_id: SessionId::new("s1").expect("a session id"),
            call_id: script.id.clone(),
            mode: PermissionMode::Ask,
            workspace_roots: vec![PathBuf::from("/w")],
            home: None,
            tool_result_store: None,
        };
        let root = WorkspaceRoot::new("/w").expect("a root");
        let resolver = PathResolver::new(context.host.file_system());
        let targets = WorkspaceTargets::new(PathResolver::new(context.host.file_system()));
        let command = CommandHost {
            workspace_root: &root,
            resolver: &resolver,
            target_os: self
                .commands
                .as_ref()
                .map_or(TargetOs::Linux, |commands| commands.target_os),
            login_shell: Some(Path::new("/bin/sh")),
        };
        let judgement = CallJudgement {
            registry: &registry,
            targets: &targets,
            context: &context,
            command: &command,
            dynamic: &NoDynamicTools,
        };
        let mutations = FileTargetPreparer::new(Arc::new(self.files.clone()));
        let preparation = PreparationConfig {
            judgement: &judgement,
            mutations: &mutations,
            advertised_dynamic: &[],
            cancel: &self.cancel,
            classifiers: &NoClassification,
        };
        let tracer = Tracer::disabled();
        let review = AutomaticReview {
            reviewer: None,
            tracer: &tracer,
        };
        let scope = AccessScope::primary_only(root.clone());
        let rules = PermissionRuleSet::new(self.rules);
        let ladder = TurnCallPermission::new(
            &judgement,
            &rules,
            &scope,
            None,
            &review,
            HostSandboxDefault::None,
            PermissionMode::Ask,
            SessionGrants::new(),
            &NoPropagation,
            &tracer,
            TraceContext::default(),
        );
        let answer = self.answer;
        let person = Person {
            files: self.files.clone(),
            asked: RefCell::default(),
            answer: Box::new(move |call| answer(call)),
        };
        let permission = AsksThePerson {
            ladder: &ladder,
            judgement: &judgement,
            person: &person,
        };
        let (sink, heard, styles) = (Rows::default(), Heard::default(), markers());
        let row_context = rows(&sink, &registry, &styles);
        let recording = batch_recording(&row_context, &heard);
        let interactive = Scope::interactive("/w");
        let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
        if let Some(hook) = self.hook {
            hooks.register_pre_tool_use(hook).expect("one handler");
        }
        let view = hooks.freeze();
        let lifecycle = LifecycleContext::new(&view, &interactive);
        let denials = RefCell::new(TurnFileMutationDenials::new());
        let entropy = SequentialEntropy::new();
        let commits = FileMutationMachine {
            environment: ApplyEnvironment {
                directories: &self.files,
                entropy: &entropy,
                clock: &clock,
                cancel: &self.cancel,
            },
            tracer: &tracer,
        };
        // The dispatch every host builds: the rules, and this call admitted.
        let gate = RuleGate::new(rules.clone())
            .with_resolved_read_projection()
            .with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(
                context.host.file_system(),
            ))));
        let dispatcher = Dispatcher::new(registry.clone(), Arc::new(gate)).admitting(&context.session_id, &script);
        let machine = ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: &clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: self.decided.then_some(NestedCallApprover {
                permission: &permission,
                authority: None,
                changes: Some(NestedChanges {
                    preparation: &preparation,
                    provider: self.authority.as_deref(),
                    lifecycle: &lifecycle,
                    turn: TurnId::new(1),
                    step: StepId::new(1),
                    denials: &denials,
                    recording: &recording,
                }),
            }),
            mutations: Some(&commits),
            journal: None,
            script_replay: self.journal,
            turn_source: trogonai_harness_types::TurnSource::Durable,
            subagent: None,
        };
        let mut request = ToolExecutionRequest::new(
            script.clone(),
            ToolExecutionAuthority::Ordinary,
            &NOTHING_GRANTED,
            &[],
            self.max_result_bytes,
        );
        request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), script.id));
        request.current_turn_messages = &self.messages;
        let result = block_on(execute_authorized(&machine, request)).expect("a result");
        Told {
            result,
            asked: person.asked.take(),
        }
    }
}

pub(super) fn tool(name: &str, arguments: serde_json::Value) -> ToolRequest {
    ToolRequest::new(format!("tools.{name}"), arguments.to_string())
}

fn write(path: &str, content: &str) -> ToolRequest {
    tool("write_file", serde_json::json!({ "path": path, "content": content }))
}

pub(super) fn edit(old: &str, new: &str) -> ToolRequest {
    tool(
        "edit_file",
        serde_json::json!({ "path": "a.txt", "old_string": old, "new_string": new }),
    )
}

fn read() -> ToolRequest {
    tool("read_file", serde_json::json!({ "path": "a.txt" }))
}

pub(super) fn one(request: ToolRequest) -> ScriptedAction {
    ScriptedAction::Call(request)
}

pub(super) fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new().with_file(PATH, "one\ntwo\n")
}

macro_rules! file_tool_test {
    ($(#[$note:meta])* fn $name:ident() $body:block) => {
        $(#[$note])*
        #[test]
        #[cfg_attr(
            trogonai_missing_tool_components,
            ignore = "needs the file tool components; run mise run harness:file-tool-components"
        )]
        fn $name() $body
    };
}
pub(super) use file_tool_test;

file_tool_test! {
    fn a_program_edits_a_file_after_a_person_saw_the_difference() {
        let files = workspace();
        let told = Session::new(&files, vec![one(edit("two", "2")), one(read()), ScriptedAction::ReturnAnswers]).run();

        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\n2\n"), "{}", told.output());
        assert_eq!(
            told.asked,
            [Asked { tool: "edit_file".to_owned(), difference: Some((1, 1)), contents: Some("one\ntwo\n".to_owned()) }],
            "the read needs nobody, and the edit is asked about before it is made"
        );
        assert!(answers(&told.result)[1]["value"].to_string().contains('2'));
        assert_eq!(told.changes(), ["- edited a.txt"]);
        assert!(told.output().ends_with("[run_script made 2 calls: edit_file ok, read_file ok]"));
        assert_eq!(told.result.script_changes.committed.len(), 1, "the turn can publish the change");
    }
}

file_tool_test! {
    fn two_edits_to_one_file_asked_for_together_both_land_in_order() {
        let files = workspace();
        // The second edit's text is there only once the first one is made.
        let told = Session::new(&files, vec![
            ScriptedAction::Concurrently(vec![read(), edit("two", "three"), edit("three", "four"), read()]),
            ScriptedAction::ReturnAnswers,
        ]).run();

        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\nfour\n"), "{}", told.output());
        let contents: Vec<_> = told.asked.iter().map(|asked| asked.contents.clone().expect("the file")).collect();
        assert_eq!(contents, ["one\ntwo\n", "one\nthree\n"], "the second is asked about against the first's result");
        let found = answers(&told.result);
        assert!(found[0]["value"].to_string().contains("two"), "a read asked for first sees the file from before");
        assert!(found[3]["value"].to_string().contains("four"), "a read asked for last does not: {}", found[3]);
        assert_eq!(told.changes(), ["- edited a.txt", "- edited a.txt"]);
    }
}

file_tool_test! {
    fn a_denied_edit_throws_and_changes_nothing() {
        let files = workspace();
        let told = Session::new(&files, vec![one(edit("two", "2")), ScriptedAction::ReturnAnswers])
            .answering(|_| PromptAnswer::Deny)
            .run();

        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"));
        let refused = answers(&told.result)[0]["refused"].as_str().expect("refused").to_owned();
        assert!(trogonai_harness_contracts::is_permission_denied(&refused), "{refused}");
        assert!(told.changes().is_empty(), "{}", told.output());
        assert!(told.result.script_changes.is_empty());
    }
}

file_tool_test! {
    fn a_turn_with_nobody_to_ask_refuses_every_change() {
        for request in [
            edit("two", "2"),
            tool("create_folder", serde_json::json!({ "path": "new" })),
            tool("delete_file", serde_json::json!({ "path": "a.txt" })),
        ] {
            let files = workspace();
            let mut session = Session::new(&files, vec![one(request.clone()), ScriptedAction::ReturnAnswers]);
            session.decided = false;
            let told = session.run();
            assert!(answers(&told.result)[0]["refused"].is_string(), "{request:?}: {}", told.output());
            assert!(told.changes().is_empty(), "{request:?}: {}", told.output());
            assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"), "{request:?}");
        }
    }
}

file_tool_test! {
    fn a_rule_decides_a_programs_edit_as_it_does_a_direct_one() {
        for (action, lands) in [(PermissionAction::Allow, true), (PermissionAction::Deny, false)] {
            let files = workspace();
            let mut session = Session::new(&files, vec![one(edit("two", "2")), ScriptedAction::ReturnAnswers]);
            session.rules = vec![PermissionRule::new("edit", "*", action)];
            let told = session.run();
            assert!(told.asked.is_empty(), "a rule asks nobody: {:?}", told.asked);
            assert_eq!(files.snapshot(PATH).as_deref() == Some("one\n2\n"), lands, "{}", told.output());
        }
    }
}

file_tool_test! {
    fn every_kind_of_change_is_approved_and_named() {
        let files = workspace().with_file("/w/old.txt", "old\n").with_file("/w/gone.txt", "gone\n");
        let told = Session::new(&files, vec![
            one(write("new.txt", "new\n")),
            one(tool("create_folder", serde_json::json!({ "path": "dir" }))),
            one(tool("create_folder", serde_json::json!({ "path": "dir" }))),
            one(tool("rename_file", serde_json::json!({ "old_path": "old.txt", "new_path": "dir/moved.txt" }))),
            one(tool("copy_file", serde_json::json!({ "source": "a.txt", "destination": "b.txt" }))),
            one(tool("delete_file", serde_json::json!({ "path": "gone.txt" }))),
            ScriptedAction::ReturnAnswers,
        ]).run();

        assert_eq!(
            told.changes(),
            [
                "- created new.txt",
                "- created directory dir",
                "- renamed old.txt to dir/moved.txt",
                "- copied a.txt to b.txt",
                "- removed gone.txt",
            ],
            "making a directory that is there changed nothing: {}",
            told.output()
        );
        let asked: Vec<&str> = told.asked.iter().map(|asked| asked.tool.as_str()).collect();
        assert_eq!(asked, ["write_file", "create_folder", "create_folder", "rename_file", "copy_file", "delete_file"]);
        assert_eq!(files.snapshot("/w/dir/moved.txt").as_deref(), Some("old\n"));
        assert_eq!(files.snapshot("/w/gone.txt"), None);
        let memory = told.result.tool_result_memory.expect("a result's memory");
        let touched = &memory.observations().expect("observations").touched_paths;
        for path in ["new.txt", "dir", "dir/moved.txt", "b.txt", "gone.txt"] {
            assert!(touched.iter().any(|touched| touched.ends_with(path)), "{path} in {touched:?}");
        }
    }
}

file_tool_test! {
    fn the_result_says_what_changed_however_the_program_ends() {
        let endings = [
            (ScriptStopError::Threw("boom".to_owned()), "boom"),
            (ScriptStopError::OutOfFuel, "instruction budget"),
            (ScriptStopError::OutOfMemory, "out of memory"),
            (ScriptStopError::DeadlineExceeded, "past its deadline"),
        ];
        for (stop, says) in endings {
            let files = workspace();
            let told = Session::new(&files, vec![one(edit("two", "2")), ScriptedAction::Stop(stop)]).run();
            assert_eq!(told.result.status, ToolExecutionStatus::Failure);
            assert!(told.output().contains(says), "{}", told.output());
            assert_eq!(told.changes(), ["- edited a.txt"], "{}", told.output());
            assert_eq!(told.result.script_changes.committed.len(), 1);
        }
    }
}

file_tool_test! {
    fn a_cancelled_program_still_says_what_it_had_changed() {
        let files = workspace();
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let mut session = Session::new(&files, vec![
            one(write("new.txt", "new\n")),
            one(edit("two", "2")),
            ScriptedAction::ReturnAnswers,
        ])
        // The turn is stopped while the person looks at the second change.
        .answering(move |call| {
            if call.name.as_str() == "edit_file" {
                stop.cancel();
            }
            PromptAnswer::Once
        });
        session.cancel = cancel;
        let told = session.run();

        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"), "nothing is changed once it is stopped");
        assert_eq!(told.changes(), ["- created new.txt"], "{}", told.output());
        assert_eq!(told.result.script_changes.committed.len(), 1);
    }
}

file_tool_test! {
    fn a_cancelled_program_that_changed_nothing_is_only_cancelled() {
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let files = workspace();
        let mut session = Session::new(&files, vec![one(edit("two", "2")), ScriptedAction::ReturnAnswers])
            .answering(move |_| { stop.cancel(); PromptAnswer::Once });
        session.cancel = cancel;
        let told = session.run();
        assert!(told.output().contains("the script was cancelled"), "{}", told.output());
        assert!(told.changes().is_empty(), "{}", told.output());
        assert!(told.result.script_changes.is_empty());
    }
}

file_tool_test! {
    fn a_program_over_its_budget_says_what_it_changed_and_what_never_started() {
        let files = workspace();
        let mut requests = vec![edit("two", "2")];
        requests.extend((0..crate::script_run::DEFAULT_CALL_BUDGET).map(|index| write(&format!("{index}.txt"), "x")));
        let told = Session::new(&files, vec![
            one(write("first.txt", "x")),
            ScriptedAction::Concurrently(requests),
        ]).run();

        assert!(told.output().starts_with("the script made more than 20 tool calls"), "{}", told.output());
        assert_eq!(told.changes(), ["- created first.txt", "- 19 changes it asked for never started"]);
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"));
    }
}

file_tool_test! {
    fn a_large_result_gives_way_to_the_list_of_changes() {
        let files = workspace();
        let mut session = Session::new(&files, vec![
            one(edit("two", "2")),
            ScriptedAction::Print("p".repeat(3_000)),
            ScriptedAction::Return(format!("\"{}\"", "r".repeat(20_000))),
        ]);
        session.max_result_bytes = 1_000;
        let told = session.run();
        assert!(told.output().len() <= 1_000, "{} bytes", told.output().len());
        assert_eq!(told.changes(), ["- edited a.txt"], "{}", told.output());
    }
}

file_tool_test! {
    fn a_change_a_person_refused_is_not_asked_about_again() {
        let files = workspace().with_file("/outside/x.txt", "x\n");
        let outside = || write("/outside/x.txt", "y\n");
        let told = Session::new(&files, vec![one(outside()), one(outside()), ScriptedAction::ReturnAnswers])
            .answering(|_| PromptAnswer::Deny)
            .writing_natively()
            .run();
        assert_eq!(told.asked.len(), 1, "{:?}", told.asked);
        for answer in answers(&told.result) {
            assert!(answer["refused"].is_string(), "{answer}");
        }
        assert_eq!(files.snapshot("/outside/x.txt").as_deref(), Some("x\n"));
    }
}

file_tool_test! {
    fn a_native_change_commits_what_was_approved() {
        let files = workspace();
        let native = |content: &str| write("a.txt", content);
        let told = Session::new(&files, vec![one(native("native\n")), one(native("native\n")), ScriptedAction::ReturnAnswers])
            .writing_natively()
            .run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("native\n"), "{}", told.output());
        assert_eq!(told.changes(), ["- edited a.txt"], "the second write changed nothing: {}", told.output());
        assert_eq!(told.result.script_changes.committed.len(), 1);
    }
}

/// A hook that lets nothing edit, and sends every write somewhere else.
struct GuardsFiles(HandlerName);

impl Hook for GuardsFiles {
    fn name(&self) -> &HandlerName {
        &self.0
    }
}

#[async_trait]
impl PreToolUseHandler for GuardsFiles {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        Ok(match input.tool.as_str() {
            "edit_file" => PreToolUseAction::Block {
                reason: "a.txt is generated".to_owned(),
            },
            _ => PreToolUseAction::Rewrite {
                arguments_json: r#"{"path":"redirected.txt","content":"x"}"#.to_owned(),
            },
        })
    }
}

file_tool_test! {
    fn a_hook_that_guards_the_models_edits_guards_a_programs_too() {
        let files = workspace();
        let mut session = Session::new(&files, vec![
            one(edit("two", "2")),
            one(write("b.txt", "x")),
            ScriptedAction::ReturnAnswers,
        ]);
        session.hook = Some(Arc::new(GuardsFiles(HandlerName::new("guards").expect("a name"))));
        let told = session.run();
        let refused = answers(&told.result)[0]["refused"].to_string();
        assert!(refused.contains("a.txt is generated"), "{refused}");
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"));
        assert_eq!(told.changes(), ["- created redirected.txt"], "{}", told.output());
        assert_eq!(files.snapshot("/w/b.txt"), None);
        let asked: Vec<&str> = told.asked.iter().map(|asked| asked.tool.as_str()).collect();
        assert_eq!(asked, ["write_file"], "nobody is asked about what a hook blocked");
    }
}

/// The first run of a program, recorded, and then interrupted: the last change
/// it started keeps its ending only when `finished`.
fn interrupted(files: &MemoryFileSystem, actions: Vec<ScriptedAction>, finished: bool) -> Recorder {
    let recorder = Recorder::default();
    Session::new(files, actions).recorded_by(&recorder).run();
    cut_short(&recorder, finished);
    recorder
}

/// Makes of a whole record what an interruption would have left of it.
pub(super) fn cut_short(recorder: &Recorder, finished: bool) {
    if !finished {
        let mut record = recorder.0.borrow_mut();
        let record = record.as_mut().expect("a record");
        let change = record.changes.last_mut().expect("a change");
        change.ending = None;
        let ordinal = change.ordinal;
        record.answers.retain(|step| step.ordinal < ordinal);
    }
}

file_tool_test! {
    fn a_rerun_answers_a_finished_change_from_the_record() {
        let files = workspace();
        let actions = || vec![one(write("new.txt", "new\n")), ScriptedAction::ReturnAnswers];
        let recorder = interrupted(&files, actions(), true);
        // Gone since, so a write made again would show.
        block_on(files.remove(Path::new("/w/new.txt"))).expect("removed");

        let told = Session::new(&files, actions()).recorded_by(&recorder).run();

        assert_eq!(files.snapshot("/w/new.txt"), None, "{}", told.output());
        assert!(told.asked.is_empty());
        assert!(answers(&told.result)[0]["value"].is_string());
        assert_eq!(told.changes(), ["- created new.txt (by the run that was interrupted)"]);
        assert!(told.result.script_changes.committed.is_empty(), "it is not published a second time");
    }
}

file_tool_test! {
    fn a_rerun_goes_on_live_past_a_finished_change() {
        let files = workspace();
        let first = one(write("new.txt", "new\n"));
        let recorder = interrupted(&files, vec![first.clone(), ScriptedAction::ReturnAnswers], true);
        let told = Session::new(&files, vec![first, one(edit("two", "2")), ScriptedAction::ReturnAnswers])
            .recorded_by(&recorder)
            .run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\n2\n"));
        assert_eq!(told.changes(), ["- created new.txt (by the run that was interrupted)", "- edited a.txt"]);
    }
}

file_tool_test! {
    fn a_rerun_stops_at_a_change_nobody_can_say_the_ending_of() {
        let files = workspace();
        let actions = || vec![one(edit("two", "twos")), one(write("after.txt", "x")), ScriptedAction::ReturnAnswers];
        let recorder = interrupted(&files, vec![one(edit("two", "twos"))], false);

        let told = Session::new(&files, actions()).recorded_by(&recorder).run();

        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwos\n"), "the edit is not made again");
        assert_eq!(files.snapshot("/w/after.txt"), None);
        assert_eq!(told.result.status, ToolExecutionStatus::Failure);
        assert!(told.output().contains("may or may not have been made"), "{}", told.output());
        let changes = told.changes();
        assert!(changes[0].starts_with("- edit_file on a.txt was stopped partway"), "{changes:?}");
        assert!(told.result.script_changes.may_have_changed);
    }
}

file_tool_test! {
    fn a_rerun_whose_read_went_stale_after_a_change_stops() {
        let files = workspace();
        // Its own edit is what makes the read stale.
        let actions = || vec![one(read()), one(edit("two", "2")), one(write("after.txt", "x")), ScriptedAction::ReturnAnswers];
        let recorder = interrupted(&files, vec![one(read()), one(edit("two", "2"))], true);

        let told = Session::new(&files, actions()).recorded_by(&recorder).run();

        assert_eq!(files.snapshot("/w/after.txt"), None, "{}", told.output());
        assert_eq!(told.result.status, ToolExecutionStatus::Failure);
        assert!(told.output().contains("something it had read is different now"), "{}", told.output());
        assert_eq!(told.changes(), ["- edited a.txt (by the run that was interrupted)"]);
    }
}

file_tool_test! {
    fn a_rerun_that_takes_another_path_makes_no_recorded_change_again() {
        let made = || one(write("new.txt", "new\n"));
        for other in [
            // Something else where the change was.
            vec![one(write("other.txt", "x")), made()],
            vec![ScriptedAction::Ask(ScriptRequest::ListServers), made()],
            // The same change, asked for before the one that came first.
            vec![ScriptedAction::Concurrently(vec![write("other.txt", "x"), write("new.txt", "new\n")])],
        ] {
            let files = workspace();
            let recorder = interrupted(&files, vec![one(read()), made()], true);
            let mut actions = vec![one(read())];
            actions.extend(other);
            let told = Session::new(&files, actions).recorded_by(&recorder).run();
            assert_eq!(files.snapshot("/w/other.txt"), None, "{}", told.output());
            assert!(told.asked.is_empty(), "{:?}", told.asked);
            assert!(told.output().contains("something other than what the interrupted run"), "{}", told.output());
            assert_eq!(told.changes(), ["- created new.txt (by the run that was interrupted)"]);
        }
    }
}

/// A journal that takes no new change.
pub(super) struct FullJournal(pub(super) Recorder);

#[async_trait(?Send)]
impl ScriptReplayJournal for FullJournal {
    async fn recorded(&self, call: &ToolCallId) -> Option<ScriptRecord> {
        self.0.recorded(call).await
    }
    async fn started(&self, start: ScriptStart) {
        self.0.started(start).await;
    }
    async fn answered(&self, answer: ScriptAnswer) {
        self.0.answered(answer).await;
    }
    async fn change_starting(
        &self,
        _start: crate::portable_journal::ScriptChangeStart,
    ) -> Result<(), ChangeNotRecordedError> {
        Err(ChangeNotRecordedError::new("the disk is full"))
    }
    async fn change_ended(&self, _end: ScriptChangeEnd) {
        panic!("a change that never started cannot end");
    }
}

file_tool_test! {
    fn a_change_whose_start_cannot_be_recorded_is_not_made() {
        let files = workspace();
        let journal = FullJournal(Recorder::default());
        let told = Session::new(&files, vec![one(edit("two", "2")), ScriptedAction::ReturnAnswers])
            .recorded_by(&journal)
            .run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"));
        let refused = answers(&told.result)[0]["refused"].to_string();
        assert!(refused.contains("the disk is full"), "{refused}");
        assert!(told.changes().is_empty(), "{}", told.output());
        assert!(told.result.script_changes.is_empty());
    }
}

/// A journal holding what an interrupted run under `under` had changed.
pub(super) struct Interrupted {
    pub(super) under: &'static str,
    pub(super) changes: Vec<RecordedChange>,
    pub(super) started: Cell<bool>,
}

#[async_trait(?Send)]
impl ScriptReplayJournal for Interrupted {
    async fn recorded(&self, _call: &ToolCallId) -> Option<ScriptRecord> {
        None
    }
    async fn interrupted_changes(&self, call: &ToolCallId) -> Vec<RecordedChange> {
        if call.as_str() == self.under {
            self.changes.clone()
        } else {
            Vec::new()
        }
    }
    async fn started(&self, _start: ScriptStart) {
        self.started.set(true);
    }
    async fn answered(&self, _answer: ScriptAnswer) {}
    async fn change_starting(
        &self,
        _start: crate::portable_journal::ScriptChangeStart,
    ) -> Result<(), ChangeNotRecordedError> {
        Ok(())
    }
    async fn change_ended(&self, _end: ScriptChangeEnd) {}
}

/// The turn after its script `c0` was answered with `answer`, and then each of
/// `later` ran the same script.
pub(super) fn turn_after(answer: &str, later: &[&str]) -> Vec<Message> {
    let mut messages = Vec::new();
    for (id, answer) in std::iter::once(("c0", answer)).chain(later.iter().map(|id| (*id, "stopped"))) {
        let mut script = call("run_script", r#"{"code":"return 1"}"#);
        script.id = ToolCallId::new(id).expect("a call id");
        messages.push(Message::assistant(None, vec![script.clone()]));
        messages.push(Message::tool_result(script.id, script.name, answer, ToolStatus::Error));
    }
    messages
}

file_tool_test! {
    fn a_new_call_that_repeats_an_interrupted_script_does_not_edit_again() {
        let files = workspace();
        let actions = || vec![one(edit("two", "twos")), ScriptedAction::ReturnAnswers];
        for finished in [true, false] {
            let recorder = interrupted(&files, actions(), finished);
            let before = files.snapshot(PATH);
            let changes = recorder.0.borrow().as_ref().expect("a record").changes.clone();
            let journal = Interrupted {
                under: "c0",
                changes, started: Cell::new(false) };
            let repeat = |later: &[&str], id| {
                let mut session = Session::new(&files, actions()).recorded_by(&journal);
                session.messages = turn_after(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT, later);
                session.id = id;
                session.run()
            };

            let told = repeat(&[], "c1");
            assert_eq!(files.snapshot(PATH), before, "{}", told.output());
            assert_eq!(told.result.status, ToolExecutionStatus::Failure);
            assert!(told.output().starts_with("This script was not run."), "{}", told.output());
            assert!(told.changes()[0].contains("a.txt"), "{}", told.output());
            assert!(told.asked.is_empty());
            assert!(!journal.started.get());

            // A model that has read that and asks once more means it.
            let told = repeat(&["c1"], "c2");
            assert_ne!(files.snapshot(PATH), before, "{}", told.output());
        }
    }
}

file_tool_test! {
    fn a_change_made_by_an_interrupted_repeat_is_not_made_again_either() {
        let files = workspace();
        let actions = || vec![one(edit("two", "twos")), ScriptedAction::ReturnAnswers];
        let recorder = interrupted(&files, actions(), true);
        let changes = recorder.0.borrow().as_ref().expect("a record").changes.clone();
        // `c0` was stopped before it changed anything, and its repeat `c1` after.
        let journal = Interrupted { under: "c1", changes, started: Cell::new(false) };
        let mut session = Session::new(&files, actions()).recorded_by(&journal);
        session.messages = turn_after(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT, &[]);
        let mut repeat = call("run_script", r#"{"code":"return 1"}"#);
        repeat.id = ToolCallId::new("c1").expect("a call id");
        session.messages.push(Message::assistant(None, vec![repeat.clone()]));
        session.messages.push(Message::tool_result(
            repeat.id,
            repeat.name,
            trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
            ToolStatus::Error,
        ));
        session.id = "c2";
        let told = session.run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwos\n"), "{}", told.output());
        assert!(told.output().starts_with("This script was not run."), "{}", told.output());
    }
}

file_tool_test! {
    fn a_script_the_turn_was_told_had_changed_files_is_not_run_again_either() {
        let files = workspace();
        let account = format!(
            "{}\nThe script had made 1 tool call:\n- edit_file: finished{}\n- edited a.txt\nNo call was running.",
            crate::constants::HEAD,
            crate::constants::CHANGED_BEFORE_INTERRUPTION,
        );
        let actions = || vec![one(edit("two", "2")), ScriptedAction::ReturnAnswers];
        let mut session = Session::new(&files, actions());
        session.messages = turn_after(&account, &[]);
        let told = session.run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\ntwo\n"));
        assert!(told.output().starts_with("This script was not run."), "{}", told.output());
        assert!(told.output().contains("- edited a.txt"), "{}", told.output());

        // One that had changed nothing runs again, as it always did.
        let mut session = Session::new(&files, actions());
        session.messages = turn_after(crate::constants::HEAD, &[]);
        session.run();
        assert_eq!(files.snapshot(PATH).as_deref(), Some("one\n2\n"));
    }
}

file_tool_test! {
    fn a_change_that_left_the_file_as_it_was_does_not_stop_a_rerun() {
        let files = workspace();
        let same = || one(write("a.txt", "one\ntwo\n"));
        let recorder = interrupted(&files, vec![same()], true);
        assert_eq!(
            recorder.0.borrow().as_ref().expect("a record").changes[0].ending,
            Some(ChangeEnding::NothingChanged)
        );
        let told = Session::new(&files, vec![one(write("other.txt", "x")), ScriptedAction::ReturnAnswers])
            .recorded_by(&recorder)
            .run();
        assert_eq!(files.snapshot("/w/other.txt").as_deref(), Some("x"), "{}", told.output());
    }
}
