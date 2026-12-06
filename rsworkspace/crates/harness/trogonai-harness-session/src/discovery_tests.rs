use std::sync::Arc;

use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_host::{LeafName, Mode};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use crate::authority::AuthorityError;
use crate::durable_state::{DurableHistory, DurableSessionPreferences};
use crate::event_log::EventIdentifier;
use crate::log_markers::AUTHORITY_INTENT_FILE;
use crate::projection::{Manifest, encode_manifest, event_file_stat_fingerprint};
use crate::store_types::FALLBACK_TITLE;

use super::*;

fn session(name: &str) -> SessionId {
    SessionId::new(name).expect("a session name")
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text), "reply")))
}

fn state(turns: Vec<HistoryTurn>) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        session("01HZ"),
        root("/projects/trogonai"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model name")),
    );
    state.updated_at = UnixMillis::new(1_700_000_500_000);
    state.history = DurableHistory::new(turns);
    state
}

fn candidate(id: &str, updated_at_ms: i64) -> WritableCandidate {
    WritableCandidate {
        id: session(id),
        workspace_root: root("/projects/trogonai"),
        updated_at: UnixMillis::new(updated_at_ms),
        storage: StorageFormat::SchemaV3,
        projection_state: ProjectionState::Current,
    }
}

fn recording() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    (Tracer::disabled().with_sink(sink.clone()), sink)
}

#[test]
fn a_session_that_has_been_read_is_shown_by_what_was_said_in_it() {
    let summary = summary_from_state(&state(vec![
        turn("plan the migration\nsecond line"),
        turn("and then some"),
    ]));

    assert_eq!(summary.id.as_str(), "01HZ");
    assert!(summary.display_metadata_present);
    assert_eq!(summary.title.as_deref(), Some("plan the migration"));
    assert_eq!(summary.preview.as_deref(), Some("plan the migration\nsecond line"));
    assert_eq!(summary.history_len, 2);
    assert_eq!(summary.created_at_ms, UnixMillis::new(1_700_000_000_000));
    assert_eq!(summary.updated_at_ms, UnixMillis::new(1_700_000_500_000));
}

#[test]
fn a_session_nothing_has_been_said_in_yet_has_nothing_to_be_called() {
    let summary = summary_from_state(&state(Vec::new()));

    assert!(!summary.display_metadata_present);
    assert_eq!(summary.title, None);
    assert_eq!(summary.preview, None);
    assert_eq!(summary.display_title(), FALLBACK_TITLE);
}

#[test]
fn a_session_continued_elsewhere_still_says_where_it_started() {
    let mut described = state(vec![turn("hello")]);
    described.workspace_root = root("/projects/other-project");

    let summary = summary_from_state(&described);

    assert_eq!(summary.workspace_root, Some(root("/projects/other-project")));
    assert_eq!(summary.origin_workspace_root, Some(root("/projects/trogonai")));
}

#[test]
fn a_session_owns_no_background_work_until_something_says_it_does() {
    assert!(!summary_from_state(&state(vec![turn("hello")])).has_managed_children);
}

#[test]
fn the_later_of_two_sessions_is_the_one_written_last() {
    let older = candidate("01HZ", 1_700_000_000_000);
    let newer = candidate("01AA", 1_700_000_000_001);

    assert!(writable_candidate_newer(&newer, &older));
    assert!(!writable_candidate_newer(&older, &newer));
}

#[test]
fn two_sessions_written_in_the_same_moment_are_still_ordered() {
    let first = candidate("01AA", 1_700_000_000_000);
    let second = candidate("01AB", 1_700_000_000_000);

    assert!(writable_candidate_newer(&second, &first));
    assert!(!writable_candidate_newer(&first, &second));
}

#[test]
fn a_session_is_not_newer_than_itself() {
    let only = candidate("01AA", 1_700_000_000_000);

    assert!(!writable_candidate_newer(&only, &only.clone()));
}

