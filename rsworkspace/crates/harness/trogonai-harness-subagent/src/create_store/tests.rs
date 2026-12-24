use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode as HoldMode;

use super::*;

const SESSION_PATH: &str = "/home/p/.trogonai-agent/sessions/s1";
const DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn fingerprint() -> RequestFingerprint {
    RequestFingerprint::from_digest(ContentHash::from_bytes([0x5a; 32]))
}

fn issued(invocation_id: &str, source: OperationIdentitySource, epoch: u64) -> OperationId {
    work(&BoundOperationId::issued(invocation_id, source.into(), epoch).to_string())
}

fn entry(operation_id: OperationId, child_id: &str) -> Entry {
    Entry {
        operation_id,
        request_fingerprint: fingerprint(),
        child_id: session(child_id),
    }
}

fn held() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

#[test]
fn round_trips_an_exact_durable_reservation() {
    let mut record = Record::new(session("01J00000000000000000000000"));
    record
        .append(entry(work("create-op"), "01J00000000000000000000001"))
        .expect("a record with room for one more create");

    let decoded = parse_record(record.render().as_bytes()).expect("a record trogonai wrote itself");

    assert_eq!(decoded.generation, 1);
    let stored = decoded.find(&work("create-op")).expect("the create trogonai made");
    assert_eq!(stored.request_fingerprint, fingerprint());
    assert_eq!(stored.child_id.as_str(), "01J00000000000000000000001");
}

#[test]
fn legacy_records_close_absent_replay_identities() {
    let legacy = format!(
        concat!(
            r#"{{"schema_version":1,"root_id":"root-id","generation":1,"entries":"#,
            r#"[{{"operation_id":"legacy-create","request_fingerprint":"{}","#,
            r#""child_id":"child-id"}}]}}"#
        ),
        DIGEST
    );

    let mut record = parse_record(legacy.as_bytes()).expect("a record an older trogonai wrote");

    assert_eq!(record.classify(&work("legacy-create")), IdentityStatus::Retained);
    assert_eq!(record.classify(&work("absent-legacy-create")), IdentityStatus::Expired);
    let epoch = record
        .reserve_identity("fresh-create", OperationIdentitySource::Model)
        .expect("an issuance for a create nobody has made");
    assert_eq!(
        record.classify(&issued("fresh-create", OperationIdentitySource::Model, epoch)),
        IdentityStatus::Absent
    );
}

