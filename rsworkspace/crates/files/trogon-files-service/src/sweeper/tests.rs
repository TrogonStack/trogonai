use buffa::MessageField;
use chrono::TimeZone;
use trogon_files_domain::domain::{
    ClaimCheck, ProviderFileRef, Sha256Digest, SlackFileRef, StorageLocator, TenantAccount,
};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::files::imports::{AttemptOutcomeKind, state_v1alpha1 as state};
use uuid::Uuid;

use super::*;

fn import_id() -> FileImportId {
    FileImportId::derive(
        &TenantAccount::new("acme").unwrap(),
        &ProviderFileRef::SlackFile(SlackFileRef::new("T1", "F1", None).unwrap()),
    )
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
}

fn import_with(attempt: state::Attempt) -> state::State {
    state::State {
        attempts: vec![attempt],
        ..state::State::default()
    }
}

fn first_attempt() -> state::Attempt {
    state::Attempt {
        number: 1,
        ..state::Attempt::default()
    }
}

#[test]
fn object_names_lead_back_to_their_attempt() {
    let id = import_id();
    let locator = StorageLocator::for_delivery(&id, AttemptNumber::FIRST, Uuid::now_v7());
    let (parsed, attempt) = object_attempt(locator.as_str()).unwrap();
    assert_eq!(parsed, id);
    assert_eq!(attempt, AttemptNumber::FIRST);
}

#[test]
fn foreign_object_names_belong_to_no_attempt() {
    assert!(object_attempt("other/thing").is_none());
    assert!(object_attempt("imports/not-an-id/1/nonce").is_none());
    let id = import_id();
    assert!(object_attempt(&format!("imports/{id}/1/")).is_none());
    assert!(object_attempt(&format!("imports/{id}/0/nonce")).is_none());
    assert!(object_attempt(&format!("imports/{id}/1/nonce/extra")).is_none());
}

#[test]
fn an_attempt_the_stream_lacks_is_unknown() {
    let view = view_of(&state::State::default(), AttemptNumber::FIRST);
    assert!(matches!(view, AttemptView::Unknown));
}

#[test]
fn an_unstarted_attempt_is_open_without_a_deadline() {
    let view = view_of(&import_with(first_attempt()), AttemptNumber::FIRST);
    assert!(matches!(view, AttemptView::Open { deadline: None }));
}

#[test]
fn a_started_attempt_is_open_until_its_deadline() {
    let attempt = state::Attempt {
        started_at: MessageField::some(timestamp_from_datetime(&at())),
        attempt_deadline: MessageField::some(timestamp_from_datetime(&(at() + chrono::Duration::seconds(580)))),
        ..first_attempt()
    };
    let view = view_of(&import_with(attempt), AttemptNumber::FIRST);
    assert!(
        matches!(view, AttemptView::Open { deadline: Some(deadline) } if deadline == at() + chrono::Duration::seconds(580))
    );
}

#[test]
fn a_stored_attempt_names_its_object() {
    let id = import_id();
    let locator = StorageLocator::for_delivery(&id, AttemptNumber::FIRST, Uuid::now_v7());
    let claim = ClaimCheck::new(locator.clone(), Sha256Digest::new([1; 32]));
    let attempt = state::Attempt {
        outcome: MessageField::some(state::AttemptOutcome {
            kind: Some(AttemptOutcomeKind::Stored(Box::new(state::StoredOutcome {
                claim_check: MessageField::some(claim.to_proto()),
                size: 1,
                ..state::StoredOutcome::default()
            }))),
        }),
        ..first_attempt()
    };
    let view = view_of(&import_with(attempt), AttemptNumber::FIRST);
    assert!(matches!(view, AttemptView::Closed { stored_ref: Some(stored) } if stored == locator.as_str()));
}

#[test]
fn a_failed_attempt_names_no_object() {
    let attempt = state::Attempt {
        outcome: MessageField::some(state::AttemptOutcome {
            kind: Some(AttemptOutcomeKind::Failed(Box::new(state::FailedOutcome::default()))),
        }),
        ..first_attempt()
    };
    let view = view_of(&import_with(attempt), AttemptNumber::FIRST);
    assert!(matches!(view, AttemptView::Closed { stored_ref: None }));
}

#[test]
fn advisories_decode_from_the_jetstream_body() {
    let body = br#"{"type":"io.nats.jetstream.advisory.v1.max_deliver","id":"x","timestamp":"2026-01-02T03:04:05Z","stream":"FILES_EVENTS","consumer":"files-import-worker","stream_seq":42,"deliveries":5}"#;
    let advisory: MaxDeliveriesAdvisory = serde_json::from_slice(body).unwrap();
    assert_eq!(advisory.stream_seq, 42);
    assert_eq!(advisory.consumer, "files-import-worker");
}