#[test]
fn a_snapshot_is_named_by_the_shape_it_was_written_in() {
    assert_eq!(storage_format_for_legacy(SchemaVersion::V1), StorageFormat::LegacyV1);
    assert_eq!(storage_format_for_legacy(SchemaVersion::V2), StorageFormat::LegacyV2);
    assert!(!storage_format_for_legacy(SchemaVersion::V2).is_current());
}

#[test]
fn a_snapshot_becomes_a_listing_entry_that_admits_it_has_no_title() {
    let summary = LegacyCandidateSummary {
        id: session("01HZ"),
        workspace_root: Some(root("/projects/trogonai")),
        created_at: UnixMillis::new(10),
        updated_at: UnixMillis::new(20),
        conversation_language: ConversationLanguage::default(),
        history_len: 3,
        schema: SchemaVersion::V1,
    }
    .into_session_summary();

    assert_eq!(summary.id.as_str(), "01HZ");
    assert_eq!(summary.workspace_root, Some(root("/projects/trogonai")));
    assert_eq!(summary.history_len, 3);
    assert!(!summary.display_metadata_present);
    assert_eq!(summary.title, None);
    assert_eq!(summary.origin_workspace_root, None);
}

#[test]
fn a_finding_about_a_size_carries_the_size_and_one_about_growth_carries_both() {
    let plain = doctor_diagnostic(session("01HZ"), DoctorIssueKind::MissingAuthority, None);
    assert_eq!(plain.bytes, None);
    assert_eq!(plain.growth_bytes, None);

    let sized = doctor_diagnostic(session("01HZ"), DoctorIssueKind::OversizedLegacySnapshot, Some(4096));
    assert_eq!(sized.bytes, Some(4096));
    assert_eq!(sized.growth_bytes, None);

    let grown = doctor_growth_diagnostic(
        session("01HZ"),
        DoctorIssueKind::CanonicalLogCompactionOverdue,
        4096,
        2048,
        12,
    );
    assert_eq!(grown.bytes, Some(4096));
    assert_eq!(grown.growth_bytes, Some(2048));
    assert_eq!(grown.growth_frames, Some(12));
}

#[test]
fn a_trace_says_which_candidate_was_looked_at_and_what_became_of_it() {
    let (tracer, sink) = recording();

    log_discovery(
        &tracer,
        &DiscoveryEvent {
            mode: DiscoveryMode::WorkspaceWritableLast,
            session_id: "01HZ",
            storage: Some(StorageFormat::SchemaV3),
            projection: Some(ProjectionState::Current),
            cause: DiscoveryCause::Listable,
            outcome: DiscoveryOutcome::Selected,
            failure: None,
        },
    );

    let lines = sink.lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(
        "session discovery mode=workspace_writable_last cause=listable \
             storage_format=schema_v3 projection_state=current \
             validated_candidate_id=01HZ outcome=selected error=none"
    ));
}

#[test]
fn a_candidate_nothing_could_be_established_about_is_still_traced() {
    let (tracer, sink) = recording();

    log_discovery(
        &tracer,
        &DiscoveryEvent {
            mode: DiscoveryMode::ReadOnlyList,
            session_id: "not-a-session",
            storage: None,
            projection: None,
            cause: DiscoveryCause::MissingManifest,
            outcome: DiscoveryOutcome::Skipped,
            failure: None,
        },
    );

    let written = sink.written();
    assert!(written.contains("storage_format=unknown projection_state=unknown"));
    assert!(written.contains("validated_candidate_id=not-a-session"));
    assert!(written.contains("error=none"));
}

#[test]
fn a_projection_behind_its_log_keeps_the_session_it_describes() {
    let (tracer, sink) = recording();

    log_discovery_error(
        &tracer,
        DiscoveryMode::ReadOnlyList,
        "01HZ",
        Some(StorageFormat::SchemaV3),
        Some(ProjectionState::Stale),
        DiscoveryFailure::ProjectionStale,
    );

    let written = sink.written();
    assert!(written.contains("cause=listable"));
    assert!(written.contains("outcome=retained"));
    assert!(written.contains("error=SessionProjectionStale"));
}

