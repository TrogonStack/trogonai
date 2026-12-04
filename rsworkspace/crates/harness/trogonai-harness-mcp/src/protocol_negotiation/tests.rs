use super::*;
use LegacyInitializeObservation as Observation;
use LegacyInitializeTransition as Transition;
use LegacyStdioVersion::{V20241105, V20250326, V20250618, V20251125};

fn parsed(json: &str) -> Value {
    serde_json::from_str(json).expect("valid JSON")
}

#[test]
fn legacy_initialization_transitions_are_bounded_and_monotonic() {
    let cases = [
        (
            V20251125,
            Observation::Accepted(V20251125),
            Transition::Accept(V20251125),
        ),
        (
            V20251125,
            Observation::Accepted(V20241105),
            Transition::Accept(V20241105),
        ),
        (
            V20250618,
            Observation::Accepted(V20251125),
            Transition::Accept(V20251125),
        ),
        (V20251125, Observation::ConnectionClosed, Transition::Retry(V20250618)),
        (V20250618, Observation::ConnectionClosed, Transition::Retry(V20250326)),
        (V20250326, Observation::ConnectionClosed, Transition::Retry(V20241105)),
        (V20241105, Observation::ConnectionClosed, Transition::Fail),
        (V20251125, Observation::Unsupported(None), Transition::Retry(V20250618)),
        (V20250618, Observation::Unsupported(None), Transition::Retry(V20250326)),
        (V20250326, Observation::Unsupported(None), Transition::Retry(V20241105)),
        (V20241105, Observation::Unsupported(None), Transition::Fail),
        (
            V20251125,
            Observation::Unsupported(Some(V20241105)),
            Transition::Retry(V20241105),
        ),
        (V20251125, Observation::Unsupported(Some(V20251125)), Transition::Fail),
        (V20250618, Observation::Unsupported(Some(V20251125)), Transition::Fail),
        (
            V20250326,
            Observation::Accepted(V20250326),
            Transition::Accept(V20250326),
        ),
    ];
    for (offered, observation, expected) in cases {
        assert_eq!(
            decide_legacy_initialize_transition(offered, observation),
            expected,
            "{offered:?} {observation:?}"
        );
    }
}

#[test]
fn method_not_found_discovery_begins_fallback_at_the_newest_legacy_version() {
    let response = parsed(r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32601,"message":"Method not found"}}"#);
    assert_eq!(
        classify_discovery_response(&response),
        Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125))
    );
}

#[test]
fn ordinary_well_formed_discovery_errors_begin_legacy_fallback_independent_of_code() {
    for text in [
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32602,"message":"Invalid params"}}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32000,"message":"Server not initialized"}}"#,
    ] {
        let response = parsed(text);
        assert_eq!(
            classify_discovery_response(&response),
            Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125)),
            "{text}"
        );
    }
}

#[test]
fn recognized_modern_discovery_errors_never_downgrade() {
    for text in [
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32021,"message":"Missing required client capability","data":{"capability":"roots"}}}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"],"requested":"2026-07-28"}}}"#,
    ] {
        let response = parsed(text);
        assert!(
            matches!(
                classify_discovery_response(&response),
                Ok(DiscoveryOutcome::ModernProtocolError(_))
            ),
            "{text}"
        );
    }
}

#[test]
fn http_discovery_accepts_stock_sdk_null_id_errors_as_legacy_fallback() {
    for text in [
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Server not initialized"}}"#,
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Bad Request: Unsupported protocol version"}}"#,
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32601,"message":"Method not found"}}"#,
    ] {
        let response = parsed(text);
        assert_eq!(
            classify_http_discovery_response(&response),
            Ok(HttpDiscoveryOutcome::LegacyFallback),
            "{text}"
        );
    }
}

#[test]
fn http_discovery_retries_modern_only_when_the_server_explicitly_supports_it() {
    let response = parsed(
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"],"requested":"2026-07-28"}}}"#,
    );
    assert_eq!(
        classify_http_discovery_response(&response),
        Ok(HttpDiscoveryOutcome::RetryModern)
    );
}

