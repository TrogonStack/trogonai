use super::*;

#[test]
fn codes_are_distinct() {
    let codes = [
        TASK_NOT_FOUND,
        TASK_NOT_CANCELABLE,
        PUSH_NOTIFICATION_NOT_SUPPORTED,
        UNSUPPORTED_OPERATION,
        CONTENT_TYPE_NOT_SUPPORTED,
        INVALID_AGENT_RESPONSE,
        EXTENDED_AGENT_CARD_NOT_CONFIGURED,
        EXTENSION_SUPPORT_REQUIRED,
        VERSION_NOT_SUPPORTED,
        AGENT_UNAVAILABLE,
    ];
    let mut seen = std::collections::HashSet::new();
    for code in codes {
        assert!(seen.insert(code), "duplicate error code {code}");
    }
}

#[test]
fn codes_in_jsonrpc_server_range() {
    // JSON-RPC reserves -32000..-32099 for server errors. All our binding-specific codes
    // should fall in that range. Spec-defined codes are also there per A2A binding rules.
    for code in [
        TASK_NOT_FOUND,
        TASK_NOT_CANCELABLE,
        PUSH_NOTIFICATION_NOT_SUPPORTED,
        UNSUPPORTED_OPERATION,
        CONTENT_TYPE_NOT_SUPPORTED,
        INVALID_AGENT_RESPONSE,
        EXTENDED_AGENT_CARD_NOT_CONFIGURED,
        EXTENSION_SUPPORT_REQUIRED,
        VERSION_NOT_SUPPORTED,
        AGENT_UNAVAILABLE,
    ] {
        assert!((-32099..=-32000).contains(&code), "{code} out of server range");
    }
}

#[test]
fn a2a_errors_carry_an_error_info_detail() {
    assert_eq!(
        jsonrpc_error_data(TASK_NOT_FOUND),
        Some(serde_json::json!([{
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": "TASK_NOT_FOUND",
            "domain": "a2a-protocol.org",
        }]))
    );
    assert_eq!(
        error_info(EXTENDED_AGENT_CARD_NOT_CONFIGURED).unwrap()["reason"],
        "EXTENDED_AGENT_CARD_NOT_CONFIGURED"
    );
    assert_eq!(
        error_info(VERSION_NOT_SUPPORTED).unwrap()["reason"],
        "VERSION_NOT_SUPPORTED"
    );
}

#[test]
fn binding_and_jsonrpc_errors_carry_no_error_info() {
    assert_eq!(jsonrpc_error_data(AGENT_UNAVAILABLE), None);
    assert_eq!(jsonrpc_error_data(-32602), None);
    assert_eq!(jsonrpc_error_data(-32000), None);
}
