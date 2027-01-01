#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_nats::ConnectOptions;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use trogon_connector_relay::{
    AcquisitionOutcome, BrokerAcquisitionClient, BrokerAcquisitionConfig, BrokerRoute, BrokerServiceXkey, ExecutorXkey,
    RequestDigest,
};
use trogon_nats::test_support::CoreTestServer;
use trogon_secrets_service::AdmissionLimit;
use trogon_secrets_service::ReleaseCaller;
use trogon_secrets_service::broker_nats::{BrokerEndpoint, CredentialReplyPublisher, serve};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, InvocationId, ProjectResourceParent,
    ProxyBindingId, ProxyBindingRef,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionFailure, AcquisitionId, AcquisitionPurpose,
    AcquisitionRef, AcquisitionStatus, ConnectorCredentialUse, CredentialReply, GetCredentialAcquisitionRequest,
    SealedCredentialReply, acquisition_purpose, connector_credential_use, credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

const SERVICE: &str = "connection-relay";
const PROJECT: &str = "execution";
const GRANT: &str = "grant-1";
const INVOCATION: &str = "invocation-1";

fn request() -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId {
                            value: GRANT.to_owned(),
                        }
                        .into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: PROJECT.to_owned(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: "binding-1".to_owned(),
                    }
                    .into(),
                },
            ))),
        }
        .into(),
        invocation_id: InvocationId {
            value: INVOCATION.to_owned(),
        }
        .into(),
        correlation_id: AuditCorrelationId {
            value: "correlation-1".to_owned(),
        }
        .into(),
        purpose: AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }
        .into(),
    }
}

fn acquisition_ref(tenant: &str) -> AcquisitionRef {
    let mut hasher = Sha256::new();
    for field in [
        "trogon/credential-broker/acquisition/v1",
        tenant,
        PROJECT,
        GRANT,
        INVOCATION,
    ] {
        let bytes = field.as_bytes();
        hasher.update((bytes.len() as u32).to_be_bytes());
        hasher.update(bytes);
    }
    AcquisitionRef {
        tenant_id: NodeId {
            value: tenant.to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: PROJECT.to_owned(),
            }
            .into(),
        }
        .into(),
        acquisition_id: AcquisitionId {
            sha256: hasher.finalize().to_vec(),
        }
        .into(),
    }
}

struct Fixture {
    broker_xkey: XKey,
    executor_public: String,
    tenant: String,
}

impl BrokerEndpoint for Fixture {
    async fn acquire(
        &self,
        caller: &ReleaseCaller,
        _request: AcquireCredentialRequest,
        original_payload: &[u8],
        reply: &mut CredentialReplyPublisher<'_>,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        assert_eq!(caller.runtime_service().as_str(), SERVICE);
        let recipient = XKey::from_public_key(&self.executor_public).unwrap();
        let message = CredentialReply {
            acquisition_ref: acquisition_ref(&self.tenant).into(),
            request_digest: RequestDigest::of(original_payload).as_digest().clone().into(),
            access_metadata: AcquiredAccessMetadata {
                credential_generation: 1,
                provider_expiry: AccessExpiry {
                    evidence: Some(Evidence::Unknown(Box::default())),
                }
                .into(),
                valid_until: Timestamp {
                    seconds: 4_000_000_000,
                    nanos: 0,
                    ..Default::default()
                }
                .into(),
            }
            .into(),
            credential: Some(credential_reply::Credential::AccessCredential(
                b"linear-read-token".to_vec(),
            )),
        };
        let sealed = self.broker_xkey.seal(&message.encode_to_vec(), &recipient).unwrap();
        reply
            .publish(SealedCredentialReply {
                xkey_sealed_reply: sealed,
            })
            .await
            .unwrap();
        Ok(AcquisitionStatus::default())
    }

    async fn get(
        &self,
        _caller: &ReleaseCaller,
        _request: GetCredentialAcquisitionRequest,
    ) -> Result<AcquisitionStatus, AcquisitionFailure> {
        Ok(AcquisitionStatus::default())
    }
}

#[tokio::test]
async fn protected_client_acquires_through_the_real_broker_transport() {
    let tenant = KeyPair::new_account().public_key();
    let server_key = KeyPair::new_user();
    let executor_key = KeyPair::new_user();
    let tenant_key = KeyPair::new_user();
    let request_subject =
        format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.AcquireCredential");
    let get_subject =
        format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.GetCredentialAcquisition");
    let inbox_prefix = format!("_INBOX.{tenant}.service.{SERVICE}");
    let config = format!(
        r#"
        accounts {{
            PLATFORM {{
                users: [
                    {{ nkey: "{}" }},
                    {{ nkey: "{}", permissions: {{
                        publish: ["{request_subject}", "{get_subject}"],
                        subscribe: ["{inbox_prefix}.>"]
                    }} }}
                ]
            }}
            {tenant} {{
                users: [{{ nkey: "{}" }}]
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
    let executor_xkey = ExecutorXkey::generate();
    let fixture = Arc::new(Fixture {
        broker_xkey: XKey::new(),
        executor_public: executor_xkey.public_key(),
        tenant: tenant.clone(),
    });
    let shutdown = CancellationToken::new();
    let serving = tokio::spawn(serve(
        server,
        Arc::clone(&fixture),
        AdmissionLimit::default(),
        shutdown.clone(),
    ));
    let route = BrokerRoute::new(&tenant, SERVICE).unwrap();
    let config = BrokerAcquisitionConfig::new(
        route,
        BrokerServiceXkey::from_public_key(&fixture.broker_xkey.public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let client = BrokerAcquisitionClient::new(executor.clone(), config);

    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.acquire(&request()).await {
                Ok(outcome) => break outcome,
                Err(trogon_connector_relay::AcquisitionClientError::Transport(error))
                    if error.kind() == async_nats::RequestErrorKind::NoResponders =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => panic!("broker transport acceptance failed: {error}"),
            }
        }
    })
    .await
    .unwrap();
    let AcquisitionOutcome::Credential(credential) = outcome else {
        panic!("expected credential");
    };
    assert_eq!(credential.material().as_bearer(), Some(b"linear-read-token".as_slice()));

    let refused = tenant_client
        .request(request_subject, request().encode_to_vec().into())
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), async_nats::RequestErrorKind::NoResponders);

    shutdown.cancel();
    serving.await.unwrap().unwrap();
}