#[test]
fn process_epoch_records_retain_exact_receipts_and_reset_authority() {
    let process_id = format!("trogonaiop:m:999:{DIGEST}");
    let mut record = Record::new(session("root-id"));
    record
        .append(entry(work(&process_id), "legacy-child"))
        .expect("a record with room for one more create");
    record.identity_epoch_high = 999;
    record.model_replay_floor = 900;
    record.model_epoch_high = 999;

    let versioned = record
        .render()
        .replace(r#""schema_version":3"#, r#""schema_version":2"#);
    let older = versioned.replace(r#","outstanding_operations":[],"identity_epoch_high":999"#, "");
    assert!(older.len() < versioned.len());

    let mut migrated = parse_record(older.as_bytes()).expect("a record an older trogonai wrote");

    assert_eq!(migrated.classify(&work(&process_id)), IdentityStatus::Retained);
    assert_eq!(migrated.identity_epoch_high, 0);
    assert_eq!(migrated.model_replay_floor, 0);
    assert_eq!(migrated.model_epoch_high, 0);
    let epoch = migrated
        .reserve_identity("post-migration", OperationIdentitySource::Model)
        .expect("an issuance this trogonai may hand out");
    assert_eq!(epoch, 1);
    assert_eq!(
        migrated.classify(&issued("post-migration", OperationIdentitySource::Model, epoch)),
        IdentityStatus::Absent
    );
}

#[test]
fn classification_admits_only_outstanding_manager_identities() {
    let retained = issued("retained", OperationIdentitySource::Human, 10);
    let mut record = Record::new(session("root-id"));
    record
        .append(entry(retained.clone(), "child-id"))
        .expect("a record with room for one more create");

    let older = issued("older", OperationIdentitySource::Human, 9);
    let same_epoch = issued("same", OperationIdentitySource::Human, 10);
    let newer = issued("newer", OperationIdentitySource::Human, 11);
    assert_eq!(record.classify(&retained), IdentityStatus::Retained);
    assert_eq!(record.classify(&older), IdentityStatus::Expired);
    assert_eq!(record.classify(&same_epoch), IdentityStatus::Expired);
    assert_eq!(record.classify(&newer), IdentityStatus::Expired);

    record.human_replay_floor = 10;
    assert_eq!(record.classify(&older), IdentityStatus::Expired);

    let epoch = record
        .reserve_identity("outstanding", OperationIdentitySource::Human)
        .expect("an issuance for a create nobody has made");
    assert_eq!(
        record.classify(&issued("outstanding", OperationIdentitySource::Human, epoch)),
        IdentityStatus::Absent
    );
}

#[test]
fn outstanding_reservations_are_bounded_without_losing_retries() {
    let mut record = Record::new(session("root-id"));
    for index in 0..MAX_OUTSTANDING_OPERATIONS {
        let epoch = record
            .reserve_identity(&format!("outstanding-{index}"), OperationIdentitySource::Model)
            .expect("an issuance while the record still has room");
        assert_eq!(epoch, index as u64 + 1);
    }

    let generation = record.generation;
    let high = record.identity_epoch_high;
    assert_eq!(
        record.reserve_identity("overflow", OperationIdentitySource::Model),
        Err(RecordError::TooManyOutstanding)
    );
    assert_eq!(record.generation, generation);
    assert_eq!(record.identity_epoch_high, high);

    assert_eq!(
        record.reserve_identity("outstanding-0", OperationIdentitySource::Model),
        Ok(1)
    );
}

#[test]
fn finalization_retires_terminal_outcomes_and_retains_retryable_ownership() {
    let mut record = Record::new(session("root-id"));

    let terminal_epoch = record
        .reserve_identity("terminal", OperationIdentitySource::Human)
        .expect("an issuance for a create nobody has made");
    let terminal = issued("terminal", OperationIdentitySource::Human, terminal_epoch);
    assert!(
        record
            .finalize_identity(&terminal, IdentityResolution::StableFailure.finalization())
            .expect("a record with room for one more revision")
    );
    assert!(!record.has_outstanding(&terminal));
    assert_eq!(record.classify(&terminal), IdentityStatus::Expired);

    let retry_epoch = record
        .reserve_identity("retry", OperationIdentitySource::Model)
        .expect("an issuance for a create nobody has made");
    let retry = issued("retry", OperationIdentitySource::Model, retry_epoch);
    assert!(
        !record
            .finalize_identity(&retry, IdentityResolution::RetryableFailure.finalization())
            .expect("a record with room for one more revision")
    );
    assert!(record.has_outstanding(&retry));
    assert_eq!(record.classify(&retry), IdentityStatus::Absent);

    assert_eq!(
        IdentityResolution::PendingApproval.finalization(),
        IdentityFinalization::Retain
    );
    assert_eq!(
        IdentityResolution::CommitIndeterminate.finalization(),
        IdentityFinalization::Retain
    );
    assert_eq!(IdentityResolution::Receipt.finalization(), IdentityFinalization::Retire);
    assert_eq!(
        IdentityResolution::AbortedBeforeEffect.finalization(),
        IdentityFinalization::Retire
    );
}

#[test]
fn the_replay_window_is_canonical_byte_bounded() {
    let suffix = "x".repeat(220);
    let count: u64 = 1300;
    let mut record = Record::new(session("root-id"));
    for index in 0..count {
        let operation_id = issued(&format!("create-{index}"), OperationIdentitySource::Model, index + 1);
        record
            .append(entry(operation_id, &format!("child-{index}-{suffix}")))
            .expect("a record with room for one more create");
    }
    record.identity_epoch_high = count;
    let oldest = record.entries[0].operation_id.clone();
    let newest = record.entries[record.entries.len() - 1].operation_id.clone();
    assert!(record.render().len() > MAX_RECORD_BYTES);

    prepare_for_save(&mut record).expect("a record retention can bring inside the ceiling");

    assert!(record.render().len() <= MAX_RECORD_BYTES);
    assert!(!record.entries.is_empty());
    assert!(u64::try_from(record.entries.len()).expect("a count that fits") < count);
    assert_eq!(record.classify(&oldest), IdentityStatus::Expired);
    assert_eq!(record.classify(&newest), IdentityStatus::Retained);
    let epoch = record
        .reserve_identity("later-create", OperationIdentitySource::Model)
        .expect("an issuance for a create nobody has made");
    assert_eq!(
        record.classify(&issued("later-create", OperationIdentitySource::Model, epoch)),
        IdentityStatus::Absent
    );
}

#[test]
fn non_monotonic_process_epochs_cannot_advance_the_manager_window() {
    let manager_five = issued("manager-five", OperationIdentitySource::Model, 5);
    let manager_two = issued("manager-two", OperationIdentitySource::Model, 2);
    let legacy_high = work(&format!("trogonaiop:m:999999:{DIGEST}"));
    let legacy_low = work(&format!("trogonaiop:m:1:{}", "1".repeat(64)));

    let mut record = Record::new(session("root-id"));
    for (operation_id, child) in [
        (manager_five.clone(), "child-five"),
        (legacy_high.clone(), "legacy-high"),
        (manager_two.clone(), "child-two"),
        (legacy_low.clone(), "legacy-low"),
    ] {
        record
            .append(entry(operation_id, child))
            .expect("a record with room for one more create");
    }
    record.identity_epoch_high = 5;

    assert!(evict_oldest_window(&mut record));
    assert_eq!(record.model_replay_floor, 0);
    assert!(record.find(&legacy_high).is_none());

    assert!(evict_oldest_window(&mut record));
    assert_eq!(record.model_replay_floor, 0);
    assert!(record.find(&legacy_low).is_none());

    assert!(evict_oldest_window(&mut record));
    assert_eq!(record.model_replay_floor, 3);
    assert!(record.find(&manager_two).is_none());
    assert!(record.find(&manager_five).is_some());
}

#[test]
fn refuses_a_record_that_cannot_be_reduced_any_further() {
    let mut record = Record::new(session("root-id"));
    record
        .append(entry(work("only-create"), "only-child"))
        .expect("a record with room for one more create");

    assert_eq!(prepare_for_save_limit(&mut record, 1), Err(RecordTooLargeError));
    assert_eq!(record.entries.len(), 1);
}

#[test]
fn rejects_malformed_partial_and_unknown_records() {
    for raw in [
        "",
        "null",
        "{}",
        r#"{"schema_version":3}"#,
        r#"{"schema_version":1,"root_id":"root-id","generation":0,"entries":[],"extra":1}"#,
        r#"{"schema_version":1,"root_id":"../outside","generation":0,"entries":[]}"#,
        r#"{"schema_version":1,"root_id":"root-id","generation":0,"entries":[{"operation_id":"a","request_fingerprint":"zz","child_id":"c"}]}"#,
    ] {
        assert!(
            matches!(parse_record(raw.as_bytes()), Err(LoadError::Invalid)),
            "{raw} is not a record"
        );
    }
    assert!(matches!(
        parse_record(br#"{"schema_version":99,"root_id":"root-id"}"#),
        Err(LoadError::UnsupportedSchema(99))
    ));
}

#[test]
fn a_root_reads_back_the_record_it_filed() {
    let mut capability = held();
    let mut record = Record::new(session("root-id"));
    record
        .append(entry(work("create-op"), "child-id"))
        .expect("a record with room for one more create");

    block_on(async {
        let mut store = Store::new(&mut capability, session("root-id"));
        assert!(store.load_optional().await.expect("an empty hold").is_none());
        store.save(&record).await.expect("a record trogonai may file");
        let read = store
            .load_optional()
            .await
            .expect("the record trogonai just filed")
            .expect("a record");
        assert_eq!(read, record);
    });
}

#[test]
fn a_root_refuses_another_roots_record() {
    let mut capability = held();
    let record = Record::new(session("other-root"));

    block_on(async {
        let mut store = Store::new(&mut capability, session("root-id"));
        assert!(matches!(store.save(&record).await, Err(SaveError::IdentityMismatch)));
    });
}

#[test]
fn a_record_filed_for_another_root_does_not_read_back() {
    let mut capability = held();
    let record = Record::new(session("other-root"));

    block_on(async {
        Store::new(&mut capability, session("other-root"))
            .save(&record)
            .await
            .expect("a record trogonai may file");
        assert!(matches!(
            Store::new(&mut capability, session("root-id")).load_optional().await,
            Err(LoadError::Invalid)
        ));
    });
}

#[test]
fn every_refusal_names_itself() {
    assert_eq!(LoadError::Invalid.name(), "InvalidRecord");
    assert_eq!(LoadError::UnsupportedSchema(9).name(), "UnsupportedSchema");
    assert_eq!(LoadError::TooLarge.name(), "RecordTooLarge");
    assert_eq!(LoadError::Child(ChildStoreError::PathUnsafe).name(), "PathUnsafe");
    assert_eq!(
        LoadError::Child(ChildStoreError::PermissionsUnsupported).name(),
        "PrivateStatePermissionsUnsupported"
    );
    assert_eq!(LoadError::Child(ChildStoreError::NotFound).name(), "StoreFailed");
    assert_eq!(SaveError::IdentityMismatch.name(), "IdentityMismatch");
    assert_eq!(SaveError::TooLarge(RecordTooLargeError).name(), "RecordTooLarge");
    assert_eq!(
        SaveError::Child(ChildStoreError::CommitIndeterminate).name(),
        "CommitIndeterminate"
    );
    assert_eq!(LockError::Busy.name(), "LockBusy");
    assert_eq!(LockError::Unsupported.name(), "LockUnsupported");
    assert_eq!(LockError::Child(ChildStoreError::PathUnsafe).name(), "PathUnsafe");
}
