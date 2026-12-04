use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer};

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::feature_cache::{CacheKeyInput, CacheScope, Capability, build_cache_key};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{FeatureIdentityKind, McpServerConfig};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;

const DEADLINE_MS: i64 = 1_000;
const URI: &str = "file:///readme.md";
const MODERN_VERSION: &str = "";
const LEGACY_VERSION: &str = "2025-11-25";

const ANSWERS: &str = r#"{"pick":{"roots":[{"uri":"file:///workspace"}]}}"#;

fn read_complete(id: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"contents":[{{"uri":"{URI}","text":"hello"}}]}}}}"#)
}

fn read_asking(id: u64) -> String {
    format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{{"resultType":"input_required","#,
            r#""inputRequests":{{"pick":{{"method":"roots/list"}}}},"#,
            r#""requestState":{{"step":1}}}}}}"#,
        ),
        id
    )
}

fn prompt_complete(id: u64) -> String {
    format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{{"messages":"#,
            r#"[{{"role":"user","content":{{"type":"text","text":"hello"}}}}]}}}}"#,
        ),
        id
    )
}

fn url_required(id: u64) -> String {
    format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":{},"error":{{"code":-32042,"message":"visit","#,
            r#""data":{{"elicitations":[{{"mode":"url","message":"Authorize","#,
            r#""url":"https://example.test/connect","elicitationId":"r-url"}}]}}}}}}"#,
        ),
        id
    )
}

fn plain_failure(id: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"gone"}}}}"#)
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    cancelled: AtomicBool,
    retiring: AtomicBool,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
}

impl Harness {
    fn new() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new()),
            timer: FixedTimer::on(FixedClock::new()),
            cancelled: AtomicBool::new(false),
            retiring: AtomicBool::new(false),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
        }
    }

    fn call<'call>(
        &'call self,
        snapshot: &'call FeatureIdentitySnapshot,
        lifecycle: &'call CredentialLifecycle<'call>,
        responder: Option<&'call dyn InputResponder>,
    ) -> FeatureCall<'call> {
        FeatureCall {
            snapshot,
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            environment: &NoEnvironment,
            app_version: "1",
            responder,
            elicitation_host: None,
            retiring: Some(&self.retiring),
            runtime: RuntimeStatus {
                discovering: false,
                retiring: false,
                legacy_url_generation: 5,
            },
            catalog_invalidated: false,
        }
    }
}

fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn credential_store(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    let clock = FixedClock::new();
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

fn lifecycle<'call>(
    authorizer: &'call Authorizer,
    store: &'call CredentialStore,
    harness: &'call Harness,
) -> CredentialLifecycle<'call> {
    CredentialLifecycle {
        authorizer,
        store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    }
}

fn snapshot() -> FeatureIdentitySnapshot {
    FeatureIdentitySnapshot {
        server_name: "docs".to_owned(),
        identity: URI.to_owned(),
        requested_uri: None,
        kind: FeatureIdentityKind::Resource,
        cache_key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: LEGACY_VERSION,
            capability: Capability::ResourceRead,
            normalized_arguments: "{}",
            scope: CacheScope::Public,
            auth_identity: [3_u8; 32],
        }),
        connection_generation: 7,
        catalog_generation: 9,
    }
}

fn sent_text(child: &ScriptedChild) -> String {
    child
        .written()
        .into_iter()
        .map(|chunk| String::from_utf8(chunk).expect("a text frame"))
        .collect()
}

fn child(frames: &[String]) -> ScriptedChild {
    let mut child = ScriptedChild::new();
    for frame in frames {
        child = child.saying(format!("{frame}\n"));
    }
    child
}

