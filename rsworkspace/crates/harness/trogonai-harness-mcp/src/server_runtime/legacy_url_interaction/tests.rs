use std::cell::RefCell;

use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::elicitation::Operation;
use crate::feature_cache::SnapshotMetadata;
use crate::feature_cache::{CacheKeyInput, CacheScope, Capability, Freshness, build_cache_key};
use crate::operation_control::OperationControl;
use crate::runtime::ContinuationTerminal;
use crate::server_runtime::catalog::{McpServerConfig, McpTool};

const SLICE: Duration = Duration::from_millis(20);

const URL_REQUESTS_JSON: &str = concat!(
    r#"{"r-url":{"method":"elicitation/create","params":{"mode":"url","#,
    r#""message":"Sign in","url":"https://example.test/one","#,
    r#""elicitationId":"r-url"}}}"#,
);

fn requests() -> Vec<InputRequest> {
    mrtr::parse_request_json_for_wire(URL_REQUESTS_JSON, Wire::LegacyMcp202511, &mrtr::Limits::default())
        .expect("the fixture is one url elicitation")
}

fn metadata() -> SnapshotMetadata {
    SnapshotMetadata {
        key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: "2025-11-25",
            capability: Capability::ToolsList,
            normalized_arguments: "{}",
            scope: CacheScope::Public,
            auth_identity: [3_u8; 32],
        }),
        connection_generation: 7,
        catalog_generation: 9,
        fetched_at_ms: 0,
        expires_at_ms: 0,
        scope: CacheScope::Public,
        freshness: Freshness::default(),
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0_u8; 32],
        subscription: None,
    }
}

fn tool() -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "search".to_owned(),
        prefixed_name: "mcp_docs_search".to_owned(),
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: String::new(),
        server_instructions: None,
    }
}

fn server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.state = crate::server_runtime::catalog::ServerState::Ready;
    server.connection.negotiated_protocol_version = "2025-11-25".to_owned();
    server.connection.tool_catalog.tools = vec![tool()];
    server.connection.tool_catalog.metadata = Some(metadata());
    server.connection.tool_catalog.available = true;
    server.connection_generation = 7;
    server.catalog_generation = 9;
    server.auth_generation = 3;
    server
}

fn snapshot(server: &McpServer) -> ToolCallSnapshot {
    let tool = tool();
    ToolCallSnapshot {
        server_name: tool.server_name,
        original_name: tool.original_name,
        prefixed_name: tool.prefixed_name,
        input_schema_json: tool.input_schema_json,
        output_schema_json: tool.output_schema_json,
        cache_key: server.connection.tool_catalog.metadata.expect("a stamped catalog").key,
        connection_generation: server.connection_generation,
        catalog_generation: server.catalog_generation,
        stdio_generation: None,
    }
}

