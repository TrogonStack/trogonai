use super::*;

#[test]
fn a_stream_name_is_one_jetstream_name() {
    assert_eq!(JournalStreamName::new("JOURNALS_I1").unwrap().as_str(), "JOURNALS_I1");
    assert_eq!(JournalStreamName::new(""), Err(JournalStreamNameError::Length));
    assert_eq!(
        JournalStreamName::new("x".repeat(256)),
        Err(JournalStreamNameError::Length)
    );
    for name in ["A.B", "A B", "A*", "A>", "A/B", "A\\B", "A\n"] {
        assert_eq!(
            JournalStreamName::new(name),
            Err(JournalStreamNameError::Character),
            "{name}"
        );
    }
}
