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
use trogonai_harness_host::memory::FixedEntropy;

use super::*;
use crate::event_log::reduce_jsonl;
use crate::event_log::{Envelope, Event, EventIdentifier, SessionStarted, encode_frame};
use crate::projection::{EventFileKind, decode_manifest};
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

fn migrated() -> DurableSessionState {
    legacy_to_durable_state(snapshot(Some(root("/kept"))), &root("/kept"), preferences())
}

fn canonical(state: &DurableSessionState) -> MigrationCanonical {
    build_migration_canonical(
        state,
        SchemaVersion::V2,
        b"{\"schema\":2}",
        &FixedEntropy::repeating([0x11, 0x22, 0x33]),
    )
    .expect("a session small enough to write down")
}

fn log_stat(size: u64) -> EventFileStat {
    EventFileStat {
        device: 3,
        inode: 7,
        kind: EventFileKind::Regular,
        mode: 0o100_600,
        link_count: 1,
        size,
        mtime_ns: 40,
        ctime_ns: 50,
    }
}

fn committed(built: &MigrationCanonical, state: &DurableSessionState, without: Option<&str>) -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    put(&dir, EVENTS_FILE, &built.events);
    let stat = block_on(event_file_stat(dir.as_ref(), EVENTS_FILE)).expect("a log on disk");
    let manifest = encode_migration_manifest(state, built, &stat).expect("a projection");
    for (name, bytes) in [
        (MANIFEST_FILE, manifest.as_str()),
        (CHECKPOINT_FILE, built.checkpoint.as_str()),
        (crate::log_markers::AUTHORITY_FILE, built.authority.as_str()),
        (built.watermark_name.as_str(), built.watermark.as_str()),
    ] {
        if without != Some(name) {
            put(&dir, name, bytes);
        }
    }
    dir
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

#[test]
fn everything_a_migration_writes_names_the_same_run_at_the_same_place() {
    let state = migrated();
    let built = canonical(&state);

    let watermark = DecodedWatermark::decode(built.watermark.as_bytes()).expect("a watermark");
    let intent = AuthorityIntent::decode(built.intent.as_bytes()).expect("a pending record");
    let marker = AuthorityMarker::decode(built.authority.as_bytes()).expect("a marker");

    assert_eq!(watermark.position, built.position);
    assert_eq!(intent.proposed, built.position);
    assert_eq!(marker.authority_id, built.authority_id);
    assert_eq!(intent.authority_id, built.authority_id);
    assert_eq!(marker.source, AuthoritySource::LegacyMigration);
    assert_eq!(intent.kind, AuthorityKind::LegacyToV3);
    assert_eq!(built.watermark_name, watermark_name(built.position.log_generation));
}

#[test]
fn the_log_a_migration_writes_adds_up_to_the_session_it_migrated() {
    let state = migrated();
    let built = canonical(&state);

    let replayed = reduce_jsonl(&built.events, None).expect("a log trogonai can read back");

    assert_eq!(replayed.state, state);
    assert_eq!(replayed.truncate_from, None);
    assert_eq!(replayed.bytes_consumed, built.position.through_event_log_bytes.get());
}

#[test]
fn the_pending_record_remembers_the_snapshot_the_migration_read() {
    let built = canonical(&migrated());

    let intent = AuthorityIntent::decode(built.intent.as_bytes()).expect("a pending record");
    let prior = intent.prior.expect("the snapshot it came from");

    assert_eq!(prior.storage_format, SchemaVersion::V2.storage_format());
    assert_eq!(prior.primary_bytes, 12);
    assert_eq!(prior.primary_sha256, ContentHash::of(b"{\"schema\":2}"));
}

