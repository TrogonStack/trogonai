//! Validation repair journeys for native checkpoint publication.
#![allow(clippy::expect_used, clippy::unwrap_used)]
use super::*;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_session::conversation_writer::ConversationWriter;
use trogonai_harness_types::ContentHash;

const COUNTER: &str = "component-publication-instance.json";
const CONTROLS: [&str; 3] = ["session.json", "permissions.json", "recovery.json"];

fn remove(fixture: &Fixture, name: &str) {
    block_on(fixture.store.handle().remove_child(&LeafName::new(name).unwrap())).unwrap();
}

fn state_fields(actual: &DurableSessionState, expected: &DurableSessionState) -> Vec<&'static str> {
    [
        (actual.component_images != expected.component_images, "component_images"),
        (actual.id != expected.id, "id"),
        (
            actual.origin_workspace_root != expected.origin_workspace_root,
            "origin_workspace_root",
        ),
        (actual.workspace_root != expected.workspace_root, "workspace_root"),
        (actual.created_at != expected.created_at, "created_at"),
        (actual.updated_at != expected.updated_at, "updated_at"),
        (
            actual.conversation_language != expected.conversation_language,
            "conversation_language",
        ),
        (actual.preferences != expected.preferences, "preferences"),
        (actual.history != expected.history, "history"),
        (
            actual.total_input_tokens != expected.total_input_tokens,
            "total_input_tokens",
        ),
        (
            actual.total_output_tokens != expected.total_output_tokens,
            "total_output_tokens",
        ),
        (actual.reply_usage != expected.reply_usage, "reply_usage"),
        (actual.permission_state != expected.permission_state, "permission_state"),
        (
            actual.last_subagent_work_id != expected.last_subagent_work_id,
            "last_subagent_work_id",
        ),
        (actual.subagent_child != expected.subagent_child, "subagent_child"),
        (
            actual.recovery_checkpoint != expected.recovery_checkpoint,
            "recovery_checkpoint",
        ),
    ]
    .into_iter()
    .filter_map(|(different, field)| different.then_some(field))
    .collect()
}

fn state_diagnostic(actual: &DurableSessionState, expected: &DurableSessionState, marker: &str, route: &str) {
    eprintln!(
        "ARCHIVE53_STATE marker={marker} route={route} fields={:?} actual_turns={} expected_turns={} actual_context={} expected_context={} actual_pending={} expected_pending={}",
        state_fields(actual, expected),
        actual.history.turns().len(),
        expected.history.turns().len(),
        actual.history.context_start(),
        expected.history.context_start(),
        actual.recovery_checkpoint.is_some(),
        expected.recovery_checkpoint.is_some()
    );
}

fn assert_state(fixture: &Fixture, expected: &DurableSessionState, marker: &str) {
    let metadata_bytes = read(fixture, "session.json");
    let metadata = trogonai_harness_session::session_metadata::decode_session_metadata(
        std::str::from_utf8(&metadata_bytes).unwrap(),
    )
    .unwrap();
    let mut expected = expected.clone();
    // Journal-only updates do not publish the separate metadata timestamp.
    expected.updated_at = trogonai_harness_types::UnixMillis::new(metadata.updated_at_ms);
    let result = load_result(fixture);
    assert!(
        result.is_ok(),
        "{marker}: aggregate admission {:?}",
        result.as_ref().err()
    );
    let loaded = result.unwrap().expect("supported conversation metadata");
    state_diagnostic(&loaded, &expected, marker, "aggregate");
    assert!(loaded == expected, "{marker}: aggregate full structural equality");
    let result = writable_result(fixture);
    assert!(
        result.is_ok(),
        "{marker}: writable admission {:?}",
        result.as_ref().err()
    );
    let reopened = result.unwrap();
    state_diagnostic(reopened.state(), &expected, marker, "writable");
    assert!(
        reopened.state() == &expected,
        "{marker}: writable full structural equality"
    );
}

