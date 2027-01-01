use std::time::Duration;

use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Any;

use trogon_decider_nats::DuplicateWindow;
use trogon_decider_runtime::AdmissionLimit;
use trogon_semconv::attribute::DecisionOutcome;
use trogonai_base_proto::google::rpc::{Code, ErrorInfo};
use trogonai_base_proto::trogonai::decider::v1::DecideRequest;

use crate::config::ModuleStore;
use crate::constants::{CONTENT_TYPE_HEADER, DEFAULT_EVENTS_STREAM, DEFAULT_SNAPSHOT_BUCKET, DEFAULT_SUBJECT_PREFIX};
use crate::endpoint::SubjectPrefix;
use crate::status::{FaultClass, find_detail};
use crate::tenant_position::TenantPosition;

use super::*;

const PRINCIPAL_SUBJECT: &str = "decider.agent.alice.DeciderService.Decide";
const FORGED_PRINCIPAL_HEADER: &str = "X-A2a-Caller-Id";
const UNDECODABLE_PAYLOAD: [u8; 4] = [0xff, 0xff, 0xff, 0xff];
const ROUTING_COMMAND: &str = "type.googleapis.com/trogon.decider.wasm_runtime.fixtures.act_chain.v1.RunTwoStepPlan";

fn endpoint() -> CommandEndpoint {
    CommandEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("the default prefix is a token"),
        TenantPosition::Absent,
    )
    .expect("the default prefix yields a conformant subject")
}

fn router() -> CommandRouter {
    CommandRouter::new(endpoint(), Arc::new(DeciderRegistryHandle::default()))
}

fn config() -> ServerConfig {
    ServerConfig {
        endpoint: endpoint(),
        queue_group: "q".to_owned(),
        events_stream: DEFAULT_EVENTS_STREAM.to_owned(),
        snapshot_bucket: DEFAULT_SNAPSHOT_BUCKET.to_owned(),
        module_store: ModuleStore::Directory("/srv/modules".into()),
        modules: Vec::new(),
        admission_limit: AdmissionLimit::try_new(4).expect("four is not zero"),
        replay_limit: None,
        duplicate_window: DuplicateWindow::try_new(Duration::from_secs(120)).expect("two minutes is a window"),
    }
}

fn module_name(value: &str) -> ModuleName {
    ModuleName::new(value).expect("test module names are valid")
}

fn engine() -> WasmDeciderEngine {
    WasmDeciderEngine::new(WasmEngineConfig::default()).expect("the default engine config builds")
}

fn routing_module() -> WasmDeciderModule {
    // Keep library tests independent of release artifacts under the ignored target directory.
    let bytes = include_bytes!("fixtures/act_chain_decider.wasm");
    WasmDeciderModule::load(engine(), bytes).expect("the routing fixture loads")
}

/// A store whose every fetch fails, so the startup path that reports an
/// unreachable module can be exercised without one.
struct UnreachableModules;

impl ModuleSource for UnreachableModules {
    type Error = std::io::Error;

    async fn fetch(&self, _reference: &ModuleReference) -> Result<Vec<u8>, Self::Error> {
        Err(std::io::Error::other("the store is unreachable"))
    }

    fn describe(&self) -> String {
        "unreachable store".to_owned()
    }
}

/// A store that answers with bytes that are not a component.
struct NotAComponent;

impl ModuleSource for NotAComponent {
    type Error = std::io::Error;

    async fn fetch(&self, _reference: &ModuleReference) -> Result<Vec<u8>, Self::Error> {
        Ok(b"\0asm not really a component".to_vec())
    }

    fn describe(&self) -> String {
        "fixture store".to_owned()
    }
}

fn reference(value: &str) -> ModuleReference {
    value.parse().expect("a well-formed reference")
}

const CREATE_SCHEDULE: &str = "type.googleapis.com/trogonai.scheduler.schedules.v1.CreateSchedule";

fn request(type_url: &str) -> DecideRequest {
    DecideRequest {
        command: MessageField::some(Any {
            type_url: type_url.to_owned(),
            ..Any::default()
        }),
        ..DecideRequest::default()
    }
}

fn fault_reason(reply: &CommandReply) -> String {
    let status = reply
        .service_error_status()
        .unwrap_or_else(|| panic!("expected a service error reply, got {reply:?}"));
    find_detail::<ErrorInfo>(status)
        .expect("every decider status names its reason")
        .reason
}

/// The checked-in schedules decider, built by `mise run artifacts:wasm-components`.
fn schedules_module() -> WasmDeciderModule {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/wasm32-unknown-unknown/release/trogon_schedules_decider.wasm");
    let bytes = std::fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "build trogon_schedules_decider.wasm for wasm32-unknown-unknown first (expected {}): {error}",
            path.display()
        )
    });
    WasmDeciderModule::load(engine(), &bytes).expect("the schedules fixture loads")
}

