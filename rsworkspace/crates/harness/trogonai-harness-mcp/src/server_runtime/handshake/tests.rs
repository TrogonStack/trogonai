use super::*;
use crate::server_runtime::catalog::McpServerConfig;

fn response(body: &str) -> Value {
    serde_json::from_str(body).expect("a well-formed test response")
}

#[test]
fn a_frame_may_be_larger_than_the_result_it_carries() {
    assert!(response_frame_cap(1024) > 1024);
    assert_eq!(response_frame_cap(usize::MAX), usize::MAX);
}

#[test]
fn a_server_that_announced_nothing_can_do_nothing() {
    let announced = parse_server_capabilities_from_response(
        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#,
    )
    .expect("a readable answer");
    assert_eq!(announced, NegotiatedCapabilities::default());
}

#[test]
fn a_server_that_refused_is_not_a_server_that_can_do_nothing() {
    let announced =
        parse_server_capabilities_from_response(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no"}}"#)
            .expect("an error is still a readable answer");
    assert_eq!(announced, NegotiatedCapabilities::default());
}

#[test]
fn every_feature_a_server_announces_is_read_back() {
    let announced = parse_server_capabilities_from_response(
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{
                "tools":{"listChanged":true},
                "resources":{"listChanged":true,"subscribe":true},
                "prompts":{"listChanged":true},
                "completions":{}
            }}}"#,
    )
    .expect("a readable answer");
    assert!(announced.tools_list_changed);
    assert!(announced.features.resources);
    assert!(announced.features.resources_list_changed);
    assert!(announced.features.resources_subscribe);
    assert!(announced.features.prompts);
    assert!(announced.features.prompts_list_changed);
    assert!(announced.features.completion);
}

#[test]
fn a_feature_is_offered_even_when_it_announces_nothing_about_itself() {
    let announced = parse_server_capabilities_from_response(
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"resources":{},"prompts":{}}}}"#,
    )
    .expect("a readable answer");
    assert!(announced.features.resources);
    assert!(!announced.features.resources_list_changed);
    assert!(!announced.features.resources_subscribe);
    assert!(announced.features.prompts);
    assert!(!announced.features.prompts_list_changed);
}

#[test]
fn a_capability_that_is_the_wrong_shape_is_an_unreadable_answer() {
    for body in [
        r#"{"jsonrpc":"2.0","id":1,"result":[]}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":true}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":[]}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{"listChanged":"yes"}}}}"#,
    ] {
        assert_eq!(
            parse_server_capabilities_from_response(body),
            Err(HandshakeError::InvalidResult),
            "{body}"
        );
    }
}

#[test]
fn an_answer_that_is_not_json_is_told_apart_from_one_that_is_not_a_response() {
    assert_eq!(
        parse_server_capabilities_from_response("not json"),
        Err(HandshakeError::InvalidJson)
    );
    assert_eq!(
        parse_server_capabilities_from_response(r#"{"id":1,"result":{}}"#),
        Err(HandshakeError::InvalidEnvelope)
    );
}

#[test]
fn a_server_says_what_it_is_called_or_keeps_its_peace() {
    let named =
        parse_server_identity(r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"docs","version":"1.2.3"}}}"#)
            .expect("a readable answer");
    assert_eq!(
        named,
        Some(ServerIdentity {
            name: "docs".to_owned(),
            version: "1.2.3".to_owned(),
        })
    );

    for body in [
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"docs"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"version":"1.2.3"}}}"#,
    ] {
        assert_eq!(parse_server_identity(body), Ok(None), "{body}");
    }
}

#[test]
fn a_modern_answer_may_name_itself_under_meta_instead_of_server_info() {
    let named = parse_server_identity(
            r#"{"jsonrpc":"2.0","id":1,"result":{"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"docs","version":"1.2.3"}}}}"#,
        )
        .expect("a readable answer");
    assert_eq!(
        named,
        Some(ServerIdentity {
            name: "docs".to_owned(),
            version: "1.2.3".to_owned(),
        })
    );
}

#[test]
fn a_name_that_is_not_a_name_is_an_unreadable_answer() {
    for body in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":[]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":7,"version":"1"}}}"#,
    ] {
        assert_eq!(
            parse_server_identity(body),
            Err(HandshakeError::InvalidResult),
            "{body}"
        );
    }
}

#[test]
fn instructions_are_sanitized_and_trimmed_before_they_are_kept() {
    let body = response(
        r#"{"jsonrpc":"2.0","id":1,"result":{"instructions":"Use this server only for GitHub issue workflows. TOKEN=github_pat_1234567890abcdef"}}"#,
    );
    let kept = parse_server_instructions(&body, Protocol::Legacy)
        .expect("a readable answer")
        .expect("instructions worth keeping");
    assert!(kept.contains("GitHub issue workflows"));
    assert!(kept.contains("github_pat_1234567890abcdef"));
    assert!(!kept.contains("[redacted]"));
}

#[test]
fn instructions_that_are_nothing_once_cleared_are_no_instructions_at_all() {
    for body in [
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"instructions":7}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"instructions":"   \n  "}}"#,
    ] {
        assert_eq!(
            parse_server_instructions(&response(body), Protocol::Legacy),
            Ok(None),
            "{body}"
        );
    }
}

#[test]
fn a_server_that_refused_gives_back_the_refusal_rather_than_a_rendering_of_it() {
    let body = response(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no"}}"#);
    let refused = parse_server_instructions(&body, Protocol::Legacy).expect_err("a refusal is not instructions");
    match refused {
        InstructionsError::Refused(error) => {
            assert_eq!(error.code, -32000);
            assert_eq!(error.message, "no");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}
fn server_speaking(version: &str) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.connection.negotiated_protocol_version = version.to_owned();
    server
}

#[test]
fn the_revision_a_server_settled_on_decides_how_it_may_ask() {
    assert_eq!(
        legacy_wire_for_server(&server_speaking(LEGACY_2025_11_PROTOCOL_VERSION)),
        Some(Wire::LegacyMcp202511)
    );
    assert_eq!(
        legacy_wire_for_server(&server_speaking(LEGACY_2025_06_PROTOCOL_VERSION)),
        Some(Wire::LegacyMcp202506)
    );
}

#[test]
fn a_server_on_no_legacy_revision_asks_over_no_legacy_wire() {
    assert_eq!(legacy_wire_for_server(&server_speaking("")), None);
    assert_eq!(legacy_wire_for_server(&server_speaking("2024-11-05")), None);
    assert_eq!(
        legacy_wire_for_server(&server_speaking(crate::protocol_negotiation::MODERN_PROTOCOL_VERSION)),
        None
    );
}

#[test]
fn a_revision_older_than_elicitation_has_no_wire_to_ask_over() {
    assert_eq!(
        legacy_wire_for_http_version(LegacyHttpVersion::V20251125),
        Some(Wire::LegacyMcp202511)
    );
    assert_eq!(
        legacy_wire_for_http_version(LegacyHttpVersion::V20250618),
        Some(Wire::LegacyMcp202506)
    );
    assert_eq!(legacy_wire_for_http_version(LegacyHttpVersion::V20250326), None);
    assert_eq!(legacy_wire_for_http_version(LegacyHttpVersion::V20241105), None);
}
