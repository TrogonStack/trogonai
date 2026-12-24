use std::path::Path;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MutationInput, PathSpan, PermissionTargetKind, PolicyEvaluatedFileTargets,
    ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope,
    TraversalState,
};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, MemoryFileSystem};
use trogonai_harness_host::{CancelToken, Directory, FileSystem};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_types::{FileIdentity, ToolCall, ToolCallId, ToolName};

use crate::mutation::{FileExecutionAuthorization, MutationBinding};
use crate::mutation_apply::{ApplyRejectionReason, ParentCleanupResidueReason};
use crate::mutation_change::MutationChange;
use crate::mutation_prepare::{approved_change, prepared_mutation};

use super::{AlreadyCommittedError, ApplyEnvironment, ApplyObserver, STAGE_PREFIX, Unobserved, apply, apply_observed};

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

/// The proof a walk would have produced when the parent is already there.
fn proof(files: &MemoryFileSystem) -> PolicyEvaluatedFileTargets {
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
    targets(
        files,
        items,
        vec![TraversalDirectory {
            component_index: 0,
            path_end: PARENT.len(),
            state: TraversalState::Existing(parent),
        }],
    )
}

/// The proof a walk would have produced when the parent has to be created.
fn creating_proof(files: &MemoryFileSystem) -> PolicyEvaluatedFileTargets {
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::CreateParent,
            path_end: PARENT.len(),
            expected_identity: None,
        },
    ];
    targets(
        files,
        items,
        vec![TraversalDirectory {
            component_index: 0,
            path_end: PARENT.len(),
            state: TraversalState::Create {
                permission_target_index: 1,
            },
        }],
    )
}

fn targets(
    files: &MemoryFileSystem,
    items: Vec<ResolvedPermissionTarget>,
    traversal: Vec<TraversalDirectory>,
) -> PolicyEvaluatedFileTargets {
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: ANCHOR.len(),
        identity: identity_of(files, ANCHOR),
        relative_components: components(),
    };
    authorize_prepared(
        ResolvedFileMutationTargets::new(PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

fn write_input() -> MutationInput {
    MutationInput::Write {
        path: "parent/note.txt".to_owned(),
        content: "after\n".to_owned(),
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

    fn change(&self, input: &MutationInput, proof: &PolicyEvaluatedFileTargets) -> MutationChange {
        block_on(approved_change(&self.files, input, proof)).expect("the call can be prepared")
    }
}

fn authorization<'c>(
    change: &'c MutationChange,
    input: &MutationInput,
    proof: PolicyEvaluatedFileTargets,
    arguments: &str,
) -> FileExecutionAuthorization<'c> {
    let prepared = prepared_mutation(change, MutationBinding::new("q-call", arguments), input, proof)
        .expect("the change can be shown");
    FileExecutionAuthorization::from_prepared(input.clone(), prepared)
}

fn workspace_with_file() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory(ANCHOR)
        .with_directory(PARENT)
        .with_file(PATH, "before\n")
}

fn staged_names(files: &MemoryFileSystem) -> Vec<String> {
    files
        .paths()
        .into_iter()
        .filter_map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .filter(|name| name.starts_with(STAGE_PREFIX))
                .map(str::to_owned)
        })
        .collect()
}

fn read(files: &MemoryFileSystem, path: &str) -> String {
    block_on(files.read_to_string(Path::new(path))).expect("the file is in the double")
}

#[test]
fn a_committed_write_leaves_the_new_content_under_the_approved_name() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);

    let result = block_on(apply(&fixture.environment(), &call(ARGUMENTS), &authorization))
        .expect("the commit was not claimed before");

    let handoff = result.committed().expect("the apply committed");
    assert_eq!(handoff.tracker.raw_path, PATH);
    assert_eq!(handoff.tracker.previous_content.as_deref(), Some("before\n"));
    assert_eq!(read(&fixture.files, PATH), "after\n");
    assert!(staged_names(&fixture.files).is_empty());
}

#[test]
fn the_one_commit_a_prepared_mutation_is_good_for_is_taken_once() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let environment = fixture.environment();

    block_on(apply(&environment, &call(ARGUMENTS), &authorization)).expect("the first apply may commit");
    let second = block_on(apply(&environment, &call(ARGUMENTS), &authorization));

    assert_eq!(second.expect_err("the commit is already spent"), AlreadyCommittedError);
}