fn origin() -> InputOrigin<'static> {
    InputOrigin {
        wire: Wire::LegacyMcp202511,
        server_name: "docs",
        operation: Operation::ToolsCall("search"),
        runtime_generation: 5,
        connection_generation: 7,
        client_generation: 7,
        catalog_generation: 9,
        request_generation: 1,
        auth_generation: 3,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

fn status() -> RuntimeStatus {
    RuntimeStatus {
        discovering: false,
        retiring: false,
        legacy_url_generation: 5,
    }
}

/// Answers every question with a fixed script, remembering what it was asked.
struct ScriptedResponder {
    answers: RefCell<Vec<String>>,
    manual: bool,
    asked: RefCell<Vec<LegacyUrlPhase>>,
}

impl ScriptedResponder {
    fn new(answers: &[&str], manual: bool) -> Self {
        Self {
            answers: RefCell::new(answers.iter().map(|answer| (*answer).to_owned()).collect()),
            manual,
            asked: RefCell::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl InputResponder for ScriptedResponder {
    fn legacy_url_manual_completion(&self) -> bool {
        self.manual
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, request: &InputRequired) -> Result<String, RuntimeError> {
        self.asked.borrow_mut().push(request.legacy_url_phase);
        let mut answers = self.answers.borrow_mut();
        if answers.is_empty() {
            return Err(RuntimeError::Failed {
                message: "nothing scripted".to_owned(),
            });
        }
        Ok(answers.remove(0))
    }

    fn continuation_terminal(&self, _origin: &InputOrigin<'_>, _terminal: ContinuationTerminal) {}
}

/// A runtime that gives a fixed answer and counts how often it was polled.
struct ScriptedHost {
    current: bool,
    slices: RefCell<usize>,
    ticking: Option<FixedClock>,
}

impl ScriptedHost {
    fn new(current: bool) -> Self {
        Self {
            current,
            slices: RefCell::new(0),
            ticking: None,
        }
    }

    fn ticking(clock: FixedClock) -> Self {
        Self {
            current: true,
            slices: RefCell::new(0),
            ticking: Some(clock),
        }
    }
}

impl LegacyUrlHost for ScriptedHost {
    fn binding_is_current(&self, _binding: &Binding<'_>, _guard: &CatalogGuard<'_>) -> bool {
        self.current
    }

    fn wait_slice(&self) {
        *self.slices.borrow_mut() += 1;
        if let Some(clock) = self.ticking.as_ref() {
            clock.advance(SLICE);
        }
    }
}

struct Fixture {
    registry: LegacyUrlRegistry,
    clock: FixedClock,
}

impl Fixture {
    fn new() -> Self {
        Self {
            registry: LegacyUrlRegistry::new(),
            clock: FixedClock::new(),
        }
    }
}

fn interaction<'call>(
    requests: &'call [InputRequest],
    responder: &'call dyn InputResponder,
    server: &'call McpServer,
    guard: &'call ToolCallSnapshot,
) -> Interaction<'call> {
    Interaction {
        origin: origin(),
        requests,
        requests_json: URL_REQUESTS_JSON,
        responder,
        runtime: status(),
        server: Some(server),
        guard: CatalogGuard::Tool(guard),
    }
}

#[test]
fn a_binding_matching_the_server_still_serving_its_catalog_is_current() {
    let server = server();
    let guard = snapshot(&server);
    let check = BindingCheck {
        server: Some(&server),
        runtime_generation: 5,
        guard: CatalogGuard::Tool(&guard),
        subscription_invalidated: false,
    };
    assert!(binding_current(&check, &binding_for(&origin())));
}

#[test]
fn a_binding_is_not_current_once_anything_it_named_has_moved() {
    let server = server();
    let guard = snapshot(&server);
    let check = BindingCheck {
        server: Some(&server),
        runtime_generation: 5,
        guard: CatalogGuard::Tool(&guard),
        subscription_invalidated: false,
    };
    let base = binding_for(&origin());
    for moved in [
        Binding {
            runtime_generation: 6,
            ..base
        },
        Binding {
            connection_generation: 8,
            ..base
        },
        Binding {
            client_generation: 8,
            ..base
        },
        Binding {
            auth_generation: 4,
            ..base
        },
        Binding {
            server_name: "other",
            ..base
        },
    ] {
        assert!(!binding_current(&check, &moved));
    }
    assert!(!binding_current(&BindingCheck { server: None, ..check }, &base,));
    assert!(!binding_current(
        &BindingCheck {
            subscription_invalidated: true,
            ..check
        },
        &base,
    ));
}

#[test]
fn a_server_on_another_revision_cannot_be_the_one_being_waited_on() {
    let mut server = server();
    server.connection.negotiated_protocol_version = "2026-07-28".to_owned();
    let guard = snapshot(&server);
    let check = BindingCheck {
        server: Some(&server),
        runtime_generation: 5,
        guard: CatalogGuard::Tool(&guard),
        subscription_invalidated: false,
    };
    assert!(!binding_current(&check, &binding_for(&origin())));
}

#[test]
fn an_interaction_raised_without_url_elicitations_is_refused() {
    let mut fixture = Fixture::new();
    let requests = mrtr::parse_request_json_for_wire(
        r#"{"roots":{"method":"roots/list"}}"#,
        Wire::LegacyMcp202511,
        &mrtr::Limits::default(),
    )
    .expect("a roots ask parses");
    let responder = ScriptedResponder::new(&[], false);
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(true);
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction(&requests, &responder, &server, &guard),
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(i64::MAX, None),
            &fixture.clock,
        )),
        Err(InteractionError::InvalidInputRequired),
    );
    assert!(waiters.is_empty());
}

