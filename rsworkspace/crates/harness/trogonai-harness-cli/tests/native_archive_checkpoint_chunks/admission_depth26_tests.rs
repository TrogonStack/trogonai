//! Checkpoint admission depth journeys for native checkpoint publication.
#![allow(clippy::panic, clippy::unwrap_used)]
use super::*;
use std::time::Duration;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::{CancelToken, PrivateStore};

struct AdmissionObservedDir {
    inner: Arc<dyn PrivateDirHandle>,
    truncates: Arc<AtomicU64>,
    syncs: Arc<AtomicU64>,
}

impl AdmissionObservedDir {
    fn wrap(&self, name: &LeafName, file: Box<dyn PrivateFileHandle>) -> Box<dyn PrivateFileHandle> {
        if name.as_str() == "events.jsonl" {
            Box::new(RepairObservedFile {
                inner: file,
                truncates: self.truncates.clone(),
                syncs: self.syncs.clone(),
            })
        } else {
            file
        }
    }
}

#[async_trait]
impl PrivateDirHandle for AdmissionObservedDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_or_create_child_dir(name, mode).await
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(match self.inner.open_or_create_child_file(name, mode).await? {
            Opened::Existing(file) => Opened::Existing(self.wrap(name, file)),
            Opened::Created(file) => Opened::Created(self.wrap(name, file)),
        })
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_child_dir(name).await
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_child_file(name)
            .await?
            .map(|file| self.wrap(name, file)))
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_child_file(name)
            .await?
            .map(|file| self.wrap(name, file)))
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_linked_child_file(name)
            .await?
            .map(|file| self.wrap(name, file)))
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_linked_child_file(name)
            .await?
            .map(|file| self.wrap(name, file)))
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        self.inner.create_temp_child(base, mode).await
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child(from, to).await
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        let into = (into as &dyn Any)
            .downcast_ref::<Self>()
            .map_or(into, |wrapped| wrapped.inner.as_ref());
        self.inner.rename_child_into(from, into, to).await
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child_tree(name).await
    }
}

fn observed_writable(fixture: &Fixture) -> (Result<LoadedWritableSession, ConversationStorageError>, u64, u64) {
    let truncates = Arc::new(AtomicU64::new(0));
    let syncs = Arc::new(AtomicU64::new(0));
    let store = PrivateStore::new(Arc::new(AdmissionObservedDir {
        inner: fixture.store.handle().clone(),
        truncates: truncates.clone(),
        syncs: syncs.clone(),
    }));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &LeafName::new("writer.lock").unwrap(),
        Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    let writable = trogonai_harness_session::log::WritableSessionDir::new(
        store,
        trogonai_harness_types::SessionId::new("archive-platform").unwrap(),
        Some(lock),
    );
    let result = block_on(
        trogonai_harness_session::loaded_writable::open_conversation_writable_session(
            writable,
            10,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ),
    );
    (result, truncates.load(Ordering::SeqCst), syncs.load(Ordering::SeqCst))
}

fn append_tail(fixture: &Fixture, tail: &str) -> Vec<u8> {
    let prefix = archive_bytes(fixture);
    let mut bytes = prefix.clone();
    bytes.extend_from_slice(tail.as_bytes());
    put(fixture, "events.jsonl", &bytes);
    prefix
}

fn refuse_loaded(fixture: &Fixture, expected: ConversationStorageError, marker: &str) {
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    let root = block_on(fixture.store.handle().stat()).unwrap();
    let (result, truncates, syncs) = observed_writable(fixture);
    assert_eq!(result.as_ref().err(), Some(&expected), "{marker}: typed refusal");
    drop(result);
    assert_eq!((truncates, syncs), (0, 0), "{marker}: ZERO_SET_LENGTH_SYNC");
    assert_eq!(
        large_visible(fixture.store.handle().as_ref(), &[]),
        before,
        "{marker}: recursive bytes and stats"
    );
    assert_eq!(
        block_on(fixture.store.handle().stat()).unwrap(),
        root,
        "{marker}: root stat"
    );
}

fn repair_loaded(fixture: &Fixture, prefix: Vec<u8>, expected: DurableSessionState, marker: &str) {
    let (result, truncates, syncs) = observed_writable(fixture);
    assert!(result.is_ok(), "{marker}: {:?}", result.as_ref().err());
    let session = result.unwrap();
    assert!(session.state() == &expected, "{marker}: full state");
    drop(session);
    assert_eq!((truncates, syncs), (1, 1), "{marker}: exactly one truncate and sync");
    assert_eq!(archive_bytes(fixture), prefix);
    assert_state(fixture, &expected, marker);
}

