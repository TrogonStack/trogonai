use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::{Directory, DirectoryTree, FsError};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_tooling::mutation_call::{MutationCallFailure, prepare_file_mutation_call};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};
use trogonai_harness_workspace::{MAX_PATH_BYTES, WorkspaceRoot};

use super::{FileTaskPolicy, run_admitted_file_task};

const CONTENT_LIMIT: usize = 4 * 1024 * 1024;
const TARGET: &str = "/w/pkg/note.txt";
const GENERATED: &str = "/w/pkg/generated.txt";
const SENTINEL: &str = "/outside/sentinel.txt";
const FINAL: &str = "The mutation result has been checked.";

struct ObservedTargets {
    files: MemoryFileSystem,
    roots: AtomicUsize,
}

#[async_trait]
impl DirectoryTree for ObservedTargets {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        self.roots.fetch_add(1, Ordering::Relaxed);
        self.files.root().await
    }
}

struct MutationProvider {
    calls: Vec<ToolCall>,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for MutationProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        let step = requests.len();
        assert!(step <= self.calls.len(), "finite mutation script");
        for call in &self.calls[..step] {
            assert!(request.messages.iter().any(|message| matches!(message,
                Message::Assistant { tool_calls, .. } if tool_calls.iter().any(|seen| seen.id == call.id && seen.name == call.name)
            )));
            assert!(request.messages.iter().any(|message| matches!(message,
                Message::ToolResult { tool_call_id, tool_name, .. } if tool_call_id == &call.id && tool_name == &call.name
            )));
        }
        requests.push(request);
        let completion = match self.calls.get(step) {
            Some(call) => ProviderCompletion {
                tool_calls: vec![call.clone()],
                ..answering(None, FinishReason::ToolCalls)
            },
            None => answering(Some(FINAL), FinishReason::Stop),
        };
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(name).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_string(),
    )
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file(TARGET, "before\n")
        .with_file(SENTINEL, "outside unchanged\n")
}

fn observed(files: &MemoryFileSystem) -> Arc<ObservedTargets> {
    Arc::new(ObservedTargets {
        files: files.clone(),
        roots: AtomicUsize::new(0),
    })
}

struct Journey {
    provider: Arc<MutationProvider>,
    committed: usize,
}

impl Journey {
    fn result(&self, id: &str) -> (ToolStatus, String) {
        let requests = self.provider.requests.lock().unwrap();
        requests
            .last()
            .unwrap()
            .messages
            .iter()
            .find_map(|message| match message {
                Message::ToolResult {
                    tool_call_id,
                    status,
                    content,
                    ..
                } if tool_call_id.as_str() == id => Some((*status, content.clone())),
                _ => None,
            })
            .expect("executed or refused call reaches the next provider request")
    }
}

fn run(files: &MemoryFileSystem, directories: Arc<ObservedTargets>, calls: Vec<ToolCall>, deny_edit: bool) -> Journey {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(files, "/w");
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Auto;
    job.prompt = "Apply only the permitted file mutation and report its outcome.".into();
    let mut rules = vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("*", ".", PermissionAction::Allow),
        PermissionRule::new("*", "pkg", PermissionAction::Allow),
        PermissionRule::new("*", "pkg/**", PermissionAction::Allow),
    ];
    if deny_edit {
        rules.push(PermissionRule::new("edit_file", "pkg/**", PermissionAction::Deny));
    }
    let expected_requests = calls.len() + 1;
    let provider = Arc::new(MutationProvider {
        calls,
        requests: Mutex::default(),
    });
    let committed = run_admitted_file_task(
        &rig,
        &config,
        &job,
        files,
        provider.clone(),
        FileTaskPolicy {
            host: memory_host(files.clone()),
            directories,
            rules: PermissionRuleSet::new(rules),
            grants: SessionGrants::new(),
        },
    );
    assert_eq!(provider.requests.lock().unwrap().len(), expected_requests);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(rig.closing.finished.lock().unwrap().len(), 1);
    assert_eq!(files.snapshot(SENTINEL).as_deref(), Some("outside unchanged\n"));
    Journey { provider, committed }
}

