use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_nats::{ConnectOptions, RequestErrorKind};
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::{KeyPair, XKey};
use trogon_nats::test_support::CoreTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, InvocationId, ProjectResourceParent, ProxyBindingId,
    ProxyBindingRef,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionPurpose, ConnectorCredentialUse, acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;

fn message(subject: String, reply: Option<String>) -> Message {
    Message {
        subject: subject.into(),
        reply: reply.map(Into::into),
        payload: Default::default(),
        headers: None,
        status: None,
        description: None,
        length: 0,
    }
}

#[test]
fn route_admits_only_the_service_and_tenant_named_by_its_reply_inbox() {
    let tenant = KeyPair::new_account().public_key();
    let other_tenant = KeyPair::new_account().public_key();
    let service = "connection-relay";
    let prefix = format!("{tenant}.secrets-broker.v1.service.{service}.CredentialBrokerService");
    let acquire = format!("{prefix}.AcquireCredential");
    let get = format!("{prefix}.GetCredentialAcquisition");
    let reply = format!("_INBOX.{tenant}.service.{service}.nonce.counter");
    let (caller, method) = admitted_route(&message(acquire.clone(), Some(reply.clone()))).unwrap();
    assert_eq!(caller.tenant().as_str(), tenant);
    assert_eq!(caller.runtime_service().as_str(), service);
    assert_eq!(method, Method::Acquire);
    let (_, method) = admitted_route(&message(get, Some(reply.clone()))).unwrap();
    assert_eq!(method, Method::Get);

    for wrong_reply in [
        format!("_INBOX.{other_tenant}.service.{service}.nonce"),
        format!("_INBOX.{tenant}.service.{service}-other.nonce"),
        format!("_INBOX.{tenant}.service.{service}."),
        format!("_INBOX.{tenant}.service.{service}.>"),
        format!("{tenant}.events.v1.records"),
    ] {
        assert!(admitted_route(&message(acquire.clone(), Some(wrong_reply))).is_none());
    }
    assert!(admitted_route(&message(acquire, None)).is_none());

    for wrong_subject in [
        format!("{prefix}.AcquireCredential.more"),
        format!("{prefix}.DispatchAcquisition"),
        format!("{tenant}.secrets.v1.service.{service}.CredentialBrokerService.AcquireCredential"),
        format!("{tenant}.secrets-broker.v1.agent.{service}.CredentialBrokerService.AcquireCredential"),
    ] {
        assert!(admitted_route(&message(wrong_subject, Some(reply.clone()))).is_none());
    }
}

struct RecordingEndpoint {
    ciphertext: Vec<u8>,
    requests: AtomicUsize,
}

fn denied() -> AcquisitionFailure {
    AcquisitionFailure {
        reason: AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED.into(),
        ..Default::default()
    }
}

impl BrokerEndpoint for RecordingEndpoint {
    async fn acquire(
        &self,
        _caller: &ReleaseCaller,
        request: AcquireCredentialRequest,
        original_payload: &[u8],
        reply: &mut CredentialReplyPublisher<'_>,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if original_payload != request.encode_to_vec() {
            return Err(denied());
        }
        let sealed = SealedCredentialReply {
            xkey_sealed_reply: self.ciphertext.clone(),
        };
        reply.publish(sealed.clone()).await.unwrap();
        assert_eq!(
            reply.publish(sealed).await,
            Err(CredentialReplyPublishError::AlreadyAttempted)
        );
        Err(denied())
    }

    async fn get(
        &self,
        _caller: &ReleaseCaller,
        _request: GetCredentialAcquisitionRequest,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        Err(denied())
    }
}

