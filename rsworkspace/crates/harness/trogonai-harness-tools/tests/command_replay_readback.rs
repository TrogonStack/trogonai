#![allow(clippy::unwrap_used)]
//! Saved command output remains readable by its exact session-scoped handle.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::private_state::{PrivateDirHandle, memory::MemoryPrivateDir};
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_tooling::command_replay::{REPLAY_MAGIC, SPOOL_SUFFIX};
use trogonai_harness_tooling::{Dispatcher, OutputLimit};
use trogonai_harness_tools::{SessionToolResults, builtin_registry};
use trogonai_harness_types::{ArtifactHandle, ContentHash, SessionId, ToolCall, ToolCallId, ToolName};

fn replay_fixture(stem: &str, bytes: &[u8]) -> (Arc<dyn PrivateDirHandle>, String) {
    let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    let mut session = block_on(SessionChildCapability::init(
        Arc::clone(&root),
        "/profile/sessions/replay",
        Mode::Writable,
    ))
    .unwrap();
    let mut framed = REPLAY_MAGIC.to_vec();
    for payload in bytes.chunks(trogonai_harness_tooling::command_replay::MAX_FRAME_PAYLOAD_BYTES) {
        framed.push(0);
        framed.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        framed.extend_from_slice(payload);
    }
    let handle = ArtifactHandle::new(format!("{stem}{SPOOL_SUFFIX}"), SPOOL_SUFFIX)
        .unwrap()
        .content_addressed(&ContentHash::of(&framed))
        .as_str()
        .to_owned();
    block_on(session.atomic_replace(
        ManagedChildKind::CommandArtifacts,
        &ManagedName::new(&handle).unwrap(),
        &framed,
    ))
    .unwrap();
    (root, handle)
}

fn read(root: Arc<dyn PrivateDirHandle>, arguments: serde_json::Value) -> trogonai_harness_tooling::DispatchOutcome {
    let context = ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("replay-session").unwrap(),
        call_id: ToolCallId::new("read-replay").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: Some(Arc::new(SessionToolResults::new(root, "/profile/sessions/replay"))),
    };
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("read_tool_result").unwrap(),
        arguments.to_string(),
    );
    block_on(
        Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(AllowAll))
            .with_limit(OutputLimit { max_bytes: 64 * 1024 })
            .dispatch(&call, &context),
    )
}

#[test]
fn a_reopened_command_replay_reads_by_range_and_query_through_the_public_tool() {
    let (root, handle) = replay_fixture("command-replay-first-run", b"first\nsecond\n");
    let range = read(
        Arc::clone(&root),
        json!({"handle":handle,"start_byte":7,"byte_count":6}),
    );
    assert!(range.is_success(), "{}", range.content);
    assert!(range.content.contains("total_bytes=\"13\""), "{}", range.content);
    assert!(range.content.contains("\nsecond\n"), "{}", range.content);
    let query = read(root, json!({"handle":handle,"query":"second"}));
    assert!(query.is_success(), "{}", query.content);
    assert!(query.content.contains("2|start_byte=7|second"), "{}", query.content);
}

#[test]
fn a_legacy_command_handle_without_a_run_component_still_reads() {
    let (root, handle) = replay_fixture("trogonai-command-replay", b"legacy\n");
    let result = read(root, json!({"handle":handle}));
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains("\nlegacy\n"), "{}", result.content);
}

#[test]
fn an_altered_command_replay_is_refused_instead_of_returning_changed_output() {
    let (root, handle) = replay_fixture("command-replay-original-run", b"original\n");
    let mut session = block_on(SessionChildCapability::init(
        Arc::clone(&root),
        "/profile/sessions/replay",
        Mode::Writable,
    ))
    .unwrap();
    let name = ManagedName::new(&handle).unwrap();
    let file = block_on(session.open_file_read_only(ManagedChildKind::CommandArtifacts, &name)).unwrap();
    let mut bytes = block_on(file.read_to_end(1024)).unwrap();
    *bytes.last_mut().unwrap() = b'x';
    block_on(session.atomic_replace(ManagedChildKind::CommandArtifacts, &name, &bytes)).unwrap();
    let result = read(root, json!({"handle":handle}));
    assert!(!result.is_success());
    assert!(result.content.contains("CommandReplayChanged"), "{}", result.content);
    assert!(!result.content.contains("originalx"));
}

#[test]
fn a_command_handle_cannot_read_another_sessions_output() {
    let (_source, handle) = replay_fixture("command-replay-private-run", b"PRIVATE_COMMAND_OUTPUT\n");
    let other: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&other),
        "/profile/sessions/other",
        Mode::Writable,
    ))
    .unwrap();
    let result = read(other, json!({"handle":handle}));
    assert!(!result.is_success());
    assert!(!result.content.contains("PRIVATE_COMMAND_OUTPUT"));
}

