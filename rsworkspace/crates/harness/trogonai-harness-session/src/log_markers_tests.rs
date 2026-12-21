use super::*;

fn session() -> SessionId {
    SessionId::new("01HZK").expect("a session name")
}

fn identifier(seed: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([seed; EventIdentifier::BYTES])
}

fn count(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).expect("a count")
}

fn position() -> CommitPosition {
    CommitPosition {
        log_generation: identifier(0x11),
        through_seq: count(7),
        through_event_id: identifier(0x22),
        through_event_log_bytes: count(2048),
    }
}

fn marker() -> AuthorityMarker {
    AuthorityMarker {
        session_id: session(),
        authority_id: identifier(0x33),
        source: AuthoritySource::NativeCreate,
    }
}

fn watermark() -> DecodedWatermark {
    DecodedWatermark {
        session_id: session(),
        position: position(),
    }
}

fn fresh_authority() -> AuthorityIntent {
    AuthorityIntent {
        session_id: session(),
        operation_id: identifier(0x44),
        kind: AuthorityKind::SessionCreate,
        authority_id: identifier(0x33),
        prior: None,
        proposed: position(),
    }
}

fn carried_authority() -> AuthorityIntent {
    AuthorityIntent {
        kind: AuthorityKind::LegacyToV3,
        prior: Some(LegacyFingerprint {
            storage_format: "legacy_v2".to_owned(),
            primary_bytes: 4096,
            primary_sha256: ContentHash::of(b"what was there"),
        }),
        ..fresh_authority()
    }
}

fn publication() -> PublicationIntent {
    PublicationIntent {
        session_id: session(),
        operation_id: identifier(0x55),
        kind: PublicationKind::WatermarkAdvance,
        prior: CommitPosition {
            through_seq: count(6),
            ..position()
        },
        proposed: position(),
    }
}

#[test]
fn an_authority_marker_says_whose_session_this_is_and_how_it_came_to_be() {
    let written = marker().encode().expect("a marker");
    assert_eq!(
        written,
        concat!(
            "{\"schema_version\":1,\"session_id\":\"01HZK\",",
            "\"authority_id\":\"33333333333333333333333333333333\",",
            "\"storage_format\":\"event_log_v1\",\"source\":\"native_create\"}\n",
        )
    );
    assert_eq!(
        AuthorityMarker::decode(written.as_bytes()).expect("the marker back"),
        marker()
    );
}

#[test]
fn a_session_carried_over_says_so_where_a_fresh_one_says_it_was_created() {
    let carried = AuthorityMarker {
        source: AuthoritySource::LegacyMigration,
        ..marker()
    };
    let written = carried.encode().expect("a marker");
    assert!(written.contains("\"source\":\"legacy_migration\""));
    assert_eq!(
        AuthorityMarker::decode(written.as_bytes()).expect("the marker back"),
        carried
    );
}

#[test]
fn a_watermark_says_how_far_a_session_has_been_committed() {
    let written = watermark().encode().expect("a watermark");
    assert_eq!(
        written,
        concat!(
            "{\"schema_version\":1,\"session_id\":\"01HZK\",",
            "\"log_generation\":\"11111111111111111111111111111111\",",
            "\"through_seq\":7,",
            "\"through_event_id\":\"22222222222222222222222222222222\",",
            "\"through_event_log_bytes\":2048}\n",
        )
    );
    assert_eq!(
        DecodedWatermark::decode(written.as_bytes()).expect("the watermark back"),
        watermark()
    );
}

