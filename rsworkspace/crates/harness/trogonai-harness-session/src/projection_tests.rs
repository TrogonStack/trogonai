use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};

use super::*;

fn at(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).expect("a number a log counts with")
}

fn named(seed: u8) -> EventIdentifier {
    let mut bytes = [0u8; EventIdentifier::BYTES];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = seed.wrapping_add(u8::try_from(index).expect("a small index"));
    }
    EventIdentifier::from_bytes(bytes)
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("r-model").expect("a model name"),
        effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
        fast_mode: true,
    }
}

fn manifest() -> Manifest {
    Manifest {
        id: SessionId::new("r-session").expect("a session name"),
        authority_id: named(0x01),
        log_generation: named(0x11),
        created_at: UnixMillis::new(100),
        updated_at: UnixMillis::new(200),
        origin_workspace_root: WorkspaceRoot::new("/tmp/origin").expect("an absolute root"),
        workspace_root: WorkspaceRoot::new("/tmp/current").expect("an absolute root"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        history_len: 4,
        total_input_tokens: 10,
        total_output_tokens: 20,
        last_event_seq: at(9),
        event_log_bytes: at(4096),
        event_log_stat_fingerprint: ContentHash::from_bytes([0x55; 32]),
        generation_base_seq: at(1),
        generation_base_bytes: at(512),
        checkpoint: None,
        preferences: preferences(),
    }
}

fn state() -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new("r-session").expect("a session name"),
        WorkspaceRoot::new("/tmp/current").expect("an absolute root"),
        UnixMillis::new(1),
        preferences(),
    );
    state.origin_workspace_root = WorkspaceRoot::new("/tmp/origin").expect("an absolute root");
    state.updated_at = UnixMillis::new(2);
    state.conversation_language = ConversationLanguage::new("en").expect("a language");
    state.total_input_tokens = 3;
    state.total_output_tokens = 4;
    state
}

fn checkpoint() -> Checkpoint {
    Checkpoint {
        session_id: SessionId::new("r-session").expect("a session name"),
        log_generation: named(0x10),
        through_seq: at(32),
        through_event_id: named(0x20),
        through_event_log_bytes: at(2048),
        state: state(),
    }
}

fn stat() -> EventFileStat {
    EventFileStat {
        device: 1,
        inode: 2,
        kind: EventFileKind::Regular,
        mode: 0o100_600,
        link_count: 1,
        size: 4096,
        mtime_ns: 10,
        ctime_ns: 20,
    }
}

#[test]
fn a_manifest_is_written_the_same_way_twice_and_read_back_whole() {
    let manifest = manifest();
    let first = encode_manifest(&manifest).expect("a manifest this wrote");
    let second = encode_manifest(&manifest).expect("a manifest this wrote");
    assert_eq!(first, second);
    assert!(first.len() <= MANIFEST_MAX_BYTES);
    assert!(!first.ends_with('\n'));
    assert_eq!(decode_manifest(&first).expect("a manifest this reads"), manifest);
}

#[test]
fn a_manifest_bigger_than_a_manifest_may_be_is_refused() {
    let mut oversized = manifest();
    oversized.preferences.model = ModelId::new("m".repeat(MANIFEST_MAX_BYTES)).expect("a model name");
    assert_eq!(encode_manifest(&oversized), Err(ProjectionError::ManifestTooLarge));
    assert_eq!(decode_manifest(""), Err(ProjectionError::ManifestTooLarge));
}

#[test]
fn a_manifest_that_counts_no_frames_is_not_a_manifest() {
    let written = encode_manifest(&manifest()).expect("a manifest this wrote");
    let empty = written.replace("\"last_event_seq\":9", "\"last_event_seq\":0");
    assert_eq!(decode_manifest(&empty), Err(ProjectionError::InvalidManifest));

    let ahead = written.replace("\"schema_version\":3", "\"schema_version\":4");
    assert_eq!(decode_manifest(&ahead), Err(ProjectionError::InvalidManifest));

    let other_format = written.replace("event_log_v1", "event_log_v2");
    assert_eq!(decode_manifest(&other_format), Err(ProjectionError::InvalidManifest));
}