#[test]
fn discovery_selects_the_newest_legacy_version_independent_of_server_ordering() {
    for text in [
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2024-11-05","2025-06-18","2025-11-25"],"capabilities":{}}}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2025-11-25","2025-06-18","2024-11-05"],"capabilities":{}}}"#,
    ] {
        let response = parsed(text);
        assert_eq!(
            classify_discovery_response(&response),
            Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125)),
            "{text}"
        );
    }
}

#[test]
fn discovery_prefers_modern_wherever_it_appears_in_the_list() {
    let response = parsed(
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2025-11-25","2026-07-28"],"capabilities":{}}}"#,
    );
    assert_eq!(classify_discovery_response(&response), Ok(DiscoveryOutcome::Modern));
}

#[test]
fn discovery_reports_unsupported_when_nothing_on_offer_is_speakable() {
    let response = parsed(
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["1999-01-01"],"capabilities":{}}}"#,
    );
    assert_eq!(
        classify_discovery_response(&response),
        Ok(DiscoveryOutcome::Unsupported)
    );
}

#[test]
fn a_modern_result_has_to_declare_itself_complete() {
    let partial = parsed(
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"partial","supportedVersions":[],"capabilities":{}}}"#,
    );
    assert_eq!(
        classify_response_payload(&partial, Protocol::Modern),
        Err(NegotiationError::UnsupportedResultType)
    );
    let untyped = parsed(r#"{"jsonrpc":"2.0","id":0,"result":{}}"#);
    assert_eq!(
        classify_response_payload(&untyped, Protocol::Modern),
        Err(NegotiationError::MissingResultType)
    );
    assert!(matches!(
        classify_response_payload(&untyped, Protocol::Legacy),
        Ok(ResponsePayload::Complete(_))
    ));
}

#[test]
fn a_discover_result_that_is_not_complete_or_lists_no_versions_is_a_legacy_answer() {
    for text in [
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"bogus","supportedVersions":["2026-07-28"],"capabilities":{}}}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":7,"supportedVersions":["2026-07-28"],"capabilities":{}}}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"input_required","supportedVersions":["2026-07-28"],"capabilities":{}}}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete"}}"#,
    ] {
        assert_eq!(
            classify_discovery_response(&parsed(text)),
            Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125)),
            "{text}"
        );
    }
}

#[test]
fn a_discover_result_without_a_result_type_counts_as_complete() {
    let response =
        parsed(r#"{"jsonrpc":"2.0","id":0,"result":{"supportedVersions":["2026-07-28"],"capabilities":{}}}"#);
    assert_eq!(classify_discovery_response(&response), Ok(DiscoveryOutcome::Modern));
}

#[test]
fn a_frame_that_is_not_a_response_is_refused_before_anything_else() {
    for text in [
        r#"{"jsonrpc":"1.0","id":0,"result":{}}"#,
        r#"{"id":0,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":0}"#,
        r#"{"jsonrpc":"2.0","id":0,"result":{},"error":{"code":-1,"message":"no"}}"#,
    ] {
        let response = parsed(text);
        assert_eq!(
            classify_response_payload(&response, Protocol::Legacy),
            Err(NegotiationError::InvalidJson),
            "{text}"
        );
    }
    let array = parsed("[]");
    assert_eq!(classify_discovery_response(&array), Err(NegotiationError::InvalidJson));
    assert_eq!(
        classify_http_discovery_response(&array),
        Err(NegotiationError::InvalidJson)
    );
}

#[test]
fn a_malformed_error_member_is_not_a_downgrade_signal() {
    for text in [
        r#"{"jsonrpc":"2.0","id":0,"error":"nope"}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"message":"no code"}}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-1}}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-1.5,"message":"fractional"}}"#,
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-1,"message":7}}"#,
    ] {
        let response = parsed(text);
        assert_eq!(
            classify_discovery_response(&response),
            Err(NegotiationError::InvalidProtocolError),
            "{text}"
        );
    }
}

#[test]
fn a_version_list_is_only_read_when_it_answers_the_version_that_was_asked() {
    let response = parsed(
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2025-11-25"],"requested":"2025-06-18"}}}"#,
    );
    let ResponsePayload::ProtocolError(protocol_error) =
        classify_response_payload(&response, Protocol::Modern).expect("a protocol error")
    else {
        panic!("expected a protocol error")
    };
    assert_eq!(select_legacy_stdio_version(&protocol_error), None);
    assert_eq!(
        select_legacy_stdio_version_for_request(&protocol_error, "2025-06-18"),
        Some(LegacyStdioVersion::V20251125)
    );
}

