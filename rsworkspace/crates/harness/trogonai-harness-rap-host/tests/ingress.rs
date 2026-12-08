//! Public RAP request acceptance against real journal progress and tool intent.

#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method};
use trogonai_harness_host::journal::{JournalId, JournalLoad, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_rap_host::{
    AuthenticationRejectedError, CallbackRequest, CallbackVerifier, MAX_CALLBACK_BODY_BYTES, MAX_CALLBACK_TEXT_BYTES,
    ProducerBinding, RapError, RapHost, ReadOnlyTool,
};
use trogonai_harness_types::{ContentHash, SecretBytes, ToolCall, ToolCallId, ToolName, UnixMillis};

fn journal_id() -> JournalId {
    JournalId::new("rap-session").expect("journal identity")
}

fn producer() -> ProducerId {
    ProducerId::new("configured-status-service").expect("producer identity")
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("status-operation").expect("operation identity"),
        call: ToolCall::local(
            ToolCallId::new("provider-call-original").expect("provider call identity"),
            ToolName::new("read_status").expect("read-only tool identity"),
            r#"{"resource":"sample"}"#.to_owned(),
        ),
        request_digest: ContentHash::of(b"configured read-only status endpoint and sample request"),
    }
}

fn credential() -> SecretBytes {
    SecretBytes::from_text("Bearer synthetic-rap-test-only")
}

fn callback() -> Value {
    json!({
        "type": "tool_result",
        "group_id": journal_id().as_str(),
        "id": operation().id.as_str(),
        "call_id": operation().call.id.as_str(),
        "text": "sample is ready"
    })
}

struct TestVerifier {
    producer: ProducerId,
    credential: SecretBytes,
    calls: AtomicUsize,
}

impl TestVerifier {
    fn new(producer: ProducerId) -> Self {
        Self {
            producer,
            credential: credential(),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CallbackVerifier for TestVerifier {
    fn verify(
        &self,
        producer: &ProducerId,
        authorization: Option<&SecretBytes>,
    ) -> Result<(), AuthenticationRejectedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if producer == &self.producer && authorization == Some(&self.credential) {
            Ok(())
        } else {
            Err(AuthenticationRejectedError)
        }
    }
}

#[derive(Default)]
struct NoEgress(AtomicUsize);

#[async_trait]
impl HttpTransport for NoEgress {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(HttpError::InvalidRequest(
            "callback attempted outbound activity".to_owned(),
        ))
    }
}

struct Fixture {
    store: Arc<MemoryJournalStore>,
    inbox: ExternalInbox,
    verifier: Arc<TestVerifier>,
    transport: Arc<NoEgress>,
}

impl Fixture {
    async fn seeded(register: bool) -> Self {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), journal_id())
            .await
            .expect("open real portable journal");
        let fixture: Value = serde_json::from_str(include_str!(
            "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
        ))
        .expect("portable journal fixture");
        let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &fixture["plain"]["events"][0]["data"],
        )
        .expect("original authority checkpoint");
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed: Vec::new(),
                model: None,
                turn_id: None,
            })))
            .await
            .expect("persist real turn progress");
        journal
            .append(JournalEvent::ToolIntent(vec![operation().call]))
            .await
            .expect("persist exact tool intent");
        let owner = store
            .claim(ClaimRequest {
                journal_id: journal_id(),
                worker: WorkerId::new("registering-worker").expect("worker identity"),
                predecessor: None,
                deadline: UnixMillis::new(1000),
                recovery_limit: RecoveryLimit::new(4).expect("bounded recovery"),
            })
            .await
            .expect("current worker claim");
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        if register {
            inbox
                .register(&owner, operation())
                .await
                .expect("register through current worker authority");
        }
        Self {
            store,
            inbox,
            verifier: Arc::new(TestVerifier::new(producer())),
            transport: Arc::new(NoEgress::default()),
        }
    }

    fn host(&self) -> RapHost {
        self.host_for(self.store.clone(), producer(), self.verifier.clone(), operation())
    }

    fn host_for(
        &self,
        store: Arc<MemoryJournalStore>,
        producer: ProducerId,
        verifier: Arc<TestVerifier>,
        operation: RegisteredOperation,
    ) -> RapHost {
        RapHost::new(
            ProducerBinding::new(
                store,
                producer,
                journal_id(),
                ReadOnlyTool::admitted(ToolName::new("read_status").expect("configured tool")),
                verifier,
            ),
            operation,
        )
    }

    async fn stored(&self) -> JournalLoad {
        self.store
            .load(&journal_id(), LoadBounds::default())
            .await
            .expect("read complete persisted prefix")
    }

    async fn assert_unchanged(&self, before: &JournalLoad) {
        assert!(
            before == &self.stored().await,
            "a refused request must not persist any bytes"
        );
        self.assert_no_egress();
    }

    fn assert_no_egress(&self) {
        assert_eq!(self.transport.0.load(Ordering::SeqCst), 0);
    }
}

