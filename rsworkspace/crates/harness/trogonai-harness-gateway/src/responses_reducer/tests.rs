use super::*;

#[test]
fn checked_accumulated_size_accepts_the_bound_and_rejects_overflow() {
    assert_eq!(checked_accumulated_size(6, 1, 7).expect("sum"), 7);
    assert!(checked_accumulated_size(usize::MAX, 1, usize::MAX).is_err());
}

struct IgnoreSink;

impl ResponsesStreamSink for IgnoreSink {}

#[test]
fn a_capture_limit_inside_a_character_keeps_the_whole_characters_before_it() {
    let cancel = CancelToken::new();
    let limits = StreamLimits::default();
    let mut reducer = Reducer::new();
    for event in [
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"message"}}"#,
        r#"{"type":"response.output_text.delta","output_index":0,"delta":"aé"}"#,
        r#"{"type":"response.output_text.delta","output_index":0,"delta":"b"}"#,
        r#"{"type":"response.completed","response":{"status":"completed"}}"#,
    ] {
        reducer
            .apply_json(event, &mut IgnoreSink, &cancel, Some(2), limits)
            .expect("event");
    }
    let completion = reducer.finish(&cancel, limits).expect("completion");
    assert_eq!(completion.content.as_deref(), Some("a"));
}
