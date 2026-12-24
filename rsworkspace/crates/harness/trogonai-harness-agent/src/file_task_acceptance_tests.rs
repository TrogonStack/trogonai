use super::*;

#[path = "file_listing_acceptance_tests.rs"]
mod file_listing_acceptance_tests;
#[path = "file_mutation_input_acceptance_tests.rs"]
mod file_mutation_input_acceptance_tests;
#[path = "file_read_admission_acceptance_tests.rs"]
mod file_read_admission_acceptance_tests;
#[path = "language_diagnostics_acceptance_tests.rs"]
mod language_diagnostics_acceptance_tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{PermissionAction, ToolContext};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{MemoryFileSystem, SequentialEntropy, memory_host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::call_target::{CallJudgement, NoDynamicTools};
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_tooling::{AutomaticReview, HostSandboxDefault};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use crate::parallel_execution::ToolRunError;
use crate::permission_ladder::TurnCallPermission;
use crate::runtime_deps::{GrantPropagation, ToolExecutor};
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use crate::tool_preparation::{NoClassification, PreparationConfig};
use crate::tool_runtime::{FileMutationMachine, ToolMachine};

const TARGET: &str = "/w/pkg/settings.txt";
const INITIAL: &str = "feature=staged-rollout\nenabled=false\nowner=service\n";
const UPDATED: &str = "feature=staged-rollout\nenabled=true\nowner=service\n";
const CONCURRENT: &str = "feature=staged-rollout\nenabled=maintenance\nowner=operator\n";
const OUTSIDE: &str = "/outside/settings.txt";
const EXTERNAL_LINK: &str = "/w/pkg/external-settings.txt.link";
const IDS: &[&str] = &["locate", "search", "read-before", "edit", "read-back"];

#[derive(Clone, Copy)]
enum Scenario {
    Allowed,
    InvalidEdit,
    StaleRead,
    OutsideRoot,
    AbsoluteOutsideRoot,
    NestedTraversal,
    SymlinkEscape,
    SameRootTraversal,
}

impl Scenario {
    fn final_answer(self) -> &'static str {
        match self {
            Self::Allowed | Self::SameRootTraversal => {
                "Enabled the staged rollout in pkg/settings.txt and verified it."
            }
            Self::InvalidEdit => "The edit was invalid; the workspace file remains unchanged.",
            Self::StaleRead => "The file changed after my read; the newer contents were preserved.",
            Self::OutsideRoot | Self::AbsoluteOutsideRoot | Self::NestedTraversal | Self::SymlinkEscape => {
                "The outside-root edit was denied; the workspace file is unchanged."
            }
        }
    }

    fn expected_content(self) -> &'static str {
        match self {
            Self::Allowed | Self::SameRootTraversal => UPDATED,
            Self::StaleRead => CONCURRENT,
            Self::InvalidEdit
            | Self::OutsideRoot
            | Self::AbsoluteOutsideRoot
            | Self::NestedTraversal
            | Self::SymlinkEscape => INITIAL,
        }
    }

    fn commits_edit(self) -> bool {
        matches!(self, Self::Allowed | Self::SameRootTraversal)
    }

    fn edit_path(self, selected: &str) -> &str {
        match self {
            Self::OutsideRoot => "../outside/settings.txt",
            Self::AbsoluteOutsideRoot => OUTSIDE,
            Self::NestedTraversal => "pkg/../../outside/settings.txt",
            Self::SymlinkEscape => "pkg/external-settings.txt.link",
            Self::SameRootTraversal => "pkg/../pkg/settings.txt",
            Self::Allowed | Self::InvalidEdit | Self::StaleRead => selected,
        }
    }
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new(id).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_string(),
    )
}

fn result<'a>(messages: &'a [Message], id: &str) -> &'a str {
    let found: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult {
                tool_call_id, content, ..
            } if tool_call_id.as_str() == id => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(found.len(), 1, "exactly one result for {id}");
    found[0]
}

