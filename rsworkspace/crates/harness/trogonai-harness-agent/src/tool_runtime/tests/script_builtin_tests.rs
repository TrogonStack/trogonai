//! A program calling the turn's read-only file tools as `tools.<name>`.
//!
//! The tools are host tools the application admitted, which is how the file
//! tool components are served, so each call needs an admitted turn and the
//! authority its approval produced, exactly as in a real session.

use std::collections::BTreeMap;

use trogonai_harness_contracts::permission::{ResolvedReadDecision, ResolvedReadTarget};
use trogonai_harness_contracts::{
    DenialReason, FileRead, HostToolConcurrency, HostToolEffect, HostToolReplayPolicy, PermissionDecision,
    PermissionGate, ReadTracker, ToolAdvertisement,
};
use trogonai_harness_host::ToolRequest;
use trogonai_harness_host::memory::ScriptedAction;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome};
use trogonai_harness_tooling::host_tool_runtime::HostToolInvocation;
use trogonai_harness_tooling::read_access::ReadExecutionAuthority;
use trogonai_harness_tools::run_script::{RunScriptTool, ScriptReach};
use trogonai_harness_types::ReadCoverage;
use trogonai_harness_types::hash::ContentHash;

use super::script_run_tests::{Counting, Recorder, answers, call_mcp, with_sandbox};
use super::*;

const PACKAGE: &str = r#"{"name":"app"}"#;

/// The files a workspace holds, served the way a file tool component answers.
struct Files {
    contents: BTreeMap<&'static str, &'static str>,
    /// Every call that reached the executor: its id, its path, and whether an
    /// approved target outside the workspace came with it.
    served: Mutex<Vec<(String, String, bool)>>,
}

impl Files {
    fn holding(contents: &[(&'static str, &'static str)]) -> Arc<Self> {
        Arc::new(Self {
            contents: contents.iter().copied().collect(),
            served: Mutex::default(),
        })
    }

    fn served(&self) -> Vec<(String, String, bool)> {
        self.served.lock().expect("not poisoned").clone()
    }
}

#[async_trait(?Send)]
impl HostToolExecutor for Files {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied("no admitted turn".to_owned()))
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        let arguments: serde_json::Value = serde_json::from_str(&invocation.arguments_json).expect("JSON arguments");
        let path = arguments["path"].as_str().expect("a path").to_owned();
        self.served.lock().expect("not poisoned").push((
            invocation.call_id.as_str().to_owned(),
            path.clone(),
            invocation.approved_read.is_some(),
        ));
        let Some(contents) = self.contents.get(path.as_str()) else {
            return Err(ToolError::Failed(format!("not found: {path}")));
        };
        Ok(ToolOutcome::text(*contents)
            .reading(FileRead {
                path: PathBuf::from("/w").join(&path),
                modified: None,
                content_hash: ContentHash::of(contents.as_bytes()),
            })
            .covering(ReadCoverage::FileShown))
    }
}

fn read_definition(name: &str) -> HostToolDefinition {
    HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new(name).expect("a tool name"),
            description: "Read a file".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::PathExisting,
            permission_category: None,
        },
        approval_policy: ApprovalPolicy::Standard,
        requires_approval: false,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: HostToolExecutionPolicy::new(
            HostToolEffect::ReadOnly,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Idempotent,
        )
        .expect("a read policy"),
        advertised: true,
        guidance: None,
        presentation: CallPresentation::new(ToolActivityKind::Read),
        file_mutation: None,
        arguments: ArgumentMapping::default(),
    }
}

/// A registry serving `definition` from `files`, an embedder's own reader, a
/// tool that changes things, and the script tool that reaches them.
fn registry(definition: HostToolDefinition, files: &Arc<Files>) -> Registry {
    let mut registry = Registry::new();
    HostToolRuntime::from_admitted_definitions(vec![definition], Arc::clone(files) as Arc<dyn HostToolExecutor>)
        .expect("an admitted reader")
        .register_into(&mut registry)
        .expect("a free name");
    let mut embedders = read_definition("embedder_lookup");
    embedders.requires_approval = true;
    HostToolRuntime::from_definitions(vec![embedders], Arc::clone(files) as Arc<dyn HostToolExecutor>)
        .expect("an embedder's reader")
        .register_into(&mut registry)
        .expect("a free name");
    let mut writes = Probe::new("write_file");
    writes.spec.risk = ToolRisk::Reversible;
    registry.register(Arc::new(writes)).expect("a free name");
    let script = RunScriptTool::reaching(&ScriptReach::of(&registry, |_| true, false)).expect("a file tool to call");
    registry.register(Arc::new(script)).expect("a free name");
    registry
}