#[tokio::test]
async fn scoped_platform_executor_gets_one_sealed_reply_and_tenant_cannot_reach_broker() {
    let tenant = KeyPair::new_account().public_key();
    let server_key = KeyPair::new_user();
    let executor_key = KeyPair::new_user();
    let tenant_key = KeyPair::new_user();
    let service = "connection-relay";
    let request_subject =
        format!("{tenant}.secrets-broker.v1.service.{service}.CredentialBrokerService.AcquireCredential");
    let inbox_prefix = format!("_INBOX.{tenant}.service.{service}");
    let config = format!(
        r#"
        accounts {{
            PLATFORM {{
                users: [
                    {{ nkey: "{}" }},
                    {{ nkey: "{}", permissions: {{
                        publish: ["{request_subject}"], subscribe: ["{inbox_prefix}.>"]
                    }} }}
                ]
                exports: [{{ service: "*.secrets.v1.>", account_token_position: 1 }}]
            }}
            {tenant} {{
                users: [{{ nkey: "{}" }}]
                imports: [{{ service: {{ account: PLATFORM, subject: "{tenant}.secrets.v1.>" }}, to: "secrets.v1.>" }}]
            }}
        }}
        "#,
        server_key.public_key(),
        executor_key.public_key(),
        tenant_key.public_key(),
    );
    let nats = CoreTestServer::start_with_config(&config).await;
    let server = ConnectOptions::new()
        .nkey(server_key.seed().unwrap())
        .connect(nats.address())
        .await
        .unwrap();
    let executor = ConnectOptions::new()
        .nkey(executor_key.seed().unwrap())
        .custom_inbox_prefix(&inbox_prefix)
        .connect(nats.address())
        .await
        .unwrap();
    let tenant_client = ConnectOptions::new()
        .nkey(tenant_key.seed().unwrap())
        .connect(nats.address())
        .await
        .unwrap();
    let sender = XKey::new();
    let recipient = XKey::new();
    let fixture = b"transport fixture";
    let endpoint = Arc::new(RecordingEndpoint {
        ciphertext: sender.seal(fixture, &recipient).unwrap(),
        requests: AtomicUsize::new(0),
    });
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(serve(
        server,
        Arc::clone(&endpoint),
        AdmissionLimit::default(),
        shutdown.clone(),
    ));

    let request = AcquireCredentialRequest {
        r#use: ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId { value: "grant".into() }.into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: "execution".into(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: "binding".into(),
                    }
                    .into(),
                },
            ))),
        }
        .into(),
        invocation_id: InvocationId {
            value: "invocation".into(),
        }
        .into(),
        correlation_id: AuditCorrelationId {
            value: "correlation".into(),
        }
        .into(),
        purpose: AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Default::default())),
        }
        .into(),
    }
    .encode_to_vec();
    let response = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match executor.request(request_subject.clone(), request.clone().into()).await {
                Ok(reply) => break reply,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => tokio::task::yield_now().await,
                Err(error) => panic!("broker request failed: {error}"),
            }
        }
    })
    .await
    .unwrap();
    let decoded =
        decode_reply::<AcquireCredentialResponse>(response.headers.as_ref(), &response.payload, ContentType::Protobuf)
            .unwrap();
    let Some(acquire_credential_response::Result::Credential(sealed)) = decoded.result else {
        panic!("expected original sealed reply");
    };
    assert_eq!(recipient.open(&sealed.xkey_sealed_reply, &sender).unwrap(), fixture);

    let invalid = executor
        .request(request_subject.clone(), Default::default())
        .await
        .unwrap();
    assert!(
        decode_reply::<AcquireCredentialResponse>(invalid.headers.as_ref(), &invalid.payload, ContentType::Protobuf)
            .is_err()
    );
    let duplicate = executor
        .request(
            request_subject.clone(),
            [request.as_slice(), request.as_slice()].concat().into(),
        )
        .await
        .unwrap();
    assert!(
        decode_reply::<AcquireCredentialResponse>(
            duplicate.headers.as_ref(),
            &duplicate.payload,
            ContentType::Protobuf
        )
        .is_err(),
        "duplicate singular fields must fail before admission"
    );
    let refused = tenant_client
        .request(request_subject, request.into())
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), RequestErrorKind::NoResponders);
    shutdown.cancel();
    running.await.unwrap().unwrap();
    assert_eq!(endpoint.requests.load(Ordering::Relaxed), 1);
}