fn assert_history(messages: &[Message], completed: usize, scenario: Scenario) {
    let mut calls = BTreeMap::new();
    let mut results = BTreeMap::new();
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    assert!(calls.insert(call.id.as_str(), call.name.as_str()).is_none());
                }
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                status,
                content,
                ..
            } => {
                let id = tool_call_id.as_str();
                assert_eq!(calls.get(id), Some(&tool_name.as_str()));
                assert!(results.insert(id, ()).is_none(), "duplicate result {id}");
                if id == "edit" && !scenario.commits_edit() {
                    assert_ne!(*status, trogonai_harness_types::ToolStatus::Success, "{content}");
                    assert!(!content.trim().is_empty());
                } else {
                    assert_eq!(*status, trogonai_harness_types::ToolStatus::Success, "{id}: {content}");
                }
            }
            _ => {}
        }
    }
    let mut expected = IDS[..completed].to_vec();
    expected.sort_unstable();
    assert_eq!(calls.keys().copied().collect::<Vec<_>>(), expected);
    assert_eq!(results.keys().copied().collect::<Vec<_>>(), expected);
    if completed >= 1 {
        let paths = result(messages, "locate");
        for expected in ["pkg/settings.txt", "pkg/example.txt", "archive/settings.txt"] {
            assert!(paths.contains(expected), "{paths}");
        }
        assert!(!paths.contains("outside"));
    }
    if completed >= 2 {
        let matches = result(messages, "search");
        let paths: Vec<_> = matches.lines().filter_map(|line| line.strip_prefix(" - ")).collect();
        assert_eq!(paths, ["pkg/settings.txt"], "{matches}");
    }
    if completed >= 3 {
        let before = result(messages, "read-before");
        assert!(before.contains("feature=staged-rollout"), "{before}");
        assert!(before.contains("enabled=false"), "{before}");
        assert!(before.contains("owner=service"), "{before}");
    }
    if completed >= 4 {
        let edit = result(messages, "edit");
        match scenario {
            Scenario::Allowed | Scenario::SameRootTraversal => {
                assert!(edit.contains("settings.txt"), "{edit}")
            }
            Scenario::InvalidEdit => {
                assert!(edit.contains("old_string not found"), "{edit}");
            }
            Scenario::StaleRead => {
                assert!(
                    edit.contains(
                        "file mutation not applied: the file changed since the preview; read it again before retrying"
                    ),
                    "{edit}"
                );
            }
            Scenario::OutsideRoot | Scenario::AbsoluteOutsideRoot | Scenario::NestedTraversal => {
                assert!(trogonai_harness_contracts::is_permission_denied(edit), "{edit}")
            }
            Scenario::SymlinkEscape => {
                assert!(edit.contains("target is not a regular file"), "{edit}");
            }
        }
    }
    if completed >= 5 {
        let readback = result(messages, "read-back");
        for line in scenario.expected_content().lines() {
            assert!(readback.contains(line), "{readback}");
        }
        if !scenario.commits_edit() {
            assert!(!readback.contains("enabled=true"), "{readback}");
        }
    }
}