fn server_on(child: &ScriptedChild, version: &str) -> McpServer {
    let dispatcher =
        block_on(Dispatcher::start(child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.negotiated_protocol_version = version.to_owned();
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server.auth_generation = 3;
    server
}

/// Answers every question from a fixed script and remembers how each run
/// was said to have ended.
struct Answering {
    answers: RefCell<Vec<String>>,
    asked: RefCell<usize>,
    terminals: RefCell<Vec<ContinuationTerminal>>,
}

impl Answering {
    fn saying(answers: &[&str]) -> Self {
        Self {
            answers: RefCell::new(answers.iter().map(|answer| (*answer).to_owned()).collect()),
            asked: RefCell::new(0),
            terminals: RefCell::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl InputResponder for Answering {
    async fn respond(
        &self,
        _origin: &InputOrigin<'_>,
        _request: &crate::call_result::InputRequired,
    ) -> Result<String, RuntimeError> {
        *self.asked.borrow_mut() += 1;
        let mut answers = self.answers.borrow_mut();
        if answers.is_empty() {
            return Err(RuntimeError::Failed {
                message: "nothing scripted".to_owned(),
            });
        }
        Ok(answers.remove(0))
    }

    fn continuation_terminal(&self, _origin: &InputOrigin<'_>, terminal: ContinuationTerminal) {
        self.terminals.borrow_mut().push(terminal);
    }
}

/// Gives the same answer to every URL question and counts the asking.
struct Deciding {
    decision: LegacyUrlRetryDecision,
    asks: usize,
    rounds: Vec<u8>,
}

impl Deciding {
    const fn new(decision: LegacyUrlRetryDecision) -> Self {
        Self {
            decision,
            asks: 0,
            rounds: Vec::new(),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl LegacyUrlAsk for Deciding {
    async fn ask(
        &mut self,
        feature: &FeatureInteraction<'_>,
        _requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError> {
        self.asks += 1;
        self.rounds.push(feature.round);
        Ok(self.decision)
    }
}

#[test]
fn a_resource_the_server_hands_over_is_read_in_one_round() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[read_complete(0)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let read = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect("the server answered the read");

    assert_eq!(read.result.contents.len(), 1);
    assert_eq!(read.received_at_ms, 0);
    assert!(read.auth_identity.is_none());
    assert_eq!(ask.asks, 0);
}

#[test]
fn a_prompt_the_server_renders_is_fetched_in_one_round() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[prompt_complete(0)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let rendered = block_on(request_prompt_get(
        &mut server,
        "greet",
        "{}",
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &prompts::Limits::default(),
    ))
    .expect("the server rendered the prompt");

    assert_eq!(rendered.messages.len(), 1);
}

#[test]
fn a_server_that_asks_first_is_answered_and_asked_again() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[read_asking(0), read_complete(1)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let responder = Answering::saying(&[ANSWERS]);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let read = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, Some(&responder)),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect("the server answered the second round");

    assert_eq!(read.result.contents.len(), 1);
    assert_eq!(*responder.asked.borrow(), 1);
    assert_eq!(*responder.terminals.borrow(), vec![ContinuationTerminal::Completed]);

    let sent = sent_text(&scripted);
    assert_eq!(sent.matches(r#""method":"resources/read""#).count(), 2);
    assert!(sent.contains(r#""inputResponses""#));
    assert!(sent.contains(r#""requestState""#));
}

#[test]
fn a_server_that_never_stops_asking_is_given_up_on() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let frames: Vec<String> = (0..=u64::from(MAX_INPUT_ROUNDS)).map(read_asking).collect();
    let scripted = child(&frames);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let answers = vec![ANSWERS; usize::from(MAX_INPUT_ROUNDS)];
    let responder = Answering::saying(&answers);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, Some(&responder)),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("a server that keeps asking is given up on");

    assert!(matches!(refusal, FeatureCallError::InputRequiredLimitExceeded));
    assert_eq!(*responder.asked.borrow(), usize::from(MAX_INPUT_ROUNDS));
    assert_eq!(
        *responder.terminals.borrow(),
        vec![ContinuationTerminal::Abandoned; usize::from(MAX_INPUT_ROUNDS)]
    );
}

#[test]
fn a_question_nobody_can_answer_stops_the_call() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[read_asking(0)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("there is nobody to put the question to");

    assert!(matches!(refusal, FeatureCallError::InputRequired));
}

#[test]
fn an_error_that_is_not_a_url_ask_comes_back_as_what_the_server_said() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[plain_failure(0)]);
    let mut server = server_on(&scripted, LEGACY_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Retry);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("the server answered with an error");

    let FeatureCallError::Protocol(failure) = refusal else {
        panic!("a plain error is a protocol failure");
    };
    assert_eq!(failure.code, -32000);
    assert_eq!(failure.message, "gone");
    assert_eq!(ask.asks, 0);
}

#[test]
fn a_url_question_somebody_saw_through_runs_the_call_again() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[url_required(0), read_complete(1)]);
    let mut server = server_on(&scripted, LEGACY_VERSION);
    let responder = Answering::saying(&[]);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Retry);

    let read = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, Some(&responder)),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect("the retry answered the read");

    assert_eq!(read.result.contents.len(), 1);
    assert_eq!(ask.asks, 1);
    assert_eq!(ask.rounds, vec![0]);
    assert_eq!(*responder.asked.borrow(), 0);
    assert!(responder.terminals.borrow().contains(&ContinuationTerminal::Completed));
}

#[test]
fn a_url_question_that_was_declined_stops_the_call() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[url_required(0), read_complete(1)]);
    let mut server = server_on(&scripted, LEGACY_VERSION);
    let responder = Answering::saying(&[]);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, Some(&responder)),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("nobody saw the URL question through");

    assert!(matches!(refusal, FeatureCallError::InputRequired));
    assert_eq!(ask.asks, 1);
    assert_eq!(sent_text(&scripted).matches(r#""method":"resources/read""#).count(), 1);
}

#[test]
fn a_call_made_while_the_runtime_is_retiring_starts_nothing() {
    let harness = Harness::new();
    harness.retiring.store(true, Ordering::Release);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[read_complete(0)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("a retiring runtime starts nothing");

    assert!(matches!(refusal, FeatureCallError::Cancelled));
    assert!(sent_text(&scripted).is_empty());
}

#[test]
fn a_caller_who_gave_up_is_not_asked_to_wait_for_an_answer() {
    let harness = Harness::new();
    harness.cancelled.store(true, Ordering::Release);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let snapshot = snapshot();
    let scripted = child(&[read_complete(0)]);
    let mut server = server_on(&scripted, MODERN_VERSION);
    let mut ask = Deciding::new(LegacyUrlRetryDecision::Declined);

    let refusal = block_on(request_resource_read(
        &mut server,
        URI,
        harness.call(&snapshot, &lifecycle, None),
        &mut ask,
        &resources::Limits::default(),
    ))
    .expect_err("a caller who gave up gets no answer");

    assert!(matches!(refusal, FeatureCallError::Send(_)));
}