#[test]
fn a_routed_command_runs_for_the_principal_its_subject_named() {
    let registry = DeciderRegistry::builder()
        .register(schedules_module())
        .expect("the schedules fixture registers")
        .build_handle();
    let router = CommandRouter::new(endpoint(), Arc::new(registry));

    let routed = router
        .route(PRINCIPAL_SUBJECT, &request(CREATE_SCHEDULE).encode_to_vec(), None)
        .expect("the schedules module claims CreateSchedule");

    assert_eq!(
        routed.principal(),
        &endpoint()
            .derive_principal(PRINCIPAL_SUBJECT)
            .expect("the subject names a principal")
    );
    assert_eq!(routed.request().command().type_, CREATE_SCHEDULE);
    assert!(format!("{routed:?}").contains("principal"));
}

#[test]
fn a_command_no_module_claims_is_unroutable() {
    let reply = router()
        .route(PRINCIPAL_SUBJECT, &request(CREATE_SCHEDULE).encode_to_vec(), None)
        .expect_err("an empty registry claims nothing");

    assert_eq!(reply.decision(), DecisionOutcome::Faulted);
    assert_eq!(
        fault_reason(&reply),
        FaultClass::Unroutable.reason(),
        "a caller told 'internal' would retry forever; told 'unroutable' it goes and activates the module"
    );
}

#[test]
fn a_payload_that_is_not_a_request_is_an_invalid_request() {
    let reply = router()
        .route(PRINCIPAL_SUBJECT, &UNDECODABLE_PAYLOAD, None)
        .expect_err("those bytes are not a DecideRequest");

    assert_eq!(fault_reason(&reply), FaultClass::InvalidRequest.reason());
}

#[test]
fn a_subject_naming_no_principal_is_refused_before_the_payload_is_read() {
    for subject in [
        "decider.robot.alice.DeciderService.Decide",
        "decider.agent.a*b.DeciderService.Decide",
    ] {
        let reply = router()
            .route(subject, &UNDECODABLE_PAYLOAD, None)
            .expect_err("the subject names nobody");

        assert_eq!(
            fault_reason(&reply),
            "PRINCIPAL_MISSING",
            "{subject:?} carries bytes that fail decoding, so any other reason means the payload was read first"
        );
        assert_eq!(
            reply.service_error_status().map(|status| status.code),
            Some(Code::UNAUTHENTICATED as i32)
        );
        assert_eq!(reply.decision(), DecisionOutcome::Denied);
    }
}

#[test]
fn a_principal_header_does_not_stand_in_for_the_subject() {
    let mut headers = HeaderMap::new();
    headers.insert(FORGED_PRINCIPAL_HEADER, "alice");

    let reply = router()
        .route(
            "decider.robot.alice.DeciderService.Decide",
            &request(CREATE_SCHEDULE).encode_to_vec(),
            Some(&headers),
        )
        .expect_err("the subject names nobody");

    assert_eq!(
        fault_reason(&reply),
        "PRINCIPAL_MISSING",
        "a header is something the caller wrote, and only the subject is something the server checked"
    );
}

#[test]
fn the_router_reads_principals_where_the_host_subscribes() {
    assert_eq!(router().endpoint(), &endpoint());
}

#[test]
fn a_routed_command_keeps_the_principal_derived_from_its_subject() {
    let registry = DeciderRegistry::builder()
        .register(routing_module())
        .expect("the routing fixture registers")
        .build_handle();
    let router = CommandRouter::new(endpoint(), Arc::new(registry));

    let routed = router
        .route(PRINCIPAL_SUBJECT, &request(ROUTING_COMMAND).encode_to_vec(), None)
        .expect("the routing fixture claims the command");

    assert_eq!(routed.principal().to_string(), "agent:alice");
    assert!(format!("{routed:?}").contains("principal: CommandPrincipal"));
}

#[test]
fn a_request_naming_no_command_is_an_invalid_request() {
    let reply = router()
        .route(PRINCIPAL_SUBJECT, &DecideRequest::default().encode_to_vec(), None)
        .expect_err("a request with no command names nothing to route");

    assert_eq!(fault_reason(&reply), FaultClass::InvalidRequest.reason());
}

#[test]
fn an_encoding_the_host_does_not_speak_is_refused_before_routing() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, "application/json");

    let reply = router()
        .route(
            PRINCIPAL_SUBJECT,
            &request(CREATE_SCHEDULE).encode_to_vec(),
            Some(&headers),
        )
        .expect_err("json is not a decider command encoding");

    assert_eq!(
        fault_reason(&reply),
        FaultClass::InvalidRequest.reason(),
        "a caller speaking the wrong encoding has a bug in its client, not in the deployment"
    );
}

#[test]
fn an_unparseable_command_id_outranks_an_unroutable_command_type() {
    let reply = router()
        .route(
            PRINCIPAL_SUBJECT,
            &request(CREATE_SCHEDULE)
                .with_command_id("not-a-uuid".to_owned())
                .encode_to_vec(),
            None,
        )
        .expect_err("a malformed command id is not a command");

    assert_eq!(
        fault_reason(&reply),
        FaultClass::InvalidRequest.reason(),
        "reporting 'unroutable' would send the caller to inspect a deployment that is fine"
    );
}