/// A session with file tools, no MCP and no language servers, whose program
/// performs `actions`.
fn session(gate: Arc<dyn PermissionGate>, files: &Arc<Files>, actions: Vec<ScriptedAction>) -> Fixtures {
    let mut fixtures = Fixtures::new();
    fixtures.dispatcher = Dispatcher::new(registry(read_definition("read_file"), files), gate);
    fixtures.context.host = memory_host(
        MemoryFileSystem::new()
            .with_file("/w/a.rs", "one\ntwo\n")
            .with_file("/outside/secret.txt", "secret\n"),
    );
    fixtures.context.mode = PermissionMode::Ask;
    with_sandbox(fixtures, actions)
}

fn workspace() -> Arc<Files> {
    Files::holding(&[("a.rs", "one\ntwo\n"), ("package.json", PACKAGE)])
}

fn tools(name: &str, arguments: &str) -> ToolRequest {
    ToolRequest::new(format!("tools.{name}"), arguments)
}

fn read(path: &str) -> ToolRequest {
    tools("read_file", &serde_json::json!({ "path": path }).to_string())
}

/// Runs the script call `c1` on `machine`, admitted in turn 1.
fn run_admitted(machine: &ToolMachine<'_>) -> ToolExecutionResult {
    let call = call("run_script", r#"{"code":"return 1"}"#);
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id));
    block_on(execute_authorized(machine, request)).expect("a result")
}

fn refusal(actions: Vec<ScriptedAction>) -> String {
    let result = run_admitted(&session(Arc::new(AllowAll), &workspace(), actions).machine());
    answers(&result)[0]["refused"].as_str().expect("refused").to_owned()
}

#[test]
fn a_program_reads_files_without_mcp_or_language_servers() {
    let files = workspace();
    let fixtures = session(
        Arc::new(AllowAll),
        &files,
        vec![
            ScriptedAction::Call(read("a.rs")),
            ScriptedAction::Concurrently(vec![read("package.json"), read("missing.rs")]),
            ScriptedAction::ReturnAnswers,
        ],
    );

    let result = run_admitted(&fixtures.machine());

    assert_eq!(result.status, ToolExecutionStatus::Success, "{}", result.model_output);
    let found = answers(&result);
    assert_eq!(found[0]["value"], "one\ntwo\n");
    assert_eq!(
        found[1]["value"], PACKAGE,
        "a JSON file arrives as its text, like any other"
    );
    assert_eq!(found[2]["refused"], "not found: missing.rs");
    assert!(
        result.model_output.contains("[run_script made 3 calls: read_file ok, "),
        "{}",
        result.model_output
    );
    let ids: Vec<String> = files.served().into_iter().map(|(id, _, _)| id).collect();
    assert_eq!(ids, ["c1:script:1", "c1:script:2", "c1:script:3"]);
}

#[test]
fn a_wrong_name_is_answered_with_the_tools_a_program_can_call() {
    let reason = refusal(vec![
        ScriptedAction::Call(tools("read", "{}")),
        ScriptedAction::ReturnAnswers,
    ]);
    assert_eq!(reason, "tools.read does not exist; tools has read_file.");
}

#[test]
fn an_mcp_tool_named_through_tools_is_pointed_at_mcp_call() {
    let actions = vec![
        ScriptedAction::Call(tools("mcp__docs__list", "{}")),
        ScriptedAction::ReturnAnswers,
    ];
    let fixtures = session(Arc::new(AllowAll), &workspace(), actions).admitting(Ok(ValidationResult::Valid));
    let refused = answers(&run_admitted(&fixtures.machine())).remove(0)["refused"].to_string();
    assert!(refused.contains("call it with mcp.call"), "{refused}");
}