fn counter_tail(canonical: bool, policy: &str) {
    let fixture = if canonical {
        canonical_seed()
    } else {
        legacy_seed(Some(3)).0
    };
    let expected = fixture.load();
    let instance = serde_json::from_slice::<u64>(&read(&fixture, COUNTER)).unwrap();
    assert!(instance > 1, "C22B_NONZERO_STALE_COUNTER_SETUP");
    let bytes = match policy {
        "missing" => None,
        "stale" => Some((instance - 1).to_string()),
        "valid" => Some(instance.to_string()),
        "gap" => Some((instance + 7).to_string()),
        _ => panic!("unknown counter policy"),
    };
    if let Some(bytes) = &bytes {
        put(&fixture, COUNTER, bytes.as_bytes());
    } else {
        remove(&fixture, COUNTER);
    }
    let prefix = append_tail(&fixture, "{\"schema_version\":1,\"seq\":");
    if policy == "valid" || policy == "gap" {
        repair_loaded(&fixture, prefix, expected, "C22B_VALID_COUNTER_ORDINARY_TAIL_REPAIRS");
    } else {
        refuse_loaded(
            &fixture,
            ConversationStorageError::InvalidMetadata,
            "C22B_COUNTER_REFUSAL_PRECEDES_REPAIR",
        );
    }
    match bytes {
        Some(bytes) => assert_eq!(read(&fixture, COUNTER), bytes.as_bytes()),
        None => assert!(
            block_on(fixture.store.handle().stat_child(&LeafName::new(COUNTER).unwrap()))
                .unwrap()
                .is_none()
        ),
    }
}

#[test]
fn legacy_missing_counter_torn_tail_refuses_without_repair() {
    counter_tail(false, "missing");
}
#[test]
fn legacy_stale_counter_torn_tail_refuses_without_repair() {
    counter_tail(false, "stale");
}
#[test]
fn canonical_missing_counter_torn_tail_refuses_without_repair() {
    counter_tail(true, "missing");
}
#[test]
fn canonical_stale_counter_torn_tail_refuses_without_repair() {
    counter_tail(true, "stale");
}
#[test]
fn legacy_valid_counter_torn_tail_repairs_once() {
    counter_tail(false, "valid");
}
#[test]
fn legacy_consumed_gap_counter_torn_tail_repairs_once() {
    counter_tail(false, "gap");
}
#[test]
fn canonical_valid_counter_torn_tail_repairs_once() {
    counter_tail(true, "valid");
}
#[test]
fn canonical_consumed_gap_counter_torn_tail_repairs_once() {
    counter_tail(true, "gap");
}

fn control_tail(canonical: bool, name: &'static str, future: bool) {
    let fixture = if canonical {
        canonical_seed()
    } else {
        legacy_seed(Some(3)).0
    };
    let mut control: serde_json::Value = serde_json::from_slice(&read(&fixture, name)).unwrap();
    if future {
        let instance: u64 = serde_json::from_slice(&read(&fixture, COUNTER)).unwrap();
        control["component_generation"] = format!("instance-{}", instance + 1).into();
        // A consumed reservation must not turn an unpublished future control into current evidence.
        put(&fixture, COUNTER, (instance + 7).to_string().as_bytes());
    } else {
        assert_eq!(name, "recovery.json");
        control["conversation_seq"] = (seq(&fixture) + 1).into();
    }
    put(&fixture, name, &serde_json::to_vec(&control).unwrap());
    append_tail(&fixture, "{\"schema_version\":1,\"seq\":");
    // A control record from a newer publication names its file; one that is only ahead of the events is opaque.
    let expected = if future {
        ConversationStorageError::ControlRecordAheadOfLog { file: name }
    } else {
        ConversationStorageError::InvalidMetadata
    };
    refuse_loaded(&fixture, expected, "C22B_CONTROL_REFUSAL_PRECEDES_REPAIR");
}
#[test]
fn legacy_current_ahead_recovery_torn_tail_refuses_without_repair() {
    control_tail(false, "recovery.json", false);
}
#[test]
fn canonical_current_ahead_recovery_torn_tail_refuses_without_repair() {
    control_tail(true, "recovery.json", false);
}
#[test]
fn legacy_future_recovery_torn_tail_refuses_without_repair() {
    control_tail(false, "recovery.json", true);
}
#[test]
fn canonical_future_recovery_torn_tail_refuses_without_repair() {
    control_tail(true, "recovery.json", true);
}
#[test]
fn legacy_future_permission_torn_tail_refuses_without_repair() {
    control_tail(false, "permissions.json", true);
}
#[test]
fn canonical_future_permission_torn_tail_refuses_without_repair() {
    control_tail(true, "permissions.json", true);
}
#[test]
fn legacy_future_manifest_torn_tail_refuses_without_repair() {
    control_tail(false, "session.json", true);
}
#[test]
fn canonical_future_manifest_torn_tail_refuses_without_repair() {
    control_tail(true, "session.json", true);
}

