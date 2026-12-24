use super::*;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("the fixture is valid JSON")
}

#[test]
fn resource_content_owns_its_text_blob_annotations_and_metadata() {
    let limits = Limits::default();
    let text = parse(
        r#"{"uri":"git://repo/a","mimeType":"text/plain","text":"hello","annotations":{"audience":["user"],"priority":0.5},"_meta":{"revision":1}}"#,
    );
    assert_eq!(
        parse_resource_content(&text, &limits),
        Ok(ResourceContent {
            uri: "git://repo/a".to_owned(),
            mime_type: Some("text/plain".to_owned()),
            annotations_json: Some(r#"{"audience":["user"],"priority":0.5}"#.to_owned()),
            metadata_json: Some(r#"{"revision":1}"#.to_owned()),
            data: ResourceData::Text("hello".to_owned()),
        })
    );

    let blob = parse(r#"{"uri":"memory://image","blob":"aGVsbG8="}"#);
    assert_eq!(
        parse_resource_content(&blob, &limits),
        Ok(ResourceContent {
            uri: "memory://image".to_owned(),
            mime_type: None,
            annotations_json: None,
            metadata_json: None,
            data: ResourceData::Blob("aGVsbG8=".to_owned()),
        })
    );
}

#[test]
fn a_resource_carries_exactly_one_of_text_and_blob() {
    let limits = Limits::default();
    for json in [
        r#"{"uri":"memory://a"}"#,
        r#"{"uri":"memory://a","text":"hello","blob":"aGVsbG8="}"#,
        r#"{"uri":"memory://a","blob":"not base64!"}"#,
        r#"{"uri":"memory://a","text":42}"#,
        r#"{"uri":"","text":"hello"}"#,
        r#"{"text":"hello"}"#,
        r#"{"uri":"memory://a","text":"hello","_meta":"notes"}"#,
    ] {
        assert_eq!(
            parse_resource_content(&parse(json), &limits),
            Err(Error::InvalidContent),
            "{json}"
        );
    }
}

#[test]
fn json_depth_accepts_the_limit_and_rejects_the_next_level() {
    let below = parse(r#"{"a":{"b":1}}"#);
    assert_eq!(validate_json_depth(&below, 2), Ok(()));
    assert_eq!(validate_json_depth(&below, 1), Err(Error::JsonDepthLimitExceeded));
    assert_eq!(validate_json_depth(&parse("1"), 0), Ok(()));
    assert_eq!(validate_json_depth(&parse("[]"), 0), Ok(()));
    assert_eq!(
        validate_json_depth(&parse("1"), MAX_SUPPORTED_JSON_DEPTH + 1),
        Err(Error::JsonDepthLimitExceeded)
    );
}

#[test]
fn an_envelope_is_read_only_once_it_is_one() {
    let limits = Limits::default();
    assert!(parse_envelope(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#, &limits).is_ok());
    for response in [
        "not json",
        r#"{"id":1,"result":{}}"#,
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{}}"#,
    ] {
        assert_eq!(
            parse_envelope(response, &limits),
            Err(Error::InvalidEnvelope),
            "{response}"
        );
    }
    assert_eq!(
        parse_envelope(
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":{"b":{}}}}"#,
            &Limits {
                max_json_depth: 2,
                ..Limits::default()
            },
        ),
        Err(Error::JsonDepthLimitExceeded)
    );
}

#[test]
fn only_a_complete_result_is_a_result() {
    let done = parse(r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","a":1}}"#);
    assert_eq!(
        complete_result(&done, Protocol::Modern),
        Ok(&parse(r#"{"resultType":"complete","a":1}"#))
    );
    let bare = parse(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert!(complete_result(&bare, Protocol::Legacy).is_ok());
    assert_eq!(
        complete_result(
            &parse(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"no"}}"#),
            Protocol::Modern,
        ),
        Err(Error::ProtocolFailure)
    );
    assert_eq!(
        complete_result(&parse(r#"{"jsonrpc":"2.0","id":1}"#), Protocol::Modern),
        Err(Error::InvalidResult)
    );
    assert_eq!(
        complete_result(&parse(r#"{"result":[]}"#), Protocol::Modern),
        Err(Error::InvalidResult)
    );
    assert_eq!(
        complete_result(&parse(r#"{"result":{"resultType":"partial"}}"#), Protocol::Modern,),
        Err(Error::UnsupportedResultType)
    );
}

#[test]
fn a_listing_is_cached_only_as_long_and_as_widely_as_the_server_said() {
    assert_eq!(
        parse_cache_hints(&parse("{}")),
        Ok(CacheHints {
            ttl_ms: None,
            scope: CacheScope::Private,
        })
    );
    assert_eq!(
        parse_cache_hints(&parse(r#"{"ttlMs":0,"cacheScope":"public"}"#)),
        Ok(CacheHints {
            ttl_ms: Some(0),
            scope: CacheScope::Public,
        })
    );
    assert_eq!(
        parse_cache_hints(&parse(r#"{"ttlMs":-5}"#)),
        Ok(CacheHints {
            ttl_ms: Some(0),
            scope: CacheScope::Private,
        })
    );
    assert_eq!(
        parse_cache_hints(&parse(r#"{"ttlMs":"soon"}"#)),
        Err(Error::InvalidResult)
    );
    assert_eq!(
        parse_cache_hints(&parse(r#"{"cacheScope":"everyone"}"#)),
        Err(Error::InvalidResult)
    );
}

#[test]
fn a_protocol_error_keeps_its_code_message_and_data() {
    let limits = Limits::default();
    assert_eq!(
        parse_protocol_error(
            &parse(r#"{"code":-32042,"message":"open this","data":{"url":"https://a.test"}}"#),
            &limits,
        ),
        Ok(ProtocolError {
            code: -32042,
            message: "open this".to_owned(),
            data_json: Some(r#"{"url":"https://a.test"}"#.to_owned()),
        })
    );
    for json in [
        r#"{"message":"no code"}"#,
        r#"{"code":-1}"#,
        r#"{"code":"-1","message":"a string code"}"#,
        r#"{"code":1.5,"message":"a fractional code"}"#,
        r#"{"code":-1,"message":42}"#,
        "[]",
    ] {
        assert_eq!(
            parse_protocol_error(&parse(json), &limits),
            Err(Error::InvalidEnvelope),
            "{json}"
        );
    }
}

#[test]
fn prompt_content_is_one_of_the_four_shapes_a_prompt_may_carry() {
    let limits = Limits::default();
    for json in [
        r#"{"type":"text","text":""}"#,
        r#"{"type":"image","data":"aGk=","mimeType":"image/png"}"#,
        r#"{"type":"audio","data":"","mimeType":"audio/wav"}"#,
        r#"{"type":"resource_link","uri":"memory://a","name":"a","icons":[{"src":"memory://i","sizes":["16x16"],"theme":"dark"}],"size":12}"#,
        r#"{"type":"resource","resource":{"uri":"memory://a","text":"hi"}}"#,
    ] {
        assert_eq!(validate_prompt_content(&parse(json), &limits), Ok(()), "{json}");
    }
    for json in [
        r#"{"type":"video","data":"aGk="}"#,
        r#"{"type":42}"#,
        r#"{"type":"text"}"#,
        r#"{"type":"image","data":"not base64!","mimeType":"image/png"}"#,
        r#"{"type":"image","data":"aGk="}"#,
        r#"{"type":"resource_link","uri":"memory://a"}"#,
        r#"{"type":"resource_link","uri":"memory://a","name":"a","size":-1}"#,
        r#"{"type":"resource_link","uri":"memory://a","name":"a","icons":[{"theme":"neon"}]}"#,
        r#"{"type":"resource"}"#,
        r#"{"type":"text","text":"hi","annotations":{"audience":["nobody"]}}"#,
        r#"{"type":"text","text":"hi","annotations":{"priority":2}}"#,
        r#"{"type":"text","text":"hi","annotations":[]}"#,
    ] {
        assert_eq!(
            validate_prompt_content(&parse(json), &limits),
            Err(Error::InvalidContent),
            "{json}"
        );
    }
}

#[test]
fn a_body_that_is_too_large_is_refused_rather_than_kept() {
    let limits = Limits {
        max_metadata_bytes: 8,
        ..Limits::default()
    };
    assert_eq!(
        bounded_json_length(&parse(r#"{"a":"bbbbbbbbbb"}"#), limits.max_metadata_bytes, 4),
        Err(Error::MetadataLimitExceeded)
    );
    assert_eq!(
        stringify_value(&parse(r#"{"a":1}"#), limits.max_metadata_bytes, 4),
        Ok(r#"{"a":1}"#.to_owned())
    );
    assert_eq!(
        parse_protocol_error(
            &parse(r#"{"code":-1,"message":"no","data":{"a":"bbbbbbbbbb"}}"#),
            &limits,
        ),
        Err(Error::MetadataLimitExceeded)
    );
}

#[test]
fn round_trip_bounds_follow_from_the_feature_bounds() {
    let limits = Limits::default();
    assert_eq!(
        mrtr_limits(&limits),
        mrtr::Limits {
            max_requests: limits.max_input_requests,
            max_name_bytes: limits.max_name_bytes,
            max_json_bytes: limits.max_metadata_bytes,
            max_string_bytes: limits.max_request_state_bytes,
            max_collection_items: limits.max_content_items,
            max_depth: mrtr::Limits::default().max_depth,
        }
    );
    assert_eq!(
        Error::from(mrtr::Error::MetadataLimitExceeded),
        Error::MetadataLimitExceeded
    );
    assert_eq!(
        Error::from(mrtr::Error::InvalidInputRequired),
        Error::InvalidInputRequired
    );
    assert_eq!(
        Error::from(mrtr::Error::InvalidInputResponses),
        Error::InvalidInputResponses
    );
}