#[test]
fn every_other_way_a_candidate_can_fail_leaves_it_out_of_the_answer() {
    for failure in [
        DiscoveryFailure::AuthorityBoundaryUnavailable,
        DiscoveryFailure::NotFound,
        DiscoveryFailure::UnsupportedSchema,
        DiscoveryFailure::LegacyTooLarge,
        DiscoveryFailure::SessionPathUnsafe,
        DiscoveryFailure::DurablePathUnsafe,
        DiscoveryFailure::Unreadable("SessionManifestInvalid"),
    ] {
        assert_eq!(failure.outcome(), DiscoveryOutcome::Excluded);
    }
}

#[test]
fn every_way_a_candidate_can_fail_names_the_reason_it_was_passed_over() {
    for (failure, cause) in [
        (DiscoveryFailure::ProjectionStale, DiscoveryCause::Listable),
        (
            DiscoveryFailure::AuthorityBoundaryUnavailable,
            DiscoveryCause::AuthorityTransition,
        ),
        (DiscoveryFailure::NotFound, DiscoveryCause::MissingManifest),
        (DiscoveryFailure::UnsupportedSchema, DiscoveryCause::UnsupportedSchema),
        (DiscoveryFailure::LegacyTooLarge, DiscoveryCause::LegacyTooLarge),
        (DiscoveryFailure::SessionPathUnsafe, DiscoveryCause::UnsafePath),
        (DiscoveryFailure::DurablePathUnsafe, DiscoveryCause::UnsafePath),
        (
            DiscoveryFailure::Unreadable("SessionManifestInvalid"),
            DiscoveryCause::InvalidManifest,
        ),
    ] {
        assert_eq!(failure.cause(), cause);
    }
}

#[test]
fn a_failure_trogonai_has_no_name_for_is_traced_under_the_name_it_had() {
    let (tracer, sink) = recording();

    log_discovery_error(
        &tracer,
        DiscoveryMode::GlobalReadOnlyLast,
        "01HZ",
        None,
        None,
        DiscoveryFailure::Unreadable("SessionManifestInvalid"),
    );

    let written = sink.written();
    assert!(written.contains("cause=invalid_manifest"));
    assert!(written.contains("error=SessionManifestInvalid"));
}

#[test]
fn a_trace_nobody_is_recording_is_never_assembled() {
    log_discovery_error(
        &Tracer::disabled(),
        DiscoveryMode::ReadOnlyList,
        "01HZ",
        None,
        None,
        DiscoveryFailure::NotFound,
    );
}

#[test]
fn every_word_a_discovery_trace_is_spelled_with_is_the_word_it_is_read_back_as() {
    assert_eq!(DiscoveryMode::ReadOnlyList.as_str(), "read_only_list");
    assert_eq!(DiscoveryMode::GlobalReadOnlyLast.as_str(), "global_read_only_last");
    assert_eq!(DiscoveryMode::WorkspaceWritableLast.as_str(), "workspace_writable_last");
    assert_eq!(DiscoveryOutcome::Selected.as_str(), "selected");
    assert_eq!(DiscoveryOutcome::Retained.as_str(), "retained");
    assert_eq!(DiscoveryOutcome::Excluded.as_str(), "excluded");
    assert_eq!(DiscoveryOutcome::Skipped.as_str(), "skipped");
    assert_eq!(StorageFormat::SchemaV3.as_str(), "schema_v3");
    assert_eq!(StorageFormat::LegacyV1.as_str(), "legacy_v1");
    assert_eq!(StorageFormat::LegacyV2.as_str(), "legacy_v2");
    assert_eq!(ProjectionState::Current.as_str(), "current");
    assert_eq!(ProjectionState::Stale.as_str(), "stale");
    assert_eq!(ProjectionState::Missing.as_str(), "missing");
    assert_eq!(ProjectionState::Invalid.as_str(), "invalid");
    assert_eq!(DiscoveryCause::Listable.as_str(), "listable");
    assert_eq!(DiscoveryCause::WorkspaceMismatch.as_str(), "workspace_mismatch");
    assert_eq!(DiscoveryCause::AuthorityTransition.as_str(), "authority_transition");
    assert_eq!(DiscoveryCause::MissingAuthority.as_str(), "missing_authority");
    assert_eq!(DiscoveryCause::InvalidAuthority.as_str(), "invalid_authority");
    assert_eq!(DiscoveryCause::MissingManifest.as_str(), "missing_manifest");
    assert_eq!(DiscoveryCause::InvalidManifest.as_str(), "invalid_manifest");
    assert_eq!(DiscoveryCause::UnsupportedSchema.as_str(), "unsupported_schema");
    assert_eq!(DiscoveryCause::LegacyTooLarge.as_str(), "legacy_too_large");
    assert_eq!(DiscoveryCause::UnsafePath.as_str(), "unsafe_path");
}

