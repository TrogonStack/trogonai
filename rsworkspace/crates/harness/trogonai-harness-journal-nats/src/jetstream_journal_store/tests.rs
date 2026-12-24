use super::*;

fn rejected(err_code: u64) -> PublishError {
    let error: jetstream::Error = serde_json::from_value(serde_json::json!({
        "code": 400,
        "err_code": err_code,
        "description": "refused",
    }))
    .unwrap();
    PublishError::with_source(PublishErrorKind::Other, error)
}

fn classified(error: PublishError) -> Option<JournalStoreError> {
    match refusal(error) {
        Refused::Moved => None,
        Refused::Store(error) => Some(error),
    }
}

#[test]
fn a_retired_incarnation_fences_its_writers() {
    assert_eq!(
        classified(rejected(ErrorCode::STREAM_NOT_MATCH.0)),
        Some(JournalStoreError::Fenced)
    );
    assert_eq!(
        classified(rejected(ErrorCode::STREAM_SEALED.0)),
        Some(JournalStoreError::Fenced)
    );
}

#[test]
fn a_moved_head_is_read_again_and_anything_else_is_unavailable() {
    assert_eq!(classified(PublishError::new(PublishErrorKind::WrongLastSequence)), None);
    assert_eq!(
        classified(PublishError::new(PublishErrorKind::MaxPayloadExceeded)),
        Some(JournalStoreError::Invalid)
    );
    for kind in [
        PublishErrorKind::TimedOut,
        PublishErrorKind::BrokenPipe,
        PublishErrorKind::StreamNotFound,
    ] {
        assert_eq!(
            classified(PublishError::new(kind)),
            Some(JournalStoreError::Unavailable)
        );
    }
    assert_eq!(
        classified(rejected(ErrorCode::STREAM_STORE_FAILED.0)),
        Some(JournalStoreError::Unavailable)
    );
}