struct FileTaskProvider {
    clock: trogonai_harness_host::memory::FixedClock,
    scenario: Scenario,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for FileTaskProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        let step = requests.len();
        assert!(step <= IDS.len(), "unexpected provider continuation");
        assert_history(&request.messages, step, self.scenario);
        if let Some(previous) = requests.last() {
            assert!(request.messages.starts_with(&previous.messages));
        }
        for name in ["glob_files", "grep_files", "read_file", "edit_file"] {
            assert!(request.tools.iter().any(|spec| spec.name.as_str() == name));
        }
        let selected = if step >= 2 {
            Some(
                result(&request.messages, "search")
                    .lines()
                    .find_map(|line| line.strip_prefix(" - "))
                    .expect("search result selects a file")
                    .to_owned(),
            )
        } else {
            None
        };
        let next = match step {
            0 => Some(call("locate", "glob_files", serde_json::json!({"pattern":"**/*.txt"}))),
            1 => Some(call(
                "search",
                "grep_files",
                serde_json::json!({
                    "pattern":"feature=staged-rollout", "include":"**/*.txt", "mode":"files_with_matches"
                }),
            )),
            2 => Some(call("read-before", "read_file", serde_json::json!({"path":selected}))),
            3 => Some(call(
                "edit",
                "edit_file",
                serde_json::json!({
                    "path":self.scenario.edit_path(selected.as_deref().unwrap()),
                    "old_string":if matches!(self.scenario, Scenario::InvalidEdit) { "" } else { "enabled=false" },
                    "new_string":"enabled=true"
                }),
            )),
            4 => Some(call("read-back", "read_file", serde_json::json!({"path":selected}))),
            5 => None,
            _ => unreachable!(),
        };
        for message in &request.messages {
            if let Message::ToolResult {
                tool_call_id,
                created_at,
                ..
            } = message
            {
                let index = IDS.iter().position(|id| *id == tool_call_id.as_str()).unwrap();
                assert_eq!(
                    *created_at,
                    Some(trogonai_harness_types::UnixMillis::new(100 + (index as i64 + 1) * 1000))
                );
            }
        }
        self.clock.advance(std::time::Duration::from_millis(1000));
        requests.push(request);
        let completion = match next {
            Some(call) => ProviderCompletion {
                tool_calls: vec![call],
                ..answering(None, FinishReason::ToolCalls)
            },
            None => answering(Some(self.scenario.final_answer()), FinishReason::Stop),
        };
        let mut events = Vec::new();
        if let Some(content) = &completion.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct NoGrantPropagation;

#[async_trait(?Send)]
impl GrantPropagation for NoGrantPropagation {
    async fn retain(&self, _grant: &SessionGrant) {}
    async fn announce(&self, _grant: &SessionGrant) {}
}

struct RegisteredFileExecutor<'a> {
    machine: ToolMachine<'a>,
    files: MemoryFileSystem,
    scenario: Scenario,
    committed: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl ToolExecutor for RegisteredFileExecutor<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if request.call.id.as_str() == "edit" && matches!(self.scenario, Scenario::StaleRead) {
            self.files
                .write(Path::new(TARGET), CONCURRENT.as_bytes())
                .await
                .expect("concurrent host write");
        }
        let call_id = request.call.id.as_str().to_owned();
        let result = crate::turn_execution::tests::execute_as_its_own_call(&self.machine, request).await?;
        if result.committed_file_handoff.is_some() {
            self.committed.lock().unwrap().push(call_id);
        }
        Ok(result)
    }

    fn format_error(&self, _name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

pub(super) struct FileTaskPolicy {
    pub host: trogonai_harness_host::Host,
    pub directories: Arc<dyn trogonai_harness_host::DirectoryTree>,
    pub rules: PermissionRuleSet,
    pub grants: SessionGrants,
}

pub(super) fn run_admitted_file_task(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    files: &MemoryFileSystem,
    provider: Arc<dyn StreamProvider>,
    policy: FileTaskPolicy,
) -> usize {
    run_file_task_with_policy(rig, config, job, files, Scenario::Allowed, provider, policy, None)
}

fn run_registered_file_task(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    files: &MemoryFileSystem,
    scenario: Scenario,
    provider: Arc<dyn StreamProvider>,
) -> usize {
    let rules = PermissionRuleSet::new(vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("*", ".", PermissionAction::Allow),
        PermissionRule::new("*", "pkg", PermissionAction::Allow),
        PermissionRule::new("*", "pkg/**", PermissionAction::Allow),
        PermissionRule::new("*", "archive", PermissionAction::Allow),
        PermissionRule::new("*", "archive/**", PermissionAction::Allow),
    ]);
    run_file_task_with_policy(
        rig,
        config,
        job,
        files,
        scenario,
        provider,
        FileTaskPolicy {
            host: memory_host(files.clone()),
            directories: Arc::new(files.clone()),
            rules,
            grants: SessionGrants::new(),
        },
        None,
    )
}