fn writable_result(fixture: &Fixture) -> Result<LoadedWritableSession, ConversationStorageError> {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(fixture.store.lock(
        &LeafName::new("writer.lock").unwrap(),
        Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    let writable = trogonai_harness_session::log::WritableSessionDir::new(
        fixture.store.clone(),
        trogonai_harness_types::SessionId::new("archive-platform").unwrap(),
        Some(lock),
    );
    block_on(
        trogonai_harness_session::loaded_writable::open_conversation_writable_session(
            writable,
            10,
            &trogonai_harness_host::memory::FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ),
    )
}

fn set_generation(fixture: &Fixture, generation: &str, bound: u64) {
    for name in CONTROLS {
        let mut value: serde_json::Value = serde_json::from_slice(&read(fixture, name)).unwrap();
        value["component_generation"] = generation.into();
        if name == "session.json" {
            value["schema_version"] = 6.into();
        }
        if name == "recovery.json" {
            value["conversation_seq"] = bound.into();
        }
        put(fixture, name, &serde_json::to_vec(&value).unwrap());
    }
}

// Normalized legacy fixture is identical under the frozen and proposed producers.
fn legacy_seed(numeric: Option<u64>) -> (Fixture, DurableSessionState, serde_json::Value) {
    let fixture = Fixture::new();
    let session = fixture.seed_nonempty();
    let mut state = session.state().clone();
    drop(session);
    let tombstone = ContentHash::of(b"unavailable image control").to_string();
    state.component_images.insert(tombstone, None);
    let mut encoded = String::new();
    trogonai_harness_session::durable_state_codec::encode_state(&mut encoded, &state).unwrap();
    let mut publication = serde_json::json!({"state": encoded, "images": state.component_images});
    if let Some(instance) = numeric {
        publication["instance"] = instance.into();
    }
    let mut ordinary: Vec<_> = values(&fixture)
        .into_iter()
        .filter(|frame| {
            frame["event"].get("user").is_some()
                || frame["event"].get("assistant").is_some()
                || frame["event"].get("turn_completed").is_some()
        })
        .collect();
    assert_eq!(ordinary.len(), 3, "legacy fixture requires one exact closed turn");
    for frame in &mut ordinary {
        frame.as_object_mut().unwrap().remove("component_publication");
        frame.as_object_mut().unwrap().remove("compatibility_usage_totals");
    }
    for _ in 0..2 {
        ordinary.push(serde_json::json!({"schema_version":3,"seq":1,"timestamp_ms":0,
                "event":{"component_publication":{}}}));
    }
    ordinary.push(serde_json::json!({"schema_version":3,"seq":6,"timestamp_ms":0,
            "event":{"component_publication":{}},"component_publication":publication,
            "compatibility_usage_totals":{"input_tokens":17,"output_tokens":5}}));
    for (index, frame) in ordinary.iter_mut().enumerate() {
        frame["seq"] = (index as u64 + 1).into();
    }
    write_values(&fixture, &ordinary);
    assert_eq!(seq(&fixture), 6);
    assert!(
        values(&fixture)
            .iter()
            .all(|frame| frame.get("canonical_checkpoint").is_none())
    );
    let generation = numeric
        .map(|instance| format!("instance-{instance}"))
        .unwrap_or_else(|| ContentHash::of(publication.to_string().as_bytes()).to_string());
    set_generation(&fixture, &generation, 6);
    match numeric {
        Some(instance) => put(&fixture, COUNTER, instance.to_string().as_bytes()),
        None => remove(&fixture, COUNTER),
    }
    (fixture, state, publication)
}

#[test]
fn accepted_hash_predecessor_reopens_without_numeric_counter() {
    let (fixture, state, _) = legacy_seed(None);
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_state(&fixture, &state, "R2_FROZEN_ACCEPTED_HASH");
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}

fn hash_migration(images: bool, absent: bool, mode: Boundary) {
    let (fixture, old, _) = legacy_seed(None);
    assert_state(&fixture, &old, "R2_PREDECESSOR_SETUP");
    let session = fixture.reopen();
    let mut next = old.clone();
    if !images {
        next.component_images.clear();
    }
    if absent {
        next.recovery_checkpoint = None;
    } else {
        let checkpoint = next.recovery_checkpoint.as_mut().unwrap();
        checkpoint.assistant_source = DurableBytes::new("same turn, new draft and route");
        checkpoint.authority.model = trogonai_harness_types::ModelId::new("fixture/replacement").unwrap();
    }
    let old_recovery = read(&fixture, "recovery.json");
    publish(&fixture, session, next.clone(), mode);
    assert_eq!(
        seq(&fixture),
        if absent { 5 } else { 6 },
        "R2_EXACT_PUBLICATION_BOUNDARY"
    );
    if !matches!(mode, Boundary::Success | Boundary::Release) {
        assert_eq!(
            read(&fixture, "recovery.json"),
            old_recovery,
            "R2_STALE_HASH_CONTROL_SETUP"
        );
    }
    assert_state(&fixture, &next, "R2_HASH_MIGRATION_SELECTS_NEW_REQUEST_OR_ABSENCE");
}

macro_rules! migration_case {
    ($name:ident, $image:expr, $absent:expr, $mode:ident) => {
        #[test]
        fn $name() {
            hash_migration($image, $absent, Boundary::$mode);
        }
    };
}
migration_case!(hash_image_success_present, true, false, Success);
migration_case!(hash_image_sync_present, true, false, SyncFault);
migration_case!(hash_image_drop_present, true, false, Drop);
migration_case!(hash_noimage_success_present, false, false, Success);
migration_case!(hash_noimage_sync_present, false, false, SyncFault);
migration_case!(hash_noimage_drop_present, false, false, Drop);
migration_case!(hash_image_success_absent, true, true, Success);
migration_case!(hash_image_sync_absent, true, true, SyncFault);
migration_case!(hash_image_drop_absent, true, true, Drop);
migration_case!(hash_noimage_success_absent, false, true, Success);
migration_case!(hash_noimage_sync_absent, false, true, SyncFault);
migration_case!(hash_noimage_drop_absent, false, true, Drop);

fn rejected_hash_control(kind: &str) {
    let (fixture, old, publication) = legacy_seed(None);
    assert_state(&fixture, &old, "R2_NEGATIVE_ACCEPTED_SETUP");
    let mut session = fixture.reopen();
    let wrong = match kind {
        "random" => ContentHash::of(b"unrelated arbitrary bytes").to_string(),
        "wrong_predecessor" => {
            let mut other = publication;
            other["images"][ContentHash::of(b"different predecessor").to_string()] = serde_json::Value::Null;
            ContentHash::of(other.to_string().as_bytes()).to_string()
        }
        "malformed" => "not-a-generation".to_owned(),
        _ => unreachable!(),
    };
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    value["component_generation"] = wrong.into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = archive_bytes(&fixture);
    assert_eq!(
        block_on(session.commit_durable_state_replacement(old, 12)),
        Err(LoadedWritableError::Storage(ConversationStorageError::InvalidMetadata)),
        "R2_UNWITNESSED_HASH_REFUSED_BEFORE_RENAME"
    );
    assert_eq!(archive_bytes(&fixture), before);
    assert_eq!(fixture.boundary.observed(), (0, 0));
}
#[test]
fn random_hash_refuses_before_rename() {
    rejected_hash_control("random");
}
#[test]
fn different_predecessor_hash_refuses_before_rename() {
    rejected_hash_control("wrong_predecessor");
}
#[test]
fn malformed_hash_refuses_before_rename() {
    rejected_hash_control("malformed");
}

#[test]
fn exact_hash_control_bytes_are_required_after_lost_ack() {
    let (fixture, old, _) = legacy_seed(None);
    publish(&fixture, fixture.reopen(), old, Boundary::Drop);
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    value["checkpoint"] = serde_json::Value::Null;
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::InvalidMetadata),
        "R2_EXACT_WITNESS_BYTES"
    );
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}

