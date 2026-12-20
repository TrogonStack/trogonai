use std::num::NonZeroU64;
use std::sync::Arc;

use crate::event_log::PreferencesChanged;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{Mode, PrivateStore};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::id::{ModelId, SessionId};
use trogonai_harness_types::time::UnixMillis;

use futures_executor::block_on;

use super::*;
use crate::event_log::{Envelope, Event, EventIdentifier, SessionStarted, encode_frame};
use crate::replay::CommitPosition;
use crate::session_json::SessionTokenUsage;

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("a project directory")
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences::new(ModelId::new("a-model").expect("a model name"))
}

fn turn(prompt: &str) -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new(prompt), "answered").into()
}

fn snapshot(workspace_root: Option<WorkspaceRoot>) -> StoredSession {
    StoredSession {
        id: SessionId::new("s-1").expect("a session id"),
        workspace_root,
        created_at: UnixMillis::new(100),
        updated_at: UnixMillis::new(900),
        conversation_language: ConversationLanguage::new("en").expect("a language tag"),
        history: vec![turn("first"), turn("second")],
        token_usage: SessionTokenUsage {
            input: 30,
            output: 12,
            web_search_requests: 4,
        },
    }
}

fn store(dir: &Arc<MemoryPrivateDir>) -> PrivateStore {
    PrivateStore::new(Arc::clone(dir) as Arc<dyn trogonai_harness_host::private_state::PrivateDirHandle>)
}

fn put(dir: &Arc<MemoryPrivateDir>, name: &str, bytes: &str) {
    dir.put_file(name, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
}

#[test]
fn a_migrated_session_keeps_every_turn_and_everything_it_spent() {
    let state = legacy_to_durable_state(snapshot(Some(root("/kept"))), &root("/asked-here"), preferences());

    assert_eq!(state.id.as_str(), "s-1");
    assert_eq!(state.created_at, UnixMillis::new(100));
    assert_eq!(state.updated_at, UnixMillis::new(900));
    assert_eq!(state.history.turns().len(), 2);
    assert_eq!(state.total_input_tokens, 30);
    assert_eq!(state.total_output_tokens, 12);
    assert_eq!(state.conversation_language.as_str(), "en");
    assert_eq!(state.preferences.effort, ReasoningEffort::default());
}

#[test]
fn a_migration_is_not_a_move_so_the_session_begins_where_it_is_continued() {
    let state = legacy_to_durable_state(snapshot(Some(root("/kept"))), &root("/asked-here"), preferences());

    assert_eq!(state.workspace_root.as_str(), "/kept");
    assert_eq!(state.origin_workspace_root.as_str(), "/kept");
}

#[test]
fn a_snapshot_that_names_no_project_is_continued_where_it_was_found() {
    let state = legacy_to_durable_state(snapshot(None), &root("/asked-here"), preferences());

    assert_eq!(state.workspace_root.as_str(), "/asked-here");
    assert_eq!(state.origin_workspace_root.as_str(), "/asked-here");
}

#[test]
fn preferences_come_from_where_the_migration_was_asked_for_or_from_what_it_kept() {
    let kept = snapshot(Some(root("/kept")));
    let asked = root("/asked-here");

    assert_eq!(
        MigrationPreferenceSource::RequestingWorkspace
            .workspace(&kept, &asked)
            .as_str(),
        "/asked-here"
    );
    assert_eq!(
        MigrationPreferenceSource::PreservedWorkspace
            .workspace(&kept, &asked)
            .as_str(),
        "/kept"
    );
}

#[test]
fn a_snapshot_that_names_no_project_has_nothing_of_its_own_to_preserve() {
    let found = snapshot(None);
    let asked = root("/asked-here");

    assert_eq!(
        MigrationPreferenceSource::PreservedWorkspace
            .workspace(&found, &asked)
            .as_str(),
        "/asked-here"
    );
}

#[test]
fn a_directory_that_kept_no_snapshot_was_never_migrated() {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);

    let refusal = futures_executor::block_on(migrated_source_bytes(&store(&dir)));

    assert!(matches!(
        refusal,
        Err(CandidateError::Authority(AuthorityError::NotFound))
    ));
}

