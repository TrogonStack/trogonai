use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MutationInput, PathSpan, PermissionTargetKind, PolicyEvaluatedFileTargets,
    ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope,
    TraversalState,
};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, MemoryFileSystem};
use trogonai_harness_host::{CancelToken, FileSystem};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_tooling::mutation::{FileExecutionAuthorization, MutationBinding};
use trogonai_harness_tooling::mutation_change::MutationChange;
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::mutation_prepare::{approved_change, prepared_mutation};
use trogonai_harness_types::{FileIdentity, ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId};

use crate::tool_contracts::ToolExecutionStatus;

use super::{Tracer, execute};

const PATH: &str = "/workspace/parent/note.txt";
const PARENT: &str = "/workspace/parent";
const ANCHOR: &str = "/workspace";
const ARGUMENTS: &str = r#"{"path":"parent/note.txt","content":"after\n"}"#;

fn identity_of(files: &MemoryFileSystem, path: &str) -> FileIdentity {
    block_on(files.entry_identity(Path::new(path))).expect("the entry is in the double")
}

fn components() -> Vec<PathSpan> {
    vec![
        PathSpan {
            start: ANCHOR.len() + 1,
            end: PARENT.len(),
        },
        PathSpan {
            start: PARENT.len() + 1,
            end: PATH.len(),
        },
    ]
}

fn proof(files: &MemoryFileSystem) -> PolicyEvaluatedFileTargets {
    proof_in(files, TraversalScope::Workspace)
}

/// The proof a walk would have produced for a parent that is already there.
fn proof_in(files: &MemoryFileSystem, scope: TraversalScope) -> PolicyEvaluatedFileTargets {
    let parent = identity_of(files, PARENT);
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: block_on(files.entry_identity(Path::new(PATH))).ok(),
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: PARENT.len(),
            expected_identity: Some(parent),
        },
    ];
    let anchor = TraversalAnchor {
        scope,
        path_end: ANCHOR.len(),
        identity: identity_of(files, ANCHOR),
        relative_components: components(),
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: PARENT.len(),
        state: TraversalState::Existing(parent),
    }];
    authorize_prepared(
        ResolvedFileMutationTargets::new(PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

fn write_input(content: &str) -> MutationInput {
    MutationInput::Write {
        path: "parent/note.txt".to_owned(),
        content: content.to_owned(),
    }
}

fn call(arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("write_file").expect("a tool name"),
        arguments.to_owned(),
    )
}

struct Fixture {
    files: MemoryFileSystem,
    clock: FixedClock,
    entropy: FixedEntropy,
    cancel: CancelToken,
}

impl Fixture {
    fn new(files: MemoryFileSystem) -> Self {
        Self {
            files,
            clock: FixedClock::new(),
            entropy: FixedEntropy::repeating([0x5a]),
            cancel: CancelToken::new(),
        }
    }

    fn environment(&self) -> ApplyEnvironment<'_> {
        ApplyEnvironment {
            directories: &self.files,
            entropy: &self.entropy,
            clock: &self.clock,
            cancel: &self.cancel,
        }
    }

    fn change(&self, input: &MutationInput, targets: &PolicyEvaluatedFileTargets) -> MutationChange {
        block_on(approved_change(&self.files, input, targets)).expect("the call can be prepared")
    }
}

fn authorization<'c>(
    change: &'c MutationChange,
    input: &MutationInput,
    targets: PolicyEvaluatedFileTargets,
) -> FileExecutionAuthorization<'c> {
    let prepared = prepared_mutation(change, MutationBinding::new("q-call", ARGUMENTS), input, targets)
        .expect("the change can be shown");
    FileExecutionAuthorization::from_prepared(input.clone(), prepared)
}

fn workspace_with_file(content: &str) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory(ANCHOR)
        .with_directory(PARENT)
        .with_file(PATH, content)
}

fn read(files: &MemoryFileSystem, path: &str) -> String {
    block_on(files.read_to_string(Path::new(path))).expect("the file is in the double")
}