fn request<'a>(body: &'a [u8], authorization: Option<&'a SecretBytes>) -> CallbackRequest<'a> {
    CallbackRequest {
        method: Method::Post,
        content_type: Some("application/json"),
        authorization,
        body,
    }
}

#[test]
fn a_valid_callback_is_durable_before_ack_and_does_not_execute_or_apply_the_call() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = Journal::open(fixture.store.clone(), journal_id())
            .await
            .expect("read original progress");
        let checkpoint = before.state().open_turn().expect("open turn").checkpoint().clone();
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let authorization = credential();
        let host = fixture.host();
        let ack = host
            .handle_request(request(&bytes, Some(&authorization)))
            .await
            .expect("authenticated terminal callback must be admitted");
        assert_eq!(ack.status, 200);
        assert_eq!(fixture.verifier.calls(), 1, "public handler must authenticate");
        assert_eq!(ack.receipt.producer, producer());
        assert_eq!(ack.receipt.operation, operation().id);
        assert_eq!(ack.receipt.delivery.as_str(), operation().id.as_str());
        drop(host);

        let reopened = ExternalInbox::new(fixture.store.clone(), journal_id(), producer());
        let pending = reopened.pending().await.expect("reopen after acknowledgement");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt, ack.receipt);
        assert_eq!(pending[0].result.call, operation().call.id);
        assert_eq!(pending[0].result.tool_name, operation().call.name);
        assert_eq!(pending[0].result.output, "sample is ready");
        let journal = Journal::open(fixture.store.clone(), journal_id())
            .await
            .expect("read durable accepted result");
        assert_eq!(
            journal.state().open_turn().expect("open turn").checkpoint(),
            &checkpoint
        );
        assert_eq!(
            journal
                .state()
                .open_turn()
                .expect("open turn")
                .ambiguous_calls()
                .count(),
            1
        );
        assert!(journal.state().inputs().is_empty(), "a callback is not a user prompt");
        assert!(!journal.state().external_operations()[0].is_applied());
        let stored = fixture.stored().await;
        assert_eq!(stored.cursor.sequence, ack.receipt.sequence);
        for event in &stored.events {
            assert!(
                !event
                    .windows(authorization.len())
                    .any(|part| part == authorization.expose()),
                "credentials cannot enter the journal"
            );
            assert!(
                !event.windows(bytes.len()).any(|part| part == bytes),
                "persist a validated result rather than the raw request body"
            );
        }
        fixture.assert_no_egress();
    });
}

#[test]
fn missing_and_wrong_credentials_are_verified_and_refused_before_persistence_or_parsing() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let wrong = SecretBytes::from_text("Bearer synthetic-wrong-test-only");
        let host = fixture.host();
        for authorization in [None, Some(&wrong)] {
            let result = host.handle_request(request(b"not JSON", authorization)).await;
            assert_eq!(result, Err(RapError::Unauthorized));
            fixture.assert_unchanged(&before).await;
        }
        assert_eq!(fixture.verifier.calls(), 2, "missing credentials also reach policy");
    });
}

