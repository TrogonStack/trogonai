use chrono::TimeZone;
use trogon_files_domain::domain::{
    AbandonmentCause, AttemptNumber, ClaimCheck, DeliveryNonce, FetchFailureReason, FileImportId, ProviderFileRef,
    RecordableFailureReason, Sha256Digest, SlackFileRef, StorageLocator, TenantAccount,
};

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

#[test]
fn redelivered_commands_reuse_their_command_id() {
    let id = import_id();
    let first = abandon_attempt(&id, AttemptNumber::FIRST, at(), AbandonmentCause::DeadlinePassed);
    let again = abandon_attempt(&id, AttemptNumber::FIRST, at(), AbandonmentCause::DeadlinePassed);
    assert_eq!(first.command_id, again.command_id);
}

#[test]
fn different_assertions_get_different_command_ids() {
    let id = import_id();
    let deadline = abandon_attempt(&id, AttemptNumber::FIRST, at(), AbandonmentCause::DeadlinePassed);
    let exhausted = abandon_attempt(&id, AttemptNumber::FIRST, at(), AbandonmentCause::DeliveriesExhausted);
    let second = abandon_attempt(
        &id,
        AttemptNumber::FIRST.next().unwrap(),
        at(),
        AbandonmentCause::DeadlinePassed,
    );
    assert_ne!(deadline.command_id, exhausted.command_id);
    assert_ne!(deadline.command_id, second.command_id);

    let not_found = record_failure(
        &id,
        AttemptNumber::FIRST,
        RecordableFailureReason::new(FetchFailureReason::NotFound).unwrap(),
        None,
    );
    let too_large = record_failure(
        &id,
        AttemptNumber::FIRST,
        RecordableFailureReason::new(FetchFailureReason::TooLarge).unwrap(),
        None,
    );
    assert_ne!(not_found.command_id, too_large.command_id);
}

#[test]
fn each_stored_object_gets_its_own_command_id() {
    let id = import_id();
    let digest = Sha256Digest::new([7; 32]);
    let one = ClaimCheck::new(
        StorageLocator::for_delivery(&id, AttemptNumber::FIRST, DeliveryNonce::generate()),
        digest,
    );
    let two = ClaimCheck::new(
        StorageLocator::for_delivery(&id, AttemptNumber::FIRST, DeliveryNonce::generate()),
        digest,
    );
    let first = record_stored(&id, AttemptNumber::FIRST, &one, 3, None, at());
    let second = record_stored(&id, AttemptNumber::FIRST, &two, 3, None, at());
    assert_ne!(first.command_id, second.command_id);
    assert_eq!(first.message.size, 3);
    assert_eq!(first.message.attempt, 1);
}