#[test]
fn a_write_that_landed_names_what_it_wrote_and_how_much() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let input = write_input("after\n");
    let change = fixture.change(&input, &proof(&fixture.files));
    let authorization = authorization(&change, &input, proof(&fixture.files));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("the mutation can be carried out");

    assert_eq!(result.model_output, "wrote parent/note.txt (6 bytes)");
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(result.committed_file_handoff.is_some());
    assert!(result.prepared_result_memory.is_some());
    assert_eq!(read(&fixture.files, PATH), "after\n");
}

#[test]
fn a_call_admission_left_unprepared_is_prepared_before_it_commits() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let authorization = FileExecutionAuthorization::new(write_input("after\n"), proof(&fixture.files));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("the mutation can be carried out");

    assert_eq!(result.model_output, "wrote parent/note.txt (6 bytes)");
    assert_eq!(read(&fixture.files, PATH), "after\n");
}

#[test]
fn a_target_reached_out_of_the_workspace_is_named_by_the_path_it_really_is() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let authorization = FileExecutionAuthorization::new(
        write_input("after\n"),
        proof_in(&fixture.files, TraversalScope::External),
    );

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("the mutation can be carried out");

    assert_eq!(result.model_output, "wrote /workspace/parent/note.txt (6 bytes)");
}

#[test]
fn a_write_of_what_is_already_there_writes_nothing_and_says_so() {
    let fixture = Fixture::new(workspace_with_file("after\n"));
    let authorization = FileExecutionAuthorization::new(write_input("after\n"), proof(&fixture.files));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("the mutation can be carried out");

    assert_eq!(
        result.model_output,
        "No changes to parent/note.txt; it already contains the requested content"
    );
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(result.committed_file_handoff.is_none());
}

#[test]
fn a_change_the_file_cannot_carry_is_refused_before_anything_is_written() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let input = MutationInput::Edit {
        path: "parent/note.txt".to_owned(),
        old_string: "nothing like this".to_owned(),
        new_string: "after\n".to_owned(),
    };
    let authorization = FileExecutionAuthorization::new(input, proof(&fixture.files));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("a refusal is an answer");

    assert_eq!(result.model_output, "edit_file failed: old_string not found in file");
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(result.status_detail.as_deref(), Some("preflight failed"));
    assert_eq!(read(&fixture.files, PATH), "before\n");
}

#[test]
fn a_call_whose_arguments_no_longer_match_the_approval_is_rejected() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let input = write_input("after\n");
    let change = fixture.change(&input, &proof(&fixture.files));
    let authorization = authorization(&change, &input, proof(&fixture.files));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(r#"{"path":"parent/other.txt","content":"after\n"}"#),
        authorization,
        None,
    ))
    .expect("a rejection is an answer");

    assert_eq!(
        result.model_output,
        "file mutation rejected because the approved call no longer matches"
    );
    assert_eq!(result.status_detail.as_deref(), Some("rejected"));
    assert_eq!(read(&fixture.files, PATH), "before\n");
}

#[test]
fn a_turn_that_ended_before_the_write_is_cancelled_rather_than_failed() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let input = write_input("after\n");
    let change = fixture.change(&input, &proof(&fixture.files));
    let authorization = authorization(&change, &input, proof(&fixture.files));
    fixture.cancel.cancel();

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        None,
    ))
    .expect("a cancellation is an answer");

    assert_eq!(result.model_output, "file mutation cancelled before commit");
    assert_eq!(result.status_detail.as_deref(), Some("cancelled"));
    assert_eq!(read(&fixture.files, PATH), "before\n");
}

#[test]
fn a_commit_a_surface_asked_to_see_in_full_carries_the_whole_file() {
    let fixture = Fixture::new(workspace_with_file("before\n"));
    let input = write_input("after\n");
    let change = fixture.change(&input, &proof(&fixture.files));
    let authorization = authorization(&change, &input, proof(&fixture.files));
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(7), ToolCallId::new("q-call").expect("a call id"));

    let result = block_on(execute(
        &fixture.environment(),
        &Tracer::disabled(),
        &call(ARGUMENTS),
        authorization,
        Some(lifecycle_id),
    ))
    .expect("the mutation can be carried out");

    let handoff = result.committed_file_handoff.expect("a commit hands the change on");
    assert!(handoff.full_view().is_some());
}