/// The run of the log the fixtures say owns the directory.
const OWNER: &str = "0123456789abcdef0123456789abcdef";

/// Another run, which owns nothing the fixtures write.
const OTHER_OWNER: &str = "fedcba9876543210fedcba9876543210";

/// The generation the fixture manifest names.
const GENERATION: &str = "11112222333344445555666677778888";

/// What the fixture log holds, whose length and fingerprint the manifest carries.
const LOG: &str = "{\"seq\":1}\n";

fn identifier(raw: &str) -> EventIdentifier {
    EventIdentifier::parse(raw).expect("an identifier")
}

fn session_dir() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a name of its own")
}

fn put(dir: &MemoryPrivateDir, name: &str, bytes: &str) {
    dir.put_file(name, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
}

fn marker_bytes(session_id: &str, authority_id: &str) -> String {
    format!(
        r#"{{"schema_version":1,"storage_format":"event_log_v1","source":"native_create","session_id":"{session_id}","authority_id":"{authority_id}"}}"#
    )
}

fn manifest(session_id: &str, dir: &Arc<MemoryPrivateDir>) -> Manifest {
    let stat = block_on(event_file_stat(dir.as_ref(), EVENTS_FILE)).expect("a log");
    let bytes = NonZeroU64::new(stat.size).expect("a log with something in it");
    Manifest {
        id: session(session_id),
        authority_id: identifier(OWNER),
        log_generation: identifier(GENERATION),
        created_at: UnixMillis::new(100),
        updated_at: UnixMillis::new(200),
        origin_workspace_root: root("/projects/origin"),
        workspace_root: root("/projects/trogonai"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        history_len: 2,
        total_input_tokens: 3,
        total_output_tokens: 4,
        last_event_seq: NonZeroU64::new(1).expect("a frame"),
        event_log_bytes: bytes,
        event_log_stat_fingerprint: event_file_stat_fingerprint(&stat, bytes.get()).expect("a plain log"),
        generation_base_seq: NonZeroU64::new(1).expect("a frame"),
        generation_base_bytes: NonZeroU64::new(1).expect("a length"),
        checkpoint: None,
        preferences: DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model name")),
    }
}

/// A directory in the current format, whose projection is current.
fn schema_v3_dir(session_id: &str) -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, store) = session_dir();
    put(&dir, EVENTS_FILE, LOG);
    put(&dir, AUTHORITY_FILE, &marker_bytes(session_id, OWNER));
    let manifest = manifest(session_id, &dir);
    put(
        &dir,
        MANIFEST_FILE,
        &encode_manifest(&manifest).expect("a manifest trogonai can write"),
    );
    (dir, store)
}

fn legacy_bytes(session_id: &str, schema_version: u8, history: &str) -> String {
    format!(
        r#"{{"schema_version":{schema_version},"id":"{session_id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":200,"conversation_language":"en","history_len":1,"history":[{history}]}}"#
    )
}

/// A directory still holding the older single file.
fn legacy_dir(session_id: &str, schema_version: u8) -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, store) = session_dir();
    put(
        &dir,
        MANIFEST_FILE,
        &legacy_bytes(session_id, schema_version, "{\"kind\":\"user\"}"),
    );
    (dir, store)
}

