//! Original wire conformance against a controlled service behind host HTTP.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::stream;
use serde_json::{Value, json};
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId, ExternalTransport,
    ExternalTransportError, ExternalWorkError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method, Redirects};
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_rap_host::ReadOnlyTool;
use trogonai_harness_rap_host::outbound::{
    AdmittedRapEndpoint, CallbackDestination, ControlledStatusQuery, ControlledStatusService, MAX_INVOCATION_BYTES,
    MAX_TOOLSET_BYTES, MAX_TOOLSET_TOOLS, OutboundBinding, OutboundError, RapOutbound,
};
use trogonai_harness_types::{ContentHash, SecretBytes, ToolCall, ToolCallId, ToolName, UnixMillis};

#[path = "support/outbound_fencing.rs"]
mod fencing_tests;

const BASE: &str = "https://service.example.test";
const DISCOVERY: &str = "https://service.example.test/.well-known/rap-toolset";
const INVOKE: &str = "https://service.example.test/invoke";
const CALLBACK: &str = "https://callback.example.test/rap";
const WIRE: &[u8] = br#"{"operation":"read_status","arguments":{"resource":"sample"},"id":"outbound-operation","call_id":"provider-call-original","callback_url":"https://callback.example.test/rap","group_id":"outbound-session"}"#;

fn producer() -> ProducerId {
    ProducerId::new("controlled-read-service").expect("producer")
}
fn group() -> JournalId {
    JournalId::new("outbound-session").expect("group")
}
fn tool() -> ToolName {
    ToolName::new("read_status").expect("tool")
}
fn credential() -> SecretBytes {
    SecretBytes::new(vec![65; 24])
}

fn digest(endpoint: &str, body: &[u8]) -> ContentHash {
    let mut input = endpoint.as_bytes().to_vec();
    input.push(b'\n');
    input.extend_from_slice(body);
    ContentHash::of(&input)
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("outbound-operation").expect("operation"),
        call: ToolCall::local(
            ToolCallId::new("provider-call-original").expect("provider call"),
            tool(),
            r#"{"resource":"sample"}"#.to_owned(),
        ),
        request_digest: digest(INVOKE, WIRE),
    }
}

fn candidate_wire(name: &str, arguments: &str) -> Vec<u8> {
    format!(
        "{{\"operation\":\"{name}\",\"arguments\":{arguments},\"id\":\"outbound-operation\",\"call_id\":\"provider-call-original\",\"callback_url\":\"{CALLBACK}\",\"group_id\":\"outbound-session\"}}"
    ).into_bytes()
}

