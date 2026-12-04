use super::*;

#[test]
fn the_version_policy_is_explicit() {
    let cases = [
        (Version::V20251125, "2025-11-25", true, true),
        (Version::V20250618, "2025-06-18", true, false),
        (Version::V20250326, "2025-03-26", false, false),
        (Version::V20241105, "2024-11-05", false, false),
    ];
    assert_eq!(cases.len(), SUPPORTED_VERSIONS.len());
    assert_eq!(SUPPORTED_VERSIONS[0], PREFERRED_VERSION);
    for (index, (version, raw, sends_header, polling_close)) in cases.into_iter().enumerate() {
        assert_eq!(parse_version(raw), Some(version));
        assert_eq!(SUPPORTED_VERSIONS[index], version);
        assert_eq!(version.as_str(), raw);
        assert_eq!(version.sends_protocol_header(), sends_header);
        assert_eq!(version.allows_polling_close(), polling_close);
    }
    assert_eq!(parse_version("2024-10-07"), None);
    assert_eq!(parse_version("2026-07-28"), None);
}

#[test]
fn a_polling_close_is_scoped_to_the_newest_revision() {
    for version in SUPPORTED_VERSIONS {
        assert!(close_is_resumable(version, Some("r-event"), false));
    }
    assert!(close_is_resumable(Version::V20251125, Some(""), true));
    assert!(!close_is_resumable(Version::V20250618, Some(""), true));
    assert!(!close_is_resumable(Version::V20250326, Some(""), true));
    assert!(!close_is_resumable(Version::V20251125, None, false));
}