#[test]
fn a_directory_that_says_who_owns_it_is_shown_from_its_manifest() {
    let (_dir, store) = schema_v3_dir("01HZ");

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert_eq!(candidate.storage, StorageFormat::SchemaV3);
    assert_eq!(candidate.projection_state, ProjectionState::Current);
    assert_eq!(candidate.summary.id, session("01HZ"));
    assert_eq!(candidate.summary.workspace_root, Some(root("/projects/trogonai")));
    assert_eq!(candidate.summary.origin_workspace_root, Some(root("/projects/origin")));
    assert_eq!(candidate.summary.history_len, 2);
    assert!(!candidate.summary.display_metadata_present);
}

#[test]
fn a_manifest_describing_a_log_that_has_since_changed_is_still_shown() {
    let (dir, store) = schema_v3_dir("01HZ");
    put(&dir, EVENTS_FILE, "{\"seq\":1}\n{\"seq\":2}\n");

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert_eq!(candidate.projection_state, ProjectionState::Stale);
    assert_eq!(candidate.summary.history_len, 2);
}

#[test]
fn a_manifest_left_by_a_run_that_no_longer_owns_the_directory_is_not_shown() {
    let (dir, store) = schema_v3_dir("01HZ");
    put(&dir, AUTHORITY_FILE, &marker_bytes("01HZ", OTHER_OWNER));

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("01HZ"))),
        Err(CandidateError::Authority(AuthorityError::Malformed))
    ));
}

#[test]
fn a_directory_in_the_current_format_with_nothing_to_describe_it_holds_no_session() {
    let (dir, store) = schema_v3_dir("01HZ");
    block_on(store.handle().remove_child(&leaf(MANIFEST_FILE))).expect("a manifest to remove");
    assert!(dir.read(MANIFEST_FILE).is_none());

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("01HZ"))),
        Err(CandidateError::Authority(AuthorityError::NotFound))
    ));
}

#[test]
fn a_manifest_written_under_another_schema_is_not_read() {
    let (dir, store) = schema_v3_dir("01HZ");
    let manifest = encode_manifest(&manifest("01HZ", &dir)).expect("a manifest");
    put(
        &dir,
        MANIFEST_FILE,
        &manifest.replace("\"schema_version\":3", "\"schema_version\":4"),
    );

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("01HZ"))),
        Err(CandidateError::UnsupportedSchema)
    ));
}

#[test]
fn what_the_sidecar_says_to_call_a_session_is_what_a_listing_shows() {
    let (_dir, store) = schema_v3_dir("01HZ");
    block_on(
        DisplayMetadata::Present {
            title: "plan the migration".to_owned(),
            preview: Some("plan the migration\nsecond line".to_owned()),
            origin_workspace_root: Some("/somewhere/else".to_owned()),
        }
        .write_sidecar(&store),
    )
    .expect("a sidecar trogonai can write");

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert!(candidate.summary.display_metadata_present);
    assert_eq!(candidate.summary.title.as_deref(), Some("plan the migration"));
    assert_eq!(candidate.summary.origin_workspace_root, Some(root("/projects/origin")));
}

#[test]
fn a_directory_that_says_nothing_about_itself_is_shown_from_its_snapshot() {
    let (_dir, store) = legacy_dir("01HZ", 2);

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert_eq!(candidate.storage, StorageFormat::LegacyV2);
    assert_eq!(candidate.projection_state, ProjectionState::Current);
    assert_eq!(candidate.summary.id, session("01HZ"));
    assert_eq!(candidate.summary.workspace_root, Some(root("/projects/trogonai")));
    assert_eq!(candidate.summary.history_len, 1);
    assert_eq!(candidate.summary.title.as_deref(), None);
}

#[test]
fn the_older_of_the_two_snapshot_shapes_is_named_as_the_older_one() {
    let (_dir, store) = legacy_dir("01HZ", 1);

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert_eq!(candidate.storage, StorageFormat::LegacyV1);
}

