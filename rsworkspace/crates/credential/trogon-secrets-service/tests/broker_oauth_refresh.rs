#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Local Broker acceptance for a refresh-required stored OAuth acquisition.
//!
//! Drives the Broker over scoped NATS with real JetStream histories and a separate
//! restore authority, OpenBao KV v2, OpenBao Transit, and a loopback OAuth server.
//! Admission supplies fixture grant facts and reads the protected executor registration.

use async_nats::{HeaderMap, RequestErrorKind};
use axum::{Form, Json, Router, extract::State, http::StatusCode, routing::post};
use buffa::{Message as _, MessageName as _};
use grpc_nats_micro::{ContentType, constants::HEADER_CONTENT_TYPE, status_codec::decode_reply};
use std::sync::atomic::AtomicUsize;
use std::time::UNIX_EPOCH;
use tokio::{net::TcpListener, task::JoinSet};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_key_management_openbao::no_redirect_client;
use trogon_secrets_service::broker_credential_history::credential_history_stream_id;
use trogon_secrets_service::provider_grants::ProviderRequestBody;
use trogonai_credential_broker_proto::custody::v1alpha1::{CustodyOperationEvent, custody_operation_event};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialResponse, AcquisitionReplyReserved, CredentialReply, GetCredentialAcquisitionRequest,
    GetCredentialAcquisitionResponse, SealedCredentialReply, acquire_credential_response, acquisition_status,
    credential_reply, get_credential_acquisition_response,
};

#[path = "support/openbao.rs"]
mod openbao_fixture;
const AUTHORIZATION_GENERATION: u64 = 2;
include!("support/broker_runtime.rs");

#[derive(Clone)]
struct FixtureProvider {
    endpoint: url::Url,
    http: reqwest::Client,
}

#[async_trait]
impl ProviderHttp for FixtureProvider {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        let ProviderRequestBody::Form(fields) = request.body else {
            panic!("refresh must use a form request");
        };
        let response = self
            .http
            .post(self.endpoint.clone())
            .form(&fields)
            .timeout(request.timeout)
            .send()
            .await
            .map_err(|_| ProviderHttpError::NoResponse)?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|_| ProviderHttpError::NoResponse)?
            .to_vec();
        Ok(ProviderHttpResponse {
            status,
            retry_after: None,
            body,
        })
    }
}

#[derive(serde::Deserialize)]
struct RefreshForm {
    grant_type: String,
    refresh_token: String,
}

async fn provider_refresh(
    State(calls): State<Arc<AtomicUsize>>,
    Form(form): Form<RefreshForm>,
) -> (StatusCode, Json<serde_json::Value>) {
    if form.grant_type != "refresh_token"
        || form.refresh_token != "refresh-1"
        || calls.fetch_add(1, Ordering::SeqCst) != 0
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid_grant"})),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "access_token": "new-access",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "new-refresh",
            "scope": "read",
        })),
    )
}

async fn broker_request<R, S>(executor: &Client, subject: &str, request: &R) -> S
where
    R: buffa::Message,
    S: buffa::Message + serde::de::DeserializeOwned,
{
    let response = tokio::time::timeout(Duration::from_secs(6), async {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
        let payload = bytes::Bytes::from(request.encode_to_vec());
        loop {
            match executor
                .request_with_headers(subject.to_owned(), headers.clone(), payload.clone())
                .await
            {
                Ok(response) => break response,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(error) => panic!("Broker request failed: {error}"),
            }
        }
    })
    .await
    .expect("Broker reply deadline");
    decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf).expect("decode Broker reply")
}

async fn acquire_over_nats(
    executor: &Client,
    subject: &str,
    request: &AcquireCredentialRequest,
) -> acquire_credential_response::Result {
    let reply: AcquireCredentialResponse = broker_request(executor, subject, request).await;
    reply.result.expect("acquisition result")
}

fn opened_reply(sealed: &SealedCredentialReply, recipient: &XKey, sender: &XKey) -> CredentialReply {
    let plaintext = recipient
        .open(&sealed.xkey_sealed_reply, sender)
        .expect("open sealed credential");
    CredentialReply::decode_from_slice(&plaintext).expect("decode credential reply")
}

