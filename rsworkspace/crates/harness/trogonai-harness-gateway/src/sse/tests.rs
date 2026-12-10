use super::*;
use trogonai_harness_host::cancel::CancelToken;

fn read_all(payload: &str, chunk: usize, max_event_bytes: usize) -> Vec<String> {
    let mut source = FixedSource::chunked(payload.as_bytes(), chunk);
    let mut reader = SseReader::new(max_event_bytes, None);
    let cancel = CancelToken::new();
    let mut events = Vec::new();
    while let Some(event) = reader.next(&mut source, &cancel).expect("event") {
        events.push(event.to_owned());
    }
    events
}

#[test]
fn provider_framing_preserves_data_across_encoding_and_chunk_boundaries() {
    let payloads = [
        "data: one\ndata:  two \n\ndata:three\n\n",
        "\u{feff}: heartbeat\r\nevent: message\r\ndata: one\r\ndata:  two \r\n\r\ndata:three\r\n\r\n",
        "data: one\rdata:  two \r\rdata:three\r\r",
    ];
    for payload in payloads {
        for chunk in 1..=payload.len() {
            let events = read_all(payload, chunk, 128);
            assert_eq!(events, ["one\n two ", "three"]);
        }
    }
}

#[test]
fn provider_framing_never_dispatches_an_unfinished_event() {
    for payload in [
        "",
        ": comment\n\n",
        "data: partial",
        "data: partial\n",
        "data: one\ndata: two\n",
    ] {
        let mut source = payload.as_bytes();
        let mut reader = SseReader::new(128, None);
        let cancel = CancelToken::new();
        assert_eq!(reader.next(&mut source, &cancel).expect("next"), None);
    }
}

#[test]
fn provider_framing_preserves_long_fields_with_mixed_delimiters() {
    let text = "x".repeat(129);
    for size in 0..=text.len() {
        let wire = format!("data:{}\r\rdata:tail\n\n", &text[..size]);
        let events = read_all(&wire, wire.len(), 256);
        assert_eq!(events, [text[..size].to_owned(), "tail".to_owned()]);
    }
}

#[test]
fn provider_framing_stops_at_the_delimiter_and_observes_cancellation() {
    let payload = "data: first\r\r";
    let mut source = FailingAfterEof {
        payload: payload.as_bytes(),
    };
    let mut reader = SseReader::new(128, None);
    let cancel = CancelToken::new();
    assert_eq!(reader.next(&mut source, &cancel).expect("first"), Some("first"));
    cancel.cancel();
    assert!(matches!(reader.next(&mut source, &cancel), Err(SseError::Cancelled)));
    let fresh = CancelToken::new();
    assert!(matches!(reader.next(&mut source, &fresh), Err(SseError::ReadFailed)));
}

#[test]
fn provider_framing_bounds_lines_assembled_events_and_ignored_wire() {
    let cases = [
        ("data: 12\n\n", 8usize, Some("12")),
        ("data: 12\n\n", 7, None),
        ("data:12\ndata:34\ndata:56\n\n", 8, Some("12\n34\n56")),
        ("data:12\ndata:34\ndata:56\n\n", 7, None),
    ];
    for (wire, max, expected) in cases {
        let mut source = wire.as_bytes();
        let mut reader = SseReader::new(max, None);
        let cancel = CancelToken::new();
        match expected {
            Some(value) => assert_eq!(reader.next(&mut source, &cancel).expect("event"), Some(value)),
            None => assert!(matches!(
                reader.next(&mut source, &cancel),
                Err(SseError::EventTooLarge)
            )),
        }
    }
    let wire = ": ignored\r\nevent: message\r\ndata:x\r\n\r\n";
    for limit in [wire.len(), wire.len() - 2] {
        let mut source = wire.as_bytes();
        let mut reader = SseReader::new(64, Some(limit));
        let cancel = CancelToken::new();
        if limit == wire.len() {
            assert_eq!(reader.next(&mut source, &cancel).expect("event"), Some("x"));
            assert_eq!(reader.next(&mut source, &cancel).expect("done"), None);
        } else {
            assert!(matches!(
                reader.next(&mut source, &cancel),
                Err(SseError::StreamTooLarge)
            ));
        }
    }
}

#[test]
fn provider_framing_reuses_split_line_storage_for_large_events() {
    let text = "x".repeat(64 * 1024);
    let wire = format!("data: {text}\n\n");
    let mut source = FixedSource::chunked(wire.as_bytes(), 128);
    let mut reader = SseReader::new(128 * 1024, None);
    let cancel = CancelToken::new();
    assert_eq!(reader.next(&mut source, &cancel).expect("event"), Some(text.as_str()));
    assert!(reader.line.capacity() + reader.data.capacity() < 2 * text.len());
}

#[test]
fn a_line_that_is_not_utf8_fails_the_read() {
    let payload = b"data: \xff\n\n";
    let mut source = FixedSource::chunked(payload, 4);
    let mut reader = SseReader::new(1024, None);
    let cancel = CancelToken::new();
    assert_eq!(reader.next(&mut source, &cancel), Err(SseError::ReadFailed));
}