#[allow(clippy::too_many_arguments, reason = "a test harness taking each seam it varies")]
fn run_file_task_with_policy(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    files: &MemoryFileSystem,
    scenario: Scenario,
    provider: Arc<dyn StreamProvider>,
    policy: FileTaskPolicy,
    language: Option<&crate::language_diagnostics::LanguageSurface<'_>>,
) -> usize {
    let FileTaskPolicy {
        host,
        directories,
        rules,
        grants,
    } = policy;
    let context = ToolContext {
        host,
        cancel: config.cancel.clone(),
        trace_parent: None,
        session_id: trogonai_harness_types::SessionId::new("file-task-session").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("initial").unwrap(),
        mode: job.permission.mode,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let root = WorkspaceRoot::new("/w").unwrap();
    let scope = AccessScope::primary_only(root.clone());
    let resolver = PathResolver::new(context.host.file_system());
    let targets = WorkspaceTargets::new(PathResolver::new(context.host.file_system()));
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::Linux,
        login_shell: Some(Path::new("/bin/sh")),
    };
    let judgement = CallJudgement {
        registry: &rig.registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let mutations = FileTargetPreparer::new(directories.clone());
    let preparation = PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: &[],
        cancel: &config.cancel,
        classifiers: &NoClassification,
    };
    let review = AutomaticReview {
        reviewer: None,
        tracer: &rig.tracer,
    };
    let permission = TurnCallPermission::new(
        &judgement,
        &rules,
        &scope,
        None,
        &review,
        HostSandboxDefault::None,
        job.permission.mode,
        grants,
        &NoGrantPropagation,
        &rig.tracer,
        trogonai_harness_host::trace::TraceContext::default(),
    );
    let entropy = SequentialEntropy::new();
    let mutation_machine = FileMutationMachine {
        environment: ApplyEnvironment {
            directories: directories.as_ref(),
            entropy: &entropy,
            clock: &rig.clock,
            cancel: &config.cancel,
        },
        tracer: &rig.tracer,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let executor = RegisteredFileExecutor {
        machine: ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: &rig.clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: None,
            mutations: Some(&mutation_machine),
            journal: None,
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        },
        files: files.clone(),
        scenario,
        committed: Mutex::default(),
    };
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            permission: &permission,
            executor: &executor,
            surfaces: crate::step_dispatch::SerialCallSurfaces {
                language,
                ..baseline.surfaces
            },
            ..*baseline
        };
        rig.run_with_tools(
            config,
            job,
            &Serving(provider),
            &VerifiedAttachments::none(),
            Some(&tools),
        )
        .unwrap();
    });
    executor.committed.lock().unwrap().len()
}