fn manifest() -> Value {
    json!({"name":"status-tools","endpoint":INVOKE,"tools":[
        {"name":"read_status","description":"Read one status",
         "inputSchema":{"type":"object","properties":{"resource":{"type":"string"}},
                        "required":["resource"],"additionalProperties":false}},
        {"name":"delete_status","description":"Not admitted by the host",
         "inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}
    ]})
}

#[derive(Clone, Copy)]
enum PostOutcome {
    Accepted,
    LostAck,
    Timeout,
    Rejected(u16),
    Redirect,
    BeforeDelivery,
}

struct ObservedRequest {
    method: Method,
    url: String,
    redirects: Redirects,
    authenticated: bool,
    content_type: Option<String>,
    accept: Option<String>,
    body: Vec<u8>,
}

struct Effect {
    body: Vec<u8>,
    acceptance: ExternalAcceptance,
}

#[derive(Default)]
struct ServiceState {
    requests: Vec<ObservedRequest>,
    effects: BTreeMap<String, Effect>,
    attempted_at_post: Vec<DispatchState>,
    status_queries: Vec<RegisteredOperation>,
    unknown: bool,
    wrong_digest: bool,
}

struct ControlledService {
    store: Arc<MemoryJournalStore>,
    state: Mutex<ServiceState>,
    discovery_body: Mutex<Vec<Vec<u8>>>,
    discovery_status: Mutex<u16>,
    post_outcome: Mutex<PostOutcome>,
    chunks_polled: Arc<AtomicUsize>,
}

impl ControlledService {
    fn new(store: Arc<MemoryJournalStore>) -> Self {
        Self {
            store,
            state: Mutex::default(),
            discovery_body: Mutex::new(vec![serde_json::to_vec(&manifest()).expect("manifest")]),
            discovery_status: Mutex::new(200),
            post_outcome: Mutex::new(PostOutcome::Accepted),
            chunks_polled: Arc::default(),
        }
    }

    fn set_manifest(&self, body: Vec<u8>) {
        *self.discovery_body.lock().expect("body") = vec![body];
    }
    fn posts(&self) -> usize {
        self.state
            .lock()
            .expect("state")
            .requests
            .iter()
            .filter(|r| r.method == Method::Post)
            .count()
    }
    fn effects(&self) -> usize {
        self.state.lock().expect("state").effects.len()
    }
    fn requests(&self) -> usize {
        self.state.lock().expect("state").requests.len()
    }

    fn response(&self, status: u16, chunks: Vec<Vec<u8>>) -> HttpResponse {
        let mut chunks = chunks.into_iter();
        let polled = self.chunks_polled.clone();
        HttpResponse {
            status,
            headers: BTreeMap::from([
                ("content-type".to_owned(), "application/json".to_owned()),
                ("location".to_owned(), "https://other.example.test/invoke".to_owned()),
                // Deliberately untrusted: the collector must count actual chunks.
                ("content-length".to_owned(), "1".to_owned()),
            ]),
            body: Box::pin(stream::poll_fn(move |_| {
                std::task::Poll::Ready(chunks.next().map(|chunk| {
                    polled.fetch_add(1, Ordering::SeqCst);
                    Ok(chunk.into())
                }))
            })),
        }
    }
}

#[async_trait]
impl HttpTransport for ControlledService {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let body = request.body.as_deref().unwrap_or_default().to_vec();
        let authenticated = request
            .headers
            .get("authorization")
            .is_some_and(|header| header.as_bytes() == credential().expose());
        self.state.lock().expect("state").requests.push(ObservedRequest {
            method: request.method,
            url: request.url.clone(),
            redirects: request.redirects,
            authenticated,
            content_type: request.headers.get("content-type").cloned(),
            accept: request.headers.get("accept").cloned(),
            body: body.clone(),
        });
        if !authenticated {
            return Ok(self.response(401, vec![]));
        }
        if request.method == Method::Get && request.url == DISCOVERY {
            return Ok(self.response(
                *self.discovery_status.lock().expect("status"),
                self.discovery_body.lock().expect("body").clone(),
            ));
        }
        if request.method != Method::Post || request.url != INVOKE {
            return Err(HttpError::InvalidRequest("unadmitted route".to_owned()));
        }
        let journal = Journal::open(self.store.clone(), group())
            .await
            .expect("service observer");
        let state = journal
            .state()
            .external_operations()
            .iter()
            .find(|entry| entry.registration().id == operation().id)
            .expect("registered operation visible at transport boundary")
            .dispatch_state();
        self.state.lock().expect("state").attempted_at_post.push(state);
        let outcome = *self.post_outcome.lock().expect("outcome");
        match outcome {
            PostOutcome::Rejected(status) => return Ok(self.response(status, vec![vec![65; 24]])),
            PostOutcome::Redirect => return Ok(self.response(307, vec![])),
            PostOutcome::BeforeDelivery => {
                return Err(HttpError::Transport {
                    message: credential().expose_text().to_owned(),
                    possibly_delivered: false,
                });
            }
            PostOutcome::Accepted | PostOutcome::LostAck | PostOutcome::Timeout => {}
        }
        // The service derives its own identity and digest from actual HTTP bytes.
        let wire: Value = serde_json::from_slice(&body).expect("actual invocation JSON");
        let id = wire["id"].as_str().expect("wire operation identity");
        let acceptance = ExternalAcceptance {
            producer: producer(),
            operation: ExternalOperationId::new(id).expect("wire id"),
            request_digest: digest(&request.url, &body),
            id: ExternalAcceptanceId::new("service-durable-row-1").expect("acceptance"),
        };
        let conflict = {
            let mut state = self.state.lock().expect("state");
            if let Some(effect) = state.effects.get(id) {
                effect.body != body
            } else {
                state.effects.insert(id.to_owned(), Effect { body, acceptance });
                false
            }
        };
        if conflict {
            return Ok(self.response(409, vec![]));
        }
        match outcome {
            PostOutcome::LostAck => Err(HttpError::Transport {
                message: credential().expose_text().to_owned(),
                possibly_delivered: true,
            }),
            PostOutcome::Timeout => Err(HttpError::Timeout),
            _ => Ok(self.response(200, vec![])),
        }
    }
}