#[test]
fn a_person_who_will_not_open_the_url_is_not_waited_on() {
    let mut fixture = Fixture::new();
    let requests = requests();
    let responder = ScriptedResponder::new(&[r#"{"r-url":{"action":"decline"}}"#], false);
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(true);
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction(&requests, &responder, &server, &guard),
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(i64::MAX, None),
            &fixture.clock,
        )),
        Ok(LegacyUrlRetryDecision::Declined),
    );
    assert_eq!(*host.slices.borrow(), 0);
    assert!(waiters.is_empty());
}

#[test]
fn an_answer_that_arrived_before_consent_was_given_needs_no_waiting() {
    let mut fixture = Fixture::new();
    let requests = requests();
    let responder = ScriptedResponder::new(&[r#"{"r-url":{"action":"accept"}}"#], false);
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(true);
    let interaction = interaction(&requests, &responder, &server, &guard);
    let tracer = trogonai_harness_host::trace::Tracer::disabled();
    let source = crate::server_runtime::legacy_url_registry::SourceCheck {
        status: status(),
        server: Some(&server),
        identity: crate::server_runtime::legacy_url_registry::SourceIdentity {
            source: crate::tool_subscription::NotificationSource {
                server_name: "docs",
                connection_generation: 7,
                client_generation: 7,
                auth_generation: 3,
            },
            runtime_generation: 5,
        },
    };
    let window = fixture
        .registry
        .begin_window(&source)
        .expect("a window opens on a current source");
    fixture
        .registry
        .register_candidates(&source, Some(window), &["r-url"], 0, &tracer)
        .expect("the elicitation is issued before the answer arrives");
    fixture.registry.journal_early(
        &crate::legacy_url_completion::WireCompletionIdentity {
            server_name: "docs",
            elicitation_id: "r-url",
            runtime_generation: 5,
            connection_generation: 7,
            client_generation: 7,
            auth_generation: 3,
        },
        false,
        0,
        &tracer,
    );
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction,
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(i64::MAX, None),
            &fixture.clock,
        )),
        Ok(LegacyUrlRetryDecision::Retry),
    );
    assert_eq!(*host.slices.borrow(), 0);
    assert!(waiters.is_empty());
}

#[test]
fn a_person_who_finishes_the_interaction_by_hand_is_asked_twice() {
    let mut fixture = Fixture::new();
    let requests = requests();
    let responder = ScriptedResponder::new(
        &[r#"{"r-url":{"action":"accept"}}"#, r#"{"r-url":{"action":"accept"}}"#],
        true,
    );
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(true);
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction(&requests, &responder, &server, &guard),
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(i64::MAX, None),
            &fixture.clock,
        )),
        Ok(LegacyUrlRetryDecision::Retry),
    );
    assert_eq!(
        *responder.asked.borrow(),
        vec![LegacyUrlPhase::Consent, LegacyUrlPhase::AwaitCompletion],
    );
    assert_eq!(*host.slices.borrow(), 0);
    assert!(waiters.is_empty());
}

#[test]
fn a_call_whose_server_moved_while_the_person_was_away_is_not_tried_again() {
    let mut fixture = Fixture::new();
    let requests = requests();
    let responder = ScriptedResponder::new(
        &[r#"{"r-url":{"action":"accept"}}"#, r#"{"r-url":{"action":"accept"}}"#],
        true,
    );
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(false);
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction(&requests, &responder, &server, &guard),
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(i64::MAX, None),
            &fixture.clock,
        )),
        Ok(LegacyUrlRetryDecision::Cancelled),
    );
    assert!(waiters.is_empty());
}

