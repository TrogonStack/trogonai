use super::*;

const STREAM: EventStreamIdentity = EventStreamIdentity::from_nanos(1);

fn position(sequence: u64, stream: Option<EventStreamIdentity>) -> ProjectionPosition {
    ProjectionPosition { sequence, stream }
}

#[test]
fn resumes_only_within_the_stream_it_was_taken_from() {
    assert!(position(4, Some(STREAM)).resumes(STREAM, 5));
    assert!(position(5, Some(STREAM)).resumes(STREAM, 5));
    assert!(!position(6, Some(STREAM)).resumes(STREAM, 5));
    assert!(!position(5, Some(EventStreamIdentity::from_nanos(2))).resumes(STREAM, 5));
    assert!(!position(5, None).resumes(STREAM, 5));
    assert!(!position(0, Some(STREAM)).resumes(STREAM, 5));
}