#[test]
fn a_version_list_with_a_non_string_in_it_is_not_read_at_all() {
    let response = parsed(
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2025-11-25",7],"requested":"2026-07-28"}}}"#,
    );
    let ResponsePayload::ProtocolError(protocol_error) =
        classify_response_payload(&response, Protocol::Modern).expect("a protocol error")
    else {
        panic!("expected a protocol error")
    };
    assert_eq!(select_legacy_stdio_version(&protocol_error), None);
}

#[test]
fn legacy_initialization_reads_the_version_the_server_settled_on() {
    let accepted = parsed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&accepted, LegacyStdioVersion::V20251125),
        Ok(LegacyInitializeObservation::Accepted(LegacyStdioVersion::V20241105))
    );

    let unknown = parsed(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"1999-01-01"}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&unknown, LegacyStdioVersion::V20251125),
        Err(NegotiationError::UnsupportedProtocolVersion)
    );

    let silent = parsed(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&silent, LegacyStdioVersion::V20251125),
        Err(NegotiationError::UnsupportedProtocolVersion)
    );
}

#[test]
fn legacy_initialization_treats_invalid_params_as_a_version_refusal() {
    let refused = parsed(
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Invalid params","data":{"supported":["2024-11-05"],"requested":"2025-11-25"}}}"#,
    );
    assert_eq!(
        classify_legacy_initialize_response(&refused, LegacyStdioVersion::V20251125),
        Ok(LegacyInitializeObservation::Unsupported(Some(
            LegacyStdioVersion::V20241105
        )))
    );

    let bare = parsed(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Invalid params"}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&bare, LegacyStdioVersion::V20251125),
        Err(NegotiationError::InitFailed)
    );

    let unsupported =
        parsed(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"Unsupported protocol version"}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&unsupported, LegacyStdioVersion::V20251125),
        Ok(LegacyInitializeObservation::Unsupported(None))
    );

    let other = parsed(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"nope"}}"#);
    assert_eq!(
        classify_legacy_initialize_response(&other, LegacyStdioVersion::V20251125),
        Err(NegotiationError::InitFailed)
    );
}

#[test]
fn every_legacy_revision_names_itself_and_its_elicitation_wire() {
    for version in [
        LegacyStdioVersion::V20251125,
        LegacyStdioVersion::V20250618,
        LegacyStdioVersion::V20250326,
        LegacyStdioVersion::V20241105,
    ] {
        assert_eq!(LegacyStdioVersion::parse(version.string()), Some(version));
    }
    assert_eq!(LegacyStdioVersion::V20251125.wire(), Some(Wire::LegacyMcp202511));
    assert_eq!(LegacyStdioVersion::V20250618.wire(), Some(Wire::LegacyMcp202506));
    assert_eq!(LegacyStdioVersion::V20250326.wire(), None);
    assert_eq!(LegacyStdioVersion::V20241105.wire(), None);
    assert_eq!(
        LegacyStdioVersion::V20250618.older(),
        Some(LegacyStdioVersion::V20250326)
    );
    assert_eq!(
        LegacyStdioVersion::V20250326.older(),
        Some(LegacyStdioVersion::V20241105)
    );
    assert_eq!(LegacyStdioVersion::parse(MODERN_PROTOCOL_VERSION), None);
}

#[test]
fn mcp_uses_initialization_unless_newer_discovery_is_explicitly_enabled() {
    assert_eq!(startup_mode(&[], None), Ok(Protocol::Legacy));
    assert_eq!(startup_mode(&[], Some(MODERN_PROTOCOL_VERSION)), Ok(Protocol::Modern));
    assert_eq!(
        startup_mode(
            &[contract::EnvVar {
                key: PROTOCOL_VERSION_ENVIRONMENT.to_owned(),
                value: LEGACY_2025_11_PROTOCOL_VERSION.to_owned(),
            }],
            Some(MODERN_PROTOCOL_VERSION),
        ),
        Ok(Protocol::Legacy)
    );
    assert_eq!(
        startup_mode(&[], Some("unknown")),
        Err(NegotiationError::UnsupportedProtocolVersion)
    );
}