#[test]
fn an_interaction_nobody_ever_finishes_stops_at_its_deadline() {
    let mut fixture = Fixture::new();
    let requests = requests();
    let responder = ScriptedResponder::new(&[r#"{"r-url":{"action":"accept"}}"#], false);
    let server = server();
    let guard = snapshot(&server);
    let mut waiters = Waiters::new();
    let clock = FixedClock::new();
    let host = ScriptedHost::ticking(clock.clone());
    assert_eq!(
        futures_executor::block_on(handle_legacy_url_required_interaction(
            &interaction(&requests, &responder, &server, &guard),
            &mut fixture.registry,
            &mut waiters,
            &host,
            &OperationControl::until(50, None),
            &clock,
        )),
        Err(InteractionError::Halted(
            crate::operation_control::OperationHaltedError::TimedOut,
        )),
    );
    assert!(*host.slices.borrow() >= 2);
    assert!(waiters.is_empty());
}

const URL_REQUIRED_DATA: &str = concat!(
    r#"{"elicitations":[{"mode":"url","message":"Authorize","#,
    r#""url":"https://example.test/connect","elicitationId":"r-url"}]}"#,
);

fn feature_snapshot() -> FeatureIdentitySnapshot {
    FeatureIdentitySnapshot {
        server_name: "docs".to_owned(),
        identity: "file:///readme.md".to_owned(),
        requested_uri: None,
        kind: crate::server_runtime::catalog::FeatureIdentityKind::Resource,
        cache_key: metadata().key,
        connection_generation: 7,
        catalog_generation: 9,
    }
}

fn feature<'call>(
    server: &'call McpServer,
    snapshot: &'call FeatureIdentitySnapshot,
    responder: &'call dyn InputResponder,
) -> FeatureInteraction<'call> {
    FeatureInteraction {
        server,
        snapshot,
        operation: Operation::ResourcesRead("file:///readme.md"),
        runtime: status(),
        responder,
        round: 0,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

#[test]
fn a_failure_that_is_not_a_url_ask_is_not_read_as_one() {
    let server = server();
    assert_eq!(legacy_url_requested(&server, -32000, Some(URL_REQUIRED_DATA)), Ok(None),);
    assert_eq!(
        legacy_url_requested(&server, LEGACY_URL_REQUIRED_ERROR_CODE, None),
        Ok(None),
    );
    let mut modern = server;
    modern.connection.negotiated_protocol_version = "2026-07-28".to_owned();
    assert_eq!(
        legacy_url_requested(&modern, LEGACY_URL_REQUIRED_ERROR_CODE, Some(URL_REQUIRED_DATA)),
        Ok(None),
    );
}

#[test]
fn a_url_ask_comes_back_as_the_questions_it_names() {
    let server = server();
    let requested = legacy_url_requested(&server, LEGACY_URL_REQUIRED_ERROR_CODE, Some(URL_REQUIRED_DATA))
        .expect("the fixture is a url ask")
        .expect("a 2025-11 server asking for a url is asking questions");
    assert_eq!(requested.requests.len(), 1);
    assert_eq!(requested.requests[0].key, "r-url");
    assert!(requested.requests_json.contains(r#""elicitationId":"r-url""#));
}

#[test]
fn a_url_ask_that_names_nothing_is_a_protocol_failure() {
    let server = server();
    assert_eq!(
        legacy_url_requested(&server, LEGACY_URL_REQUIRED_ERROR_CODE, Some(r#"{"elicitations":[]}"#),),
        Err(InteractionError::Protocol),
    );
}

#[test]
fn a_feature_call_that_asked_for_a_url_is_tried_again_once_it_is_visited() {
    let mut fixture = Fixture::new();
    let server = server();
    let snapshot = feature_snapshot();
    let requested = legacy_url_requested(&server, LEGACY_URL_REQUIRED_ERROR_CODE, Some(URL_REQUIRED_DATA))
        .expect("the fixture is a url ask")
        .expect("a 2025-11 server asking for a url is asking questions");
    let responder = ScriptedResponder::new(
        &[r#"{"r-url":{"action":"accept"}}"#, r#"{"r-url":{"action":"accept"}}"#],
        true,
    );
    let mut waiters = Waiters::new();
    let host = ScriptedHost::new(true);
    let feature = feature(&server, &snapshot, &responder);
    let handled = futures_executor::block_on(respond_to_legacy_url_required(
        &feature,
        &requested,
        &mut fixture.registry,
        &mut waiters,
        &host,
        &OperationControl::until(i64::MAX, None),
        &fixture.clock,
    ))
    .expect("the person accepted twice");
    assert_eq!(handled.decision, LegacyUrlRetryDecision::Retry);
    assert_eq!(handled.origin.request_generation, 1);
    assert_eq!(handled.origin.server_name, "docs");
    assert_eq!(handled.origin.wire, Wire::LegacyMcp202511);
    assert!(waiters.is_empty());
}

#[test]
fn a_later_round_asks_under_a_later_request_generation() {
    let server = server();
    let snapshot = feature_snapshot();
    let responder = ScriptedResponder::new(&[], false);
    let feature = FeatureInteraction {
        round: 2,
        ..feature(&server, &snapshot, &responder)
    };
    assert_eq!(legacy_url_origin(&feature).request_generation, 3);
}