#[test]
fn initialization_settles_only_on_a_committed_revision() {
    assert_eq!(
        initialized_version(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#),
        Ok(Version::V20250618)
    );
    // The revision that predates the transport is one a server may settle on.
    assert_eq!(
        initialized_version(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#),
        Ok(Version::V20241105)
    );
    assert_eq!(
        initialized_version(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-10-07"}}"#),
        Err(LegacyError::McpUnsupportedProtocolVersion)
    );
    assert_eq!(
        initialized_version(r#"{"jsonrpc":"2.0","id":1}"#),
        Err(LegacyError::McpNoResult)
    );
    assert_eq!(initialized_version("["), Err(LegacyError::McpInvalidJson));
    assert_eq!(
        initialized_version(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"},"error":{"code":-1,"message":"x"}}"#
        ),
        Err(LegacyError::McpInvalidResult)
    );
}

#[test]
fn a_session_id_must_be_one_that_can_be_sent() {
    assert_eq!(validate_session_id("rust-session-123"), Ok(()));
    assert_eq!(validate_session_id(""), Err(LegacyError::InvalidMcpSessionId));
    assert_eq!(
        validate_session_id("contains space"),
        Err(LegacyError::InvalidMcpSessionId)
    );
    assert_eq!(
        validate_session_id("contains\nnewline"),
        Err(LegacyError::InvalidMcpSessionId)
    );
    assert_eq!(
        validate_session_id(&"s".repeat(1025)),
        Err(LegacyError::InvalidMcpSessionId)
    );
}

#[test]
fn an_initialize_refusal_carries_its_challenge() {
    let mut response = OperationResponse {
        authentication_rejected: true,
        www_authenticate: Some("Bearer scope=\"tools.call\"".to_owned()),
        ..OperationResponse::default()
    };
    assert_eq!(
        transfer_initialize_auth_challenge(&mut response),
        Err(LegacyError::McpAuthenticationRequired {
            challenge: Some("Bearer scope=\"tools.call\"".to_owned()),
        })
    );
    assert_eq!(response.www_authenticate, None);
}

#[test]
fn an_answered_request_is_never_mistaken_for_a_question() {
    assert_eq!(
        classify_event(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#, 7, None),
        Ok(EventOutcome::Final)
    );
    assert_eq!(
        classify_event(
            r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}"#,
            7,
            None
        ),
        Ok(EventOutcome::Notification)
    );
    assert_eq!(
        classify_event(r#"{"jsonrpc":"2.0","id":7,"method":"roots/list","params":{}}"#, 7, None),
        Ok(EventOutcome::ServerRequest)
    );
    assert_eq!(classify_event("", 7, None), Ok(EventOutcome::Empty));
}

#[test]
fn an_event_naming_another_request_is_refused() {
    assert_eq!(
        classify_event(r#"{"jsonrpc":"2.0","id":8,"result":{}}"#, 7, None),
        Err(LegacyError::MismatchedResponseId)
    );
    assert_eq!(
        classify_event(r#"{"jsonrpc":"2.0","id":7}"#, 7, None),
        Err(LegacyError::UnsupportedServerRequest)
    );
    assert_eq!(
        classify_event(r#"{"jsonrpc":"1.0","id":7,"result":{}}"#, 7, None),
        Err(LegacyError::InvalidSseEvent)
    );
    assert_eq!(classify_event("not json", 7, None), Err(LegacyError::InvalidSseEvent));
    assert_eq!(
        classify_event(
            r#"{"jsonrpc":"2.0","id":7,"result":{},"error":{"code":-1,"message":"x"}}"#,
            7,
            None
        ),
        Err(LegacyError::InvalidSseEvent),
        "a reply that is both a success and a failure is neither"
    );
}

#[derive(Default)]
struct Recorder {
    progress: Mutex<Vec<f64>>,
    notifications: Mutex<Vec<String>>,
}

impl ProgressSink for Recorder {
    fn report(&self, update: &Progress) {
        self.progress.lock().expect("recorder poisoned").push(update.progress);
    }
}

impl NotificationSink for Recorder {
    fn notify(&self, notification: &Value) {
        self.notifications
            .lock()
            .expect("recorder poisoned")
            .push(notification["method"].as_str().unwrap_or_default().to_owned());
    }
}

#[test]
fn a_progress_report_naming_this_request_reaches_its_sink() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_event(
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":7,"progress":0.5,"total":1}}"#,
            7,
            Some(&recorder)
        ),
        Ok(EventOutcome::Progress)
    );
    assert_eq!(*recorder.progress.lock().expect("recorder poisoned"), [0.5]);

    assert_eq!(
        classify_event(
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":9,"progress":0.5}}"#,
            7,
            Some(&recorder)
        ),
        Ok(EventOutcome::Notification)
    );
    assert_eq!(recorder.progress.lock().expect("recorder poisoned").len(), 1);
}

#[test]
fn a_frame_that_answers_something_is_not_a_notification() {
    let recorder = Recorder::default();
    assert_eq!(
        route_notification(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#, &recorder),
        Ok(())
    );
    assert!(recorder.notifications.lock().expect("recorder poisoned").is_empty());
    assert_eq!(
        route_notification(r#"{"jsonrpc":"2.0","method":"notifications/x"}"#, &recorder),
        Ok(())
    );
    assert_eq!(
        *recorder.notifications.lock().expect("recorder poisoned"),
        ["notifications/x"]
    );
    assert_eq!(
        route_notification(r#"{"jsonrpc":"1.0","method":"x"}"#, &recorder),
        Err(LegacyError::InvalidSseEvent)
    );
    assert_eq!(
        route_notification(r#"{"jsonrpc":"2.0"}"#, &recorder),
        Err(LegacyError::InvalidSseEvent)
    );
}

#[test]
fn a_resumption_header_must_be_one_that_can_be_sent() {
    let control = Control::until(1_000);
    let mut options = OperationOptions::to("https://example.test/mcp", &[], control);
    options.last_event_id = Some("unsafe\u{1}id");
    assert_eq!(
        append_headers(options, false),
        Err(LegacyError::Header(HeaderError::InvalidValue))
    );
}

#[test]
fn the_oldest_revision_is_sent_no_protocol_header() {
    let control = Control::until(1_000);
    let mut options = OperationOptions::to("https://example.test/mcp", &[], control);
    options.version = Some(Version::V20250326);
    options.session_id = Some("rust-session-123");
    let headers = append_headers(options, true).expect("the headers are sendable");
    let names: Vec<&str> = headers.iter().map(|header| header.name.as_str()).collect();
    assert_eq!(names, ["Accept", "MCP-Session-Id"]);
    assert_eq!(headers[0].value, "application/json, text/event-stream");

    options.version = Some(Version::V20250618);
    let headers = append_headers(options, false).expect("the headers are sendable");
    let names: Vec<&str> = headers.iter().map(|header| header.name.as_str()).collect();
    assert_eq!(names, ["Accept", "MCP-Protocol-Version", "MCP-Session-Id"]);
    assert_eq!(headers[0].value, "text/event-stream");
    assert_eq!(headers[1].value, "2025-06-18");
}

#[test]
fn a_header_lookup_ignores_case_and_surrounding_space() {
    let mut headers = BTreeMap::new();
    headers.insert("mcp-session-id".to_owned(), " rust-session-123 \r\n".to_owned());
    assert_eq!(find_header_value(&headers, "MCP-Session-Id"), Some("rust-session-123"));
    assert_eq!(find_header_value(&headers, "absent"), None);
}

#[test]
fn a_gate_moves_the_deadline_the_control_is_measured_against() {
    let gate = DeadlineGate::init(100);
    let control = Control {
        deadline_ms: 5_000,
        deadline_gate: Some(&gate),
        cancellation: CancellationSources::default(),
    };
    assert_eq!(control.current_deadline_ms(), 100);
    assert!(control.expired(150));
    assert!(!control.expired(50));

    let ungated = Control::until(5_000);
    assert_eq!(ungated.current_deadline_ms(), 5_000);
    assert!(!ungated.expired(150));
    assert_eq!(ungated.check(150), Ok(()));
    assert_eq!(ungated.check(5_000), Err(LegacyError::McpRequestTimedOut));
}