#[test]
fn migrated_hash_controls_do_not_hide_current_numeric_ahead_or_later_progress() {
    let (fixture, old, _) = legacy_seed(None);
    publish(&fixture, fixture.reopen(), old, Boundary::Drop);
    let mut session = fixture.reopen();
    block_on(session.append_event(support::followup(), 13, &Tracer::disabled())).unwrap();
    assert!(session.state().recovery_checkpoint.is_none());
    drop(session);
    assert!(
        fixture.load().recovery_checkpoint.is_none(),
        "R2_LATER_PROGRESS_EXPIRES_FALLBACK"
    );
    let mut session = fixture.reopen();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    drop(session);
    assert_eq!(fixture.reopen().state().recovery_checkpoint, Some(checkpoint));
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    value["conversation_seq"] = (seq(&fixture) + 1).into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::InvalidMetadata),
        "R2_NUMERIC_AHEAD_STILL_REFUSES"
    );
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}

struct RepairObservedFile {
    inner: Box<dyn PrivateFileHandle>,
    truncates: Arc<AtomicU64>,
    syncs: Arc<AtomicU64>,
}
#[async_trait]
impl PrivateFileHandle for RepairObservedFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_all(limit).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_range(offset, len).await
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_all(bytes).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_at(offset, bytes).await
    }
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        self.truncates.fetch_add(1, Ordering::SeqCst);
        self.inner.set_length(length).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.syncs.fetch_add(1, Ordering::SeqCst);
        self.inner.sync().await
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        self.inner.try_lock().await
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}

fn observe_writer(fixture: &Fixture) -> (Result<ConversationWriter, ConversationWriterError>, u64, u64) {
    let truncates = Arc::new(AtomicU64::new(0));
    let syncs = Arc::new(AtomicU64::new(0));
    let file = RepairObservedFile {
        inner: block_on(trogonai_harness_session::log::open_managed_file(
            fixture.store.handle().as_ref(),
            "events.jsonl",
            trogonai_harness_session::log_markers::OpenMode::Writable,
        ))
        .unwrap(),
        truncates: truncates.clone(),
        syncs: syncs.clone(),
    };
    let result = block_on(ConversationWriter::open(Box::new(file)));
    (result, truncates.load(Ordering::SeqCst), syncs.load(Ordering::SeqCst))
}