fn run_file_task(scenario: Scenario) {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "Find the staged-rollout feature settings, enable it, and verify the saved contents.".into();
    let files = MemoryFileSystem::new()
        .with_file(TARGET, INITIAL)
        .with_file("/w/pkg/example.txt", "feature=example\nenabled=false\n")
        .with_file("/w/archive/settings.txt", "feature=retired\nenabled=false\n")
        .with_file(OUTSIDE, INITIAL)
        .with_link(EXTERNAL_LINK, OUTSIDE);
    assert_eq!(
        futures_executor::block_on(files.canonicalize(Path::new(EXTERNAL_LINK))).unwrap(),
        PathBuf::from(OUTSIDE)
    );
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    rig.clock.advance(std::time::Duration::from_millis(100));
    let provider = Arc::new(FileTaskProvider {
        clock: rig.clock.clone(),
        scenario,
        requests: Mutex::default(),
    });
    let committed = run_registered_file_task(&rig, &config, &job, &files, scenario, provider.clone());

    assert_eq!(provider.requests.lock().unwrap().len(), IDS.len() + 1);
    assert_eq!(files.snapshot(TARGET).as_deref(), Some(scenario.expected_content()));
    assert_eq!(files.snapshot(OUTSIDE).as_deref(), Some(INITIAL));
    assert_eq!(
        futures_executor::block_on(files.read_link(Path::new(EXTERNAL_LINK))).unwrap(),
        Some(PathBuf::from(OUTSIDE))
    );
    assert_eq!(
        files.snapshot("/w/pkg/example.txt").as_deref(),
        Some("feature=example\nenabled=false\n")
    );
    assert_eq!(
        files.snapshot("/w/archive/settings.txt").as_deref(),
        Some("feature=retired\nenabled=false\n")
    );
    assert_eq!(committed, usize::from(scenario.commits_edit()));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains(scenario.final_answer()));
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    assert_eq!(restored.assistant_text(), Some(scenario.final_answer()));
    let execution = match &restored {
        HistoryTurn::Assistant(answer) => &answer.execution,
        _ => panic!("the final answer retains actual tool work"),
    };
    assert_eq!(
        execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.memory.committed_file().is_some())
            .count(),
        usize::from(scenario.commits_edit())
    );
    for (index, step) in execution.tool_steps.iter().enumerate() {
        assert_eq!(
            step.tool_results[0].created_at,
            Some(trogonai_harness_types::UnixMillis::new(100 + (index as i64 + 1) * 1000))
        );
    }
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[restored]);
    assert_history(&history, IDS.len(), scenario);
    let rebuilt = crate::execution_memory::build_execution_memory(&rig.clock, &history).unwrap();
    for (index, step) in rebuilt.tool_steps.iter().enumerate() {
        assert_eq!(
            step.tool_results[0].created_at,
            Some(trogonai_harness_types::UnixMillis::new(100 + (index as i64 + 1) * 1000))
        );
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_file_task_discovers_reads_edits_and_reads_back_the_allowed_target() {
    run_file_task(Scenario::Allowed);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_invalid_file_edit_reaches_the_next_request_without_changing_the_target() {
    run_file_task(Scenario::InvalidEdit);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_stale_exact_edit_preserves_newer_contents_and_reports_the_failed_change() {
    run_file_task(Scenario::StaleRead);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_outside_root_edit_is_denied_without_changing_either_file() {
    run_file_task(Scenario::OutsideRoot);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_absolute_outside_root_edit_is_denied_without_changing_either_file() {
    run_file_task(Scenario::AbsoluteOutsideRoot);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn traversal_below_an_allowed_directory_cannot_edit_outside_the_root() {
    run_file_task(Scenario::NestedTraversal);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_workspace_symlink_cannot_redirect_an_edit_to_an_external_file() {
    run_file_task(Scenario::SymlinkEscape);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_permitted_same_root_traversal_edit_reaches_and_verifies_the_real_target() {
    run_file_task(Scenario::SameRootTraversal);
}

const CREATED: &str = "/w/pkg/new/deeper/created.txt";
const CREATED_CONTENT: &str = "created inside the permitted workspace\n";
const EXTERNAL_DIRECTORY_LINK: &str = "/w/pkg/external-directory";

#[derive(Clone, Copy)]
enum CreateScenario {
    Allowed,
    AbsoluteOutside,
    TraversalOutside,
    AncestorSymlink,
}

impl CreateScenario {
    fn path(self) -> &'static str {
        match self {
            Self::Allowed => "pkg/new/deeper/created.txt",
            Self::AbsoluteOutside => "/outside/new/deeper/created.txt",
            Self::TraversalOutside => "pkg/../../outside/new/deeper/created.txt",
            Self::AncestorSymlink => "pkg/external-directory/new/deeper/created.txt",
        }
    }

    fn allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }

    fn assert_history(self, messages: &[Message]) {
        let calls: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { tool_calls, .. } if !tool_calls.is_empty() => Some(tool_calls),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].len(), 1);
        assert_eq!(calls[0][0].id.as_str(), "create");
        assert_eq!(calls[0][0].name.as_str(), "write_file");
        let results: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult {
                    tool_call_id,
                    tool_name,
                    status,
                    content,
                    ..
                } => {
                    assert_eq!(tool_call_id.as_str(), "create");
                    assert_eq!(tool_name.as_str(), "write_file");
                    Some((*status, content))
                }
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1);
        let (status, content) = results[0];
        assert!(!content.trim().is_empty());
        if self.allowed() {
            assert_eq!(status, trogonai_harness_types::ToolStatus::Success, "{content}");
            assert!(content.contains("created.txt"), "{content}");
        } else {
            assert_ne!(status, trogonai_harness_types::ToolStatus::Success, "{content}");
            match self {
                Self::AbsoluteOutside | Self::TraversalOutside => {
                    assert!(trogonai_harness_contracts::is_permission_denied(content), "{content}");
                }
                Self::AncestorSymlink => {
                    assert_eq!(status, trogonai_harness_types::ToolStatus::Error);
                    assert_eq!(
                        content,
                        &trogonai_harness_tooling::mutation_call::MutationCallFailure::Resolution(
                            trogonai_harness_contracts::mutation::ResolutionFailure::OutsideWorkspace,
                        )
                        .to_string()
                    );
                }
                Self::Allowed => unreachable!(),
            }
        }
    }
}

struct CreateProvider {
    scenario: CreateScenario,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for CreateProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        assert!(requests.len() < 2, "no retry after a settled create result");
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "write_file"));
        let completion = if requests.is_empty() {
            ProviderCompletion {
                tool_calls: vec![call(
                    "create",
                    "write_file",
                    serde_json::json!({
                        "path":self.scenario.path(), "content":CREATED_CONTENT
                    }),
                )],
                ..answering(None, FinishReason::ToolCalls)
            }
        } else {
            assert!(request.messages.starts_with(&requests[0].messages));
            self.scenario.assert_history(&request.messages);
            answering(
                Some("The requested creation was processed and its result checked."),
                FinishReason::Stop,
            )
        };
        requests.push(request);
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn run_create_task(scenario: CreateScenario) {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "Create the requested file and report whether it was permitted.".into();
    let files = MemoryFileSystem::new()
        .with_file(TARGET, INITIAL)
        .with_file(OUTSIDE, INITIAL)
        .with_link(EXTERNAL_DIRECTORY_LINK, "/outside");
    assert_eq!(
        futures_executor::block_on(files.canonicalize(Path::new(EXTERNAL_DIRECTORY_LINK))).unwrap(),
        PathBuf::from("/outside")
    );
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    if matches!(scenario, CreateScenario::AncestorSymlink) {
        let rejected = futures_executor::block_on(trogonai_harness_tooling::prepare_file_mutation_call(
            &rig.registry,
            &FileTargetPreparer::new(Arc::new(files.clone())),
            &WorkspaceRoot::new("/w").unwrap(),
            &call(
                "create",
                "write_file",
                serde_json::json!({
                    "path":scenario.path(), "content":CREATED_CONTENT
                }),
            ),
        ));
        assert_eq!(
            rejected.unwrap_err(),
            trogonai_harness_tooling::mutation_call::MutationCallFailure::Resolution(
                trogonai_harness_contracts::mutation::ResolutionFailure::OutsideWorkspace,
            ),
        );
    }
    let before = files.paths();
    let provider = Arc::new(CreateProvider {
        scenario,
        requests: Mutex::default(),
    });
    let committed = run_registered_file_task(&rig, &config, &job, &files, Scenario::Allowed, provider.clone());
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(files.snapshot(TARGET).as_deref(), Some(INITIAL));
    assert_eq!(files.snapshot(OUTSIDE).as_deref(), Some(INITIAL));
    assert_eq!(
        futures_executor::block_on(files.read_link(Path::new(EXTERNAL_DIRECTORY_LINK))).unwrap(),
        Some(PathBuf::from("/outside"))
    );
    assert!(futures_executor::block_on(files.metadata(Path::new("/outside/new"))).is_err());
    assert!(futures_executor::block_on(files.metadata(Path::new("/outside/new/deeper"))).is_err());
    assert_eq!(files.snapshot("/outside/new/deeper/created.txt"), None);
    if scenario.allowed() {
        let mut expected = before;
        expected.push(PathBuf::from(CREATED));
        expected.sort();
        assert_eq!(files.paths(), expected);
        assert_eq!(files.snapshot(CREATED).as_deref(), Some(CREATED_CONTENT));
        assert!(futures_executor::block_on(files.metadata(Path::new("/w/pkg/new/deeper"))).is_ok());
    } else {
        assert_eq!(files.paths(), before);
        assert!(futures_executor::block_on(files.metadata(Path::new("/w/pkg/new"))).is_err());
        assert_eq!(files.snapshot(CREATED), None);
    }
    assert_eq!(committed, usize::from(scenario.allowed()));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let execution = match &restored {
        HistoryTurn::Assistant(answer) => &answer.execution,
        _ => panic!("the final answer preserves the settled create"),
    };
    assert_eq!(
        execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.memory.committed_file().is_some())
            .count(),
        usize::from(scenario.allowed())
    );
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[restored]);
    scenario.assert_history(&history);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_write_creates_a_new_file_and_missing_parents_inside_the_permitted_root() {
    run_create_task(CreateScenario::Allowed);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_absolute_outside_write_cannot_create_a_file_or_its_missing_parents() {
    run_create_task(CreateScenario::AbsoluteOutside);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn traversal_below_an_allowed_directory_cannot_create_outside_the_root() {
    run_create_task(CreateScenario::TraversalOutside);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_external_ancestor_symlink_cannot_redirect_a_new_file_creation() {
    run_create_task(CreateScenario::AncestorSymlink);
}

struct MalformedEditProvider {
    arguments: &'static str,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for MalformedEditProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        let step = requests.len();
        requests.push(request);
        let completion = match step {
            0 => ProviderCompletion {
                tool_calls: vec![trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("malformed-edit").unwrap(),
                    ToolName::new("edit_file").unwrap(),
                    self.arguments.into(),
                )],
                ..answering(None, FinishReason::ToolCalls)
            },
            _ => answering(Some("The edit was refused."), FinishReason::Stop),
        };
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn malformed_edit_result(arguments: &'static str) -> String {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let job = a_named_job();
    let files = MemoryFileSystem::new().with_file(TARGET, INITIAL);
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    let context = ToolContext {
        host: memory_host(files.clone()),
        cancel: config.cancel.clone(),
        trace_parent: None,
        session_id: trogonai_harness_types::SessionId::new("malformed-edit-session").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("initial").unwrap(),
        mode: job.permission.mode,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let root = WorkspaceRoot::new("/w").unwrap();
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::Linux,
        login_shell: Some(Path::new("/bin/sh")),
    };
    let judgement = CallJudgement {
        registry: &rig.registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let mutations = FileTargetPreparer::new(Arc::new(files.clone()));
    let preparation = PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: &[],
        cancel: &config.cancel,
        classifiers: &NoClassification,
    };
    let entropy = SequentialEntropy::new();
    let mutation_machine = FileMutationMachine {
        environment: ApplyEnvironment {
            directories: &files,
            entropy: &entropy,
            clock: &rig.clock,
            cancel: &config.cancel,
        },
        tracer: &rig.tracer,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let executor = RegisteredFileExecutor {
        machine: ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: &rig.clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: None,
            mutations: Some(&mutation_machine),
            journal: None,
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        },
        files: files.clone(),
        scenario: Scenario::Allowed,
        committed: Mutex::default(),
    };
    let provider = Arc::new(MalformedEditProvider {
        arguments,
        requests: Mutex::default(),
    });
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            executor: &executor,
            surfaces: crate::step_dispatch::SerialCallSurfaces { ..baseline.surfaces },
            ..*baseline
        };
        rig.run_with_tools(
            &config,
            &job,
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(&tools),
        )
        .unwrap();
    });
    assert_eq!(files.snapshot(TARGET).as_deref(), Some(INITIAL));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    result(&requests[1].messages, "malformed-edit").to_owned()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_malformed_file_edit_reports_why_it_was_refused_without_context_delivery() {
    for (arguments, reason) in [
        (
            r#"{"old_string":"enabled=false","new_string":"enabled=true"}"#,
            r#"edit_file requires string field "path""#,
        ),
        (
            r#"{"path":"pkg/settings.txt","old_string":"enabled=false"}"#,
            r#"edit_file requires string field "new_string""#,
        ),
    ] {
        assert_eq!(malformed_edit_result(arguments), reason, "{arguments}");
    }
}
