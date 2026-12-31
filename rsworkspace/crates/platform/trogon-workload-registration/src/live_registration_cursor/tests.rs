#![allow(clippy::expect_used)]

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use buffa::{EnumValue, Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{
    RegistrationBinding as WireBinding, RegistrationSnapshot, WorkloadRole as WireRole,
};

use super::*;
use crate::{RegistrationProjectionError, RegistrationScope, ScopeName, StreamProfile};

const FENCE: NonZeroU64 = NonZeroU64::MIN;

fn live() -> LiveRegistration {
    LiveRegistration::new("acme", "tickets", "trogon.example", FENCE).expect("scope")
}

fn profile() -> StreamProfile {
    let scope = RegistrationScope::new(
        ScopeName::new("acme").expect("tenant"),
        ScopeName::new("tickets").expect("project"),
        "trogon.example",
    )
    .expect("scope");
    StreamProfile::for_scope(&scope, FENCE)
}

fn snapshot(revision: u64, agent: &str) -> Vec<u8> {
    let now = SystemTime::now();
    RegistrationSnapshot {
        tenant: "acme".into(),
        project: "tickets".into(),
        recovery_fence: FENCE.get(),
        registration_revision: revision,
        trust_revision: 1,
        issued_at: MessageField::some(Timestamp::from(now)),
        expires_at: MessageField::some(Timestamp::from(now + Duration::from_secs(60))),
        bindings: vec![WireBinding {
            spiffe_id: "spiffe://trogon.example/acme/agents/triage-7".into(),
            tenant: "acme".into(),
            project: "tickets".into(),
            role: EnumValue::from(WireRole::Agent),
            application_id: Some(agent.into()),
        }],
        approved_root_sha256: Vec::new(),
    }
    .encode_to_vec()
}

struct Reading {
    cursor: LiveRegistrationCursor,
    subject: String,
}

impl Reading {
    fn new() -> Self {
        let cursor = LiveRegistrationCursor::new(live());
        let subject = cursor.live().subject();
        Self { cursor, subject }
    }

    fn put(&mut self, sequence: u64, payload: &[u8]) -> Result<Option<RegistrationSet>, LiveReadError> {
        self.cursor
            .entry(sequence, &self.subject, &HeaderMap::new(), payload, SystemTime::now())
    }
}

#[test]
fn a_new_put_is_handed_out_once_and_again_only_after_a_failure() {
    let mut reading = Reading::new();
    let first = snapshot(1, "triage-7");
    let set = reading.put(1, &first).expect("first put").expect("a set to apply");
    assert_eq!(set.registration_revision().get(), 1);
    assert!(reading.put(1, &first).expect("same entry").is_none());
    reading.cursor.invalidate();
    assert_eq!(reading.put(1, &first).expect("re-read after a failure"), Some(set));
    let newer = reading.put(2, &snapshot(2, "billing-2")).expect("newer put");
    assert_eq!(newer.map(|set| set.registration_revision().get()), Some(2));
}

#[test]
fn an_earlier_sequence_or_a_changed_entry_at_the_same_sequence_is_refused() {
    let mut reading = Reading::new();
    reading.put(5, &snapshot(5, "triage-7")).expect("put");
    assert!(matches!(
        reading.put(4, &snapshot(5, "triage-7")),
        Err(LiveReadError::Revision)
    ));
    assert!(matches!(
        reading.put(5, &snapshot(5, "billing-2")),
        Err(LiveReadError::Revision)
    ));
    let oversized = vec![0; MAX_SNAPSHOT_BYTES + 1];
    assert!(matches!(
        reading.put(6, &oversized),
        Err(LiveReadError::Projection(RegistrationProjectionError::TooLarge))
    ));
    assert!(
        matches!(reading.put(6, &snapshot(6, "triage-7")), Err(LiveReadError::Revision)),
        "an oversized entry still claims its sequence"
    );
}

#[test]
fn a_delete_marker_or_another_subject_is_not_a_registration() {
    let mut reading = Reading::new();
    let mut headers = HeaderMap::new();
    headers.insert("KV-Operation", "DEL");
    let subject = reading.subject.clone();
    assert!(matches!(
        reading.cursor.entry(1, &subject, &headers, &[], SystemTime::now()),
        Err(LiveReadError::Removed)
    ));
    assert!(matches!(
        reading.cursor.entry(
            2,
            "$KV.other.key",
            &HeaderMap::new(),
            &snapshot(2, "triage-7"),
            SystemTime::now()
        ),
        Err(LiveReadError::Removed)
    ));
}

#[test]
fn a_snapshot_older_than_one_accepted_is_a_rollback_even_at_a_newer_sequence() {
    let mut reading = Reading::new();
    reading.put(1, &snapshot(2, "billing-2")).expect("put");
    let replayed = snapshot(1, "triage-7");
    assert!(matches!(reading.put(2, &replayed), Err(LiveReadError::Rollback)));
    reading.cursor.invalidate();
    assert!(matches!(reading.put(2, &replayed), Err(LiveReadError::Rollback)));
    assert!(reading.put(3, &snapshot(3, "triage-7")).expect("newer").is_some());
}

#[test]
fn only_the_provisioned_profile_of_the_first_incarnation_is_trusted() {
    let mut cursor = LiveRegistrationCursor::new(live());
    let created = DateTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let config = profile().live_config();
    cursor.check_stream(&config, created).expect("provisioned profile");
    cursor.check_stream(&config, created).expect("same incarnation");
    assert!(matches!(
        cursor.check_stream(&config, created + Duration::from_secs(1)),
        Err(LiveReadError::Incarnation)
    ));
    let mut loose = config;
    loose.deny_purge = false;
    assert!(matches!(
        cursor.check_stream(&loose, created),
        Err(LiveReadError::Stream(_))
    ));
}
