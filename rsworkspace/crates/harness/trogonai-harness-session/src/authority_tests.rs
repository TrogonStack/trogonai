use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::{ConversationLanguage, EffortName, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;

use super::*;
use crate::durable_state::DurableSessionPreferences;
use crate::layout::WorkspaceRoot;
use crate::log_markers::EVENTS_FILE;
use crate::projection::{Manifest, encode_manifest};

const ONE: &str = "0123456789abcdef0123456789abcdef";
const TWO: &str = "fedcba9876543210fedcba9876543210";
const DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn marker_bytes() -> String {
    format!(
        r#"{{"schema_version":1,"storage_format":"event_log_v1","source":"native_create","session_id":"s-1","authority_id":"{ONE}"}}"#
    )
}

fn creation_bytes() -> String {
    format!(
        r#"{{"schema_version":1,"session_id":"s-1","operation_id":"{TWO}","kind":"session_create","authority_id":"{ONE}","prior":null,"proposed":{{"storage_format":"event_log_v1","log_generation":"{ONE}","through_seq":3,"through_event_id":"{TWO}","through_event_log_bytes":512}}}}"#
    )
}

fn migration_bytes() -> String {
    format!(
        r#"{{"schema_version":1,"session_id":"s-1","operation_id":"{TWO}","kind":"legacy_to_v3","authority_id":"{ONE}","prior":{{"storage_format":"legacy_snapshot_v2","primary_bytes":0,"primary_sha256":"{DIGEST}"}},"proposed":{{"storage_format":"event_log_v1","log_generation":"{ONE}","through_seq":1,"through_event_id":"{TWO}","through_event_log_bytes":64}}}}"#
    )
}

#[test]
fn a_marker_says_which_session_a_directory_holds_and_who_owns_it() {
    assert_eq!(
        parse_authority_marker(marker_bytes().as_bytes()).expect("a marker"),
        AuthorityMarker {
            session_id: SessionId::new("s-1").expect("a session id"),
            authority_id: EventIdentifier::parse(ONE).expect("an identifier"),
            source: AuthoritySource::NativeCreate,
        }
    );
}

#[test]
fn a_marker_written_under_another_format_is_not_read() {
    let other = marker_bytes().replace("event_log_v1", "legacy_snapshot_v2");
    assert_eq!(
        parse_authority_marker(other.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
    let older = marker_bytes().replace("\"schema_version\":1", "\"schema_version\":2");
    assert_eq!(
        parse_authority_marker(older.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_marker_naming_something_no_session_could_be_called_is_not_read() {
    let escaping = marker_bytes().replace("\"s-1\"", "\"../elsewhere\"");
    assert_eq!(
        parse_authority_marker(escaping.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_fence_over_a_new_directory_replaces_no_snapshot() {
    let transition = parse_authority_transition(creation_bytes().as_bytes()).expect("a transition");
    assert_eq!(transition.kind, AuthorityTransitionKind::SessionCreate);
    assert_eq!(transition.prior, None);
    assert_eq!(transition.proposed.through_seq.get(), 3);
    assert_eq!(transition.proposed.through_event_log_bytes.get(), 512);
}

#[test]
fn a_fence_over_a_migration_carries_the_snapshot_it_measured() {
    let transition = parse_authority_transition(migration_bytes().as_bytes()).expect("a transition");
    assert_eq!(transition.kind, AuthorityTransitionKind::LegacyToV3);
    assert_eq!(
        transition.prior.expect("a fingerprint"),
        LegacyFingerprint {
            schema: SchemaVersion::V2,
            primary_bytes: 0,
            primary_sha256: ContentHash::of(b""),
        }
    );
}

#[test]
fn a_fence_says_which_of_the_two_things_it_is_doing_and_only_that_one() {
    let creation_with_prior = creation_bytes().replace(
        "\"prior\":null",
        &format!(r#""prior":{{"storage_format":"legacy_snapshot_v1","primary_bytes":1,"primary_sha256":"{DIGEST}"}}"#),
    );
    assert_eq!(
        parse_authority_transition(creation_with_prior.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
    let migration_without_prior = migration_bytes().replace(
        &format!(r#""prior":{{"storage_format":"legacy_snapshot_v2","primary_bytes":0,"primary_sha256":"{DIGEST}"}}"#),
        "\"prior\":null",
    );
    assert_eq!(
        parse_authority_transition(migration_without_prior.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_fence_carrying_a_field_this_trogonai_does_not_know_is_not_read() {
    let extra = creation_bytes().replace("\"prior\":null", "\"prior\":null,\"reason\":\"why\"");
    assert_eq!(
        parse_authority_transition(extra.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
    let missing = creation_bytes().replace("\"prior\":null,", "");
    assert_eq!(
        parse_authority_transition(missing.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_fence_proposing_a_boundary_no_log_could_stand_at_is_not_read() {
    for zeroed in ["\"through_seq\":3", "\"through_event_log_bytes\":512"] {
        let key = zeroed.split(':').next().expect("a key");
        let broken = creation_bytes().replace(zeroed, &format!("{key}:0"));
        assert_eq!(
            parse_authority_transition(broken.as_bytes()),
            Err(SessionFormatError::Malformed),
            "read {zeroed} as zero"
        );
    }
}

#[test]
fn an_identifier_has_one_spelling_and_a_digest_has_one_spelling() {
    assert!(parse_identifier(ONE).is_ok());
    assert_eq!(
        parse_identifier(&ONE.to_uppercase()),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(parse_identifier(""), Err(SessionFormatError::Malformed));
    assert_eq!(parse_identifier(&format!("{ONE}0")), Err(SessionFormatError::Malformed));
    assert_eq!(parse_digest(DIGEST).expect("a digest"), ContentHash::of(b""));
    assert_eq!(parse_digest(&DIGEST.to_uppercase()), Err(SessionFormatError::Malformed));
}

#[test]
fn a_count_is_whole_and_is_not_negative() {
    let object = serde_json::from_str::<Value>(
        r#"{"whole":7,"fractional":1.5,"negative":-1,"spelled":"7","huge":18446744073709551616}"#,
    )
    .expect("an object");
    let object = object.as_object().expect("an object");
    assert_eq!(json_u64(object, "whole").expect("a count"), 7);
    for key in ["fractional", "negative", "spelled", "huge", "absent"] {
        assert_eq!(
            json_u64(object, key),
            Err(SessionFormatError::Malformed),
            "read {key} as a count"
        );
    }
}

#[test]
fn an_object_holds_what_was_asked_for_and_nothing_else() {
    let value = serde_json::from_str::<Value>(r#"{"a":1,"b":2}"#).expect("an object");
    assert!(exact_json_object(&value, &["a", "b"]).is_ok());
    assert_eq!(exact_json_object(&value, &["a"]), Err(SessionFormatError::Malformed));
    assert_eq!(
        exact_json_object(&value, &["a", "b", "c"]),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        exact_json_object(&value, &["a", "c"]),
        Err(SessionFormatError::Malformed)
    );
    let array = serde_json::from_str::<Value>("[]").expect("an array");
    assert_eq!(exact_json_object(&array, &[]), Err(SessionFormatError::Malformed));
}

#[test]
fn a_snapshot_of_the_same_length_is_not_the_same_snapshot() {
    let snapshot = br#"{"schema_version":2}"#;
    let expected = LegacyFingerprint {
        schema: SchemaVersion::V2,
        primary_bytes: snapshot.len() as u64,
        primary_sha256: ContentHash::of(snapshot),
    };
    assert!(legacy_fingerprint_matches(snapshot, &expected));
    assert!(!legacy_fingerprint_matches(br#"{"schema_version":1}"#, &expected));
    assert!(!legacy_fingerprint_matches(b"", &expected));
    assert!(!legacy_fingerprint_matches(b"not json at all!!!!!", &expected));
}

#[test]
fn a_manifest_says_its_version_without_saying_anything_else() {
    assert_eq!(
        manifest_schema_version(br#"{"schema_version":3,"anything":[1,2]}"#).expect("a version"),
        3
    );
    for payload in [&b"[]"[..], b"{}", b"", br#"{"schema_version":"3"}"#] {
        assert_eq!(
            manifest_schema_version(payload),
            Err(SessionFormatError::Malformed),
            "read {} as a version",
            String::from_utf8_lossy(payload)
        );
    }
}

#[test]
fn a_fence_is_only_about_the_directory_it_was_found_in() {
    let transition = parse_authority_transition(creation_bytes().as_bytes()).expect("a transition");
    assert!(require_authority_transition_session(&transition, &SessionId::new("s-1").expect("a session id")).is_ok());
    assert_eq!(
        require_authority_transition_session(&transition, &SessionId::new("s-2").expect("a session id")),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn every_word_these_records_are_stored_as_is_a_word_they_are_read_back_from() {
    for source in [AuthoritySource::NativeCreate, AuthoritySource::LegacyMigration] {
        assert_eq!(AuthoritySource::parse(source.as_str()), Some(source));
    }
    for kind in [
        AuthorityTransitionKind::SessionCreate,
        AuthorityTransitionKind::LegacyToV3,
    ] {
        assert_eq!(AuthorityTransitionKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(AuthoritySource::parse("session_create"), None);
    assert_eq!(AuthorityTransitionKind::parse("native_create"), None);
}

fn dir() -> Arc<MemoryPrivateDir> {
    MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR)
}

fn named() -> SessionId {
    SessionId::new("s-1").expect("a session id")
}

fn put(dir: &MemoryPrivateDir, name: &str, bytes: &str) {
    dir.put_file(name, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
}

fn manifest_bytes(session_id: &str) -> String {
    encode_manifest(&Manifest {
        id: SessionId::new(session_id).expect("a session id"),
        authority_id: EventIdentifier::parse(ONE).expect("an identifier"),
        log_generation: EventIdentifier::parse(TWO).expect("an identifier"),
        created_at: UnixMillis::new(100),
        updated_at: UnixMillis::new(200),
        origin_workspace_root: WorkspaceRoot::new("/tmp/origin").expect("an absolute root"),
        workspace_root: WorkspaceRoot::new("/tmp/origin").expect("an absolute root"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        history_len: 1,
        total_input_tokens: 1,
        total_output_tokens: 1,
        last_event_seq: NonZeroU64::new(1).expect("a frame"),
        event_log_bytes: NonZeroU64::new(64).expect("a length"),
        event_log_stat_fingerprint: ContentHash::from_bytes([0x55; 32]),
        generation_base_seq: NonZeroU64::new(1).expect("a frame"),
        generation_base_bytes: NonZeroU64::new(1).expect("a length"),
        checkpoint: None,
        preferences: DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort")),
            fast_mode: false,
        },
    })
    .expect("a manifest trogonai can write")
}

/// The snapshot the rollback tests are putting back.
const SNAPSHOT: &str = "{\"schema_version\":2}";

/// A fence over a migration away from [`SNAPSHOT`].
///
/// The length and the digest are taken from the bytes themselves, because a
/// fence is only a fence over the snapshot it measured and a rollback that
/// matched anything else would put back a session nobody had.
fn snapshot_fence() -> String {
    let digest = ContentHash::of(SNAPSHOT.as_bytes());
    let length = SNAPSHOT.len();
    format!(
        r#"{{"schema_version":1,"session_id":"s-1","operation_id":"{TWO}","kind":"legacy_to_v3","authority_id":"{ONE}","prior":{{"storage_format":"legacy_snapshot_v2","primary_bytes":{length},"primary_sha256":"{digest}"}},"proposed":{{"storage_format":"event_log_v1","log_generation":"{ONE}","through_seq":1,"through_event_id":"{TWO}","through_event_log_bytes":64}}}}"#
    )
}

fn snapshot_transition() -> AuthorityTransition {
    parse_authority_transition(snapshot_fence().as_bytes()).expect("a transition")
}

#[test]
fn a_directory_that_says_who_owns_it_is_the_format_that_says_so() {
    let dir = dir();
    put(&dir, AUTHORITY_FILE, &marker_bytes());

    assert_eq!(
        block_on(classify_authority(dir.as_ref(), &named())).expect("a classification"),
        AuthorityClassification::SchemaV3
    );
}

#[test]
fn a_directory_that_says_nothing_about_itself_is_the_older_shape() {
    let dir = dir();

    assert_eq!(
        block_on(classify_authority(dir.as_ref(), &named())).expect("a classification"),
        AuthorityClassification::Legacy
    );
}

#[test]
fn a_directory_owned_by_another_session_is_not_read_as_this_one() {
    let dir = dir();
    put(&dir, AUTHORITY_FILE, &marker_bytes().replace("s-1", "s-2"));

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::Malformed)
    ));
}

#[test]
fn a_directory_being_written_is_not_read_at_all() {
    let dir = dir();
    put(&dir, AUTHORITY_INTENT_FILE, &creation_bytes());
    put(&dir, AUTHORITY_FILE, &marker_bytes());

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::BoundaryUnavailable)
    ));
}

#[test]
fn a_fence_left_behind_by_another_session_is_not_this_sessions_fence() {
    let dir = dir();
    put(&dir, AUTHORITY_INTENT_FILE, &creation_bytes().replace("s-1", "s-2"));

    assert!(matches!(
        block_on(require_authority_fence_absent(dir.as_ref(), &named())),
        Err(AuthorityError::Malformed)
    ));
}

#[test]
fn a_creation_that_stopped_before_it_said_who_owned_it_is_no_session() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, &manifest_bytes("s-1"));

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::NotFound)
    ));
}

#[test]
fn that_same_directory_is_still_a_snapshot_to_whoever_asked_for_one() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, &manifest_bytes("s-1"));

    assert_eq!(
        block_on(classify_authority_allowing_large_legacy(dir.as_ref(), &named())).expect("a classification"),
        AuthorityClassification::Legacy
    );
}

#[test]
fn a_snapshot_that_is_not_a_manifest_leaves_the_directory_a_snapshot() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, "{\"schema_version\":2}");

    assert_eq!(
        block_on(classify_authority(dir.as_ref(), &named())).expect("a classification"),
        AuthorityClassification::Legacy
    );
}

#[test]
fn a_manifest_naming_another_session_is_not_this_sessions_directory() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, &manifest_bytes("s-2"));

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::Malformed)
    ));
}

#[test]
fn a_link_where_a_session_file_should_be_is_not_followed() {
    let dir = dir();
    dir.put_symlink(AUTHORITY_FILE);

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::PathUnsafe)
    ));
}

#[test]
fn a_session_file_somebody_else_also_has_a_name_for_is_not_read() {
    let dir = dir();
    dir.put_linked_file(AUTHORITY_FILE, marker_bytes().into_bytes(), Mode::PRIVATE_FILE, 2);

    assert!(matches!(
        block_on(classify_authority(dir.as_ref(), &named())),
        Err(AuthorityError::PathUnsafe)
    ));
}

#[test]
fn a_file_that_is_not_there_reads_as_nothing_rather_than_as_empty() {
    let dir = dir();

    assert_eq!(
        block_on(read_optional_session_file(
            dir.as_ref(),
            AUTHORITY_FILE,
            AUTHORITY_MAX_BYTES
        ))
        .expect("a directory trogonai can read"),
        None
    );
    assert!(!block_on(entry_exists_relative(dir.as_ref(), AUTHORITY_FILE)).expect("a directory trogonai can read"));
}

#[test]
fn a_log_is_fingerprinted_by_where_it_is_and_not_by_what_is_in_it() {
    let dir = dir();
    put(&dir, EVENTS_FILE, "one line\n");

    let stat = block_on(event_file_stat(dir.as_ref(), EVENTS_FILE)).expect("a log");

    assert_eq!(stat.kind, EventFileKind::Regular);
    assert_eq!(stat.link_count, 1);
    assert_eq!(stat.size, 9);
    assert_eq!(stat.mode, u64::from(Mode::PRIVATE_FILE.bits()));
    assert_ne!(stat.inode, 0);
    assert_ne!(stat.device, 0);
}

#[test]
fn a_log_that_is_not_there_is_not_a_log_with_nothing_in_it() {
    let dir = dir();

    assert!(matches!(
        block_on(event_file_stat(dir.as_ref(), EVENTS_FILE)),
        Err(AuthorityError::Malformed)
    ));
}

#[test]
fn a_log_under_two_names_is_not_a_log_this_session_owns() {
    let dir = dir();
    dir.put_linked_file(EVENTS_FILE, b"one line\n".to_vec(), Mode::PRIVATE_FILE, 2);

    assert!(matches!(
        block_on(event_file_stat(dir.as_ref(), EVENTS_FILE)),
        Err(AuthorityError::PathUnsafe)
    ));
}

#[test]
fn a_rollback_puts_the_snapshot_back_and_takes_the_fence_down_last() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, "{\"replaced\":true}");
    put(&dir, LEGACY_MANIFEST_FILE, SNAPSHOT);
    put(&dir, AUTHORITY_FILE, &marker_bytes());
    put(&dir, AUTHORITY_INTENT_FILE, &snapshot_fence());
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    block_on(restore_legacy_authority(&store, &snapshot_transition())).expect("a migration trogonai can roll back");

    assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(SNAPSHOT.as_bytes()));
    assert_eq!(dir.read(AUTHORITY_FILE), None);
    assert_eq!(dir.read(AUTHORITY_INTENT_FILE), None);
}

#[test]
fn a_rollback_that_finds_the_snapshot_already_back_leaves_it_where_it_is() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, SNAPSHOT);
    put(&dir, AUTHORITY_INTENT_FILE, &snapshot_fence());
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    block_on(restore_legacy_authority(&store, &snapshot_transition())).expect("a migration trogonai can roll back");

    assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(SNAPSHOT.as_bytes()));
    assert_eq!(dir.read(AUTHORITY_INTENT_FILE), None);
}

#[test]
fn a_rollback_with_no_snapshot_to_go_back_to_says_so_rather_than_guessing() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, "{\"replaced\":true}");
    put(&dir, LEGACY_MANIFEST_FILE, "not the measured snapshot");
    put(&dir, AUTHORITY_INTENT_FILE, &snapshot_fence());
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

    assert!(matches!(
        block_on(restore_legacy_authority(&store, &snapshot_transition())),
        Err(AuthorityError::MigrationIndeterminate)
    ));
    assert_eq!(
        dir.read(AUTHORITY_INTENT_FILE).map(|bytes| bytes.len()),
        Some(snapshot_fence().len())
    );
}