#[async_trait(?Send)]
impl ControlledStatusService for ControlledService {
    async fn lookup(&self, query: ControlledStatusQuery<'_>) -> Result<ExternalLookup, ExternalTransportError> {
        assert_eq!(query.producer, &producer());
        assert_eq!(query.group, &group());
        assert_eq!(query.endpoint.base_url(), BASE);
        assert_eq!(query.endpoint.invocation_url(), INVOKE);
        assert_eq!(query.callback.as_str(), CALLBACK);
        let mut state = self.state.lock().expect("state");
        state.status_queries.push(query.operation.clone());
        if state.unknown {
            return Ok(ExternalLookup::Unknown);
        }
        let Some(effect) = state.effects.get(query.operation.id.as_str()) else {
            return Ok(ExternalLookup::Absent);
        };
        if effect.acceptance.request_digest != query.operation.request_digest {
            return Err(ExternalTransportError::Conflict);
        }
        let mut acceptance = effect.acceptance.clone();
        if state.wrong_digest {
            acceptance.request_digest = ContentHash::of(b"wrong service evidence");
        }
        Ok(ExternalLookup::Accepted(acceptance))
    }
}

struct Fixture {
    store: Arc<MemoryJournalStore>,
    claim: WorkerClaim,
    inbox: ExternalInbox,
    service: Arc<ControlledService>,
}

impl Fixture {
    async fn seeded() -> Self {
        Self::seeded_operation(operation()).await
    }

    async fn seeded_operation(registered: RegisteredOperation) -> Self {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), group()).await.expect("journal");
        let fixture: Value = serde_json::from_str(include_str!(
            "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
        ))
        .expect("checkpoint fixture");
        let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &fixture["plain"]["events"][0]["data"],
        )
        .expect("authority checkpoint");
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed: vec![],
                model: None,
                turn_id: None,
            })))
            .await
            .expect("progress");
        journal
            .append(JournalEvent::ToolIntent(vec![registered.call.clone()]))
            .await
            .expect("intent");
        let claim = store
            .claim(ClaimRequest {
                journal_id: group(),
                worker: WorkerId::new("outgoing-worker").expect("worker"),
                predecessor: None,
                deadline: UnixMillis::new(1000),
                recovery_limit: RecoveryLimit::new(4).expect("recovery limit"),
            })
            .await
            .expect("claim");
        let inbox = ExternalInbox::new(store.clone(), group(), producer());
        inbox.register(&claim, registered).await.expect("claimed registration");
        let service = Arc::new(ControlledService::new(store.clone()));
        Self {
            store,
            claim,
            inbox,
            service,
        }
    }

    fn driver(&self, status: bool) -> RapOutbound {
        self.driver_for(status, BASE, INVOKE, CALLBACK, credential())
    }

    fn driver_for(&self, status: bool, base: &str, endpoint: &str, callback: &str, auth: SecretBytes) -> RapOutbound {
        RapOutbound::new(
            OutboundBinding::new(
                producer(),
                group(),
                AdmittedRapEndpoint::admitted(base.to_owned(), endpoint.to_owned()),
                CallbackDestination::admitted(callback.to_owned()),
                ReadOnlyTool::admitted(tool()),
                auth,
            ),
            self.service.clone(),
            status.then(|| self.service.clone() as Arc<dyn ControlledStatusService>),
        )
    }

    async fn dispatch(&self, driver: &RapOutbound) -> Result<DispatchState, ExternalWorkError> {
        self.inbox.dispatch(&self.claim, &operation().id, driver).await
    }

    fn assert_post(&self, expected: &[u8]) {
        let state = self.service.state.lock().expect("state");
        let posts: Vec<_> = state.requests.iter().filter(|r| r.method == Method::Post).collect();
        assert_eq!(posts.len(), 1, "one actual host transport POST required");
        let post = posts[0];
        assert_eq!(post.url, INVOKE);
        assert_eq!(post.redirects, Redirects::Returned);
        assert!(
            post.authenticated,
            "transport must receive actual SecretBytes credentials"
        );
        assert_eq!(post.content_type.as_deref(), Some("application/json"));
        assert_eq!(post.body, expected, "exact original wire bytes");
        assert_eq!(state.attempted_at_post, vec![DispatchState::Attempted]);
    }
}

#[test]
fn discovery_uses_the_admitted_host_transport_and_exposes_only_the_configured_read_only_tool() {
    block_on(async {
        let f = Fixture::seeded().await;
        let result = f.driver(true).discover().await;
        assert_eq!(f.service.requests(), 1, "discovery must cross actual host HTTP");
        assert_eq!(result.expect("valid bounded discovery").tools, vec![tool()]);
        let state = f.service.state.lock().expect("state");
        let get = &state.requests[0];
        assert_eq!(get.method, Method::Get);
        assert_eq!(get.url, DISCOVERY);
        assert_eq!(get.accept.as_deref(), Some("application/json"));
        assert_eq!(get.redirects, Redirects::Returned);
        assert!(get.authenticated, "discovery must use the admitted credential");
        assert!(get.body.is_empty());
        assert!(state.effects.is_empty());
    });
}