fn raw_case(line: &str) {
    let (fixture, state, _) = legacy_seed(None);
    assert_state(&fixture, &state, "R3_VALID_LEGACY_SETUP");
    let mut bytes = archive_bytes(&fixture);
    bytes.extend_from_slice(line.as_bytes());
    put(&fixture, "events.jsonl", &bytes);
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(line).is_err(),
        "R3_RAW_DISCRIMINATOR_REFUSAL"
    );
    assert!(
        trogonai_harness_session::conversation_frame::decode_conversation_frame(line).is_err(),
        "R3_LIGHTWEIGHT_REFUSAL"
    );
    let view = trogonai_harness_session::conversation_transition::ConversationStateView {
        last_seq: 6,
        ..Default::default()
    };
    assert!(
        trogonai_harness_session::conversation_transition::validate_conversation_transition_line(&view, line).is_err(),
        "R3_TRANSITION_REFUSAL"
    );
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::InvalidMetadata),
        "R3_AGGREGATE_REFUSAL"
    );
    assert!(writable_result(&fixture).is_err(), "R3_WRITABLE_REFUSAL");
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}
#[test]
fn schema4_then3_cannot_downgrade() {
    raw_case(
        "{\"schema_version\":4,\"schema_version\":3,\"seq\":7,\"timestamp_ms\":0,\"event\":{\"component_publication\":{}}}\n",
    );
}
#[test]
fn schema3_then4_cannot_downgrade() {
    raw_case(
        "{\"schema_version\":3,\"schema_version\":4,\"seq\":7,\"timestamp_ms\":0,\"event\":{\"component_publication\":{}}}\n",
    );
}
#[test]
fn escaped_schema_discriminator_cannot_downgrade() {
    raw_case(
        "{\"schema_vers\\u0069on\":4,\"schema_version\":3,\"seq\":7,\"timestamp_ms\":0,\"event\":{\"component_publication\":{}}}\n",
    );
}
fn canonical_duplicate_case(nested: bool) {
    let fixture = canonical_seed();
    let original = archive_bytes(&fixture);
    let text = std::str::from_utf8(&original).unwrap();
    let line = text
        .lines()
        .find(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["canonical_checkpoint"]["kind"] == "descriptor"
        })
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    let view = trogonai_harness_session::conversation_transition::ConversationStateView {
        last_seq: value["seq"].as_u64().unwrap() - 1,
        ..Default::default()
    };
    let valid = format!("{line}\n");
    assert!(trogonai_harness_session::conversation_event::decode_conversation_envelope(&valid).is_ok());
    assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(&valid).is_ok());
    assert!(
        trogonai_harness_session::conversation_transition::validate_conversation_transition_line(&view, &valid).is_ok()
    );
    assert!(load_result(&fixture).is_ok(), "R3_VALID_DESCRIPTOR_CONTROL");
    let bad = if nested {
        let instance = value["canonical_checkpoint"]["instance"].as_u64().unwrap();
        let needle = format!("\"instance\":{instance}");
        line.replacen(&needle, &format!("{needle},{needle}"), 1)
    } else {
        line.replacen("\"schema_version\":4", "\"schema_version\":4,\"schema_version\":4", 1)
    };
    assert_ne!(bad, line);
    let bad_line = format!("{bad}\n");
    put(&fixture, "events.jsonl", text.replacen(&valid, &bad_line, 1).as_bytes());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(&bad_line).is_err(),
        "R3_VALID_DESCRIPTOR_DUPLICATE_REFUSAL"
    );
    assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(&bad_line).is_err());
    assert!(
        trogonai_harness_session::conversation_transition::validate_conversation_transition_line(&view, &bad_line)
            .is_err()
    );
    assert_eq!(load_result(&fixture), Err(ConversationStorageError::InvalidMetadata));
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}
#[test]
fn equal_schema_duplicates_refuse() {
    canonical_duplicate_case(false);
}
#[test]
fn nested_new_record_duplicates_refuse() {
    canonical_duplicate_case(true);
}

#[test]
fn legacy_unrelated_unknown_keys_remain_accepted() {
    let (fixture, _, _) = legacy_seed(None);
    let line = "{\"schema_version\":3,\"seq\":7,\"timestamp_ms\":0,\"event\":{\"component_publication\":{}},\"unknown\":{\"schema_version\":4,\"duplicate\":1,\"duplicate\":2}}\n";
    assert!(trogonai_harness_session::conversation_event::decode_conversation_envelope(line).is_ok());
    assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(line).is_ok());
    let view = trogonai_harness_session::conversation_transition::ConversationStateView {
        last_seq: 6,
        ..Default::default()
    };
    assert!(
        trogonai_harness_session::conversation_transition::validate_conversation_transition_line(&view, line).is_ok()
    );
    let mut bytes = archive_bytes(&fixture);
    bytes.extend_from_slice(line.as_bytes());
    put(&fixture, "events.jsonl", &bytes);
    assert!(load_result(&fixture).unwrap().unwrap().recovery_checkpoint.is_none());
    assert!(writable_result(&fixture).is_ok());
}

fn recognizable_tail(tail: &str) {
    let (fixture, state, _) = legacy_seed(None);
    assert_state(&fixture, &state, "R4_LEGACY_PREFIX_SETUP");
    let prefix = archive_bytes(&fixture);
    let mut bytes = prefix.clone();
    bytes.extend_from_slice(tail.as_bytes());
    put(&fixture, "events.jsonl", &bytes);
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    let (result, truncates, syncs) = observe_writer(&fixture);
    assert!(
        matches!(result, Err(ConversationWriterError::InvalidConversationFrame)),
        "R4_RECOGNIZABLE_TAIL_REFUSED"
    );
    assert_eq!((truncates, syncs), (0, 0), "R4_ZERO_TRUNCATE_AND_SYNC");
    assert_eq!(load_result(&fixture), Err(ConversationStorageError::InvalidMetadata));
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
    let boundary =
        block_on(trogonai_harness_session::conversation_recovery::find_conversation_recovery_boundary(&fixture.store))
            .unwrap();
    assert_eq!((boundary.seq, boundary.bytes), (6, prefix.len() as u64));
    let recovered = block_on(
        trogonai_harness_session::conversation_storage::load_conversation_recovery_state(
            &fixture.store,
            &state.id,
            boundary,
        ),
    )
    .unwrap();
    assert!(recovered.recovery_checkpoint.is_none());
    assert_eq!(recovered.history, state.history);
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}
#[test]
fn schema4_first_partial_tail_refuses_before_repair() {
    recognizable_tail("{\"schema_version\":4,\"seq\":7,");
}
#[test]
fn escaped_canonical_key_without_newline_refuses_before_repair() {
    recognizable_tail(
        "{\"schema_version\":3,\"seq\":7,\"timestamp_ms\":0,\"event\":{\"component_publication\":{}},\"canonical_check\\u0070oint\":{}}",
    );
}