#[test]
fn the_projection_a_migration_leaves_points_at_the_checkpoint_it_wrote() {
    let state = migrated();
    let built = canonical(&state);
    let bytes = built.position.through_event_log_bytes.get();

    let encoded = encode_migration_manifest(&state, &built, &log_stat(bytes)).expect("a projection beside the log");
    let manifest = decode_manifest(&encoded).expect("a projection trogonai can read back");

    assert_eq!(manifest.authority_id, built.authority_id);
    assert_eq!(manifest.log_generation, built.position.log_generation);
    assert_eq!(manifest.last_event_seq, built.position.through_seq);
    assert_eq!(manifest.event_log_bytes, built.position.through_event_log_bytes);
    assert_eq!(manifest.generation_base_bytes, built.generation_base_bytes);
    assert_eq!(manifest.history_len, 2);
    let checkpoint = manifest.checkpoint.expect("the checkpoint it wrote");
    assert_eq!(checkpoint.seq, built.position.through_seq);
    assert_eq!(checkpoint.digest, ContentHash::of(built.checkpoint.as_bytes()));
}

#[test]
fn a_projection_is_refused_when_the_log_on_disk_is_not_the_log_that_was_written() {
    let state = migrated();
    let built = canonical(&state);
    let bytes = built.position.through_event_log_bytes.get();

    let mismatched = encode_migration_manifest(&state, &built, &log_stat(bytes + 1));

    assert!(matches!(mismatched, Err(ProjectionError::InvalidEventFileStat)));
}

#[test]
fn the_log_a_migration_wrote_reads_back_as_the_session_the_position_names() {
    let state = migrated();
    let built = canonical(&state);

    assert_eq!(
        replay_migration_events(&built.events, built.position).expect("the session back"),
        state
    );
}

#[test]
fn a_log_that_ends_anywhere_but_where_the_position_says_is_refused() {
    let state = migrated();
    let built = canonical(&state);
    let short = CommitPosition {
        through_event_log_bytes: NonZeroU64::new(built.generation_base_bytes.get()).expect("the opening frame"),
        ..built.position
    };

    assert!(replay_migration_events(&built.events, short).is_err());
    assert!(replay_migration_events("", built.position).is_err());
}

#[test]
fn a_migration_that_wrote_everything_hands_back_the_session_it_migrated() {
    let state = migrated();
    let built = canonical(&state);
    let dir = committed(&built, &state, None);

    let read_back = block_on(validate_migration_target(
        dir.as_ref(),
        &state.id,
        built.authority_id,
        built.position,
    ))
    .expect("a migration that finished");

    assert_eq!(read_back, state);
}

#[test]
fn a_migration_missing_any_one_of_its_records_is_neither_finished_nor_not() {
    let state = migrated();
    let built = canonical(&state);

    for missing in [
        crate::log_markers::AUTHORITY_FILE,
        MANIFEST_FILE,
        CHECKPOINT_FILE,
        &built.watermark_name,
    ] {
        let dir = committed(&built, &state, Some(missing));

        assert!(matches!(
            block_on(validate_migration_target(
                dir.as_ref(),
                &state.id,
                built.authority_id,
                built.position,
            )),
            Err(AuthorityError::MigrationIndeterminate)
        ));
    }
}

fn schema_v3_log() -> (String, CommitPosition, EventIdentifier) {
    let generation = EventIdentifier::from_bytes([0x10; EventIdentifier::BYTES]);
    let first_id = EventIdentifier::from_bytes([0x20; EventIdentifier::BYTES]);
    let second_id = EventIdentifier::from_bytes([0x30; EventIdentifier::BYTES]);
    let opening = encode_frame(&Envelope {
        log_generation: generation,
        seq: FIRST_SEQ,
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

#[test]
fn a_directory_holding_another_run_of_the_log_is_not_this_migration() {
    let state = migrated();
    let built = canonical(&state);
    let dir = committed(&built, &state, None);

    let elsewhere = EventIdentifier::parse(&"ab".repeat(16)).expect("an identifier");

    assert!(matches!(
        block_on(validate_migration_target(
            dir.as_ref(),
            &state.id,
            elsewhere,
            built.position,
        )),
        Err(AuthorityError::MigrationIndeterminate)
    ));
}