#[test]
fn no_routing_failure_ever_reports_as_a_decision() {
    let payloads = [
        request(CREATE_SCHEDULE).encode_to_vec(),
        request("not-a-type-url").encode_to_vec(),
        DecideRequest::default().encode_to_vec(),
        UNDECODABLE_PAYLOAD.to_vec(),
    ];

    for payload in &payloads {
        let reply = router()
            .route(PRINCIPAL_SUBJECT, payload, None)
            .expect_err("nothing routes in an empty registry");

        assert!(
            reply.service_error_status().is_some(),
            "a command the host never ran has to answer on the error channel, or micro's num_errors stops tracking whether this host is working"
        );
        assert_eq!(reply.decision(), DecisionOutcome::Faulted);
    }
}

#[test]
fn the_router_exposes_the_routable_set_it_reads() {
    assert!(
        router().registry().routes().is_empty(),
        "an empty registry claims nothing"
    );
}

#[test]
fn the_events_stream_captures_every_configured_modules_subtree() {
    let mut config = config();
    config.events_stream = "TENANT_EVENTS".to_owned();

    let stream = events_stream_config(
        &config,
        &[module_name("scheduler.schedules"), module_name("billing.invoices")],
    )
    .expect("both module names form a subtree");

    assert_eq!(stream.name, "TENANT_EVENTS");
    assert_eq!(
        stream.subjects,
        vec!["scheduler.schedules.events.>", "billing.invoices.events.>"],
        "a module the stream does not capture is a module whose events land nowhere"
    );
}

#[test]
fn the_events_stream_accepts_a_whole_decision_at_once() {
    let stream =
        events_stream_config(&config(), &[module_name("scheduler.schedules")]).expect("the module name is a subtree");

    assert!(
        stream.allow_atomic_publish,
        "without it a multi-event decision could land half-appended, which is a state no fold can read"
    );
}

#[test]
fn the_events_stream_carries_the_window_command_idempotency_rests_on() {
    let mut config = config();
    config.duplicate_window = DuplicateWindow::try_new(Duration::from_secs(30)).expect("thirty seconds is a window");

    let stream =
        events_stream_config(&config, &[module_name("scheduler.schedules")]).expect("the module name is a subtree");

    assert_eq!(stream.duplicate_window, Duration::from_secs(30));
}

#[test]
fn the_snapshot_bucket_keeps_only_the_revision_anyone_reads() {
    let mut config = config();
    config.snapshot_bucket = "TENANT_SNAPSHOTS".to_owned();

    let bucket = snapshot_bucket_config(&config);

    assert_eq!(bucket.bucket, "TENANT_SNAPSHOTS");
    assert_eq!(
        bucket.history, 1,
        "a snapshot is a cache of a fold, so every revision but the latest is storage nobody reads"
    );
}

#[test]
fn the_events_stream_never_enables_direct_or_mirror_reads() {
    let config = events_stream_config(&config(), &[]).expect("the events stream config");

    assert!(!config.allow_direct, "a query must not read through direct get");
    assert!(
        !config.mirror_direct,
        "a query must not read from a mirror that can lag the stream"
    );
}

#[test]
fn a_host_asked_to_serve_several_tenants_names_the_state_they_would_share() {
    let mut config = config();
    config.endpoint = CommandEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("the default prefix is a token"),
        TenantPosition::Wildcard,
    )
    .expect("the default prefix yields a conformant subject");
    config.events_stream = "SHARED_EVENTS".to_owned();
    config.snapshot_bucket = "SHARED_SNAPSHOTS".to_owned();

    let Err(StartupError::StateNotScopedByTenant {
        events_stream,
        snapshot_bucket,
    }) = ensure_one_tenant_account(&config)
    else {
        panic!("a command principal carries no tenant, so nothing would tell one tenant's streams from another's");
    };
    assert_eq!(events_stream, "SHARED_EVENTS");
    assert_eq!(snapshot_bucket, "SHARED_SNAPSHOTS");
}

#[tokio::test]
async fn a_module_the_store_cannot_produce_names_the_store_that_was_searched() {
    let Err(error) = load_modules(
        &engine(),
        &UnreachableModules,
        &[reference("scheduler.schedules@0.1.0")],
    )
    .await
    else {
        panic!("nothing is reachable there");
    };

    let StartupError::FetchModule { reference, store, .. } = error else {
        panic!("expected a fetch failure, got {error}");
    };
    assert_eq!(reference.to_string(), "scheduler.schedules@0.1.0");
    assert_eq!(
        store, "unreachable store",
        "an operator told only 'module not found' does not learn which store to go and look in"
    );
}

#[tokio::test]
async fn bytes_that_are_not_a_decider_component_stop_startup() {
    let Err(error) = load_modules(&engine(), &NotAComponent, &[reference("scheduler.schedules@0.1.0")]).await else {
        panic!("those bytes are not a component");
    };

    assert!(
        matches!(error, StartupError::LoadModule { .. }),
        "a host that started with an unloadable module would fail every command it routes there instead: {error}"
    );
}

#[tokio::test]
async fn a_host_configured_with_no_modules_loads_none() {
    let modules = load_modules(&engine(), &UnreachableModules, &[])
        .await
        .expect("an empty configuration asks the store for nothing");

    assert!(modules.is_empty());
}
