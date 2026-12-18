use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::DurableSessionPreferences;
use crate::layout::WorkspaceRoot;

use super::*;

const TOOL_RESULT: &str = "result-read-0102030405060708";
const REPLAY: &str = "replay-0102030405060708";

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("r-model").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).expect("a session id"),
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        UnixMillis::new(100),
        preferences(),
    )
}

fn sealed(stem: &str, artifact: RecoveredArtifact, bytes: &[u8]) -> String {
    ArtifactHandle::new(format!("{stem}{}", artifact.suffix()), artifact.suffix())
        .expect("a name this test just built")
        .content_addressed(&ContentHash::of(bytes))
        .as_str()
        .to_owned()
}

fn attached(id: usize, snapshot: Option<&str>) -> ImageAttachment {
    ImageAttachment {
        id,
        path: "/pictures/moon.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: snapshot.map(ToOwned::to_owned),
        snapshot_sha256: None,
    }
}

fn turned(images: Vec<ImageAttachment>) -> DurableHistory {
    DurableHistory::new(vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("look").with_images(images),
        "looked",
    )))])
}

fn branch(root: &Arc<MemoryPrivateDir>, kind: ManagedChildKind) -> Arc<MemoryPrivateDir> {
    let mut dir = Arc::clone(root);
    for segment in kind.segments() {
        dir = dir.put_dir(segment, FileMode::PRIVATE_DIR);
    }
    dir
}

fn capability(root: &Arc<MemoryPrivateDir>, mode: Mode) -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        Arc::clone(root) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
        "/home/ada/.trogonai-agent/sessions/s1",
        mode,
    ))
    .expect("a directory trogonai may hold")
}

fn copy_into(
    source: &Arc<MemoryPrivateDir>,
    target: &Arc<MemoryPrivateDir>,
    artifact: RecoveredArtifact,
    handle: &str,
    expected_bytes: Option<usize>,
) -> Result<(), SessionRecoveryError> {
    let mut source = capability(source, Mode::ReadOnly);
    let mut target = capability(target, Mode::Writable);
    block_on(copy_recovered_managed_child(
        &mut source,
        &mut target,
        artifact,
        handle,
        expected_bytes,
    ))
}

#[test]
fn every_file_beside_a_log_is_filed_and_named_the_way_its_branch_names_them() {
    assert_eq!(RecoveredArtifact::ToolResult.kind(), ManagedChildKind::ToolResults);
    assert_eq!(RecoveredArtifact::ToolResult.suffix(), ".txt");
    assert_eq!(
        RecoveredArtifact::CommandReplay.kind(),
        ManagedChildKind::CommandArtifacts
    );
    assert_eq!(RecoveredArtifact::CommandReplay.suffix(), ".bin");
    assert_eq!(RecoveredArtifact::CommandLog.kind(), ManagedChildKind::CommandArtifacts);
    assert_eq!(RecoveredArtifact::CommandLog.suffix(), ".log");
}

#[test]
fn a_handle_written_before_trogonai_sealed_them_says_nothing_about_its_bytes() {
    let unsealed = "command-1.log";

    assert!(!RecoveredArtifact::CommandLog.seals_own_bytes(unsealed));
    assert!(!RecoveredArtifact::CommandLog.names_bytes(unsealed, &ContentHash::of(b"anything")));
}

#[test]
fn a_handle_reads_as_sealed_only_under_the_suffix_its_own_branch_uses() {
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, b"hello");

    assert!(RecoveredArtifact::ToolResult.seals_own_bytes(&handle));
    assert!(!RecoveredArtifact::CommandReplay.seals_own_bytes(&handle));
}