fn ordinary_tail(canonical: bool, tail: &str) {
    let fixture = if canonical {
        canonical_seed()
    } else {
        legacy_seed(None).0
    };
    let expected = fixture.load();
    if canonical {
        assert!(
            values(&fixture)
                .iter()
                .any(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor"),
            "R4_COMPLETE_GROUP_SETUP"
        );
    }
    let prefix = archive_bytes(&fixture);
    let mut bytes = prefix.clone();
    bytes.extend_from_slice(tail.as_bytes());
    put(&fixture, "events.jsonl", &bytes);
    let (result, truncates, syncs) = observe_writer(&fixture);
    assert!(result.is_ok(), "R4_ORDINARY_TAIL_STILL_REPAIRABLE");
    drop(result);
    assert_eq!((truncates, syncs), (1, 1));
    assert_eq!(archive_bytes(&fixture), prefix);
    assert_state(&fixture, &expected, "R4_COMPLETE_BOUNDARY_RETAINED");
}
#[test]
fn ordinary_torn_append_after_complete_group_repairs() {
    ordinary_tail(true, "{\"schema_version\":1,\"seq\":");
}
#[test]
fn ordinary_torn_append_after_legacy_prefix_repairs() {
    ordinary_tail(false, "{\"schema_version\":1,\"seq\":");
}
#[test]
fn unidentifiable_short_tail_stays_distinct() {
    ordinary_tail(false, "{\"sch");
}

fn numeric_evidence(case: &str) {
    let (fixture, expected, publication) = legacy_seed(Some(3));
    assert_state(&fixture, &expected, "R5_VALID_NUMERIC_SETUP");
    let mut session = fixture.reopen();
    let mut frames = values(&fixture);
    let mut first = publication.clone();
    match case {
        "earlier7" => first["instance"] = 7.into(),
        "state_conflict" => {
            let mut state = expected.clone();
            state.recovery_checkpoint.as_mut().unwrap().assistant_source =
                DurableBytes::new("conflicting identity body");
            let mut text = String::new();
            trogonai_harness_session::durable_state_codec::encode_state(&mut text, &state).unwrap();
            first["state"] = text.into();
        }
        "image_conflict" => first["images"][ContentHash::of(b"other image").to_string()] = serde_json::Value::Null,
        "missing_counter" | "earlier_numeric_missing_counter" | "gap" | "identical" => {}
        "malformed_state" => first["state"] = "malformed typed state".into(),
        "malformed_images" => first["images"] = serde_json::json!([1, 2, 3]),
        _ => unreachable!(),
    }
    frames[4]["component_publication"] = first;
    if case == "earlier_numeric_missing_counter" {
        frames[5]["component_publication"]
            .as_object_mut()
            .unwrap()
            .remove("instance");
        let hash = ContentHash::of(frames[5]["component_publication"].to_string().as_bytes()).to_string();
        set_generation(&fixture, &hash, 6);
    }
    write_values(&fixture, &frames);
    if matches!(case, "missing_counter" | "earlier_numeric_missing_counter") {
        remove(&fixture, COUNTER);
    }
    if case == "gap" {
        put(&fixture, COUNTER, b"9");
    }
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    if matches!(case, "gap" | "identical") {
        assert_eq!(load_result(&fixture).unwrap().unwrap(), expected);
        block_on(session.commit_durable_state_replacement(expected.clone(), 12)).unwrap();
        drop(session);
        assert_eq!(
            read(&fixture, COUNTER),
            if case == "gap" { b"10".to_vec() } else { b"4".to_vec() }
        );
        assert_state(&fixture, &expected, "R5_LEGAL_IDENTITY_OR_CONSUMED_GAP");
    } else {
        assert_eq!(
            load_result(&fixture),
            Err(ConversationStorageError::InvalidMetadata),
            "R5_ALL_PUBLICATION_EVIDENCE_VALIDATED"
        );
        assert!(
            block_on(session.commit_durable_state_replacement(expected, 12)).is_err(),
            "R5_RESERVATION_REFUSES_CONFLICT"
        );
        drop(session);
        assert!(writable_result(&fixture).is_err());
        assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
    }
}
#[test]
fn earlier7_later3_counter3_refuses() {
    numeric_evidence("earlier7");
}
#[test]
fn same_instance_different_state_refuses() {
    numeric_evidence("state_conflict");
}
#[test]
fn same_instance_different_images_refuses() {
    numeric_evidence("image_conflict");
}
#[test]
fn any_numeric_evidence_requires_counter() {
    numeric_evidence("missing_counter");
}
#[test]
fn earlier_numeric_evidence_with_final_hash_still_requires_counter() {
    numeric_evidence("earlier_numeric_missing_counter");
}
#[test]
fn earlier_malformed_typed_state_refuses() {
    numeric_evidence("malformed_state");
}
#[test]
fn earlier_malformed_image_body_refuses() {
    numeric_evidence("malformed_images");
}
#[test]
fn identical_numeric_publications_remain_legal() {
    numeric_evidence("identical");
}
#[test]
fn consumed_reservation_gap_remains_legal() {
    numeric_evidence("gap");
}

fn legacy_lifetime(receipt: bool) {
    let (fixture, expected, _) = legacy_seed(Some(3));
    assert_state(&fixture, &expected, "LEGACY_NO_CANONICAL_GROUP_SETUP");
    let refusals = Arc::new(AtomicU64::new(0));
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let store = trogonai_harness_host::PrivateStore::new(Arc::new(RecoveryClearDir {
        inner: fixture.store.handle().clone(),
        refusals: refusals.clone(),
        armed: armed.clone(),
    }));
    let mut displaced: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    displaced["component_generation"] = "instance-2".into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&displaced).unwrap());
    let mut session = open_store(store);
    assert!(
        session.state().recovery_checkpoint == expected.recovery_checkpoint,
        "LEGACY_DISPLACED_CONTROL_EMBEDDED_FALLBACK_SETUP"
    );
    let old_control = read(&fixture, "recovery.json");
    armed.store(true, Ordering::SeqCst);
    let reply = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([94; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(0),
            output_tokens: Some(0),
            ..Default::default()
        },
    };
    let update = if receipt {
        SessionUpdate::ReplyUsageRecorded(reply.clone())
    } else {
        support::followup()
    };
    block_on(session.append_event(update, 21, &Tracer::disabled())).unwrap();
    assert_eq!(seq(&fixture), if receipt { 7 } else { 9 });
    if receipt {
        assert_eq!(
            refusals.load(Ordering::SeqCst),
            0,
            "receipt append does not attempt cleanup"
        );
        assert_eq!(
            block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 22, &Tracer::disabled())),
            Err(LoadedWritableError::Storage(ConversationStorageError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(
                    "recovery clear injected before rename".to_owned()
                ))
            ))),
            "LEGACY_RECEIPT_ACK_THEN_EXPLICIT_CLEAR_FAILURE"
        );
        assert_eq!(
            session.state().recovery_checkpoint,
            expected.recovery_checkpoint,
            "failed explicit clear keeps the old in-memory value"
        );
    } else {
        assert!(session.state().recovery_checkpoint.is_none());
    }
    // Only an explicit clear writes recovery.json; a committed turn leaves it.
    assert_eq!(
        refusals.load(Ordering::SeqCst),
        u64::from(receipt),
        "LEGACY_ACTUAL_FAILED_CLEAR_SETUP"
    );
    assert_eq!(read(&fixture, "recovery.json"), old_control);
    let mut next = session.state().clone();
    next.recovery_checkpoint = None;
    if !receipt {
        let SessionUpdate::HistoryTurnCommitted(committed) = support::followup() else {
            unreachable!()
        };
        next.history.push(committed.turn);
    }
    drop(session);
    armed.store(false, Ordering::SeqCst);
    assert!(
        values(&fixture)
            .iter()
            .all(|frame| frame.get("canonical_checkpoint").is_none()),
        "LEGACY_BRANCH_MUST_REMAIN_ISOLATED"
    );
    assert_state(&fixture, &next, "LEGACY_PROGRESS_EXPIRES_UNCLEARED_PENDING");
    assert_eq!(
        next.component_images, expected.component_images,
        "LEGACY_IMAGE_AND_TOMBSTONE_LIFETIME"
    );
    if receipt {
        assert_eq!(next.reply_usage.receipts(), &[reply]);
    } else {
        assert_eq!(next.history.turns().len(), 2);
        assert_eq!((next.total_input_tokens, next.total_output_tokens), (50, 12));
    }
    let attachment = next.history.turns()[0].user().unwrap().images[0].clone();
    let dir = block_on(fixture.store.handle().open_child_dir(&LeafName::new("images").unwrap()))
        .unwrap()
        .unwrap();
    let snapshot = trogonai_harness_images::SnapshotDirectory::new(dir, "images");
    let loaded =
        block_on(snapshot.load_verified(&attachment, &trogonai_harness_images::CaptureBudget::unbounded())).unwrap();
    assert_eq!(
        ContentHash::of(loaded.bytes()).to_string(),
        attachment.snapshot_sha256.unwrap()
    );
    let mut session = fixture.reopen();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    next = session.state().clone();
    drop(session);
    assert_state(&fixture, &next, "LEGACY_EXACT_CURRENT_SET_WINS");
    let mut session = fixture.reopen();
    block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 22, &Tracer::disabled())).unwrap();
    next = session.state().clone();
    drop(session);
    assert!(next.recovery_checkpoint.is_none());
    assert_state(&fixture, &next, "LEGACY_EXACT_NULL_WINS_OVER_EMBEDDED_REQUEST");
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    value["conversation_seq"] = (seq(&fixture) + 1).into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::InvalidMetadata),
        "LEGACY_CURRENT_AHEAD_REFUSES"
    );
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}
#[test]
fn legacy_image_history_progress_preserves_only_image_lifetime() {
    legacy_lifetime(false);
}
#[test]
fn legacy_image_receipt_progress_failed_clear_preserves_only_image_lifetime() {
    legacy_lifetime(true);
}

