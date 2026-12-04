use super::*;

fn parse(payload: &[u8], parser: &mut Parser) -> Result<Vec<Event>, SseError> {
    let mut events = Vec::new();
    parser.feed(payload, &mut events)?;
    parser.finish()?;
    Ok(events)
}

#[test]
fn legacy_sse_parser_preserves_event_data_id_and_bounded_retry() {
    let mut parser = Parser::init(1024, 256, 4);
    let events = parse(
        b"event: message\r\ndata: one\ndata: two\nid: event-7\nretry: 90000\n\n",
        &mut parser,
    )
    .expect("a well-formed stream parses");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind.as_deref(), Some(&b"message"[..]));
    assert_eq!(events[0].data, b"one\ntwo");
    assert_eq!(events[0].id.as_deref(), Some(&b"event-7"[..]));
    assert_eq!(events[0].retry_ms, Some(MAX_RETRY_MS));
}

#[test]
fn legacy_sse_parser_accepts_cr_lf_and_crlf_across_every_chunk_split() {
    let payloads: [&[u8]; 4] = [
        b"event: message\ndata: one\ndata: two\nid: r-event\n\n",
        b"event: message\rdata: one\rdata: two\rid: r-event\r\r",
        b"event: message\r\ndata: one\r\ndata: two\r\nid: r-event\r\n\r\n",
        b"event: message\r\ndata: one\rdata: two\r\nid: r-event\r\r\n",
    ];
    for payload in payloads {
        for split in 0..=payload.len() {
            let mut parser = Parser::init(payload.len(), 128, 1);
            let mut events = Vec::new();
            parser
                .feed(&payload[..split], &mut events)
                .expect("a split delimiter is still one delimiter");
            parser
                .feed(&payload[split..], &mut events)
                .expect("a split delimiter is still one delimiter");
            parser.finish().expect("the stream ended in one piece");

            assert_eq!(events.len(), 1, "split at {split}");
            assert_eq!(events[0].kind.as_deref(), Some(&b"message"[..]));
            assert_eq!(events[0].data, b"one\ntwo");
            assert_eq!(events[0].id.as_deref(), Some(&b"r-event"[..]));
        }
    }
}

#[test]
fn legacy_sse_parser_emits_empty_priming_events() {
    let mut parser = Parser::init(256, 64, 2);
    let events = parse(b"id:\ndata:\n\n", &mut parser).expect("a priming event parses");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, b"");
    assert_eq!(events[0].id.as_deref(), Some(&b""[..]));
}

#[test]
fn legacy_sse_parser_rejects_partial_and_over_limit_streams() {
    let mut partial = Parser::init(64, 32, 1);
    assert_eq!(parse(b"data: unfinished", &mut partial), Err(SseError::BrokenSseStream));

    let mut over_limit = Parser::init(8, 8, 1);
    assert_eq!(
        parse(b"data: too long\n\n", &mut over_limit),
        Err(SseError::ResponseTooLarge)
    );

    let mut too_many = Parser::init(0, 64, 1);
    assert_eq!(
        parse(b"data: one\n\ndata: two\n\n", &mut too_many),
        Err(SseError::TooManySseEvents)
    );

    let mut long_event = Parser::init(0, 4, 0);
    assert_eq!(
        parse(b"data: abcdefgh\n\n", &mut long_event),
        Err(SseError::SseEventTooLarge)
    );
}

#[test]
fn legacy_sse_parser_ignores_comments_unknown_fields_and_unparseable_retries() {
    let mut parser = Parser::init(0, 64, 0);
    let events = parse(
        b": keep-alive\nnonsense\nretry: soon\nfield: value\ndata: kept\n\n",
        &mut parser,
    )
    .expect("ignored lines are not errors");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, b"kept");
    assert_eq!(events[0].retry_ms, None);
    assert_eq!(events[0].kind, None);
}

#[test]
fn legacy_sse_parser_refuses_an_id_carrying_a_null_byte() {
    let mut parser = Parser::init(0, 64, 0);
    let events = parse(b"id: bad\0id\ndata: kept\n\n", &mut parser).expect("a rejected id is not a rejected stream");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, None);
    assert_eq!(events[0].data, b"kept");
}

#[test]
fn legacy_sse_parser_keeps_the_last_event_and_id_of_a_single_event() {
    let mut parser = Parser::init(0, 64, 0);
    let events = parse(
        b"event: first\nevent: second\nid: one\nid: two\ndata: body\n\n",
        &mut parser,
    )
    .expect("repeated fields parse");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind.as_deref(), Some(&b"second"[..]));
    assert_eq!(events[0].id.as_deref(), Some(&b"two"[..]));
}

#[test]
fn legacy_sse_parser_survives_every_corpus_payload_split_in_half() {
    let corpus: [&[u8]; 8] = [
        b"",
        b"\n",
        b"data: {}\n\n",
        b"data: {}\r\r",
        b"event: message\nid: r-event\nretry: 500\ndata: {\"jsonrpc\":\"2.0\"}\n\n",
        b"data: one\r\ndata: two\r\n\r\n",
        b"data: one\r\ndata: two\r\r\n",
        b"\xff\x00\n\n",
    ];
    for payload in corpus {
        let split = payload.len() / 2;
        let mut parser = Parser::init(1024, 256, 16);
        let mut events = Vec::new();
        if parser.feed(&payload[..split], &mut events).is_err() {
            continue;
        }
        if parser.feed(&payload[split..], &mut events).is_err() {
            continue;
        }
        if parser.finish().is_err() {
            continue;
        }
        assert!(events.len() <= 16);
    }
}

#[test]
fn set_max_event_bytes_applies_to_the_rest_of_the_stream() {
    let mut parser = Parser::init(0, 4, 0);
    let mut events = Vec::new();
    parser.set_max_event_bytes(64);
    parser
        .feed(b"data: a longer body\n\n", &mut events)
        .expect("the raised bound applies");

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, b"a longer body");
}