#[test]
fn a_call_whose_arguments_changed_is_not_the_call_that_was_approved() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);

    let result = block_on(apply(
        &fixture.environment(),
        &call(r#"{"path":"parent/note.txt","content":"something else\n"}"#),
        &authorization,
    ))
    .expect("a mismatch is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::BindingMismatch
    );
    assert_eq!(read(&fixture.files, PATH), "before\n");
}

#[test]
fn a_turn_that_ended_before_the_apply_started_writes_nothing() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    fixture.cancel.cancel();

    let result = block_on(apply(&fixture.environment(), &call(ARGUMENTS), &authorization))
        .expect("cancellation is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::Cancelled
    );
    assert_eq!(read(&fixture.files, PATH), "before\n");
    assert!(staged_names(&fixture.files).is_empty());
}

#[test]
fn a_target_replaced_since_it_was_read_is_not_written_over() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    block_on(fixture.files.write(Path::new(PATH), b"somebody else\n")).expect("the double accepts a write");

    let result = block_on(apply(&fixture.environment(), &call(ARGUMENTS), &authorization))
        .expect("a stale preimage is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::StalePreimage
    );
    assert_eq!(read(&fixture.files, PATH), "somebody else\n");
    assert!(staged_names(&fixture.files).is_empty());
}

#[test]
fn a_write_that_creates_its_parent_commits_and_leaves_no_residue() {
    let fixture = Fixture::new(MemoryFileSystem::new().with_directory(ANCHOR));
    let input = write_input();
    let proof = creating_proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);

    let result = block_on(apply(&fixture.environment(), &call(ARGUMENTS), &authorization))
        .expect("the commit was not claimed before");

    let handoff = result.committed().expect("the apply committed");
    assert_eq!(handoff.tracker.previous_content, None);
    assert_eq!(read(&fixture.files, PATH), "after\n");
}

/// An observer that puts something else under the target's name.
struct ReplaceTarget {
    files: MemoryFileSystem,
}

#[async_trait::async_trait]
impl ApplyObserver for ReplaceTarget {
    async fn after_final_preimage_read(&self, _parent: &dyn Directory, _target_name: &str) {
        self.files
            .write(Path::new(PATH), b"somebody else\n")
            .await
            .expect("the double accepts a write");
        self.files
            .remove(Path::new(PATH))
            .await
            .expect("the double accepts a removal");
        self.files
            .write(Path::new(PATH), b"somebody else\n")
            .await
            .expect("the double accepts a write");
    }
}

#[test]
fn a_target_replaced_between_the_last_read_and_the_rename_is_refused() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = ReplaceTarget {
        files: fixture.files.clone(),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("a stale preimage is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::StalePreimage
    );
    assert_eq!(read(&fixture.files, PATH), "somebody else\n");
    assert!(staged_names(&fixture.files).is_empty());
}