fn nested(depth: usize, object: bool) -> String {
    let (open, close) = if object { ("{\"x\":", "}") } else { ("[", "]") };
    format!("{}0{}", open.repeat(depth), close.repeat(depth))
}
fn ordinary_with_unknown(value: &str, complete: bool) -> String {
    let mut text = format!(
        "{{\"schema_version\":3,\"seq\":7,\"timestamp_ms\":0,\"event\":{{\"component_publication\":{{}}}},\"unknown\":{value}"
    );
    if complete {
        text.push_str("}\n");
    } else {
        text.push_str(",\"next\":");
    }
    text
}
fn depth_boundary(object: bool) {
    for (depth, accepted) in [(126, true), (127, false)] {
        let line = ordinary_with_unknown(&nested(depth, object), true);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).is_ok(),
            accepted,
            "C22C_PINNED_DEFAULT_DEPTH_SETUP"
        );
        assert_eq!(
            trogonai_harness_session::conversation_event::decode_conversation_envelope(&line).is_ok(),
            accepted,
            "C22C_COMPLETE_DEFAULT_DEPTH_PARITY"
        );
        assert_eq!(
            trogonai_harness_session::conversation_frame::decode_conversation_frame(&line).is_ok(),
            accepted
        );
        let (fixture, expected, _) = legacy_seed(None);
        let prefix = append_tail(&fixture, &ordinary_with_unknown(&nested(depth, object), false));
        if accepted {
            repair_loaded(
                &fixture,
                prefix,
                expected,
                "C22C_DEFAULT_BOUNDARY_ORDINARY_TAIL_REPAIRS",
            );
        } else {
            refuse_loaded(
                &fixture,
                ConversationStorageError::Writer(ConversationWriterError::InvalidConversationFrame),
                "C22C_DEPTH_EXHAUSTION_REFUSES_BEFORE_REPAIR",
            );
        }
    }
}
#[test]
fn arrays_match_pinned_default_depth_boundary() {
    depth_boundary(false);
}
#[test]
fn objects_match_pinned_default_depth_boundary() {
    depth_boundary(true);
}

fn deep_tail(object: bool, order: &str) {
    let deep = nested(4096, object);
    let tail = match order {
        "ordinary" => ordinary_with_unknown(&deep, false),
        "before_schema" => format!("{{\"unknown\":{deep},\"schema_version\":4,"),
        "after_schema" => format!("{{\"schema_version\":4,\"unknown\":{deep},"),
        "before_key" => {
            format!("{{\"unknown\":{deep},\"canonical_check\\u0070oint\":{{}},")
        }
        "after_key" => format!("{{\"canonical_check\\u0070oint\":{{}},\"unknown\":{deep},"),
        _ => panic!("unknown order"),
    };
    assert!(tail.len() < 8 * 1024 * 1024, "C22C_SUBCAP_SETUP");
    let (fixture, _, _) = legacy_seed(None);
    append_tail(&fixture, &tail);
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    let (writer, truncates, syncs) = observe_writer(&fixture);
    assert!(
        matches!(writer, Err(ConversationWriterError::InvalidConversationFrame)),
        "C22C_DEEP_SUBCAP_TAIL_REFUSES"
    );
    assert_eq!((truncates, syncs), (0, 0));
    assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
    refuse_loaded(
        &fixture,
        ConversationStorageError::Writer(ConversationWriterError::InvalidConversationFrame),
        "C22C_DEPTH_EXHAUSTION_REFUSES_BEFORE_REPAIR",
    );
}
#[test]
fn deep_array_ordinary_tail_refuses() {
    deep_tail(false, "ordinary");
}
#[test]
fn deep_object_ordinary_tail_refuses() {
    deep_tail(true, "ordinary");
}
#[test]
fn deep_array_before_schema4_refuses() {
    deep_tail(false, "before_schema");
}
#[test]
fn deep_object_before_schema4_refuses() {
    deep_tail(true, "before_schema");
}
#[test]
fn deep_array_after_schema4_refuses() {
    deep_tail(false, "after_schema");
}
#[test]
fn deep_object_after_schema4_refuses() {
    deep_tail(true, "after_schema");
}
#[test]
fn deep_array_before_escaped_key_refuses() {
    deep_tail(false, "before_key");
}
#[test]
fn deep_object_before_escaped_key_refuses() {
    deep_tail(true, "before_key");
}
#[test]
fn deep_array_after_escaped_key_refuses() {
    deep_tail(false, "after_key");
}
#[test]
fn deep_object_after_escaped_key_refuses() {
    deep_tail(true, "after_key");
}

