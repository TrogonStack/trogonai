use super::*;

fn record(content: &str, coverage: ReadCoverage) -> ReadRecord {
    ReadRecord {
        modified: None,
        content_hash: ContentHash::of(content.as_bytes()),
        coverage,
    }
}

#[test]
fn a_second_read_replaces_what_the_session_knew() {
    let mut tracker = ReadTracker::new();

    tracker.record("/w/note.txt", record("first", ReadCoverage::FileShown));
    tracker.record("/w/note.txt", record("second", ReadCoverage::Partial));

    let stored = tracker.lookup("/w/note.txt").expect("recorded");
    assert_eq!(stored.content_hash, ContentHash::of(b"second"));
    assert_eq!(stored.coverage, ReadCoverage::Partial);
    assert_eq!(tracker.len(), 1);
}

#[test]
fn a_file_the_session_never_read_is_not_recorded_as_read() {
    let tracker = ReadTracker::new();

    assert!(tracker.lookup("/w/missing.txt").is_none());
    assert!(tracker.is_empty());
}

#[test]
fn an_empty_file_and_a_filled_one_are_told_apart() {
    assert_ne!(ContentHash::of(b""), ContentHash::of(b"x"));
    assert_eq!(ContentHash::of(b""), ContentHash::of(b""));
}