#[test]
fn legacy_live_boundary_set_null_and_ahead_do_not_change_images_or_tombstones() {
    let (fixture, mut expected, _) = legacy_seed(Some(3));
    let mut session = fixture.reopen();
    let mut checkpoint = expected.recovery_checkpoint.clone().unwrap();
    checkpoint.assistant_source = DurableBytes::new("same turn with exact current replacement");
    set(&mut session, &checkpoint);
    drop(session);
    expected.recovery_checkpoint = Some(checkpoint);
    assert_eq!(seq(&fixture), 6);
    assert_state(&fixture, &expected, "LEGACY_LIVE_CURRENT_SET");
    let mut session = fixture.reopen();
    block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 22, &Tracer::disabled())).unwrap();
    drop(session);
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    assert!(value["checkpoint"].is_null());
    assert_eq!(value["conversation_seq"], 6);
    assert_eq!(value["component_generation"], "instance-3");
    expected.recovery_checkpoint = None;
    assert_eq!(seq(&fixture), 6);
    assert_state(&fixture, &expected, "LEGACY_LIVE_NULL_BEATS_EMBEDDED_PENDING");
    assert!(
        values(&fixture)
            .iter()
            .all(|frame| frame.get("canonical_checkpoint").is_none())
    );
    value["conversation_seq"] = 7.into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(load_result(&fixture), Err(ConversationStorageError::InvalidMetadata));
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}

