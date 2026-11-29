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
    let head = Head::from_record(42, false, &headers(cursor, Some(retry), Some(9))).unwrap();
    assert_eq!(
        head,
        Head {
            guard: 42,
            cursor,
            retry: Some(retry),
            authority: AuthorityAt::Sequence(9),
        }
    );
    assert_eq!(head.authority_sequence(), Some(9));
    let plain = Head::from_record(1, false, &headers(cursor, None, None)).unwrap();
    assert_eq!((plain.retry, plain.authority), (None, AuthorityAt::None));
}

#[test]
fn an_authority_record_is_its_own_authority() {
    let head = Head::from_record(12, true, &headers(JournalCursor::INITIAL, None, Some(3))).unwrap();
    assert_eq!(head.authority, AuthorityAt::Head);
    assert_eq!(head.authority_sequence(), Some(12));
}

#[test]
fn a_record_without_a_head_is_unreadable() {
    assert_eq!(
        Head::from_record(1, false, &HeaderMap::new()),
        Err(JournalStoreError::Unavailable)
    );
    let mut zero_epoch = headers(Head::empty().cursor, None, None);
    zero_epoch.insert(EPOCH_HEADER, "0");
    assert_eq!(
        Head::from_record(1, false, &zero_epoch),
        Err(JournalStoreError::Unavailable)
    );
    let mut torn = headers(Head::empty().cursor, None, None);
    torn.insert(RETRY_HEADER, "1:0");
    assert_eq!(Head::from_record(1, false, &torn), Err(JournalStoreError::Unavailable));
    let mut pointer = headers(Head::empty().cursor, None, None);
    pointer.insert(AUTHORITY_HEADER, "x");
    assert_eq!(
        Head::from_record(1, false, &pointer),
        Err(JournalStoreError::Unavailable)
    );
}