#[test]
fn a_manifest_may_not_begin_a_run_after_the_frame_it_ends_at() {
    let mut ahead = manifest();
    ahead.generation_base_seq = at(10);
    assert_eq!(encode_manifest(&ahead), Err(ProjectionError::InvalidManifest));

    let mut past = manifest();
    past.generation_base_bytes = at(8192);
    assert_eq!(encode_manifest(&past), Err(ProjectionError::InvalidManifest));

    let mut late = manifest();
    late.checkpoint = Some(ManifestCheckpoint {
        seq: at(10),
        digest: ContentHash::of(b"whatever"),
    });
    assert_eq!(encode_manifest(&late), Err(ProjectionError::InvalidManifest));
}

#[test]
fn a_manifest_names_a_checkpoint_or_none_at_all() {
    let mut vouched = manifest();
    vouched.checkpoint = Some(ManifestCheckpoint {
        seq: at(5),
        digest: ContentHash::of(b"a checkpoint"),
    });
    let written = encode_manifest(&vouched).expect("a manifest this wrote");
    assert_eq!(decode_manifest(&written).expect("a manifest this reads"), vouched);

    let half = written.replace("\"checkpoint_seq\":5", "\"checkpoint_seq\":null");
    assert_eq!(decode_manifest(&half), Err(ProjectionError::InvalidManifest));
}

#[test]
fn a_checkpoint_holds_the_session_it_says_it_holds() {
    let checkpoint = checkpoint();
    let written = encode_checkpoint(&checkpoint).expect("a checkpoint this wrote");
    assert!(written.len() <= CHECKPOINT_MAX_BYTES);
    assert_eq!(
        decode_checkpoint(&written).expect("a checkpoint this reads"),
        checkpoint
    );

    let elsewhere = written.replace("\"session_id\":\"r-session\"", "\"session_id\":\"s-session\"");
    assert_eq!(decode_checkpoint(&elsewhere), Err(ProjectionError::InvalidCheckpoint));
    assert_eq!(decode_checkpoint(""), Err(ProjectionError::CheckpointTooLarge));

    let mut mismatched = checkpoint;
    mismatched.session_id = SessionId::new("s-session").expect("a session name");
    assert_eq!(encode_checkpoint(&mismatched), Err(ProjectionError::InvalidCheckpoint));
}

#[test]
fn a_log_replaced_by_another_of_the_same_length_is_not_the_same_log() {
    let original = event_file_stat_fingerprint(&stat(), 4096).expect("a plain file");

    let mut replaced = stat();
    replaced.inode += 1;
    assert_ne!(
        event_file_stat_fingerprint(&replaced, 4096).expect("a plain file"),
        original
    );

    let mut touched = stat();
    touched.ctime_ns += 1;
    assert_ne!(
        event_file_stat_fingerprint(&touched, 4096).expect("a plain file"),
        original
    );

    let mut hard_linked = stat();
    hard_linked.link_count = 2;
    assert_eq!(
        event_file_stat_fingerprint(&hard_linked, 4096),
        Err(ProjectionError::InvalidEventFileStat)
    );

    let mut wrong_size = stat();
    wrong_size.size += 1;
    assert_eq!(
        event_file_stat_fingerprint(&wrong_size, 4096),
        Err(ProjectionError::InvalidEventFileStat)
    );

    let mut a_directory = stat();
    a_directory.kind = EventFileKind::Directory;
    assert_eq!(
        event_file_stat_fingerprint(&a_directory, 4096),
        Err(ProjectionError::InvalidEventFileStat)
    );
}

#[test]
fn a_manifest_taken_against_one_log_goes_stale_when_that_log_changes() {
    let mut manifest = manifest();
    manifest.event_log_stat_fingerprint =
        event_file_stat_fingerprint(&stat(), manifest.event_log_bytes.get()).expect("a plain file");
    assert!(!is_manifest_stale(&manifest, &stat()));

    let mut touched = stat();
    touched.mtime_ns += 1;
    assert!(is_manifest_stale(&manifest, &touched));
    assert_eq!(
        manifest.updated_at.as_millis(),
        200,
        "when the log was touched says nothing about when the session was"
    );

    let mut gone = stat();
    gone.kind = EventFileKind::SymbolicLink;
    assert!(is_manifest_stale(&manifest, &gone));
}