#[test]
fn hash_identical_checkpoint_drop_keeps_request_and_carries_witness_across_replacement() {
    for images in [true, false] {
        let (fixture, mut expected, _) = legacy_seed(None);
        assert_state(&fixture, &expected, "R2_IDENTICAL_CHECKPOINT_ACCEPTED_PREDECESSOR");
        let session = fixture.reopen();
        if !images {
            expected.component_images.clear();
        }
        publish(&fixture, session, expected.clone(), Boundary::Drop);
        assert_eq!(seq(&fixture), 6);
        assert_state(&fixture, &expected, "R2_IDENTICAL_CHECKPOINT_NEW_IDENTITY");
        let session = fixture.reopen();
        publish(&fixture, session, expected.clone(), Boundary::Drop);
        assert_eq!(read(&fixture, COUNTER), b"2");
        assert_state(&fixture, &expected, "R2_DURABLE_WITNESS_CARRIED_FORWARD");
    }
}

#[test]
fn accepted_hash_legacy_unknown_recovery_keys_survive_migration() {
    let (fixture, expected, _) = legacy_seed(None);
    let old = read(&fixture, "recovery.json");
    let mut text = std::str::from_utf8(&old).unwrap().trim_end().to_owned();
    assert!(text.ends_with('}'));
    text.pop();
    text.push_str(",\"unknown_legacy_key\":{\"duplicate\":1,\"duplicate\":2}} ");
    put(&fixture, "recovery.json", text.as_bytes());
    assert_state(&fixture, &expected, "R2_LEGACY_UNKNOWN_CONTROL_ACCEPTED_SETUP");
    publish(&fixture, fixture.reopen(), expected.clone(), Boundary::Drop);
    assert_eq!(read(&fixture, "recovery.json"), text.as_bytes());
    assert_state(&fixture, &expected, "R2_EXACT_VALIDATED_LEGACY_CONTROL_IS_DISPLACED");
}