#[test]
fn a_snapshot_naming_another_session_is_not_shown_as_this_one() {
    let (_dir, store) = legacy_dir("01HZ", 2);

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("other"))),
        Err(CandidateError::Authority(AuthorityError::Malformed))
    ));
}

#[test]
fn a_snapshot_written_under_a_schema_trogonai_does_not_read_is_not_shown() {
    let (dir, store) = session_dir();
    put(&dir, MANIFEST_FILE, &legacy_bytes("01HZ", 9, ""));

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("01HZ"))),
        Err(CandidateError::UnsupportedSchema)
    ));
}

#[test]
fn a_snapshot_that_keeps_its_head_behind_its_history_is_read_whole() {
    let (dir, store) = session_dir();
    let padding = "x".repeat(80 * 1024);
    put(
        &dir,
        MANIFEST_FILE,
        &format!(
            r#"{{"history":[{{"kind":"user","text":"{padding}"}}],"schema_version":2,"id":"01HZ","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":200,"conversation_language":"en","history_len":1}}"#
        ),
    );

    let candidate = block_on(classify_read_only_candidate(&store, &session("01HZ"))).expect("a candidate");

    assert_eq!(candidate.storage, StorageFormat::LegacyV2);
    assert_eq!(candidate.summary.id, session("01HZ"));
    assert_eq!(candidate.summary.history_len, 1);
}

#[test]
fn a_snapshot_directory_carrying_a_marker_is_not_read_as_a_snapshot() {
    let (dir, store) = legacy_dir("01HZ", 2);
    put(&dir, AUTHORITY_FILE, &marker_bytes("01HZ", OWNER));

    assert!(matches!(
        block_on(classify_legacy_candidate(&store, &session("01HZ"))),
        Err(CandidateError::Authority(AuthorityError::Malformed))
    ));
}

#[test]
fn a_directory_in_the_current_format_with_no_marker_is_not_read_as_one() {
    let (dir, store) = schema_v3_dir("01HZ");
    block_on(store.handle().remove_child(&leaf(AUTHORITY_FILE))).expect("a marker to remove");
    assert!(dir.read(AUTHORITY_FILE).is_none());

    assert!(matches!(
        block_on(classify_schema_v3_candidate(&store, &session("01HZ"))),
        Err(CandidateError::Authority(AuthorityError::Malformed))
    ));
}

#[test]
fn a_directory_being_written_is_not_shown_at_all() {
    let (dir, store) = schema_v3_dir("01HZ");
    put(
        &dir,
        AUTHORITY_INTENT_FILE,
        &format!(
            r#"{{"schema_version":1,"session_id":"01HZ","operation_id":"{OTHER_OWNER}","kind":"session_create","authority_id":"{OWNER}","prior":null,"proposed":{{"storage_format":"event_log_v1","log_generation":"{GENERATION}","through_seq":1,"through_event_id":"{OTHER_OWNER}","through_event_log_bytes":64}}}}"#
        ),
    );

    assert!(matches!(
        block_on(classify_read_only_candidate(&store, &session("01HZ"))),
        Err(CandidateError::Authority(AuthorityError::BoundaryUnavailable))
    ));
}

fn grown_manifest() -> Manifest {
    let (dir, _store) = session_dir();
    put(&dir, EVENTS_FILE, LOG);
    manifest("01HZ", &dir)
}

fn position(generation: &str, seq: u64, bytes: u64) -> CommitPosition {
    CommitPosition {
        log_generation: identifier(generation),
        through_seq: NonZeroU64::new(seq).expect("a frame"),
        through_event_id: identifier(OWNER),
        through_event_log_bytes: NonZeroU64::new(bytes).expect("a length"),
    }
}

#[test]
fn a_log_that_has_not_grown_far_is_not_overdue_for_compaction() {
    let manifest = grown_manifest();

    assert_eq!(
        compaction_growth_diagnostic(
            &session("01HZ"),
            &manifest,
            &position(GENERATION, 2, 64),
            false,
            DoctorInspectionOptions::default(),
        ),
        None
    );
}