#[test]
fn a_matching_digest_does_not_make_malformed_replay_frames_readable() {
    let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    let mut session = block_on(SessionChildCapability::init(
        Arc::clone(&root),
        "/profile/sessions/replay",
        Mode::Writable,
    ))
    .unwrap();
    let bytes = b"not a replay: DO_NOT_PUBLISH_THIS_TEXT";
    let handle = ArtifactHandle::new("command-replay-malformed.bin", SPOOL_SUFFIX)
        .unwrap()
        .content_addressed(&ContentHash::of(bytes))
        .as_str()
        .to_owned();
    block_on(session.atomic_replace(
        ManagedChildKind::CommandArtifacts,
        &ManagedName::new(&handle).unwrap(),
        bytes,
    ))
    .unwrap();
    let result = read(root, json!({"handle":handle}));
    assert!(!result.is_success());
    assert!(result.content.contains("InvalidCommandReplay"), "{}", result.content);
    assert!(!result.content.contains("DO_NOT_PUBLISH_THIS_TEXT"));
}

#[test]
fn an_unsealed_or_unrecognized_artifact_cannot_be_read_as_a_command_replay() {
    let (root, valid) = replay_fixture("command-replay-valid", b"SECRET_REPLAY\n");
    let mut session = block_on(SessionChildCapability::init(
        Arc::clone(&root),
        "/profile/sessions/replay",
        Mode::Writable,
    ))
    .unwrap();
    let bytes = block_on(
        block_on(session.open_file_read_only(ManagedChildKind::CommandArtifacts, &ManagedName::new(&valid).unwrap()))
            .unwrap()
            .read_to_end(1024),
    )
    .unwrap();
    for handle in [
        "command-replay-unsealed.bin".to_owned(),
        ArtifactHandle::new("other-private-artifact.bin", SPOOL_SUFFIX)
            .unwrap()
            .content_addressed(&ContentHash::of(&bytes))
            .as_str()
            .to_owned(),
    ] {
        block_on(session.atomic_replace(
            ManagedChildKind::CommandArtifacts,
            &ManagedName::new(&handle).unwrap(),
            &bytes,
        ))
        .unwrap();
        let result = read(Arc::clone(&root), json!({"handle":handle}));
        assert!(!result.is_success());
        assert!(!result.content.contains("SECRET_REPLAY"));
    }
}

#[test]
fn a_command_replay_cannot_exceed_the_whole_read_budget() {
    let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    let mut session = block_on(SessionChildCapability::init(
        Arc::clone(&root),
        "/profile/sessions/replay",
        Mode::Writable,
    ))
    .unwrap();
    let payload = vec![b'x'; trogonai_harness_tooling::command_replay::MAX_FRAME_PAYLOAD_BYTES];
    let mut bytes = REPLAY_MAGIC.to_vec();
    while bytes.len() <= trogonai_harness_tools::result_store::STORED_TEXT_MAX_BYTES {
        bytes.push(0);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&payload);
    }
    assert!(
        trogonai_harness_tooling::command_replay::frames(&bytes)
            .unwrap()
            .all(|frame| frame.is_ok())
    );
    let handle = ArtifactHandle::new("command-replay-over-budget.bin", SPOOL_SUFFIX)
        .unwrap()
        .content_addressed(&ContentHash::of(&bytes))
        .as_str()
        .to_owned();
    block_on(session.atomic_replace(
        ManagedChildKind::CommandArtifacts,
        &ManagedName::new(&handle).unwrap(),
        &bytes,
    ))
    .unwrap();
    let result = read(root, json!({"handle":handle,"start_byte":1,"byte_count":10}));
    assert!(
        !result.is_success(),
        "oversized replays must not enter a whole-file read"
    );
    assert!(result.content.contains("SessionChildStoreFailed"), "{}", result.content);
}

#[test]
fn a_large_multiframe_command_replay_exposes_its_saved_tail_by_range_and_query() {
    const TAIL: &str = "LARGE_COMMAND_UNIQUE_TAIL\n";
    let text = format!("{}{TAIL}", "same-line\n".repeat(150_001));
    assert!(text.len() > 1024 * 1024);
    let (root, handle) = replay_fixture("command-replay-large-run", text.as_bytes());
    let range = read(
        Arc::clone(&root),
        json!({"handle":handle, "start_byte":text.len()-TAIL.len()+1, "byte_count":TAIL.len()}),
    );
    assert!(range.is_success(), "{}", range.content);
    assert!(range.content.contains(TAIL), "{}", range.content);
    assert!(range.content.len() < 1024);
    let query = read(root, json!({"handle":handle,"query":"LARGE_COMMAND_UNIQUE_TAIL"}));
    assert!(query.is_success(), "{}", query.content);
    assert!(
        query.content.contains(&format!(
            "150002|start_byte={}|LARGE_COMMAND_UNIQUE_TAIL",
            text.len() - TAIL.len() + 1
        )),
        "{}",
        query.content
    );
    assert!(query.content.len() < 1024);
}