#[test]
fn authenticated_callbacks_cannot_substitute_session_operation_or_provider_call_identity() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        for field in ["group_id", "id", "call_id"] {
            let mut value = callback();
            value[field] = json!("unrelated-identity");
            let bytes = serde_json::to_vec(&value).expect("wire callback");
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::ScopeMismatch),
                "refuse substituted {field}"
            );
            fixture.assert_unchanged(&before).await;
        }
        for missing in [Value::Null, json!("")] {
            let mut value = callback();
            value["call_id"] = missing;
            let bytes = serde_json::to_vec(&value).expect("wire callback");
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::ScopeMismatch)
            );
            fixture.assert_unchanged(&before).await;
        }
    });
}

#[test]
fn an_authenticated_different_producer_cannot_complete_another_producers_operation() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let other = ProducerId::new("other-configured-service").expect("other producer");
        let verifier = Arc::new(TestVerifier::new(other.clone()));
        let host = fixture.host_for(fixture.store.clone(), other, verifier.clone(), operation());
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let authorization = credential();
        assert_eq!(
            host.handle_request(request(&bytes, Some(&authorization))).await,
            Err(RapError::UnknownOperation)
        );
        assert_eq!(verifier.calls(), 1);
        fixture.assert_unchanged(&before).await;
    });
}

#[test]
fn callback_configuration_does_not_register_an_operation_without_a_worker_claim() {
    block_on(async {
        let fixture = Fixture::seeded(false).await;
        let before = fixture.stored().await;
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let authorization = credential();
        assert_eq!(
            fixture
                .host()
                .handle_request(request(&bytes, Some(&authorization)))
                .await,
            Err(RapError::UnknownOperation)
        );
        fixture.assert_unchanged(&before).await;
    });
}

#[test]
fn a_configured_read_only_route_refuses_a_different_registered_tool() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let mut different = operation();
        different.call.name = ToolName::new("unconfigured_tool").expect("other tool");
        let host = fixture.host_for(fixture.store.clone(), producer(), fixture.verifier.clone(), different);
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let authorization = credential();
        assert_eq!(
            host.handle_request(request(&bytes, Some(&authorization))).await,
            Err(RapError::ScopeMismatch)
        );
        fixture.assert_unchanged(&before).await;
    });
}

#[test]
fn an_exact_terminal_retry_after_reconstruction_returns_the_same_receipt_without_an_append() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let authorization = credential();
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let first = fixture
            .host()
            .handle_request(request(&bytes, Some(&authorization)))
            .await
            .expect("first durable callback");
        let before = fixture.stored().await;
        let retry = fixture
            .host()
            .handle_request(request(&bytes, Some(&authorization)))
            .await
            .expect("exact retry must recover original acknowledgement");
        assert_eq!(retry, first);
        fixture.assert_unchanged(&before).await;
        assert_eq!(fixture.inbox.pending().await.expect("pending result").len(), 1);
        assert_eq!(fixture.verifier.calls(), 2, "retries also authenticate");
    });
}

#[test]
fn changed_text_under_a_retained_terminal_identity_conflicts_without_replacing_the_result() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let authorization = credential();
        let mut value = callback();
        let bytes = serde_json::to_vec(&value).expect("wire callback");
        fixture
            .host()
            .handle_request(request(&bytes, Some(&authorization)))
            .await
            .expect("first durable callback");
        let before = fixture.stored().await;
        value["text"] = json!("changed completion");
        let changed = serde_json::to_vec(&value).expect("changed callback");
        assert_eq!(
            fixture
                .host()
                .handle_request(request(&changed, Some(&authorization)))
                .await,
            Err(RapError::Conflict)
        );
        fixture.assert_unchanged(&before).await;
        assert_eq!(
            fixture.inbox.pending().await.expect("pending result")[0].result.output,
            "sample is ready"
        );
    });
}