#[test]
fn only_an_admitted_reader_is_callable_and_a_script_cannot_start_another() {
    for name in ["write_file", "embedder_lookup"] {
        let reason = refusal(vec![
            ScriptedAction::Call(tools(name, r#"{"path":"a.rs"}"#)),
            ScriptedAction::ReturnAnswers,
        ]);
        assert_eq!(
            reason,
            format!("{name} is a built-in tool a script cannot call; tools has read_file.")
        );
    }
    for request in [
        tools("run_script", r#"{"code":"return 1"}"#),
        ToolRequest::new("run_script", r#"{"code":"return 1"}"#),
    ] {
        let reason = refusal(vec![ScriptedAction::Call(request), ScriptedAction::ReturnAnswers]);
        assert!(reason.contains("a script cannot start another script"), "{reason}");
    }
}

#[test]
fn a_built_in_named_through_mcp_call_is_pointed_at_tools() {
    let reason = refusal(vec![
        ScriptedAction::Call(ToolRequest::new("read_file", r#"{"path":"a.rs"}"#)),
        ScriptedAction::ReturnAnswers,
    ]);
    assert!(reason.contains("call it as tools.read_file(arguments)"), "{reason}");
}

#[test]
fn what_a_program_reads_is_not_reported_as_read_by_the_model() {
    let files = workspace();
    let tracker = Arc::new(Mutex::new(ReadTracker::new()));
    let mut fixtures = session(
        Arc::new(AllowAll),
        &files,
        vec![
            ScriptedAction::Call(read("a.rs")),
            ScriptedAction::Return("1".to_owned()),
        ],
    );
    fixtures.dispatcher = Dispatcher::new(fixtures.dispatcher.registry().clone(), Arc::new(AllowAll))
        .with_read_tracker(Arc::clone(&tracker));

    let script = run_admitted(&fixtures.machine());

    assert!(script.model_output.contains("read_file ok"), "{}", script.model_output);
    assert!(tracker.lock().expect("not poisoned").is_empty());
    let memory = script.tool_result_memory.expect("a result's memory");
    assert!(
        memory
            .observations()
            .is_none_or(|observed| observed.read.is_none() && observed.coverage.is_none())
    );

    // The same read made by the model itself is reported, so the program's was withheld.
    let direct = call("read_file", r#"{"path":"a.rs"}"#);
    let mut request = ToolExecutionRequest::new(
        direct.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), direct.id));
    let direct = block_on(execute_authorized(&fixtures.machine(), request)).expect("a result");
    assert!(tracker.lock().expect("not poisoned").lookup("/w/a.rs").is_some());
    let memory = direct.tool_result_memory.expect("a result's memory");
    assert!(memory.observations().is_some_and(|observed| observed.read.is_some()));
}

#[test]
fn the_turns_journal_holds_the_script_and_none_of_its_calls() {
    let fixtures = session(
        Arc::new(AllowAll),
        &workspace(),
        vec![
            ScriptedAction::Call(read("a.rs")),
            ScriptedAction::Call(read("package.json")),
            ScriptedAction::ReturnAnswers,
        ],
    );
    run_admitted(&fixtures.machine());
    let journalled: Vec<String> = fixtures
        .journalled()
        .iter()
        .map(|call| call.name().text().to_owned())
        .collect();
    assert_eq!(journalled, ["run_script"]);
}

/// Admits the script, and leaves every read to whoever approves it.
struct AsksAboutReads;

impl ToolAdvertisement for AsksAboutReads {}

#[async_trait]
impl PermissionGate for AsksAboutReads {
    fn resolved_read(&self, _: &ToolSpec, _: &ResolvedReadTarget, _: &ToolContext) -> ResolvedReadDecision {
        ResolvedReadDecision::NeedsApproval
    }

    async fn evaluate(
        &self,
        spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        if spec.name.as_str() == "run_script" {
            PermissionDecision::allow("the program was approved")
        } else {
            PermissionDecision::Ask {
                reason: "confirm the read".into(),
                suggested_grants: Vec::new(),
            }
        }
    }
}

/// An approver that says yes to every read, holding the file it was asked
/// about when it is told to, as the prompt for an outside path does.
struct ApprovesReads {
    context: ToolContext,
    spec: ToolSpec,
    holds: bool,
    asked: Mutex<Vec<String>>,
}

impl ApprovesReads {
    fn of(fixtures: &Fixtures, holds: bool) -> Self {
        Self {
            context: fixtures.context.for_call(fixtures.context.call_id.clone()),
            spec: read_definition("read_file").spec,
            holds,
            asked: Mutex::default(),
        }
    }
}

#[async_trait(?Send)]
impl crate::step_run::CallPermission for ApprovesReads {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        _change: &'grant crate::step_run::CallChange,
        _authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
        _revalidation: Option<&crate::tool_contracts::LivePermissionRevalidation<'grant>>,
        _review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, crate::tool_admission::PermissionRequestFailedError> {
        self.asked
            .lock()
            .expect("not poisoned")
            .push(call.arguments_json.clone());
        let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).expect("JSON arguments");
        let authority = if self.holds {
            let path = arguments["path"].as_str().expect("a path");
            ToolExecutionAuthority::ScopedRead(
                ReadExecutionAuthority::capture_for_call(&self.spec, path, &arguments, &self.context, &call.id)
                    .await
                    .expect("the file is there"),
            )
        } else {
            ToolExecutionAuthority::Ordinary
        };
        Ok(PermissionOutcome::Admitted {
            authority,
            human_approval: HumanApprovalProvenance::Once,
            feedback: None,
            auto_review: None,
        })
    }
}

fn run_approved(fixtures: &Fixtures, approver: &ApprovesReads) -> ToolExecutionResult {
    let mut machine = fixtures.machine();
    machine.approver = Some(crate::tool_contracts::NestedCallApprover {
        permission: approver,
        authority: None,
        changes: None,
    });
    run_admitted(&machine)
}

#[test]
fn an_approved_read_outside_the_workspace_reaches_the_tool_with_the_file_it_was_approved_for() {
    const OUTSIDE: &str = "/outside/secret.txt";
    let actions = || vec![ScriptedAction::Call(read(OUTSIDE)), ScriptedAction::ReturnAnswers];
    let files = Files::holding(&[(OUTSIDE, "secret\n")]);

    let fixtures = session(Arc::new(AsksAboutReads), &files, actions());
    let result = run_approved(&fixtures, &ApprovesReads::of(&fixtures, true));
    assert_eq!(answers(&result)[0]["value"], "secret\n", "{}", result.model_output);
    assert_eq!(
        files.served(),
        [("c1:script:1".to_owned(), OUTSIDE.to_owned(), true)],
        "the approved target travels with the call"
    );

    // Without the held file the live gate has only its own answer, which is to ask.
    let fixtures = session(Arc::new(AsksAboutReads), &files, actions());
    let result = run_approved(&fixtures, &ApprovesReads::of(&fixtures, false));
    assert!(answers(&result)[0]["refused"].is_string(), "{}", result.model_output);
    assert_eq!(files.served().len(), 1, "a read nobody approved never reaches the tool");
}

#[test]
fn an_approval_covers_the_arguments_a_renamed_tool_runs_with() {
    let files = workspace();
    let mut definition = read_definition("Read");
    definition.arguments = ArgumentMapping::default()
        .renaming("file_path", "path")
        .expect("one rename");
    let mut fixtures = session(
        Arc::new(AsksAboutReads),
        &files,
        vec![
            ScriptedAction::Call(tools("Read", r#"{"file_path":"a.rs"}"#)),
            ScriptedAction::ReturnAnswers,
        ],
    );
    fixtures.dispatcher = Dispatcher::new(registry(definition, &files), Arc::new(AsksAboutReads));
    let approver = ApprovesReads::of(&fixtures, false);

    let result = run_approved(&fixtures, &approver);

    assert_eq!(
        *approver.asked.lock().expect("not poisoned"),
        [r#"{"path":"a.rs"}"#],
        "the approver judges what the tool will be given"
    );
    assert_eq!(answers(&result)[0]["value"], "one\ntwo\n", "{}", result.model_output);
}

#[test]
fn a_rule_that_denies_a_read_reaches_the_program_as_its_refusal() {
    struct Denies;
    impl ToolAdvertisement for Denies {}
    #[async_trait]
    impl PermissionGate for Denies {
        async fn evaluate(
            &self,
            spec: &ToolSpec,
            _requires_approval: bool,
            _arguments: &serde_json::Value,
            _context: &ToolContext,
        ) -> PermissionDecision {
            if spec.name.as_str() == "run_script" {
                return PermissionDecision::allow("the program was approved");
            }
            PermissionDecision::Deny {
                reason: "a rule denies it".into(),
                denial: DenialReason::PolicyDenied,
                rule: None,
            }
        }
    }
    let files = workspace();
    let fixtures = session(
        Arc::new(Denies),
        &files,
        vec![ScriptedAction::Call(read("a.rs")), ScriptedAction::ReturnAnswers],
    );
    let result = run_approved(&fixtures, &ApprovesReads::of(&fixtures, false));
    let refused = answers(&result)[0]["refused"].as_str().expect("refused").to_owned();
    assert!(trogonai_harness_contracts::is_permission_denied(&refused), "{refused}");
    assert!(files.served().is_empty());
}

/// How a program holds its calls: one after another, or all open at once.
#[derive(Clone, Copy, Debug)]
enum Held {
    Blocking,
    Deferred,
}

/// A program that reads `a.rs`, then calls an MCP tool, run on a session whose
/// `a.rs` holds `contents`, answering from and recording into `recorder`.
///
/// Returns what the model is told, how many reads ran, and how many MCP calls
/// reached the server.
fn rerun(held: Held, recorder: &Recorder, contents: &'static str) -> (ToolExecutionResult, usize, usize) {
    let files = Files::holding(&[("a.rs", contents)]);
    let calls = vec![read("a.rs"), ToolRequest::new("mcp__docs__list", "{}")];
    let mut actions = match held {
        Held::Blocking => vec![ScriptedAction::Call(read("a.rs")), call_mcp("mcp__docs__list")],
        Held::Deferred => vec![ScriptedAction::Concurrently(calls)],
    };
    actions.push(ScriptedAction::ReturnAnswers);
    let mut fixtures = session(Arc::new(AllowAll), &files, actions).admitting(Ok(ValidationResult::Valid));
    let counting = Arc::new(Counting::default());
    fixtures.dynamic_tools = Some(Arc::clone(&counting) as Arc<dyn DynamicToolCaller>);
    let mut machine = fixtures.machine();
    machine.script_replay = Some(recorder);
    let result = run_admitted(&machine);
    (result, files.served().len(), counting.reached())
}

#[test]
fn a_rerun_makes_a_recorded_read_again_and_goes_on_along_the_record_when_it_still_matches() {
    for held in [Held::Blocking, Held::Deferred] {
        let recorder = Recorder::default();
        let (first, reads, calls) = rerun(held, &recorder, "one\n");
        assert_eq!((reads, calls), (1, 1), "{held:?}");
        let recorded = recorder.ordinals();

        let (again, reads, calls) = rerun(held, &recorder, "one\n");

        assert_eq!(reads, 1, "{held:?}: the read is made again");
        assert_eq!(calls, 0, "{held:?}: the MCP call is answered from the record");
        assert_eq!(answers(&again), answers(&first), "{held:?}");
        assert!(
            again.model_output.contains("; 1 answered from the journal]"),
            "{held:?}: {}",
            again.model_output
        );
        assert_eq!(recorder.ordinals(), recorded, "{held:?}: nothing new was recorded");
    }
}

#[test]
fn a_rerun_whose_file_changed_drops_the_record_and_goes_on_live() {
    for held in [Held::Blocking, Held::Deferred] {
        let recorder = Recorder::default();
        rerun(held, &recorder, "one\n");

        let (again, reads, calls) = rerun(held, &recorder, "changed\n");

        assert_eq!(
            reads, 1,
            "{held:?}: the read is made once, not once to compare and once to answer"
        );
        assert_eq!(calls, 1, "{held:?}: nothing after the stale read is trusted");
        assert_eq!(answers(&again)[0]["value"], "changed\n", "{held:?}");
        assert!(
            !again.model_output.contains("answered from the journal"),
            "{held:?}: {}",
            again.model_output
        );
    }
}

#[test]
fn a_file_tool_runs_only_for_an_admitted_turn() {
    let files = workspace();
    let fixtures = session(
        Arc::new(AllowAll),
        &files,
        vec![ScriptedAction::Call(read("a.rs")), ScriptedAction::ReturnAnswers],
    );
    let result = block_on(execute_tool_call(
        &fixtures.machine(),
        &[],
        &NOTHING_GRANTED,
        call("run_script", r#"{"code":"return 1"}"#),
        8_000,
    ))
    .expect("a result");
    assert!(
        result.model_output.contains("did not carry admitted turn authority"),
        "{}",
        result.model_output
    );
    assert!(files.served().is_empty());
}

#[test]
fn a_childs_program_calls_only_the_tools_its_live_authority_names() {
    let files = workspace();
    let run_under = |tools: &[&str]| {
        let fixtures = session(
            Arc::new(AllowAll),
            &files,
            vec![ScriptedAction::Call(read("a.rs")), ScriptedAction::ReturnAnswers],
        );
        let mut live = LiveToolAuthority::new(7, "root", PermissionMode::Ask);
        live.tools = tools.iter().map(|tool| (*tool).to_owned()).collect();
        let live = crate::runtime_deps::ResolvedLiveToolAuthority {
            authority: live,
            decision: crate::runtime_deps::LiveToolAuthorityDecision::Allow,
        };
        let approver = ApprovesReads::of(&fixtures, false);
        let mut machine = fixtures.machine();
        machine.approver = Some(crate::tool_contracts::NestedCallApprover {
            permission: &approver,
            authority: Some(&live),
            changes: None,
        });
        answers(&run_admitted(&machine)).remove(0)
    };
    assert_eq!(run_under(&["run_script", "read_file"])["value"], "one\ntwo\n");
    assert!(run_under(&["run_script"])["refused"].is_string());
    assert_eq!(files.served().len(), 1);
}