fn assert_input_refused(call: ToolCall, expected: &str) {
    let files = files();
    let initial_paths = files.paths();
    let directories = observed(&files);
    let registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    let preparation = futures_executor::block_on(prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(directories.clone()),
        &WorkspaceRoot::new("/w").unwrap(),
        &call,
    ));
    assert!(matches!(preparation, Err(MutationCallFailure::Arguments(ref reason)) if reason == expected));
    assert_eq!(
        directories.roots.load(Ordering::Relaxed),
        0,
        "the typed argument refusal precedes target preparation"
    );
    let id = call.id.as_str().to_owned();
    let journey = run(&files, directories.clone(), vec![call], false);
    let (status, content) = journey.result(&id);
    assert_eq!(status, ToolStatus::Error, "{}", &content[..content.len().min(300)]);
    assert!(!trogonai_harness_contracts::is_permission_denied(&content));
    assert_eq!(
        directories.roots.load(Ordering::Relaxed),
        0,
        "the production loop must not acquire a mutation target"
    );
    assert_eq!(journey.committed, 0);
    assert_eq!(files.snapshot(TARGET).as_deref(), Some("before\n"));
    assert!(files.snapshot(GENERATED).is_none());
    assert_eq!(files.paths(), initial_paths);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_oversized_write_is_refused_before_mutation_target_preparation() {
    assert_input_refused(
        call(
            "write_file",
            serde_json::json!({"path":"pkg/generated.txt", "content":"x".repeat(CONTENT_LIMIT + 1)}),
        ),
        "write_file failed: content exceeds the 4 MiB preparation limit",
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_oversized_edit_old_string_is_refused_before_target_preparation() {
    assert_input_refused(
        call(
            "edit_file",
            serde_json::json!({"path":"pkg/note.txt", "old_string":"x".repeat(CONTENT_LIMIT + 1), "new_string":"after"}),
        ),
        "edit_file failed: old_string exceeds the 4 MiB preparation limit",
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_oversized_edit_new_string_is_refused_before_target_preparation() {
    assert_input_refused(
        call(
            "edit_file",
            serde_json::json!({"path":"pkg/note.txt", "old_string":"before", "new_string":"x".repeat(CONTENT_LIMIT + 1)}),
        ),
        "edit_file failed: new_string exceeds the 4 MiB preparation limit",
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn overlimit_mutation_paths_are_argument_failures_before_target_preparation() {
    for call in [
        call(
            "write_file",
            serde_json::json!({"path":"p".repeat(MAX_PATH_BYTES + 1), "content":"after"}),
        ),
        call(
            "edit_file",
            serde_json::json!({"path":"p".repeat(MAX_PATH_BYTES + 1), "old_string":"before", "new_string":"after"}),
        ),
    ] {
        assert_input_refused(
            call,
            "file mutation preparation failed: path exceeds the preparation limit",
        );
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_exact_limit_write_commits_under_the_real_workspace_policy() {
    let files = files();
    let directories = observed(&files);
    let content = "x".repeat(CONTENT_LIMIT);
    let journey = run(
        &files,
        directories.clone(),
        vec![call(
            "write_file",
            serde_json::json!({"path":"pkg/generated.txt", "content":content}),
        )],
        false,
    );
    assert_eq!(journey.result("write_file").0, ToolStatus::Success);
    assert_eq!(journey.committed, 1);
    assert!(directories.roots.load(Ordering::Relaxed) > 0);
    let saved = files.snapshot(GENERATED).unwrap();
    assert_eq!(saved.as_bytes(), content.as_bytes());
    assert_eq!(files.snapshot(TARGET).as_deref(), Some("before\n"));
}

fn edit_calls() -> Vec<ToolCall> {
    vec![
        call("read_file", serde_json::json!({"path":"pkg/note.txt"})),
        call(
            "edit_file",
            serde_json::json!({"path":"pkg/note.txt", "old_string":"before", "new_string":"after"}),
        ),
    ]
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_valid_edit_changes_bytes_and_records_a_committed_receipt() {
    let files = files();
    let journey = run(&files, observed(&files), edit_calls(), false);
    assert_eq!(journey.result("read_file").0, ToolStatus::Success);
    assert_eq!(journey.result("edit_file").0, ToolStatus::Success);
    assert_eq!(journey.committed, 1);
    assert_eq!(files.snapshot(TARGET).as_deref(), Some("after\n"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_denied_edit_preserves_bytes_without_a_committed_receipt() {
    let files = files();
    let journey = run(&files, observed(&files), edit_calls(), true);
    assert_eq!(journey.result("read_file").0, ToolStatus::Success);
    let (status, content) = journey.result("edit_file");
    assert_eq!(status, ToolStatus::Denied);
    assert!(trogonai_harness_contracts::is_permission_denied(&content));
    let refusal: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(refusal["error"]["reason"], "policy_denied");
    assert_eq!(journey.committed, 0);
    assert_eq!(files.snapshot(TARGET).as_deref(), Some("before\n"));
}
