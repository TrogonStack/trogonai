use super::*;

#[test]
fn a_capturing_sink_keeps_the_lines_it_was_given_in_order() {
    let sink = CapturingTraceSink::new();
    sink.write_line("first\n");
    sink.write_line("second\n");
    assert_eq!(sink.lines(), vec!["first\n".to_owned(), "second\n".to_owned()]);
    assert_eq!(sink.written(), "first\nsecond\n");
}

#[test]
fn a_log_exactly_at_the_ceiling_is_still_appended_to() {
    let rotation = LogRotation::default();
    assert_eq!(rotation.max_bytes(), 2 * 1024 * 1024);
    assert!(!rotation.should_rotate(rotation.max_bytes()));
    assert!(rotation.should_rotate(rotation.max_bytes() + 1));
}