async fn discovery_refuses(body: Vec<u8>, expected: OutboundError) {
    let f = Fixture::seeded().await;
    f.service.set_manifest(body);
    let before = f.store.load(&group(), LoadBounds::default()).await.expect("before");
    let result = f.driver(true).discover().await;
    assert_eq!(f.service.requests(), 1, "exercise the wire decoder, not a blanket stub");
    assert_eq!(result, Err(expected));
    assert_eq!(f.service.posts(), 0);
    assert_eq!(f.service.effects(), 0);
    assert_eq!(
        f.store.load(&group(), LoadBounds::default()).await.expect("after"),
        before
    );
}

macro_rules! discovery_case {
    ($name:ident, $body:expr, $error:expr) => {
        #[test]
        fn $name() {
            block_on(discovery_refuses($body, $error));
        }
    };
}

discovery_case!(
    a_non_object_toolset_refuses,
    b"[]".to_vec(),
    OutboundError::InvalidToolset
);
discovery_case!(invalid_utf8_toolset_refuses, vec![0xff], OutboundError::InvalidToolset);
discovery_case!(
    trailing_json_refuses,
    {
        let mut body = serde_json::to_vec(&manifest()).expect("manifest");
        body.extend_from_slice(b"{}");
        body
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    duplicate_root_fields_refuse,
    {
        serde_json::to_string(&manifest())
            .expect("manifest")
            .replacen("{", "{\"name\":\"duplicate\",", 1)
            .into_bytes()
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    unknown_root_fields_refuse,
    {
        let mut body = manifest();
        body["unexpected"] = json!(true);
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    duplicate_tool_names_refuse,
    {
        let mut body = manifest();
        body["tools"][1] = body["tools"][0].clone();
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    invalid_non_allowlisted_schema_refuses_the_entire_toolset,
    {
        let mut body = manifest();
        body["tools"][1]["inputSchema"] = json!("not a schema");
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    invalid_schema_properties_refuse,
    {
        let mut body = manifest();
        body["tools"][1]["inputSchema"] = json!({"type":"object","properties":[]});
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    remote_schema_references_refuse_without_extra_network,
    {
        let mut body = manifest();
        body["tools"][0]["inputSchema"] = json!({"$ref":"https://other.example.test/schema"});
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    duplicate_nested_tool_fields_refuse,
    {
        serde_json::to_string(&manifest())
            .expect("manifest")
            .replacen("\"inputSchema\":", "\"name\":\"shadow\",\"inputSchema\":", 1)
            .into_bytes()
    },
    OutboundError::InvalidToolset
);
discovery_case!(
    discovery_cannot_change_the_admitted_origin,
    {
        let mut body = manifest();
        body["endpoint"] = json!("https://other.example.test/invoke");
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidConfiguration
);
discovery_case!(
    discovery_cannot_change_the_admitted_path,
    {
        let mut body = manifest();
        body["endpoint"] = json!("https://service.example.test/other");
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidConfiguration
);
discovery_case!(
    discovery_cannot_downgrade_to_http,
    {
        let mut body = manifest();
        body["endpoint"] = json!("http://service.example.test/invoke");
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::InvalidConfiguration
);
discovery_case!(
    migration_obligations_refuse,
    {
        let mut body = manifest();
        body["needsMigration"] = json!(true);
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::Unsupported
);
discovery_case!(
    tool_count_is_bounded,
    {
        let mut body = manifest();
        body["tools"] = Value::Array((0..=MAX_TOOLSET_TOOLS).map(|i| json!({
        "name":if i == 0 { "read_status".to_owned() } else { format!("tool_{i}") },"description":"bounded","inputSchema":{"type":"object"}
    })).collect());
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::TooLarge
);
discovery_case!(
    decoded_schema_nesting_is_bounded,
    {
        let mut schema = json!({"type":"string"});
        for _ in 0..40 {
            schema = json!({"type":"object","properties":{"nested":schema}});
        }
        let mut body = manifest();
        body["tools"][0]["inputSchema"] = schema;
        serde_json::to_vec(&body).expect("manifest")
    },
    OutboundError::TooLarge
);

#[test]
fn streamed_discovery_stops_at_the_byte_ceiling_without_trusting_content_length() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.discovery_body.lock().expect("body") =
            vec![vec![b' '; MAX_TOOLSET_BYTES], vec![b' '], vec![b'x'; MAX_TOOLSET_BYTES]];
        let result = f.driver(true).discover().await;
        assert_eq!(f.service.requests(), 1);
        assert_eq!(result, Err(OutboundError::TooLarge));
        assert_eq!(
            f.service.chunks_polled.load(Ordering::SeqCst),
            2,
            "drop unread tail at the first over-limit chunk"
        );
        assert_eq!(f.service.posts(), 0);
    });
}

async fn discovery_status_refuses(status: u16) {
    let f = Fixture::seeded().await;
    *f.service.discovery_status.lock().expect("status") = status;
    let result = f.driver(true).discover().await;
    assert_eq!(f.service.requests(), 1);
    assert_eq!(result, Err(OutboundError::HttpStatus(status)));
    let state = f.service.state.lock().expect("state");
    assert_eq!(state.requests[0].redirects, Redirects::Returned);
    assert_eq!(state.requests[0].url, DISCOVERY);
}

macro_rules! discovery_status_case {
    ($name:ident, $status:expr) => {
        #[test]
        fn $name() {
            block_on(discovery_status_refuses($status));
        }
    };
}

discovery_status_case!(discovery_301_never_forwards_credentials, 301);
discovery_status_case!(discovery_302_never_forwards_credentials, 302);
discovery_status_case!(discovery_307_never_forwards_credentials, 307);
discovery_status_case!(discovery_308_never_forwards_credentials, 308);
discovery_status_case!(discovery_401_refuses, 401);
discovery_status_case!(discovery_429_refuses, 429);
discovery_status_case!(discovery_500_refuses, 500);

async fn configuration_refuses(base: &str, endpoint: &str, callback: &str, auth: SecretBytes) {
    let f = Fixture::seeded().await;
    assert_eq!(
        f.driver_for(true, base, endpoint, callback, auth).discover().await,
        Err(OutboundError::InvalidConfiguration)
    );
    assert_eq!(f.service.requests(), 0);
}

macro_rules! configuration_case {
    ($name:ident, $base:expr, $endpoint:expr, $callback:expr, $auth:expr) => {
        #[test]
        fn $name() {
            block_on(configuration_refuses($base, $endpoint, $callback, $auth));
        }
    };
}

configuration_case!(
    configured_cross_origin_refuses,
    BASE,
    "https://other.example.test/invoke",
    CALLBACK,
    credential()
);
configuration_case!(
    configured_plain_http_refuses,
    "http://service.example.test",
    "http://service.example.test/invoke",
    CALLBACK,
    credential()
);
configuration_case!(
    configured_userinfo_refuses,
    BASE,
    "https://!@service.example.test/invoke",
    CALLBACK,
    credential()
);
configuration_case!(
    configured_fragment_refuses,
    BASE,
    "https://service.example.test/invoke#fragment",
    CALLBACK,
    credential()
);
configuration_case!(
    configured_insecure_callback_refuses,
    BASE,
    INVOKE,
    "http://callback.example.test/rap",
    credential()
);
configuration_case!(empty_credentials_refuse, BASE, INVOKE, CALLBACK, SecretBytes::empty());
configuration_case!(
    non_utf8_credentials_refuse,
    BASE,
    INVOKE,
    CALLBACK,
    SecretBytes::new(vec![0xff])
);
configuration_case!(
    header_injection_credentials_refuse,
    BASE,
    INVOKE,
    CALLBACK,
    SecretBytes::new(vec![13, 10])
);

#[test]
fn claimed_dispatch_persists_attempted_before_actual_post_and_preserves_exact_wire_identity() {
    block_on(async {
        let f = Fixture::seeded().await;
        let result = f.dispatch(&f.driver(true)).await;
        f.assert_post(WIRE);
        assert_eq!(f.service.effects(), 1, "independent service effect table");
        assert!(matches!(result, Ok(DispatchState::Accepted(_))));
        let state = f.service.state.lock().expect("state");
        assert!(
            !state.status_queries.is_empty(),
            "plain 200 must not invent durable acceptance"
        );
        assert!(state.status_queries.iter().all(|query| query == &operation()));
        assert_eq!(
            state.effects[operation().id.as_str()].acceptance.request_digest,
            operation().request_digest
        );
    });
}

#[test]
fn the_controlled_service_effect_table_independently_deduplicates_bytes_and_rejects_conflicts() {
    block_on(async {
        let f = Fixture::seeded().await;
        for _ in 0..2 {
            let response = f
                .service
                .send(
                    HttpRequest::post_json(INVOKE, WIRE)
                        .header("authorization", credential().expose_text())
                        .unredirected(),
                )
                .await
                .expect("fixture HTTP");
            assert_eq!(response.status, 200);
        }
        let changed = candidate_wire("read_status", r#"{"resource":"different"}"#);
        let response = f
            .service
            .send(
                HttpRequest::post_json(INVOKE, changed)
                    .header("authorization", credential().expose_text())
                    .unredirected(),
            )
            .await
            .expect("fixture conflict");
        assert_eq!(response.status, 409);
        assert_eq!(f.service.posts(), 3);
        assert_eq!(f.service.effects(), 1);
        assert_eq!(
            f.service.state.lock().expect("state").effects[operation().id.as_str()].body,
            WIRE
        );
    });
}

#[test]
fn an_exactly_bounded_discovery_body_is_accepted() {
    block_on(async {
        let f = Fixture::seeded().await;
        let mut body = serde_json::to_vec(&manifest()).expect("manifest");
        body.resize(MAX_TOOLSET_BYTES, b' ');
        f.service.set_manifest(body);
        let result = f.driver(true).discover().await;
        assert_eq!(f.service.requests(), 1);
        assert_eq!(result.expect("inclusive encoded bound").tools, vec![tool()]);
        assert_eq!(f.service.posts(), 0);
    });
}

#[test]
fn an_exactly_bounded_invocation_preserves_all_bytes_through_claimed_dispatch() {
    block_on(async {
        let overhead = WIRE.len() - "sample".len();
        let resource = "x".repeat(MAX_INVOCATION_BYTES - overhead);
        let arguments = format!("{{\"resource\":\"{resource}\"}}");
        let expected = candidate_wire("read_status", &arguments);
        assert_eq!(expected.len(), MAX_INVOCATION_BYTES);
        let mut registered = operation();
        registered.call.arguments_json = arguments;
        registered.request_digest = digest(INVOKE, &expected);
        let f = Fixture::seeded_operation(registered).await;
        let result = f.dispatch(&f.driver(true)).await;
        f.assert_post(&expected);
        assert_eq!(f.service.effects(), 1);
        assert!(matches!(result, Ok(DispatchState::Accepted(_))));
    });
}

#[test]
fn lost_post_ack_reopens_uncertain_then_reconciles_the_same_identity_without_another_effect() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::LostAck;
        let driver = f.driver(true);
        assert_eq!(
            f.dispatch(&driver).await.expect("dispatch evidence"),
            DispatchState::Indeterminate
        );
        f.assert_post(WIRE);
        assert_eq!(f.service.effects(), 1);
        drop(driver);
        let reopened = ExternalInbox::new(f.store.clone(), group(), producer());
        let rebuilt = f.driver(true);
        assert!(matches!(
            reopened.dispatch(&f.claim, &operation().id, &rebuilt).await,
            Err(ExternalWorkError::NeedsReconciliation)
        ));
        assert_eq!(f.service.posts(), 1);
        let state = reopened
            .reconcile(&f.claim, &operation().id, &rebuilt)
            .await
            .expect("status proof");
        assert!(matches!(state, DispatchState::Accepted(_)));
        assert_eq!(f.service.posts(), 1);
        assert_eq!(f.service.effects(), 1);
        assert!(
            f.service
                .state
                .lock()
                .expect("state")
                .status_queries
                .iter()
                .all(|q| q == &operation())
        );
    });
}

async fn unknown_status_preserves_reconciliation(controlled: bool) {
    let f = Fixture::seeded().await;
    f.service.state.lock().expect("state").unknown = true;
    let driver = f.driver(controlled);
    assert_eq!(
        f.dispatch(&driver).await.expect("uncertain"),
        DispatchState::Indeterminate
    );
    f.assert_post(WIRE);
    assert_eq!(f.service.effects(), 1);
    let reopened = ExternalInbox::new(f.store.clone(), group(), producer());
    assert_eq!(
        reopened
            .reconcile(&f.claim, &operation().id, &f.driver(controlled))
            .await
            .expect("unknown"),
        DispatchState::Indeterminate
    );
    assert!(matches!(
        reopened.dispatch(&f.claim, &operation().id, &driver).await,
        Err(ExternalWorkError::NeedsReconciliation)
    ));
    assert_eq!(f.service.posts(), 1);
    assert_eq!(f.service.effects(), 1);
    if !controlled {
        assert!(f.service.state.lock().expect("state").status_queries.is_empty());
    } else {
        assert!(!f.service.state.lock().expect("state").status_queries.is_empty());
    }
}

#[test]
fn plain_rap_200_does_not_invent_durable_acceptance_or_status() {
    block_on(unknown_status_preserves_reconciliation(false));
}

#[test]
fn controlled_unknown_preserves_needs_reconciliation_without_speculative_resend() {
    block_on(unknown_status_preserves_reconciliation(true));
}

#[test]
fn timeout_after_remote_effect_is_uncertain_and_only_status_can_acknowledge_it() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::Timeout;
        let driver = f.driver(true);
        assert_eq!(
            f.dispatch(&driver).await.expect("timeout evidence"),
            DispatchState::Indeterminate
        );
        f.assert_post(WIRE);
        assert_eq!(f.service.effects(), 1);
        assert!(matches!(
            f.inbox
                .reconcile(&f.claim, &operation().id, &driver)
                .await
                .expect("status"),
            DispatchState::Accepted(_)
        ));
        assert_eq!(f.service.posts(), 1);
    });
}

async fn unsuccessful_post_is_uncertain(outcome: PostOutcome) {
    let f = Fixture::seeded().await;
    *f.service.post_outcome.lock().expect("outcome") = outcome;
    let driver = f.driver(true);
    assert_eq!(
        f.dispatch(&driver).await.expect("uncertain HTTP outcome"),
        DispatchState::Indeterminate
    );
    f.assert_post(WIRE);
    assert_eq!(f.service.effects(), 0);
    assert!(matches!(
        f.dispatch(&driver).await,
        Err(ExternalWorkError::NeedsReconciliation)
    ));
    assert_eq!(f.service.posts(), 1);
    assert!(
        f.service
            .state
            .lock()
            .expect("state")
            .requests
            .iter()
            .all(|r| r.url == INVOKE || r.url == DISCOVERY)
    );
}

macro_rules! post_status_case {
    ($name:ident, $outcome:expr) => {
        #[test]
        fn $name() {
            block_on(unsuccessful_post_is_uncertain($outcome));
        }
    };
}

post_status_case!(post_401_is_uncertain_without_auto_retry, PostOutcome::Rejected(401));
post_status_case!(post_409_is_uncertain_without_auto_retry, PostOutcome::Rejected(409));
post_status_case!(post_429_is_uncertain_without_auto_retry, PostOutcome::Rejected(429));
post_status_case!(post_503_is_uncertain_without_auto_retry, PostOutcome::Rejected(503));
post_status_case!(post_redirect_never_forwards_credentials, PostOutcome::Redirect);

#[test]
fn only_controlled_absence_allows_an_explicit_same_bytes_retry() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::BeforeDelivery;
        let driver = f.driver(true);
        assert_eq!(
            f.dispatch(&driver).await.expect("transport evidence"),
            DispatchState::Indeterminate
        );
        f.assert_post(WIRE);
        assert_eq!(f.service.effects(), 0);
        assert!(matches!(
            f.dispatch(&driver).await,
            Err(ExternalWorkError::NeedsReconciliation)
        ));
        assert_eq!(
            f.inbox
                .reconcile(&f.claim, &operation().id, &driver)
                .await
                .expect("admitted absence"),
            DispatchState::ReconciledAbsent
        );
        assert_eq!(f.service.posts(), 1, "lookup itself must not resend");
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::Accepted;
        assert!(matches!(
            f.dispatch(&f.driver(true)).await.expect("explicit retry"),
            DispatchState::Accepted(_)
        ));
        assert_eq!(f.service.posts(), 2);
        assert_eq!(f.service.effects(), 1);
        let state = f.service.state.lock().expect("state");
        assert!(
            state
                .requests
                .iter()
                .filter(|r| r.method == Method::Post)
                .all(|r| r.body == WIRE)
        );
        assert_eq!(
            state.attempted_at_post,
            vec![DispatchState::Attempted, DispatchState::Attempted]
        );
    });
}

#[test]
fn unacknowledged_attempt_persistence_never_reaches_http_and_reopen_requires_reconciliation() {
    block_on(async {
        let f = Fixture::seeded().await;
        f.store.fail_next_append_after_write();
        assert!(matches!(
            f.dispatch(&f.driver(true)).await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        assert_eq!(f.service.requests(), 0);
        assert_eq!(f.service.effects(), 0);
        assert_eq!(
            f.inbox.dispatch_status(&operation().id).await.expect("durable attempt"),
            DispatchState::Attempted
        );
        assert!(matches!(
            f.dispatch(&f.driver(true)).await,
            Err(ExternalWorkError::NeedsReconciliation)
        ));
        assert_eq!(f.service.requests(), 0);
    });
}

#[test]
fn failed_attempt_persistence_leaves_prepared_and_never_reaches_http() {
    block_on(async {
        let f = Fixture::seeded().await;
        f.store.fail_next_append();
        assert!(f.dispatch(&f.driver(true)).await.is_err());
        assert_eq!(f.service.requests(), 0);
        assert_eq!(f.service.effects(), 0);
        assert_eq!(
            f.inbox.dispatch_status(&operation().id).await.expect("prepared"),
            DispatchState::Prepared
        );
    });
}

#[test]
fn changed_payload_or_endpoint_under_the_original_digest_cannot_create_a_remote_effect() {
    block_on(async {
        let f = Fixture::seeded().await;
        let driver = f.driver(true);
        let mut changed = operation();
        changed.call.arguments_json = r#"{"resource":"different"}"#.to_owned();
        assert!(matches!(
            f.inbox.register(&f.claim, changed.clone()).await,
            Err(ExternalWorkError::Conflict)
        ));
        assert!(driver.dispatch(&changed).await.is_err());
        let changed_endpoint = f.driver_for(true, BASE, "https://service.example.test/other", CALLBACK, credential());
        assert!(changed_endpoint.dispatch(&operation()).await.is_err());
        let changed_callback = f.driver_for(
            true,
            BASE,
            INVOKE,
            "https://callback.example.test/different",
            credential(),
        );
        assert!(changed_callback.dispatch(&operation()).await.is_err());
        assert_eq!(f.service.posts(), 0);
        assert_eq!(f.service.effects(), 0);
    });
}

#[test]
fn non_allowlisted_tools_invalid_arguments_and_oversize_invocations_refuse_before_post() {
    block_on(async {
        for (name, arguments) in [
            ("delete_status", r#"{"resource":"sample"}"#.to_owned()),
            ("subscribe_status", "{}".to_owned()),
            ("image_status", "{}".to_owned()),
            ("choose_status", "{}".to_owned()),
            ("read_status", "[]".to_owned()),
            ("read_status", r#"{"resource":1}"#.to_owned()),
            ("read_status", r#"{"resource":"sample","extra":true}"#.to_owned()),
            (
                "read_status",
                format!("{{\"resource\":\"{}\"}}", "x".repeat(MAX_INVOCATION_BYTES)),
            ),
        ] {
            let f = Fixture::seeded().await;
            let mut invalid = operation();
            invalid.call.name = ToolName::new(name).expect("name");
            invalid.call.arguments_json = arguments;
            invalid.request_digest = digest(INVOKE, &candidate_wire(name, &invalid.call.arguments_json));
            assert!(f.driver(true).dispatch(&invalid).await.is_err());
            assert_eq!(f.service.posts(), 0);
            assert_eq!(f.service.effects(), 0);
        }
    });
}

#[test]
fn mismatched_controlled_status_evidence_cannot_become_durable_acceptance() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::LostAck;
        let driver = f.driver(true);
        f.dispatch(&driver).await.expect("uncertain");
        f.assert_post(WIRE);
        f.service.state.lock().expect("state").wrong_digest = true;
        let result = f.inbox.reconcile(&f.claim, &operation().id, &driver).await;
        assert!(!matches!(result, Ok(DispatchState::Accepted(_))));
        assert_eq!(
            f.inbox.dispatch_status(&operation().id).await.expect("state"),
            DispatchState::Indeterminate
        );
        assert!(matches!(
            f.dispatch(&driver).await,
            Err(ExternalWorkError::NeedsReconciliation)
        ));
        assert_eq!(f.service.posts(), 1);
        assert_eq!(f.service.effects(), 1);
    });
}

#[test]
fn outgoing_debug_and_transport_errors_do_not_retain_credentials_or_request_bodies() {
    block_on(async {
        let f = Fixture::seeded().await;
        *f.service.post_outcome.lock().expect("outcome") = PostOutcome::BeforeDelivery;
        let driver = f.driver(true);
        let error = driver.dispatch(&operation()).await.expect_err("unacknowledged send");
        assert_eq!(f.service.posts(), 1, "redaction must exercise the real transport error");
        let diagnostics = format!("{driver:?} {error:?} {error}");
        assert!(!diagnostics.contains(credential().expose_text()), "credential leaked");
        assert!(!diagnostics.contains("sample"), "request content leaked");
        assert!(!diagnostics.contains(CALLBACK), "callback destination leaked");
    });
}
