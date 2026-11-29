use super::*;

#[test]
fn a_record_states_its_whole_head() {
    let cursor = JournalCursor {
        epoch: JournalEpoch::new(NonZeroU64::new(3).unwrap()),
        sequence: JournalSequence::new(7),
    };
    let retry = Retry {
        expected: JournalCursor {
            sequence: JournalSequence::new(6),
            ..cursor
        },
        digest: ContentHash::of(b"event"),
    };
    let head = Head::from_record(42, &headers(cursor, Some(retry))).unwrap();
    assert_eq!(
        head,
        Head {
            guard: 42,
            cursor,
            retry: Some(retry)
        }
    );
    assert_eq!(Head::from_record(1, &headers(cursor, None)).unwrap().retry, None);
}

#[test]
fn a_record_without_a_head_is_unreadable() {
    assert_eq!(
        Head::from_record(1, &HeaderMap::new()),
        Err(JournalStoreError::Unavailable)
    );
    let mut zero_epoch = headers(Head::empty().cursor, None);
    zero_epoch.insert(EPOCH_HEADER, "0");
    assert_eq!(Head::from_record(1, &zero_epoch), Err(JournalStoreError::Unavailable));
    let mut torn = headers(Head::empty().cursor, None);
    torn.insert(RETRY_HEADER, "1:0");
    assert_eq!(Head::from_record(1, &torn), Err(JournalStoreError::Unavailable));
}