#[test]
fn a_log_grown_past_the_bytes_worth_replaying_is_overdue_for_compaction() {
    let manifest = grown_manifest();
    let options = DoctorInspectionOptions {
        compaction_byte_threshold: 100,
        ..DoctorInspectionOptions::default()
    };

    assert_eq!(
        compaction_growth_diagnostic(
            &session("01HZ"),
            &manifest,
            &position(GENERATION, 2, 501),
            false,
            options,
        ),
        Some(
            DoctorDiagnostic::new(session("01HZ"), DoctorIssueKind::CanonicalLogCompactionOverdue)
                .with_bytes(501)
                .with_growth(500, 1)
        )
    );
}

#[test]
fn a_log_grown_past_the_frames_worth_replaying_is_overdue_for_compaction() {
    let manifest = grown_manifest();
    let options = DoctorInspectionOptions {
        compaction_frame_threshold: 4,
        ..DoctorInspectionOptions::default()
    };

    let found = compaction_growth_diagnostic(
        &session("01HZ"),
        &manifest,
        &position(GENERATION, 9, 64),
        false,
        options,
    )
    .expect("a log that has grown");

    assert_eq!(found.kind, DoctorIssueKind::CanonicalLogCompactionOverdue);
    assert_eq!(found.growth_frames, Some(8));
}

#[test]
fn a_log_that_grew_because_compaction_failed_says_so_rather_than_overdue() {
    let manifest = grown_manifest();
    let options = DoctorInspectionOptions {
        compaction_byte_threshold: 100,
        ..DoctorInspectionOptions::default()
    };

    let found = compaction_growth_diagnostic(
        &session("01HZ"),
        &manifest,
        &position(GENERATION, 2, 501),
        true,
        options,
    )
    .expect("a log that has grown");

    assert_eq!(found.kind, DoctorIssueKind::CanonicalLogCompactionFailed);
}

#[test]
fn growth_is_not_measured_against_a_run_of_the_log_that_is_over() {
    let manifest = grown_manifest();
    let options = DoctorInspectionOptions {
        compaction_byte_threshold: 100,
        ..DoctorInspectionOptions::default()
    };

    assert_eq!(
        compaction_growth_diagnostic(
            &session("01HZ"),
            &manifest,
            &position(OTHER_OWNER, 2, 501),
            false,
            options,
        ),
        None
    );
}

#[test]
fn what_a_run_of_the_log_that_is_over_left_behind_is_worth_sweeping_up() {
    let manifest = grown_manifest();

    assert_eq!(
        cleanup_candidate_diagnostic(
            &session("01HZ"),
            &manifest,
            [
                EVENTS_FILE,
                MANIFEST_FILE,
                format!("commit.{OTHER_OWNER}.json").as_str(),
            ],
        ),
        Some(doctor_diagnostic(
            session("01HZ"),
            DoctorIssueKind::CleanupCandidate,
            None
        ))
    );
}

#[test]
fn a_compaction_that_stopped_partway_through_an_old_run_is_swept_up_too() {
    let manifest = grown_manifest();

    assert!(
        cleanup_candidate_diagnostic(
            &session("01HZ"),
            &manifest,
            [format!("events.compact.{OTHER_OWNER}.tmp").as_str()],
        )
        .is_some()
    );
}

#[test]
fn what_the_run_of_the_log_in_use_wrote_is_not_swept_up() {
    let manifest = grown_manifest();

    assert_eq!(
        cleanup_candidate_diagnostic(
            &session("01HZ"),
            &manifest,
            [
                EVENTS_FILE,
                AUTHORITY_FILE,
                format!("commit.{GENERATION}.json").as_str(),
                format!("events.compact.{GENERATION}.tmp").as_str(),
            ],
        ),
        None
    );
}

#[test]
fn a_directory_holding_nothing_from_a_run_that_is_over_has_nothing_to_sweep() {
    let manifest = grown_manifest();

    assert_eq!(
        cleanup_candidate_diagnostic(&session("01HZ"), &manifest, [EVENTS_FILE, MANIFEST_FILE]),
        None
    );
}