#[test]
fn an_unacknowledged_append_never_returns_callback_success_and_same_identity_can_recover() {
    block_on(async {
        for persisted in [false, true] {
            let fixture = Fixture::seeded(true).await;
            let authorization = credential();
            let bytes = serde_json::to_vec(&callback()).expect("wire callback");
            if persisted {
                fixture.store.fail_next_append_after_write();
            } else {
                fixture.store.fail_next_append();
            }
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::PersistenceUnacknowledged)
            );
            let pending = fixture.inbox.pending().await.expect("inspect uncertain append");
            assert_eq!(pending.len(), usize::from(persisted));
            let original = pending.first().map(|pending| pending.receipt.clone());
            let ack = fixture
                .host()
                .handle_request(request(&bytes, Some(&authorization)))
                .await
                .expect("retry exact original identity after storage recovers");
            if let Some(original) = original {
                assert_eq!(ack.receipt, original);
            }
            assert_eq!(fixture.inbox.pending().await.expect("single durable result").len(), 1);
            fixture.assert_no_egress();
        }
    });
}

#[test]
fn request_method_and_content_type_are_checked_before_persistence() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        let bytes = serde_json::to_vec(&callback()).expect("wire callback");
        let mut wrong_method = request(&bytes, Some(&authorization));
        wrong_method.method = Method::Get;
        assert_eq!(
            fixture.host().handle_request(wrong_method).await,
            Err(RapError::MethodNotAllowed)
        );
        fixture.assert_unchanged(&before).await;
        for content_type in [None, Some("text/plain"), Some("application/json; charset=latin1")] {
            let mut wrong_type = request(&bytes, Some(&authorization));
            wrong_type.content_type = content_type;
            assert_eq!(
                fixture.host().handle_request(wrong_type).await,
                Err(RapError::UnsupportedMediaType)
            );
            fixture.assert_unchanged(&before).await;
        }
    });
}

#[test]
fn malformed_missing_duplicate_and_unknown_schema_fields_never_reach_the_inbox() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        let mut missing = callback();
        missing.as_object_mut().expect("object").remove("text");
        let mut wrong_text = callback();
        wrong_text["text"] = json!(42);
        let mut unknown = callback();
        unknown["unexpected"] = json!("untrusted-body-marker");
        let mut wire_authority = callback();
        wire_authority["user_id"] = json!("claimed-owner");
        wire_authority["thread_ancestors"] = json!(["other-session"]);
        let mut missing_call = callback();
        missing_call.as_object_mut().expect("object").remove("call_id");
        let duplicate = br#"{"type":"tool_result","group_id":"rap-session","id":"status-operation","call_id":"provider-call-original","text":"first","text":"second"}"#.to_vec();
        for bytes in [
            b"{".to_vec(),
            vec![0xff],
            b"[]".to_vec(),
            b"null".to_vec(),
            serde_json::to_vec(&missing).expect("missing text"),
            serde_json::to_vec(&wrong_text).expect("wrong text"),
            serde_json::to_vec(&unknown).expect("unknown field"),
            serde_json::to_vec(&wire_authority).expect("untrusted authority"),
            duplicate,
        ] {
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::InvalidPayload)
            );
            fixture.assert_unchanged(&before).await;
        }
        let bytes = serde_json::to_vec(&missing_call).expect("missing secondary call identity");
        assert_eq!(
            fixture
                .host()
                .handle_request(request(&bytes, Some(&authorization)))
                .await,
            Err(RapError::ScopeMismatch)
        );
        fixture.assert_unchanged(&before).await;
    });
}

#[test]
fn encoded_and_decoded_byte_limits_refuse_oversized_callbacks_without_persistence() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        let mut large_text = callback();
        large_text["text"] = json!("x".repeat(MAX_CALLBACK_TEXT_BYTES + 1));
        let mut large_utf8 = callback();
        large_utf8["text"] = json!("é".repeat(MAX_CALLBACK_TEXT_BYTES / 2 + 1));
        for bytes in [
            vec![b' '; MAX_CALLBACK_BODY_BYTES + 1],
            serde_json::to_vec(&large_text).expect("oversized decoded text"),
            serde_json::to_vec(&large_utf8).expect("byte rather than character limit"),
        ] {
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::TooLarge)
            );
            fixture.assert_unchanged(&before).await;
        }
    });
}