#[test]
fn shallow_unknown_duplicates_ordinary_tail_still_repairs() {
    let (fixture, expected, _) = legacy_seed(None);
    let tail = ordinary_with_unknown("{\"schema_version\":4,\"same\":1,\"same\":2}", false);
    let prefix = append_tail(&fixture, &tail);
    repair_loaded(
        &fixture,
        prefix,
        expected,
        "C22C_LEGACY_UNKNOWN_DUPLICATES_REMAIN_TOLERANT",
    );
}
#[test]
fn too_short_unidentifiable_tail_still_repairs_public_loaded() {
    let (fixture, expected, _) = legacy_seed(None);
    let prefix = append_tail(&fixture, "{\"sch");
    repair_loaded(&fixture, prefix, expected, "C22C_TOO_SHORT_POSITIVE");
}
#[test]
fn physical_frame_cap_refuses_independently_of_depth() {
    let (fixture, _, _) = legacy_seed(None);
    let tail = format!("{{\"unknown\":\"{}", "a".repeat(8 * 1024 * 1024));
    assert!(tail.len() > 8 * 1024 * 1024);
    append_tail(&fixture, &tail);
    refuse_loaded(
        &fixture,
        ConversationStorageError::Writer(ConversationWriterError::InvalidConversationFrame),
        "C22C_PHYSICAL_CAP_INDEPENDENT",
    );
}

fn descriptor_with_predecessor(value: Option<serde_json::Value>) -> String {
    let fixture = canonical_seed();
    let mut descriptor = values(&fixture)
        .into_iter()
        .find(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
        .unwrap();
    descriptor["canonical_checkpoint"]
        .as_object_mut()
        .unwrap()
        .remove("predecessor");
    if let Some(value) = value {
        descriptor["canonical_checkpoint"]["predecessor"] = value;
    }
    format!("{}\n", descriptor)
}
fn valid_predecessor() -> serde_json::Value {
    serde_json::json!({"generation": vec![0u8;32], "manifest": vec![1u8;32], "permission": null, "recovery": null})
}
fn raw_predecessor(line: &str, accepted: bool) {
    assert_eq!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(line).is_ok(),
        accepted,
        "C22_PREDECESSOR_EXPLICIT_WIRE_POLICY"
    );
    assert_eq!(
        trogonai_harness_session::conversation_frame::decode_conversation_frame(line).is_ok(),
        accepted
    );
}
#[test]
fn predecessor_absent_is_none() {
    raw_predecessor(&descriptor_with_predecessor(None), true);
}
#[test]
fn predecessor_explicit_null_is_none() {
    raw_predecessor(&descriptor_with_predecessor(Some(serde_json::Value::Null)), true);
}
#[test]
fn predecessor_populated_fixed_hashes_are_accepted() {
    raw_predecessor(&descriptor_with_predecessor(Some(valid_predecessor())), true);
}
#[test]
fn predecessor_vacuous_all_none_is_rejected_as_normalization() {
    let mut value = valid_predecessor();
    value["manifest"] = serde_json::Value::Null;
    raw_predecessor(&descriptor_with_predecessor(Some(value)), false);
}
#[test]
fn predecessor_malformed_fixed_hashes_refuse() {
    for bad in [
        serde_json::json!([0]),
        serde_json::json!(vec![0; 33]),
        serde_json::json!(vec![256; 32]),
        serde_json::json!("hash"),
        serde_json::Value::Null,
    ] {
        let mut value = valid_predecessor();
        value["generation"] = bad;
        raw_predecessor(&descriptor_with_predecessor(Some(value)), false);
    }
    for field in ["manifest", "permission", "recovery"] {
        let mut value = valid_predecessor();
        value[field] = serde_json::json!([1]);
        raw_predecessor(&descriptor_with_predecessor(Some(value)), false);
    }
}
#[test]
fn predecessor_unknown_fields_and_wrong_types_refuse() {
    let mut value = valid_predecessor();
    value["unknown"] = 1.into();
    raw_predecessor(&descriptor_with_predecessor(Some(value)), false);
    for value in [
        serde_json::json!(false),
        serde_json::json!([]),
        serde_json::json!("predecessor"),
    ] {
        raw_predecessor(&descriptor_with_predecessor(Some(value)), false);
    }
}
#[test]
fn predecessor_duplicate_keys_refuse() {
    let line = descriptor_with_predecessor(Some(valid_predecessor()));
    let duplicate = line.replacen("\"predecessor\":{", "\"predecessor\":{\"manifest\":null,", 1);
    assert_ne!(duplicate, line);
    raw_predecessor(&duplicate, false);
}

mod retained_depth36_tests;