/// An observer that writes over whatever the apply staged.
struct RewriteStagedFile {
    files: MemoryFileSystem,
    seen: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ApplyObserver for RewriteStagedFile {
    async fn after_stage(&self, _parent: &dyn Directory, staged_name: &str) {
        self.seen
            .lock()
            .expect("the observer is not poisoned")
            .push(staged_name.to_owned());
        self.files
            .write(&Path::new(PARENT).join(staged_name), b"not what was written\n")
            .await
            .expect("the double accepts a write");
    }
}

#[test]
fn content_changed_under_the_staged_name_is_never_renamed_over_the_target() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = RewriteStagedFile {
        files: fixture.files.clone(),
        seen: Mutex::new(Vec::new()),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("a changed staged file is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::StagedSourceChanged
    );
    assert_eq!(read(&fixture.files, PATH), "before\n");
    assert!(staged_names(&fixture.files).is_empty());
    let seen = observer.seen.lock().expect("the observer is not poisoned");
    assert_eq!(seen.len(), 1);
    assert!(seen[0].starts_with(STAGE_PREFIX));
}

/// An observer that cancels the turn once the staged file is written.
struct CancelAfterStage {
    cancel: CancelToken,
}

#[async_trait::async_trait]
impl ApplyObserver for CancelAfterStage {
    async fn after_stage(&self, _parent: &dyn Directory, _staged_name: &str) {
        self.cancel.cancel();
    }
}

#[test]
fn a_turn_that_ends_mid_apply_takes_its_staged_file_with_it() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = CancelAfterStage {
        cancel: fixture.cancel.clone(),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("cancellation is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::Cancelled
    );
    assert_eq!(read(&fixture.files, PATH), "before\n");
    assert!(staged_names(&fixture.files).is_empty());
}

/// An observer that cancels the turn while the content is being written.
struct CancelAfterChunk {
    cancel: CancelToken,
    chunks: Mutex<Vec<usize>>,
}

#[async_trait::async_trait]
impl ApplyObserver for CancelAfterChunk {
    async fn after_write_chunk(&self, written: usize) {
        self.chunks.lock().expect("the observer is not poisoned").push(written);
        self.cancel.cancel();
    }
}

#[test]
fn a_turn_that_ends_while_the_content_is_being_written_stops_writing() {
    let fixture = Fixture::new(workspace_with_file());
    let input = write_input();
    let proof = proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = CancelAfterChunk {
        cancel: fixture.cancel.clone(),
        chunks: Mutex::new(Vec::new()),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("cancellation is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::Cancelled
    );
    assert_eq!(
        *observer.chunks.lock().expect("the observer is not poisoned"),
        vec!["after\n".len()]
    );
    assert_eq!(read(&fixture.files, PATH), "before\n");
    assert!(staged_names(&fixture.files).is_empty());
}

#[test]
fn a_parent_created_for_a_rejected_apply_is_taken_back_out() {
    let fixture = Fixture::new(MemoryFileSystem::new().with_directory(ANCHOR));
    let input = write_input();
    let proof = creating_proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = CancelAfterStage {
        cancel: fixture.cancel.clone(),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("cancellation is an answer rather than an error");

    let rejection = result.rejection().expect("a rejection");
    assert_eq!(rejection.reason, ApplyRejectionReason::Cancelled);
    assert!(rejection.created_parent_residue.is_empty());
    assert!(!fixture.files.paths().iter().any(|path| path == Path::new(PARENT)));
}

/// An observer that puts a file into the directory the apply created.
struct FillCreatedParent {
    files: MemoryFileSystem,
    cancel: CancelToken,
}

#[async_trait::async_trait]
impl ApplyObserver for FillCreatedParent {
    async fn after_stage(&self, _parent: &dyn Directory, _staged_name: &str) {
        self.files
            .write(&Path::new(PARENT).join("someone-elses.txt"), b"mine\n")
            .await
            .expect("the double accepts a write");
        self.cancel.cancel();
    }
}

#[test]
fn a_created_parent_somebody_else_is_using_is_reported_rather_than_emptied() {
    let fixture = Fixture::new(MemoryFileSystem::new().with_directory(ANCHOR));
    let input = write_input();
    let proof = creating_proof(&fixture.files);
    let change = fixture.change(&input, &proof);
    let authorization = authorization(&change, &input, proof, ARGUMENTS);
    let observer = FillCreatedParent {
        files: fixture.files.clone(),
        cancel: fixture.cancel.clone(),
    };

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &observer,
    ))
    .expect("cancellation is an answer rather than an error");

    let rejection = result.rejection().expect("a rejection");
    assert_eq!(rejection.reason, ApplyRejectionReason::Cancelled);
    let residue = rejection
        .created_parent_residue
        .first()
        .expect("the directory could not be taken back out");
    assert_eq!(residue.reason, ParentCleanupResidueReason::NotEmpty);
    assert_eq!(residue.component_index, 0);
    assert_eq!(residue.permission_target_index, 1);
    assert_eq!(read(&fixture.files, "/workspace/parent/someone-elses.txt"), "mine\n");
}

#[test]
fn an_authorization_that_was_never_prepared_has_nothing_to_apply() {
    let fixture = Fixture::new(workspace_with_file());
    let proof = proof(&fixture.files);
    let authorization = FileExecutionAuthorization::new(write_input(), proof);

    let result = block_on(apply_observed(
        &fixture.environment(),
        &call(ARGUMENTS),
        &authorization,
        &Unobserved,
    ))
    .expect("nothing to apply is an answer rather than an error");

    assert_eq!(
        result.rejection().expect("a rejection").reason,
        ApplyRejectionReason::BindingMismatch
    );
}