#[test]
fn deeply_nested_json_is_refused_without_journal_mutation() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        let deep = format!("{}0{}", "[".repeat(256), "]".repeat(256));
        assert_eq!(
            fixture
                .host()
                .handle_request(request(deep.as_bytes(), Some(&authorization)))
                .await,
            Err(RapError::InvalidPayload)
        );
        fixture.assert_unchanged(&before).await;
    });
}

#[test]
fn images_structured_content_and_subscription_setup_are_explicitly_unsupported() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        let mut image = callback();
        image["content"] = json!([{"type":"image","data":"AA==","mediaType":"image/png"}]);
        let mut malformed_image = callback();
        malformed_image["content"] = json!([{"type":"image","data":"invalid-base64","mediaType":"invalid"}]);
        let mut text_content = callback();
        text_content["content"] = json!([{"type":"text","text":"structured text"}]);
        let mut many_content = callback();
        many_content["content"] = json!(vec![json!({"type":"text","text":"item"}); 256]);
        let mut display_image = callback();
        display_image["display_as"] = json!([{"type":"image","content":{"data":"AA==","mediaType":"image/png"}}]);
        let mut subscribe = callback();
        subscribe["subscription"] = json!(true);
        for value in [
            image,
            malformed_image,
            text_content,
            many_content,
            display_image,
            subscribe,
        ] {
            let bytes = serde_json::to_vec(&value).expect("unsupported media callback");
            assert_eq!(
                fixture
                    .host()
                    .handle_request(request(&bytes, Some(&authorization)))
                    .await,
                Err(RapError::Unsupported)
            );
            fixture.assert_unchanged(&before).await;
        }
    });
}

#[test]
fn subscription_events_without_delivery_identity_choices_and_migration_never_acknowledge() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let before = fixture.stored().await;
        let authorization = credential();
        for value in [
            json!({"type":"subscription_event","group_id":"rap-session",
                "tool_call_id":"status-operation","text":"repeated observation"}),
            json!({"type":"user_choice","group_id":"rap-session","id":"status-operation",
                "text":"choose","choices":["continue"]}),
            json!({"type":"oauth","group_id":"rap-session","id":"status-operation"}),
            json!({"type":"migration","group_id":"rap-session","id":"status-operation"}),
            json!({"type":"view_update","group_id":"rap-session","id":"status-operation"}),
            json!({"type":"unknown","group_id":"rap-session","id":"status-operation"}),
        ] {
            let bytes = serde_json::to_vec(&value).expect("unsupported callback");
            for _ in 0..2 {
                assert_eq!(
                    fixture
                        .host()
                        .handle_request(request(&bytes, Some(&authorization)))
                        .await,
                    Err(RapError::Unsupported)
                );
                fixture.assert_unchanged(&before).await;
            }
        }
    });
}

#[test]
fn public_request_debug_and_error_diagnostics_never_include_credentials_or_body_bytes() {
    block_on(async {
        let fixture = Fixture::seeded(true).await;
        let authorization = credential();
        let body = b"synthetic-private-body-marker";
        let request = request(body, Some(&authorization));
        let debug = format!("{request:?}");
        assert!(!debug.contains(authorization.expose_text()), "redact credential bytes");
        assert!(
            !debug.contains(std::str::from_utf8(body).expect("marker")),
            "redact body bytes"
        );
        let error = fixture
            .host()
            .handle_request(request)
            .await
            .expect_err("malformed callback");
        assert_eq!(error, RapError::InvalidPayload);
        let diagnostic = format!("{error:?}: {error}");
        assert!(!diagnostic.contains(authorization.expose_text()), "sanitize errors");
        assert!(
            !diagnostic.contains(std::str::from_utf8(body).expect("marker")),
            "sanitize errors"
        );
    });
}