#[test]
fn a_rollback_of_a_creation_has_no_snapshot_it_could_put_back() {
    let dir = dir();
    let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
    let creation = parse_authority_transition(creation_bytes().as_bytes()).expect("a fence");

    assert!(matches!(
        block_on(restore_legacy_authority(&store, &creation)),
        Err(AuthorityError::Malformed)
    ));
}

#[test]
fn an_entry_that_is_removed_is_removed_for_good() {
    let dir = dir();
    put(&dir, AUTHORITY_INTENT_FILE, &creation_bytes());

    block_on(delete_session_entry(dir.as_ref(), AUTHORITY_INTENT_FILE)).expect("an entry trogonai can remove");

    assert_eq!(dir.read(AUTHORITY_INTENT_FILE), None);
    assert!(matches!(
        block_on(delete_session_entry(dir.as_ref(), AUTHORITY_INTENT_FILE)),
        Err(AuthorityError::Host(HostFailureError::NotFound))
    ));
}

#[test]
fn a_snapshot_is_read_one_byte_past_the_length_it_was_measured_at() {
    let dir = dir();
    put(&dir, MANIFEST_FILE, "twelve bytes");
    let file = block_on(dir.open_child_file(&leaf(MANIFEST_FILE).expect("a leaf name")))
        .expect("a directory trogonai can read")
        .expect("a file that is there");

    let bytes = block_on(read_exact_legacy_file(file.as_ref(), 12)).expect("a snapshot");

    assert_eq!(bytes, b"twelve bytes");
    assert!(matches!(
        block_on(read_exact_legacy_file(file.as_ref(), 10)),
        Err(AuthorityError::Host(HostFailureError::TooLarge))
    ));
}