#[test]
fn the_snapshot_a_migration_kept_answers_for_its_length_and_its_schema() {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let bytes = "{\"schema_version\":2,\"id\":\"s-1\"}";
    dir.put_file(LEGACY_MANIFEST_FILE, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    let store = store(&dir);

    let length = futures_executor::block_on(migrated_source_bytes(&store)).expect("a snapshot that was kept");
    let schema = futures_executor::block_on(migrated_source_schema_version(&store, SourceLength::OpenedOnItsOwn))
        .expect("a snapshot trogonai reads");

    assert_eq!(length, bytes.len() as u64);
    assert_eq!(schema, SchemaVersion::V2);
}

#[test]
fn a_snapshot_written_under_a_schema_this_trogonai_does_not_read_is_refused() {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    dir.put_file(
        LEGACY_MANIFEST_FILE,
        b"{\"schema_version\":9,\"id\":\"s-1\"}".to_vec(),
        Mode::PRIVATE_FILE,
    );

    let refusal = futures_executor::block_on(migrated_source_schema_version(
        &store(&dir),
        SourceLength::AskedForByName,
    ));

    assert!(matches!(refusal, Err(CandidateError::UnsupportedSchema)));
}

fn schema_v3_log() -> (String, CommitPosition, EventIdentifier) {
    let generation = EventIdentifier::from_bytes([0x10; EventIdentifier::BYTES]);
    let first_id = EventIdentifier::from_bytes([0x20; EventIdentifier::BYTES]);
    let second_id = EventIdentifier::from_bytes([0x30; EventIdentifier::BYTES]);
    let opening = encode_frame(&Envelope {
        log_generation: generation,
        seq: NonZeroU64::MIN,
        event_id: first_id,
        timestamp: UnixMillis::new(10),
        event: Event::SessionStarted(SessionStarted {
            id: SessionId::new("s-1").expect("a session id"),
            created_at: UnixMillis::new(100),
            origin_workspace_root: root("/kept"),
            workspace_root: root("/kept"),
            conversation_language: ConversationLanguage::new("en").expect("a language tag"),
            preferences: preferences(),
            subagent_child: false,
        }),
    })
    .expect("an opening frame");
    let second = encode_frame(&Envelope {
        log_generation: generation,
        seq: NonZeroU64::new(2).expect("two"),
        event_id: second_id,
        timestamp: UnixMillis::new(900),
        event: Event::PreferencesChanged(PreferencesChanged {
            provider: None,
            service_tier: None,
            model: None,
            effort: None,
            fast_mode: Some(true),
        }),
    })
    .expect("a second frame");
    let text = format!("{opening}{second}");
    let position = CommitPosition {
        log_generation: generation,
        through_seq: NonZeroU64::new(2).expect("two"),
        through_event_id: second_id,
        through_event_log_bytes: NonZeroU64::new(text.len() as u64).expect("the log length"),
    };
    (text, position, generation)
}

#[test]
fn a_schema_v3_watermark_names_the_session_its_committed_prefix_holds() {
    let (log, position, generation) = schema_v3_log();
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    put(&dir, EVENTS_FILE, &log);
    let watermark = DecodedWatermark {
        session_id: SessionId::new("s-1").expect("a session id"),
        position,
    }
    .encode()
    .expect("a watermark");
    put(&dir, &watermark_name(generation), &watermark);

    let imported = block_on(load_schema_v3_read_only(
        dir.as_ref(),
        &SessionId::new("s-1").expect("a session id"),
    ))
    .expect("a schema-v3 prefix");

    assert_eq!(imported.source_bytes, log.len() as u64);
    assert_eq!(imported.generation, generation);
    assert_eq!(imported.state.id.as_str(), "s-1");
    assert!(imported.state.preferences.fast_mode);
}

#[test]
fn a_schema_v3_import_refuses_a_watermark_for_another_session() {
    let (log, position, generation) = schema_v3_log();
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    put(&dir, EVENTS_FILE, &log);
    let watermark = DecodedWatermark {
        session_id: SessionId::new("other").expect("a session id"),
        position,
    }
    .encode()
    .expect("a watermark");
    put(&dir, &watermark_name(generation), &watermark);

    assert!(matches!(
        block_on(load_schema_v3_read_only(
            dir.as_ref(),
            &SessionId::new("s-1").expect("a session id"),
        )),
        Err(AuthorityError::Malformed)
    ));
}
