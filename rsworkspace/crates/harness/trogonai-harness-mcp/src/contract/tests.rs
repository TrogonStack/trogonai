use super::*;
use std::cell::Cell;

struct RecordingSink {
    prepared: Cell<usize>,
    dispatched: Cell<usize>,
}

impl ServerRequestSink for RecordingSink {
    type Error = InvalidEnvelopeError;

    fn dispatch(&self, frame: &str) -> Result<(), Self::Error> {
        assert!(!frame.is_empty());
        self.dispatched.set(self.dispatched.get() + 1);
        Ok(())
    }
}

struct PreparingSink {
    prepared: Cell<usize>,
}

impl ServerRequestSink for PreparingSink {
    type Error = InvalidEnvelopeError;

    fn prepare(&self, _frame: &str) -> Result<(), Self::Error> {
        self.prepared.set(self.prepared.get() + 1);
        Ok(())
    }

    fn dispatch(&self, _frame: &str) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn a_sink_with_nothing_to_ready_still_takes_every_frame() {
    let sink = RecordingSink {
        prepared: Cell::new(0),
        dispatched: Cell::new(0),
    };
    assert_eq!(sink.prepare(r#"{"method":"elicitation/create"}"#), Ok(()));
    assert_eq!(sink.dispatch(r#"{"method":"elicitation/create"}"#), Ok(()));
    assert_eq!(sink.prepared.get(), 0);
    assert_eq!(sink.dispatched.get(), 1);

    let preparing = PreparingSink { prepared: Cell::new(0) };
    assert_eq!(preparing.prepare("{}"), Ok(()));
    assert_eq!(preparing.prepared.get(), 1);
}

struct RefusingObserver;

impl ResponseObserver for RefusingObserver {
    type Error = InvalidEnvelopeError;

    fn observe(&self, _response: &Value) -> Result<(), Self::Error> {
        Err(InvalidEnvelopeError)
    }
}

#[test]
fn an_observer_that_refuses_a_response_says_so() {
    assert_eq!(RefusingObserver.observe(&Value::Null), Err(InvalidEnvelopeError));
}

struct BrokenProfile;

#[async_trait]
impl ProfileConfigInspector for BrokenProfile {
    async fn inspect(&self, _home: Option<&str>) -> ProfileConfigDiagnostic {
        ProfileConfigDiagnostic::Failed(ProfileConfigError::new("InvalidJson"))
    }
}

#[test]
fn a_profile_nobody_looked_at_reports_nothing_and_a_broken_one_names_itself() {
    assert_eq!(ProfileConfigDiagnostic::default(), ProfileConfigDiagnostic::Clear);
    let ProfileConfigDiagnostic::Failed(failure) = futures_executor::block_on(BrokenProfile.inspect(None)) else {
        panic!("a broken profile reports its failure");
    };
    assert_eq!(failure.name(), "InvalidJson");
    assert_eq!(failure.to_string(), "InvalidJson");
}

#[test]
fn a_server_nobody_configured_carries_the_default_timeouts() {
    let config = ServerConfig::named("docs");
    assert_eq!(config.startup_timeout_ms, DEFAULT_STARTUP_TIMEOUT_MS);
    assert_eq!(config.operation_timeout_ms, DEFAULT_OPERATION_TIMEOUT_MS);
    assert_eq!(config.restart_limit, DEFAULT_RESTART_LIMIT);
    assert!(config.enabled);
    assert!(!config.required);
    assert_eq!(config.transport, McpTransport::Stdio);
}

#[test]
fn only_the_active_transport_target_is_reachable() {
    let stdio = ServerConfig {
        command: Some("node".to_owned()),
        ..ServerConfig::named("stdio")
    };
    assert_eq!(stdio.stdio_command(), Ok("node"));
    assert_eq!(stdio.remote_url(), Err(InvalidServerConfigError));

    let remote = ServerConfig {
        transport: McpTransport::Http,
        url: Some("https://example.test/mcp".to_owned()),
        ..ServerConfig::named("remote")
    };
    assert_eq!(remote.remote_url(), Ok("https://example.test/mcp"));
    assert_eq!(remote.stdio_command(), Err(InvalidServerConfigError));
}

#[test]
fn a_missing_or_empty_target_is_no_target_at_all() {
    assert_eq!(
        ServerConfig::named("missing").stdio_command(),
        Err(InvalidServerConfigError)
    );
    let empty_remote = ServerConfig {
        transport: McpTransport::Sse,
        url: Some(String::new()),
        ..ServerConfig::named("empty")
    };
    assert_eq!(empty_remote.remote_url(), Err(InvalidServerConfigError));
    let empty_stdio = ServerConfig {
        command: Some(String::new()),
        ..ServerConfig::named("empty")
    };
    assert_eq!(empty_stdio.stdio_command(), Err(InvalidServerConfigError));
}

#[test]
fn a_configuration_source_admits_only_its_product_scope() {
    let sources = [ConfigSource::Profile, ConfigSource::Acp, ConfigSource::Workspace];
    let scopes = [ConfigScope::Profile, ConfigScope::AcpSession, ConfigScope::Workspace];
    for source in sources {
        for scope in scopes {
            let expected = match source {
                ConfigSource::Profile => matches!(scope, ConfigScope::Profile),
                ConfigSource::Acp => matches!(scope, ConfigScope::AcpSession),
                ConfigSource::Workspace => matches!(scope, ConfigScope::Workspace),
            };
            assert_eq!(source_allows_scope(source, scope), expected, "{source:?} / {scope:?}");
        }
    }
}

#[test]
fn workspace_admission_is_present_exactly_for_workspace_source() {
    let sources = [ConfigSource::Profile, ConfigSource::Acp, ConfigSource::Workspace];
    let admissions = [
        None,
        Some(WorkspaceAdmission::Pending),
        Some(WorkspaceAdmission::Approved),
        Some(WorkspaceAdmission::Rejected),
    ];
    for source in sources {
        for admission in admissions {
            let expected = if matches!(source, ConfigSource::Workspace) {
                admission.is_some()
            } else {
                admission.is_none()
            };
            assert_eq!(
                source_allows_workspace_admission(source, admission),
                expected,
                "{source:?} / {admission:?}"
            );
        }
    }
}

#[test]
fn a_profile_config_warning_owns_a_bounded_key() {
    let warning = ProfileConfigWarning::new(ProfileConfigWarningCause::SuspiciousServerKey, Some("MCP-Servers"), 2);
    assert_eq!(warning.key(), Some("MCP-Servers"));
    assert_eq!(warning.additional_matches, 2);

    let long = "x".repeat(MAX_PROFILE_CONFIG_WARNING_KEY_BYTES + 16);
    let truncated = ProfileConfigWarning::new(ProfileConfigWarningCause::SuspiciousServerKey, Some(&long), 0);
    assert_eq!(
        truncated.key().map(str::len),
        Some(MAX_PROFILE_CONFIG_WARNING_KEY_BYTES)
    );
    assert_eq!(
        ProfileConfigWarning::new(ProfileConfigWarningCause::SuspiciousKeyScanIndeterminate, None, 0,).key(),
        None
    );
}

#[test]
fn the_default_startup_timeout_allows_thirty_second_cold_starts() {
    assert_eq!(DEFAULT_STARTUP_TIMEOUT_MS, 30_000);
}

#[test]
fn a_response_envelope_needs_version_two_and_exactly_one_payload_member() {
    let cases = [
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":null}", true),
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":null}", true),
        ("{\"id\":1,\"result\":null}", false),
        ("{\"jsonrpc\":\"1.0\",\"id\":1,\"result\":null}", false),
        ("{\"jsonrpc\":2.0,\"id\":1,\"result\":null}", false),
        ("{\"jsonrpc\":\"2.0\",\"id\":1}", false),
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":null,\"error\":null}", false),
        ("[]", false),
    ];
    for (json, valid) in cases {
        let value: Value = serde_json::from_str(json).expect("the fixture is valid JSON");
        assert_eq!(validate_jsonrpc_response_envelope(&value).is_ok(), valid, "{json}");
    }
}

struct CountingGuard {
    acquisitions: Cell<usize>,
    releases: Cell<usize>,
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &CountingGuard {
    type Error = ();

    async fn acquire(&self) -> Result<(), Self::Error> {
        self.acquisitions.set(self.acquisitions.get() + 1);
        Ok(())
    }

    fn release(&self) {
        self.releases.set(self.releases.get() + 1);
    }
}

#[test]
fn a_precommit_acquires_and_releases_exactly_once() {
    let guard = CountingGuard {
        acquisitions: Cell::new(0),
        releases: Cell::new(0),
    };
    let mut precommit = TransportPrecommit::new(&guard);
    futures_executor::block_on(precommit.acquire()).expect("the guard is available");
    futures_executor::block_on(precommit.acquire()).expect("the guard is available");
    assert!(precommit.is_acquired());
    precommit.release();
    precommit.release();
    assert!(!precommit.is_acquired());
    assert_eq!(guard.acquisitions.get(), 1);
    assert_eq!(guard.releases.get(), 1);
}

struct RefusingGuard;

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for RefusingGuard {
    type Error = &'static str;

    async fn acquire(&self) -> Result<(), Self::Error> {
        Err("closed")
    }

    fn release(&self) {
        unreachable!("a guard that was never taken is never given back");
    }
}

#[test]
fn a_refused_precommit_holds_nothing_to_give_back() {
    let mut precommit = TransportPrecommit::new(RefusingGuard);
    assert_eq!(futures_executor::block_on(precommit.acquire()), Err("closed"));
    assert!(!precommit.is_acquired());
    precommit.release();
}