#[test]
fn escaped_canonical_schema4_complete_json_without_newline_refuses_before_repair() {
    let value = serde_json::json!({"schema_version":4,"seq":7,"timestamp_ms":0,
            "event":{"component_publication":{}},"canonical_checkpoint":{
                "kind":"descriptor","instance":1,"first_seq":7,"chunks":0,"total_bytes":0,
                "checksum":ContentHash::of(&[]),"presence":"absent"}});
    let tail = value
        .to_string()
        .replace("\"canonical_checkpoint\"", "\"canonical_check\\u0070oint\"");
    assert!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(&format!("{tail}\n")).is_ok(),
        "R4_COMPLETE_ESCAPED_RECORD_CONTROL"
    );
    recognizable_tail(&tail);
}
fn witnessed_hash_lifetime(receipt: bool) {
    let (fixture, old, _) = legacy_seed(None);
    publish(&fixture, fixture.reopen(), old, Boundary::Drop);
    let expected = fixture.load();
    assert_state(&fixture, &expected, "WITNESSED_HASH_MIGRATION_SETUP");
    let refusals = Arc::new(AtomicU64::new(0));
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let store = trogonai_harness_host::PrivateStore::new(Arc::new(RecoveryClearDir {
        inner: fixture.store.handle().clone(),
        refusals: refusals.clone(),
        armed: armed.clone(),
    }));
    let mut session = open_store(store);
    assert!(
        session.state().recovery_checkpoint == expected.recovery_checkpoint,
        "WITNESSED_HASH_DISPLACED_CONTROL_EMBEDDED_FALLBACK_SETUP"
    );
    let old_control = read(&fixture, "recovery.json");
    let control: serde_json::Value = serde_json::from_slice(&old_control).unwrap();
    assert!(ContentHash::parse(control["component_generation"].as_str().unwrap()).is_some());
    let frames = values(&fixture);
    let descriptor = frames
        .iter()
        .find(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
        .unwrap();
    assert_eq!(
        descriptor["canonical_checkpoint"]["predecessor"]["recovery"],
        serde_json::to_value(ContentHash::of(&old_control)).unwrap()
    );
    assert_eq!(seq(&fixture), 6);
    armed.store(true, Ordering::SeqCst);
    let reply = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([94; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(0),
            output_tokens: Some(0),
            ..Default::default()
        },
    };
    let update = if receipt {
        SessionUpdate::ReplyUsageRecorded(reply.clone())
    } else {
        support::followup()
    };
    block_on(session.append_event(update, 21, &Tracer::disabled())).unwrap();
    assert_eq!(seq(&fixture), if receipt { 7 } else { 9 });
    if receipt {
        assert_eq!(
            refusals.load(Ordering::SeqCst),
            0,
            "receipt append does not attempt cleanup"
        );
        assert_eq!(
            block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 22, &Tracer::disabled())),
            Err(LoadedWritableError::Storage(ConversationStorageError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(
                    "recovery clear injected before rename".to_owned()
                ))
            ))),
            "WITNESSED_HASH_RECEIPT_ACK_THEN_EXPLICIT_CLEAR_FAILURE"
        );
        assert_eq!(
            session.state().recovery_checkpoint,
            expected.recovery_checkpoint,
            "failed explicit clear keeps the old in-memory value"
        );
    } else {
        assert!(session.state().recovery_checkpoint.is_none());
    }
    // Only an explicit clear writes recovery.json; a committed turn leaves it.
    assert_eq!(
        refusals.load(Ordering::SeqCst),
        u64::from(receipt),
        "WITNESSED_HASH_ACTUAL_FAILED_CLEAR_SETUP"
    );
    assert_eq!(read(&fixture, "recovery.json"), old_control);
    let mut next = session.state().clone();
    next.recovery_checkpoint = None;
    if !receipt {
        let SessionUpdate::HistoryTurnCommitted(committed) = support::followup() else {
            unreachable!()
        };
        next.history.push(committed.turn);
    }
    drop(session);
    armed.store(false, Ordering::SeqCst);
    assert!(
        values(&fixture).iter().any(|frame| {
            frame["canonical_checkpoint"]["kind"] == "descriptor"
                && frame["canonical_checkpoint"]["predecessor"].is_object()
        }),
        "WITNESSED_HASH_BRANCH_MUST_REMAIN_ISOLATED"
    );
    assert_state(&fixture, &next, "WITNESSED_HASH_PROGRESS_EXPIRES_UNCLEARED_PENDING");
    assert_eq!(
        next.component_images, expected.component_images,
        "WITNESSED_HASH_IMAGE_AND_TOMBSTONE_LIFETIME"
    );
    if receipt {
        assert_eq!(next.reply_usage.receipts(), &[reply]);
    } else {
        assert_eq!(next.history.turns().len(), 2);
        assert_eq!((next.total_input_tokens, next.total_output_tokens), (50, 12));
    }
    let attachment = next.history.turns()[0].user().unwrap().images[0].clone();
    let dir = block_on(fixture.store.handle().open_child_dir(&LeafName::new("images").unwrap()))
        .unwrap()
        .unwrap();
    let snapshot = trogonai_harness_images::SnapshotDirectory::new(dir, "images");
    let loaded =
        block_on(snapshot.load_verified(&attachment, &trogonai_harness_images::CaptureBudget::unbounded())).unwrap();
    assert_eq!(
        ContentHash::of(loaded.bytes()).to_string(),
        attachment.snapshot_sha256.unwrap()
    );
    let mut session = fixture.reopen();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    next = session.state().clone();
    drop(session);
    assert_state(&fixture, &next, "WITNESSED_HASH_EXACT_CURRENT_SET_WINS");
    let mut session = fixture.reopen();
    block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 22, &Tracer::disabled())).unwrap();
    next = session.state().clone();
    drop(session);
    assert!(next.recovery_checkpoint.is_none());
    assert_state(&fixture, &next, "WITNESSED_HASH_EXACT_NULL_WINS_OVER_EMBEDDED_REQUEST");
    let mut value: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    value["conversation_seq"] = (seq(&fixture) + 1).into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::InvalidMetadata),
        "WITNESSED_HASH_CURRENT_AHEAD_REFUSES"
    );
    assert!(writable_result(&fixture).is_err());
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
}
#[test]
fn witnessed_hash_history_progress_expires_pending() {
    witnessed_hash_lifetime(false);
}
#[test]
fn witnessed_hash_receipt_progress_failed_clear_expires_pending() {
    witnessed_hash_lifetime(true);
}

mod admission_depth26_tests;
