use super::*;

#[test]
fn batches_short_lines_and_splits_long_utf8_output_with_a_bounded_event_count() {
    let short = "hi\n".repeat(1000);
    assert_eq!(output_events(OutputStream::Stdout, short.as_bytes(), false).len(), 1);
    let long = "界\0".repeat(constants::MAX_EVENTS_PER_STREAM * constants::MAX_TEXT_BYTES);
    let events = output_events(OutputStream::Stderr, long.as_bytes(), false);
    assert_eq!(events.len(), constants::MAX_EVENTS_PER_STREAM);
    let mut actual = String::new();
    for event in &events[..events.len() - 1] {
        let LifecycleEvent::Output {
            stream: OutputStream::Stderr,
            text,
        } = event
        else {
            panic!("expected stderr output");
        };
        assert!(text.len() <= constants::MAX_TEXT_BYTES);
        assert!(serde_json::to_vec(event).expect("serializes").len() < 64 * 1024);
        actual.push_str(text);
    }
    assert!(long.starts_with(&actual));
    assert!(matches!(events.last(), Some(LifecycleEvent::Output { text, .. }) if text == constants::TRUNCATION_MARKER));
}
