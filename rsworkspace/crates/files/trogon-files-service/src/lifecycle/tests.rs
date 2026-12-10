use trogonai_proto::files::imports::v1alpha1;

use super::*;

#[test]
fn requested_opens_the_first_attempt() {
    let event = AttemptEvent::from_parts(v1alpha1::FileImportRequested::FULL_NAME, &[]).unwrap();
    assert_eq!(event, AttemptEvent::Opened(AttemptNumber::FIRST));
}

#[test]
fn retried_opens_the_attempt_it_names() {
    let payload = v1alpha1::FileImportRetried {
        attempt: 3,
        ..Default::default()
    }
    .encode_to_vec();
    let event = AttemptEvent::from_parts(v1alpha1::FileImportRetried::FULL_NAME, &payload).unwrap();
    assert_eq!(event, AttemptEvent::Opened(AttemptNumber::new(3).unwrap()));
}

#[test]
fn stored_and_failed_close_their_attempt() {
    let stored = v1alpha1::FileStored {
        attempt: 2,
        ..Default::default()
    }
    .encode_to_vec();
    let failed = v1alpha1::FileFetchFailed {
        attempt: 1,
        ..Default::default()
    }
    .encode_to_vec();
    assert_eq!(
        AttemptEvent::from_parts(v1alpha1::FileStored::FULL_NAME, &stored).unwrap(),
        AttemptEvent::Closed(AttemptNumber::new(2).unwrap())
    );
    assert_eq!(
        AttemptEvent::from_parts(v1alpha1::FileFetchFailed::FULL_NAME, &failed).unwrap(),
        AttemptEvent::Closed(AttemptNumber::FIRST)
    );
}

#[test]
fn started_without_a_deadline_is_unreadable() {
    let payload = v1alpha1::FileImportAttemptStarted {
        attempt: 1,
        ..Default::default()
    }
    .encode_to_vec();
    assert!(matches!(
        AttemptEvent::from_parts(v1alpha1::FileImportAttemptStarted::FULL_NAME, &payload),
        Err(AttemptEventError::Deadline)
    ));
}

#[test]
fn other_events_change_no_attempt() {
    assert_eq!(
        AttemptEvent::from_parts(v1alpha1::FileImportShared::FULL_NAME, &[]).unwrap(),
        AttemptEvent::Other
    );
}

#[test]
fn a_message_without_a_type_header_is_refused() {
    assert!(matches!(
        AttemptEvent::read(None, &[]),
        Err(AttemptEventError::MissingType)
    ));
}