async fn event_receipts(store: &impl StreamRead<str>, stream_id: &str, stream: &str) -> Vec<serde_json::Value> {
    store
        .read_stream(ReadStreamRequest {
            stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap_or_else(|_| panic!("could not read {stream}"))
        .events
        .into_iter()
        .map(|entry| {
            let event_type = entry.event.r#type;
            let action = if event_type == CustodyOperationEvent::FULL_NAME {
                let envelope = CustodyOperationEvent::decode_from_slice(&entry.event.content).expect("custody event");
                match envelope.event.expect("custody event variant") {
                    custody_operation_event::Event::Claimed(_) => "Claimed",
                    custody_operation_event::Event::RefreshLinked(_) => "RefreshLinked",
                    custody_operation_event::Event::ConsumptiveExchangeReserved(_) => "ConsumptiveExchangeReserved",
                    custody_operation_event::Event::OutcomeUnknown(_) => "OutcomeUnknown",
                    custody_operation_event::Event::Succeeded(_) => "Succeeded",
                    custody_operation_event::Event::Failed(_) => "Failed",
                }
            } else {
                event_type.rsplit('.').next().expect("event name")
            };
            serde_json::json!({
                "stream": stream,
                "position": entry.stream_position.to_string(),
                "recorded_at": entry.recorded_at.to_rfc3339(),
                "event_type": event_type,
                "action": action,
            })
        })
        .collect()
}

#[tokio::test]
async fn refresh_required_oauth_acquisition_commits_one_successor_and_retry_does_not_refresh_again() {
    trogon_std::tls::install_default_crypto_provider();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time")
        .as_secs();
    let tenant_account = KeyPair::new_account().public_key();
    let original = TokenSetPlaintext {
        access_token: SecretString::new("expired-access").expect("fixture token"),
        refresh_token: Some(SecretString::new("refresh-1").expect("fixture refresh token")),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                seconds: (now - 100) as i64,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: None,
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned()]),
        issuer: "https://issuer.example".to_owned(),
        resource: None,
        bundle_generation: 1,
        operation_id: "initial-op".to_owned(),
        fence: 1,
    };
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider fixture");
    let provider_address = listener.local_addr().expect("provider fixture address");
    let router = Router::new()
        .route("/token", post(provider_refresh))
        .with_state(Arc::clone(&provider_calls));
    let mut provider_task = JoinSet::new();
    provider_task.spawn(async move { axum::serve(listener, router).await.expect("serve provider fixture") });
    let provider = FixtureProvider {
        endpoint: url::Url::parse(&format!("http://{provider_address}/token")).unwrap(),
        http: no_redirect_client().unwrap(),
    };
    let mut servers = Vec::new();
    let mut broker = BrokerFixture::start(
        &mut servers,
        &tenant_account,
        "connection-1",
        original,
        TokenEndpoint::parse("https://provider.example.invalid/token").unwrap(),
        None,
        provider,
        OpenBaoFixture::start().await,
    )
    .await;
    let executor = broker.executor.clone();
    let executor_xkey = broker.executor_xkey.clone();
    let service_xkey = broker.service_xkey.clone();
    let prefix = format!("{tenant_account}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService");
    let acquire_subject = format!("{prefix}.AcquireCredential");
    let get_subject = format!("{prefix}.GetCredentialAcquisition");
    let secret_ref = secret_ref();
    let request = acquire_request("invocation-1");
    let acquire_credential_response::Result::Credential(sealed) =
        acquire_over_nats(&executor, &acquire_subject, &request).await
    else {
        panic!("first acquisition must return a sealed credential");
    };
    let reply = opened_reply(&sealed, &executor_xkey, &service_xkey);
    let get_request = GetCredentialAcquisitionRequest {
        acquisition_ref: reply.acquisition_ref.clone(),
    };
    let status_reply: GetCredentialAcquisitionResponse = broker_request(&executor, &get_subject, &get_request).await;
    let Some(get_credential_acquisition_response::Result::Status(status)) = status_reply.result else {
        panic!("GetCredentialAcquisition must return redacted status");
    };
    assert_eq!(status.acquisition_ref, reply.acquisition_ref);
    assert!(matches!(
        status.custody,
        Some(acquisition_status::Custody::Succeeded(_))
    ));
    assert_eq!(
        reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    match reply.credential {
        Some(credential_reply::Credential::AccessCredential(token)) => {
            assert!(token == b"new-access");
        }
        _ => panic!("expected an access credential"),
    }
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    let snapshot = broker.history.load(&secret_ref).await.unwrap();
    let credential = snapshot.present().expect("credential");
    assert_eq!(credential.bundle_generation, Some(2));
    assert_eq!(
        credential.current_version.as_option().map(|version| version.version),
        Some(2)
    );
    assert!(credential.unsettled_refresh.as_option().is_none());

    broker.restart().await;
    let later = acquire_request("invocation-2");
    let acquire_credential_response::Result::Credential(later_sealed) =
        acquire_over_nats(&executor, &acquire_subject, &later).await
    else {
        panic!("later invocation must return a sealed credential");
    };
    let later_reply = opened_reply(&later_sealed, &executor_xkey, &service_xkey);
    assert_eq!(
        later_reply
            .access_metadata
            .as_option()
            .map(|metadata| metadata.credential_generation),
        Some(2)
    );
    let Some(credential_reply::Credential::AccessCredential(token)) = later_reply.credential else {
        panic!("restarted broker must release the rotated credential");
    };
    assert!(token == b"new-access");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    // The original request can only recover metadata after its one publication.
    let acquire_credential_response::Result::Status(retry) =
        acquire_over_nats(&executor, &acquire_subject, &request).await
    else {
        panic!("retry must return status without republishing the credential");
    };
    assert_eq!(retry.acquisition_ref, status.acquisition_ref);
    assert!(matches!(retry.custody, Some(acquisition_status::Custody::Succeeded(_))));
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    broker.key_paused.store(true, Ordering::SeqCst);
    let rejected = acquire_request("invocation-after-key-pause");
    let acquire_credential_response::Result::Status(rejected) =
        acquire_over_nats(&executor, &acquire_subject, &rejected).await
    else {
        panic!("a paused key must return failure status without publishing credentials");
    };
    let Some(acquisition_status::Custody::Failed(failure)) = rejected.custody else {
        panic!("a paused key must fail custody");
    };
    assert_eq!(
        failure.reason.as_known(),
        Some(trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason::KeyDenied)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    broker.key_paused.store(false, Ordering::SeqCst);
    broker.withdraw().await;
    let withdrawn = acquire_request("invocation-after-executor-withdrawal");
    let acquire_credential_response::Result::Status(withdrawn) =
        acquire_over_nats(&executor, &acquire_subject, &withdrawn).await
    else {
        panic!("a withdrawn executor must receive metadata only");
    };
    let Some(acquisition_status::Custody::Failed(failure)) = withdrawn.custody else {
        panic!("a withdrawn executor must fail custody");
    };
    assert_eq!(
        failure.reason.as_known(),
        Some(trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason::Denied)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);

    broker.stop().await;
    let stores = &broker.stores;
    let history = &broker.history;
    let initial_id = acquisition_stream_id(status.acquisition_ref.as_option().expect("original reference")).unwrap();
    let later_id = acquisition_stream_id(later_reply.acquisition_ref.as_option().expect("later reference")).unwrap();
    let credential_id = credential_history_stream_id(&parent(), &secret_ref).unwrap();
    let mut receipts = event_receipts(history.inner(), &credential_id, "Credential history").await;
    let orig = event_receipts(&stores.acquisition, &initial_id, "Initial acquisition").await;
    assert_eq!(
        orig.iter()
            .filter(|event| event["event_type"] == AcquisitionReplyReserved::FULL_NAME)
            .count(),
        1
    );
    let orig_custody = event_receipts(&stores.custody, &initial_id, "Initial custody operation").await;
    assert_eq!(
        orig_custody
            .iter()
            .filter(|event| event["action"] == "RefreshLinked")
            .count(),
        1
    );
    receipts.extend(orig);
    receipts.extend(orig_custody);
    receipts.extend(event_receipts(&stores.acquisition, &later_id, "Later acquisition").await);
    receipts.extend(event_receipts(&stores.custody, &later_id, "Later custody operation").await);
    let rejected_id = acquisition_stream_id(rejected.acquisition_ref.as_option().expect("rejected reference")).unwrap();
    receipts.extend(event_receipts(&stores.acquisition, &rejected_id, "Acquisition after key pause").await);
    receipts.extend(event_receipts(&stores.custody, &rejected_id, "Custody after key pause").await);
    let ledger = serde_json::json!({
        "jetstream_events": receipts,
        "provider_fixture_calls": provider_calls.load(Ordering::SeqCst),
        "sealed_replies_after_original_retry": 0,
    });
    println!("BROKER_ACQUISITION_LEDGER {ledger}");
}
