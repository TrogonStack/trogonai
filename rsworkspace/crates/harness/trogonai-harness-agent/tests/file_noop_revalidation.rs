//! Prepared equality disclosures still require a current file and admitted call.

#![allow(clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_agent::file_mutation_execution::execute;
use trogonai_harness_agent::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, MemoryFileSystem};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, FilePermissions, FileSystem};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::{
    FileMutationAdmission, FileMutationPreflight, FileMutationRequest, PendingFileMutation, admit_file_mutation,
    approved_change, prepare_file_mutation_call,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

const PATH: &str = "/workspace/parent/note.txt";
const CONTENT: &str = "approved contents\n";

struct Fixture {
    files: MemoryFileSystem,
    root: WorkspaceRoot,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    clock: FixedClock,
    entropy: FixedEntropy,
    cancel: CancelToken,
}

impl Fixture {
    fn new() -> Self {
        Self {
            files: MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_directory("/workspace/parent")
                .with_file(PATH, CONTENT),
            root: WorkspaceRoot::new("/workspace").expect("workspace"),
            rules: PermissionRuleSet::default(),
            grants: SessionGrants::new(),
            clock: FixedClock::new(),
            entropy: FixedEntropy::repeating([0x5a]),
            cancel: CancelToken::new(),
        }
    }

    fn request(&self) -> FileMutationRequest<'_> {
        FileMutationRequest {
            root: &self.root,
            mode: PermissionMode::Ask,
            rules: &self.rules,
            session_grants: &self.grants,
            local_grants: &self.grants,
            can_prompt: true,
            session_state: None,
            prepare_permission_identity: false,
        }
    }

    /// The real `write_file` component, over this fixture's files.
    fn write_component(&self) -> trogonai_harness_tooling::Registry {
        let mut registry = trogonai_harness_tooling::Registry::new();
        assert!(
            trogonai_harness_tool_roles::test_components::register_file_tools(
                &mut registry,
                &["write_file"],
                Path::new("/workspace"),
                Arc::new(self.files.clone()),
                Arc::new(self.files.clone()),
            ),
            "the tool components are built"
        );
        registry
    }

    fn prepare(&self) -> (ToolCall, PendingFileMutation) {
        let call = ToolCall::local(
            ToolCallId::new("write-call").expect("call"),
            ToolName::new("write_file").expect("registered name"),
            serde_json::json!({"path":"parent/note.txt", "content":CONTENT}).to_string(),
        );
        let prepared = block_on(prepare_file_mutation_call(
            &self.write_component(),
            &FileTargetPreparer::new(Arc::new(self.files.clone())),
            &self.root,
            &call,
        ))
        .expect("registered mutation call");
        let FileMutationAdmission::Pending(pending) =
            admit_file_mutation(&call, prepared, &self.request()).expect("admission")
        else {
            panic!("an unresolved write must be prepared before approval");
        };
        (call, pending)
    }

    fn authorize<'a>(
        &self,
        pending: PendingFileMutation,
        change: &'a trogonai_harness_tooling::MutationChange,
    ) -> FileExecutionAuthorization<'a> {
        let authorization = match pending.settle(change, &self.request()).expect("settlement") {
            FileMutationPreflight::Allowed(authorization) => authorization,
            other => panic!("the workspace equality disclosure is permitted: {other:?}"),
        };
        assert!(authorization.prepared().expect("prepared change").is_noop());
        authorization
    }

    fn execute(&self, call: &ToolCall, authorization: FileExecutionAuthorization<'_>) -> ToolExecutionResult {
        block_on(execute(
            &ApplyEnvironment {
                directories: &self.files,
                entropy: &self.entropy,
                clock: &self.clock,
                cancel: &self.cancel,
            },
            &Tracer::disabled(),
            call,
            authorization,
            None,
        ))
        .expect("tool result")
    }
}

fn assert_refused(result: &ToolExecutionResult, detail: &str) {
    assert_eq!(result.status, ToolExecutionStatus::Failure, "{}", result.model_output);
    assert_eq!(result.status_detail.as_deref(), Some(detail));
    assert!(result.committed_file_handoff.is_none());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_prepared_noop_does_not_report_success_after_the_file_content_changes() {
    let fixture = Fixture::new();
    let (call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    let original_identity = block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity");
    let newer = "replacement edits\n";
    assert_eq!(newer.len(), CONTENT.len());
    block_on(fixture.files.write(Path::new(PATH), newer.as_bytes())).expect("concurrent edit");
    assert_eq!(
        block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity"),
        original_identity
    );

    let result = fixture.execute(&call, authorization);

    assert_refused(&result, "stale preview");
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(newer));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_prepared_noop_does_not_report_success_after_the_file_is_removed() {
    let fixture = Fixture::new();
    let (call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    block_on(fixture.files.remove(Path::new(PATH))).expect("remove target");

    assert_refused(&fixture.execute(&call, authorization), "stale preview");
    assert!(fixture.files.snapshot(PATH).is_none());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_prepared_noop_rejects_a_replacement_file_even_with_identical_contents() {
    let fixture = Fixture::new();
    let (call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    let identity = block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity");
    block_on(fixture.files.remove(Path::new(PATH))).expect("remove target");
    block_on(fixture.files.write(Path::new(PATH), CONTENT.as_bytes())).expect("replacement file");
    assert_ne!(
        block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity"),
        identity
    );

    assert_refused(&fixture.execute(&call, authorization), "stale preview");
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(CONTENT));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_cancelled_noop_is_not_reported_as_successful() {
    let fixture = Fixture::new();
    let (call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    fixture.cancel.cancel();

    assert_refused(&fixture.execute(&call, authorization), "cancelled");
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(CONTENT));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_noop_cannot_disclose_success_for_different_call_arguments() {
    let fixture = Fixture::new();
    let (mut call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    call.arguments_json = serde_json::json!({"path":"note.txt", "content":"different"}).to_string();

    assert_refused(&fixture.execute(&call, authorization), "rejected");
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(CONTENT));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_noop_cannot_disclose_success_for_a_different_tool() {
    let fixture = Fixture::new();
    let (mut call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    call.name = ToolName::new("read_file").expect("another registered name");

    assert_refused(&fixture.execute(&call, authorization), "rejected");
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(CONTENT));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_valid_noop_preserves_the_readonly_file_and_creates_no_staged_entries() {
    let mut fixture = Fixture::new();
    fixture.files = fixture.files.with_permissions(PATH, FilePermissions::from_mode(0o444));
    let (call, pending) = fixture.prepare();
    let change = block_on(approved_change(
        &fixture.files,
        pending.input(),
        pending.policy_targets(),
    ))
    .expect("read prepared contents");
    let authorization = fixture.authorize(pending, &change);
    let identity = block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity");
    let entries = block_on(fixture.files.read_dir(Path::new("/workspace/parent"))).expect("entries");

    let result = fixture.execute(&call, authorization);

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(result.model_output.contains("already contains the requested content"));
    assert!(result.committed_file_handoff.is_none());
    assert_eq!(fixture.files.snapshot(PATH).as_deref(), Some(CONTENT));
    assert_eq!(
        block_on(fixture.files.entry_identity(Path::new(PATH))).expect("identity"),
        identity
    );
    assert_eq!(
        block_on(fixture.files.read_dir(Path::new("/workspace/parent"))).expect("entries"),
        entries
    );
    assert_eq!(fixture.files.permissions(PATH), Some(FilePermissions::from_mode(0o444)));
}