#[test]
fn a_watermark_is_only_believed_about_the_session_and_the_run_it_names() {
    let written = watermark().encode().expect("a watermark");
    assert_eq!(
        DecodedWatermark::position_for(written.as_bytes(), &session(), identifier(0x11)).expect("the position"),
        position()
    );
    assert_eq!(
        DecodedWatermark::position_for(written.as_bytes(), &session(), identifier(0x99)),
        Err(SessionFormatError::Malformed)
    );
    let elsewhere = SessionId::new("01HZQ").expect("a session name");
    assert_eq!(
        DecodedWatermark::position_for(written.as_bytes(), &elsewhere, identifier(0x11)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn each_run_of_a_log_has_its_own_watermark_to_be_named_by() {
    assert_eq!(
        watermark_name(identifier(0x11)),
        "commit.11111111111111111111111111111111.json"
    );
    assert_ne!(watermark_name(identifier(0x11)), watermark_name(identifier(0x12)));
}

#[test]
fn a_fresh_session_records_that_nothing_was_there_before_it() {
    let written = fresh_authority().encode().expect("an intent");
    assert!(written.contains("\"kind\":\"session_create\""));
    assert!(written.contains("\"prior\":null,\"proposed\":{\"storage_format\":\"event_log_v1\""));
    assert_eq!(
        AuthorityIntent::decode(written.as_bytes()).expect("the intent back"),
        fresh_authority()
    );
}

#[test]
fn a_carried_over_session_records_what_it_was_carried_from() {
    let written = carried_authority().encode().expect("an intent");
    assert!(written.contains(concat!(
        "\"prior\":{\"storage_format\":\"legacy_v2\",\"primary_bytes\":4096,",
        "\"primary_sha256\":\""
    )));
    assert_eq!(
        AuthorityIntent::decode(written.as_bytes()).expect("the intent back"),
        carried_authority()
    );
}

#[test]
fn an_authority_that_contradicts_itself_about_what_was_there_is_refused() {
    let lying = AuthorityIntent {
        kind: AuthorityKind::LegacyToV3,
        prior: None,
        ..fresh_authority()
    };
    let written = lying.encode().expect("an intent");
    assert_eq!(
        AuthorityIntent::decode(written.as_bytes()),
        Err(SessionFormatError::Malformed)
    );

    let inventing = AuthorityIntent {
        kind: AuthorityKind::SessionCreate,
        ..carried_authority()
    };
    let written = inventing.encode().expect("an intent");
    assert_eq!(
        AuthorityIntent::decode(written.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_publication_records_where_the_log_stood_and_where_it_would_stand() {
    let written = publication().encode().expect("an intent");
    assert_eq!(
        written,
        concat!(
            "{\"schema_version\":1,\"session_id\":\"01HZK\",",
            "\"operation_id\":\"55555555555555555555555555555555\",",
            "\"kind\":\"watermark_advance\",",
            "\"prior\":{\"log_generation\":\"11111111111111111111111111111111\",",
            "\"through_seq\":6,",
            "\"through_event_id\":\"22222222222222222222222222222222\",",
            "\"through_event_log_bytes\":2048},",
            "\"proposed\":{\"log_generation\":\"11111111111111111111111111111111\",",
            "\"through_seq\":7,",
            "\"through_event_id\":\"22222222222222222222222222222222\",",
            "\"through_event_log_bytes\":2048}}\n",
        )
    );
    assert_eq!(
        PublicationIntent::decode(written.as_bytes()).expect("the intent back"),
        publication()
    );
}

#[test]
fn a_log_being_rewritten_is_recorded_as_a_different_thing_from_one_moving_along() {
    let replacing = PublicationIntent {
        kind: PublicationKind::LogGenerationReplace,
        ..publication()
    };
    let written = replacing.encode().expect("an intent");
    assert!(written.contains("\"kind\":\"log_generation_replace\""));
    assert_eq!(
        PublicationIntent::decode(written.as_bytes()).expect("the intent back"),
        replacing
    );
}

#[test]
fn a_record_written_by_something_that_is_not_this_format_is_refused() {
    let extra = concat!(
        "{\"schema_version\":1,\"session_id\":\"01HZK\",",
        "\"authority_id\":\"33333333333333333333333333333333\",",
        "\"storage_format\":\"event_log_v1\",\"source\":\"native_create\",\"note\":\"hi\"}\n"
    );
    assert_eq!(
        AuthorityMarker::decode(extra.as_bytes()),
        Err(SessionFormatError::Malformed)
    );

    let missing = "{\"schema_version\":1,\"session_id\":\"01HZK\"}\n";
    assert_eq!(
        AuthorityMarker::decode(missing.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_record_from_a_schema_this_trogonai_does_not_write_is_refused() {
    let written = marker().encode().expect("a marker");
    let ahead = written.replace("\"schema_version\":1", "\"schema_version\":2");
    assert_eq!(
        AuthorityMarker::decode(ahead.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_record_about_another_storage_format_is_refused() {
    let written = marker().encode().expect("a marker");
    let foreign = written.replace("event_log_v1", "event_log_v2");
    assert_eq!(
        AuthorityMarker::decode(foreign.as_bytes()),
        Err(SessionFormatError::Malformed)
    );

    let written = fresh_authority().encode().expect("an intent");
    let foreign = written.replace("event_log_v1", "event_log_v2");
    assert_eq!(
        AuthorityIntent::decode(foreign.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn an_identifier_is_only_read_back_in_the_one_spelling_it_is_written_in() {
    let written = marker().encode().expect("a marker");
    let shouted = written.replace("33333333333333333333333333333333", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    assert_eq!(
        AuthorityMarker::decode(shouted.as_bytes()),
        Err(SessionFormatError::Malformed)
    );

    let short = written.replace("33333333333333333333333333333333", "3333");
    assert_eq!(
        AuthorityMarker::decode(short.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_count_that_is_not_a_whole_number_is_not_a_count() {
    let written = watermark().encode().expect("a watermark");
    for spelling in ["7.5", "-7", "\"7\"", "1e3"] {
        let bent = written.replace("\"through_seq\":7", &format!("\"through_seq\":{spelling}"));
        assert_eq!(
            DecodedWatermark::decode(bent.as_bytes()),
            Err(SessionFormatError::Malformed),
            "{spelling} should not be a count"
        );
    }
}

#[test]
fn a_position_at_the_start_of_a_log_is_not_a_position_anything_was_committed_at() {
    let written = watermark().encode().expect("a watermark");
    let empty = written.replace("\"through_seq\":7", "\"through_seq\":0");
    assert_eq!(
        DecodedWatermark::decode(empty.as_bytes()),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_record_that_names_a_session_no_directory_could_be_called_is_refused() {
    let written = marker().encode().expect("a marker");
    for name in ["", "..", "../elsewhere"] {
        let elsewhere = written.replace("\"session_id\":\"01HZK\"", &format!("\"session_id\":\"{name}\""));
        assert_eq!(
            AuthorityMarker::decode(elsewhere.as_bytes()),
            Err(SessionFormatError::Malformed),
            "{name} should not name a session"
        );
    }
}

#[test]
fn nothing_at_all_is_not_a_record_and_neither_is_more_than_one_may_hold() {
    assert_eq!(AuthorityMarker::decode(b""), Err(SessionFormatError::Malformed));

    let padded = SessionId::new("a".repeat(200)).expect("a session name");
    let large = AuthorityMarker {
        session_id: padded,
        ..marker()
    };
    assert!(large.encode().is_ok());

    let mut oversized = vec![b' '; AUTHORITY_MAX_BYTES + 1];
    oversized[0] = b'{';
    assert_eq!(AuthorityMarker::decode(&oversized), Err(SessionFormatError::Malformed));
}

#[test]
fn a_finding_about_a_watermark_names_a_position_only_when_there_is_one_to_believe() {
    assert_eq!(
        CommitWatermarkInspection::nothing_to_believe(CommitWatermarkStatus::Missing),
        CommitWatermarkInspection {
            status: CommitWatermarkStatus::Missing,
            position: None,
        }
    );
    assert_eq!(
        CommitWatermarkInspection::believed(position()),
        CommitWatermarkInspection {
            status: CommitWatermarkStatus::Valid,
            position: Some(position()),
        }
    );
}

#[test]
fn a_sweep_that_found_nothing_says_it_found_nothing() {
    assert_eq!(
        CleanupReport::default(),
        CleanupReport {
            removed: 0,
            report_only: 0,
            ignored: 0,
        }
    );
}

#[test]
fn what_a_run_of_the_log_leaves_behind_is_named_after_that_run() {
    let generation = identifier(0x11);

    assert_eq!(
        watermark_name(generation),
        "commit.11111111111111111111111111111111.json"
    );
    assert_eq!(
        compaction_temp_name(generation),
        "events.compact.11111111111111111111111111111111.tmp"
    );
}

#[test]
fn the_run_a_leftover_file_belongs_to_is_read_back_out_of_its_name() {
    let generation = identifier(0x11);

    assert_eq!(
        cleanup_candidate_generation(&watermark_name(generation)),
        Some(generation)
    );
    assert_eq!(
        cleanup_candidate_generation(&compaction_temp_name(generation)),
        Some(generation)
    );
}

#[test]
fn a_name_that_is_not_one_of_the_two_files_a_run_leaves_behind_names_no_run() {
    for name in [
        EVENTS_FILE,
        MANIFEST_FILE,
        AUTHORITY_FILE,
        "commit.pending.json",
        "commit..json",
        "commit.1111111111111111111111111111111.json",
        "commit.111111111111111111111111111111111.json",
        "commit.1111111111111111111111111111111g.json",
        "commit.11111111111111111111111111111111.tmp",
        "events.compact.11111111111111111111111111111111.json",
    ] {
        assert_eq!(
            cleanup_candidate_generation(name),
            None,
            "`{name}` was read as a run of the log"
        );
    }
}