#[test]
fn a_tool_result_whose_name_disagrees_with_its_bytes_is_not_something_to_recover() {
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, b"hello");

    assert!(matches!(
        validate_recovered_managed_child_digest(
            RecoveredArtifact::ToolResult,
            &handle,
            &ContentHash::of(b"something else"),
        ),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_tool_result_that_was_never_sealed_is_not_a_tool_result_trogonai_wrote() {
    assert!(matches!(
        validate_recovered_managed_child_digest(
            RecoveredArtifact::ToolResult,
            "result-read.txt",
            &ContentHash::of(b"hello"),
        ),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_command_log_nobody_sealed_is_carried_over_as_it_was_found() {
    assert!(
        validate_recovered_managed_child_digest(
            RecoveredArtifact::CommandLog,
            "command-1.log",
            &ContentHash::of(b"output"),
        )
        .is_ok()
    );
}

#[test]
fn a_sealed_command_replay_that_disagrees_with_its_bytes_is_refused() {
    let handle = sealed(REPLAY, RecoveredArtifact::CommandReplay, b"frames");

    assert!(
            validate_recovered_managed_child_digest(
                RecoveredArtifact::CommandReplay,
                &handle,
                &ContentHash::of(b"frames"),
            )
            .is_ok()
        );
    assert!(matches!(
        validate_recovered_managed_child_digest(
            RecoveredArtifact::CommandReplay,
            &handle,
            &ContentHash::of(b"other frames"),
        ),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_recovered_session_is_always_later_than_the_session_it_was_read_from() {
    let at = |millis: u64| std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis);

    assert_eq!(
        recovered_updated_at(UnixMillis::new(200), at(5_000)),
        UnixMillis::new(5_000)
    );
    assert_eq!(
        recovered_updated_at(UnixMillis::new(200), at(200)),
        UnixMillis::new(201),
        "a recovery in the same millisecond still comes after"
    );
    assert_eq!(
        recovered_updated_at(UnixMillis::new(9_000), at(5_000)),
        UnixMillis::new(9_001),
        "a clock behind the source's does not put the copy first"
    );
}

#[test]
fn what_a_recovered_session_starts_as_carries_everything_except_its_turns() {
    let mut recovered = state("s1");
    recovered.history = turned(Vec::new());
    recovered.total_input_tokens = 700;
    recovered.total_output_tokens = 300;
    recovered.updated_at = UnixMillis::new(900);

    let initial = recovery_initial_state(&recovered);

    assert_eq!(initial.id, recovered.id);
    assert_eq!(initial.workspace_root, recovered.workspace_root);
    assert_eq!(initial.created_at, recovered.created_at);
    assert_eq!(initial.updated_at, UnixMillis::new(900));
    assert_eq!(initial.preferences, recovered.preferences);
    assert!(initial.history.turns().is_empty());
    assert_eq!(initial.total_input_tokens, 0);
    assert_eq!(initial.total_output_tokens, 0);
}

#[test]
fn an_image_staged_for_a_recovery_is_pointed_at_where_it_will_live() {
    let mut history = turned(vec![attached(1, Some("/h/.trogonai-agent/sessions/x/images/1.png"))]);

    rebase_recovered_image_snapshots(
        &mut history,
        Path::new("/h/.trogonai-agent/sessions/x/images"),
        Path::new("/h/.trogonai-agent/sessions/s2/images"),
    )
    .expect("an image this test just staged");

    assert_eq!(
        history.turns()[0].user().expect("a user turn").images[0]
            .snapshot_path
            .as_deref(),
        Some("/h/.trogonai-agent/sessions/s2/images/1.png")
    );
}

#[test]
fn an_image_that_was_never_staged_is_not_one_a_recovery_can_move() {
    let mut history = turned(vec![attached(1, Some("/somewhere/else/1.png"))]);

    assert!(matches!(
        rebase_recovered_image_snapshots(
            &mut history,
            Path::new("/h/.trogonai-agent/sessions/x/images"),
            Path::new("/h/.trogonai-agent/sessions/s2/images"),
        ),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_turn_that_attached_nothing_of_its_own_is_left_alone() {
    let mut history = turned(vec![attached(1, None)]);

    rebase_recovered_image_snapshots(
        &mut history,
        Path::new("/h/.trogonai-agent/sessions/x/images"),
        Path::new("/h/.trogonai-agent/sessions/s2/images"),
    )
    .expect("a turn with nothing to move");

    assert!(
        history.turns()[0].user().expect("a user turn").images[0]
            .snapshot_path
            .is_none()
    );
}

#[test]
fn a_file_beside_one_log_is_carried_whole_to_the_other() {
    let bytes = vec![7_u8; COPY_CHUNK_BYTES + 11];
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, &bytes);
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults).put_file(&handle, bytes.clone(), FileMode::PRIVATE_FILE);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let carried = branch(&target, ManagedChildKind::ToolResults);

    copy_into(
        &source,
        &target,
        RecoveredArtifact::ToolResult,
        &handle,
        Some(bytes.len()),
    )
    .expect("a file this test just wrote");

    assert_eq!(carried.read(&handle).as_deref(), Some(bytes.as_slice()));
}

#[test]
fn a_file_a_stopped_recovery_already_carried_over_is_not_carried_twice() {
    let bytes = b"hello".to_vec();
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, &bytes);
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults).put_file(&handle, bytes.clone(), FileMode::PRIVATE_FILE);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let carried = branch(&target, ManagedChildKind::ToolResults);
    carried.put_file(&handle, bytes.clone(), FileMode::PRIVATE_FILE);

    copy_into(
        &source,
        &target,
        RecoveredArtifact::ToolResult,
        &handle,
        Some(bytes.len()),
    )
    .expect("a file that is already what it would be copied as");

    assert_eq!(carried.read(&handle).as_deref(), Some(bytes.as_slice()));
}

#[test]
fn a_file_already_at_the_name_holding_other_bytes_stops_the_recovery() {
    let bytes = b"hello".to_vec();
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, &bytes);
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults).put_file(&handle, bytes, FileMode::PRIVATE_FILE);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&target, ManagedChildKind::ToolResults).put_file(&handle, b"world".to_vec(), FileMode::PRIVATE_FILE);

    assert!(matches!(
        copy_into(&source, &target, RecoveredArtifact::ToolResult, &handle, Some(5),),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_file_that_is_not_as_long_as_the_session_says_stops_the_recovery() {
    let bytes = b"hello".to_vec();
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, &bytes);
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults).put_file(&handle, bytes, FileMode::PRIVATE_FILE);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);

    assert!(matches!(
        copy_into(&source, &target, RecoveredArtifact::ToolResult, &handle, Some(9),),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn a_file_whose_name_disagrees_with_its_bytes_is_not_left_behind() {
    let handle = sealed(TOOL_RESULT, RecoveredArtifact::ToolResult, b"hello");
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults).put_file(&handle, b"world".to_vec(), FileMode::PRIVATE_FILE);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let carried = branch(&target, ManagedChildKind::ToolResults);

    assert!(matches!(
        copy_into(&source, &target, RecoveredArtifact::ToolResult, &handle, Some(5),),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
    assert!(carried.read(&handle).is_none());
}

#[test]
fn a_file_the_session_refers_to_and_nobody_wrote_stops_the_recovery() {
    let source = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    branch(&source, ManagedChildKind::ToolResults);
    let target = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);

    assert!(matches!(
        copy_into(
            &source,
            &target,
            RecoveredArtifact::ToolResult,
            "result-read-0102030405060708.txt",
            None,
        ),
        Err(SessionRecoveryError::BoundaryInvalid)
    ));
}

#[test]
fn where_a_session_keeps_its_images_is_under_the_session_itself() {
    assert_eq!(
        image_snapshot_storage_dir(
            Path::new("/home/ada/.trogonai-agent/sessions"),
            &SessionId::new("s1").expect("a session id"),
        ),
        Path::new("/home/ada/.trogonai-agent/sessions/s1/images"),
    );
}

#[test]
fn recovery_artifact_errors_distinguish_damaged_bytes_from_operational_failures() {
    assert!(matches!(
        recovery_artifact_read_error(ChildStoreError::NotFound),
        SessionRecoveryError::BoundaryInvalid
    ));
    assert!(matches!(
        recovery_artifact_read_error(ChildStoreError::Host(
            trogonai_harness_host::private_state::HostFailureError::PermissionDenied
        )),
        SessionRecoveryError::ChildStore(_)
    ));
}