#[test]
fn a_session_read_the_long_way_round_is_checked_against_the_manifest() {
    let mut described = manifest();
    described.created_at = UnixMillis::new(1);
    described.updated_at = UnixMillis::new(2);
    described.history_len = 0;
    described.total_input_tokens = 3;
    described.total_output_tokens = 4;
    assert!(state_matches_manifest(&state(), &described));

    let mut counted_differently = described.clone();
    counted_differently.history_len = 1;
    assert!(!state_matches_manifest(&state(), &counted_differently));

    let mut set_differently = described;
    set_differently.preferences.fast_mode = false;
    assert!(!state_matches_manifest(&state(), &set_differently));
}

fn vouched_for() -> (Manifest, String, Checkpoint, EventBoundary, EventBoundary) {
    let checkpoint = checkpoint();
    let bytes = encode_checkpoint(&checkpoint).expect("a checkpoint this wrote");
    let mut manifest = manifest();
    manifest.log_generation = checkpoint.log_generation;
    manifest.checkpoint = Some(ManifestCheckpoint {
        seq: checkpoint.through_seq,
        digest: ContentHash::of(bytes.as_bytes()),
    });
    manifest.last_event_seq = at(40);
    manifest.event_log_bytes = at(4096);

    let watermark = EventBoundary {
        log_generation: checkpoint.log_generation,
        seq: at(40),
        event_id: named(0x30),
        event_log_bytes: 4096,
        semantic: true,
    };
    let boundary = EventBoundary {
        log_generation: checkpoint.log_generation,
        seq: checkpoint.through_seq,
        event_id: checkpoint.through_event_id,
        event_log_bytes: checkpoint.through_event_log_bytes.get(),
        semantic: true,
    };
    (manifest, bytes, checkpoint, watermark, boundary)
}

#[test]
fn a_checkpoint_is_trusted_only_where_every_part_agrees() {
    let (manifest, bytes, checkpoint, watermark, boundary) = vouched_for();
    validate_checkpoint_reference(&manifest, &bytes, &checkpoint, &watermark, &boundary)
        .expect("a checkpoint this log vouches for");

    let mut corrupt = bytes.clone();
    corrupt.push(' ');
    assert_eq!(
        validate_checkpoint_reference(&manifest, &corrupt, &checkpoint, &watermark, &boundary),
        Err(ProjectionError::CheckpointHashMismatch)
    );

    let mut older = boundary;
    older.log_generation = named(0x40);
    assert_eq!(
        validate_checkpoint_reference(&manifest, &bytes, &checkpoint, &watermark, &older),
        Err(ProjectionError::StaleCheckpoint)
    );

    let mut provisional = boundary;
    provisional.semantic = false;
    assert_eq!(
        validate_checkpoint_reference(&manifest, &bytes, &checkpoint, &watermark, &provisional),
        Err(ProjectionError::InvalidCheckpointBoundary)
    );

    let mut elsewhere = boundary;
    elsewhere.event_log_bytes += 1;
    assert_eq!(
        validate_checkpoint_reference(&manifest, &bytes, &checkpoint, &watermark, &elsewhere),
        Err(ProjectionError::InvalidCheckpointBoundary)
    );

    let mut behind = watermark;
    behind.seq = at(39);
    assert_eq!(
        validate_checkpoint_reference(&manifest, &bytes, &checkpoint, &behind, &boundary),
        Err(ProjectionError::StaleCheckpoint)
    );

    let mut unvouched = manifest.clone();
    unvouched.checkpoint = None;
    assert_eq!(
        validate_checkpoint_reference(&unvouched, &bytes, &checkpoint, &watermark, &boundary),
        Err(ProjectionError::StaleCheckpoint)
    );

    let mut another_session = manifest;
    another_session.id = SessionId::new("s-session").expect("a session name");
    assert_eq!(
        validate_checkpoint_reference(&another_session, &bytes, &checkpoint, &watermark, &boundary),
        Err(ProjectionError::StaleCheckpoint)
    );
}
