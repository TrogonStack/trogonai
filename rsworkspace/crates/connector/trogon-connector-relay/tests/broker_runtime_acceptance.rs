#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_nats::ConnectOptions;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use trogon_connector_relay::{
    AcquisitionOutcome, BrokerAcquisitionClient, BrokerAcquisitionConfig, BrokerRoute, BrokerServiceXkey, ExecutorXkey,
    LinearProviderTransport, LinearReadClient, ProviderHttpResponse, RequestDigest,
};
use trogon_nats::test_support::{CoreTestServer, JetStreamTestServer};
use trogon_secrets_service::broker::ports::{
    AdmissionLease, AdmittedAcquisition, BrokerAdmission, CustodyAdmission, CustodyAdmissionGrant, CustodyCallContext,
    CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest,
    TenantDirectory,
};
use trogon_secrets_service::broker::runtime::BrokerRuntime;
use trogon_secrets_service::broker::store::{RESTORE_FENCE_BUCKET, RestoreFence};
use trogon_secrets_service::broker::{BrokerStoreConfig, BrokerStores, CommittedCustody, CustodyRuntime};
use trogon_secrets_service::broker_nats::serve;
use trogon_secrets_service::{AdmissionLimit, TenantAccount};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionRef,
    ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef, CredentialRoleName, Digest, InvocationId,
    PrincipalId, ProjectResourceParent, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionEvidence, AcquisitionMethod, AcquisitionPurpose,
    AcquisitionRecipient, ConnectorCredentialUse, CredentialReply, SealedCredentialReply, StaticCredentialAcquisition,
    StaticCredentialKind, acquisition_method, acquisition_purpose, connector_credential_use, credential_reply,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

const SERVICE: &str = "connection-relay";
const PROJECT: &str = "execution";
const GRANT: &str = "grant-1";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";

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
            value: CORRELATION.to_owned(),
        }
        .into(),
        purpose: AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }
        .into(),
    }
}

fn digest() -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: vec![7; 32],
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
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
}

fn acceptance(
    context: &trogon_secrets_service::broker::ports::AdmissionContext,
    request: &AcquireCredentialRequest,
    executor_public: &str,
) -> AcquisitionEvidence {
    let grant_ref = grant_ref();
    let connection_ref = ConnectionRef {
        connection_id: ConnectionId {
            value: "connection-1".to_owned(),
        }
        .into(),
        configuration_digest: digest().into(),
        connector_release_ref: ConnectorReleaseRef {
            release_id: ConnectorReleaseId {
                value: "release-1".to_owned(),
            }
            .into(),
            definition_digest: digest().into(),
            resource_parent: ConnectorReleaseParent {
                connector_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            }
            .into(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "custody".to_owned(),
            }
            .into(),
        }
        .into(),
    };
    let permit = |kind| PolicyRuleRef {
        kind,
        subject: PolicySubject {
            subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
                value: "node-execution".to_owned(),
            }))),
        }
        .into(),
        stream_revision: 1,
    };
    AcquisitionEvidence {
        r#use: request.r#use.clone(),
        granted_use: GrantedUse {
            grant_ref: grant_ref.clone().into(),
            ..Default::default()
        }
        .into(),
        workload_use: Default::default(),
        delegated_use: Default::default(),
        connection_ref: connection_ref.into(),
        authorization_generation: 1,
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
        destination: EgressHost {
            host: "api.linear.app".to_owned(),
            port: 443,
        }
        .into(),
        method: AcquisitionMethod {
            method: Some(acquisition_method::Method::StaticCredential(Box::new(
                StaticCredentialAcquisition {
                    kind: StaticCredentialKind::ApiKey.into(),
                    binding_generation: 1,
                },
            ))),
        }
        .into(),
        recipient: AcquisitionRecipient {
            principal_id: PrincipalId {
                value: SERVICE.to_owned(),
            }
            .into(),
            registration_revision: 1,
            recovery_fence: 1,
            reply_key_sha256: Sha256::digest(executor_public.as_bytes()).to_vec(),
        }
        .into(),
        correlation_id: request.correlation_id.clone(),
        invocation_id: request.invocation_id.clone(),
        request_digest: context.request_digest().cloned().into(),
        deadline: Timestamp {
            seconds: 4_000_000_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        purpose: request.purpose.clone(),
        permit_ref: permit(PolicyRuleKind::ConnectionPermission.into()).into(),
        egress_policy_ref: permit(PolicyRuleKind::EgressPermission.into()).into(),
    }
}

struct FixtureAdmission {
    executor_public: String,
}

impl BrokerAdmission for FixtureAdmission {
    type Error = Infallible;
    type Lease = FixtureLease;

    async fn admit(
        &self,
        context: &trogon_secrets_service::broker::ports::AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<AdmittedAcquisition<Self::Lease>, Self::Error> {
        Ok(AdmittedAcquisition {
            acceptance: acceptance(context, request, &self.executor_public),
            lease: FixtureLease,
        })
    }

    async fn authorize_status(
        &self,
        _context: &trogon_secrets_service::broker::ports::AdmissionContext,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn reauthorize(
        &self,
        _context: &trogon_secrets_service::broker::ports::AdmissionContext,
        _lease: &Self::Lease,
        _acceptance: &AcquisitionEvidence,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct FixtureLease;

impl AdmissionLease for FixtureLease {
    type Error = Infallible;

    fn require_live(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(60)
    }
}

struct FixtureCustody {
    broker_xkey: XKey,
    executor_public: String,
    calls: Arc<AtomicUsize>,
}

struct FixtureCustodyAdmission {
    request_digest: Digest,
}

impl CustodyAdmission for FixtureCustodyAdmission {
    type Error = Infallible;

    async fn authorize(&self, context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        assert_eq!(context.correlation_id.value, CORRELATION);
        Ok(CustodyAdmissionGrant {
            acceptance: AcquisitionEvidence {
                request_digest: self.request_digest.clone().into(),
                ..Default::default()
            },
            credential_generation: 1,
        })
    }
}

impl CustodyMaterial for FixtureCustody {
    type Error = Infallible;

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let metadata = AcquiredAccessMetadata {
            credential_generation: request.credential_generation,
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
        };
        let reply = CredentialReply {
            acquisition_ref: request.operation.acquisition_ref,
            request_digest: request.acceptance.request_digest,
            access_metadata: metadata.clone().into(),
            credential: Some(credential_reply::Credential::AccessCredential(
                b"linear-read-token".to_vec(),
            )),
        };
        let recipient = XKey::from_public_key(&self.executor_public).unwrap();
        let sealed = self.broker_xkey.seal(&reply.encode_to_vec(), &recipient).unwrap();
        Ok(CustodyMaterialOutcome {
            access_metadata: metadata,
            sealed_reply: SealedCredentialReply {
                xkey_sealed_reply: sealed,
            },
        })
    }
}

struct FixtureKeyPolicy;

impl KeyPolicy for FixtureKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

struct FixtureTenants {
    tenant: String,
}

struct FixtureLinear;

impl LinearProviderTransport for FixtureLinear {
    type Error = Infallible;

    async fn post_graphql(&self, bearer: &[u8], query: &'static str) -> Result<ProviderHttpResponse, Self::Error> {
        assert_eq!(bearer, b"linear-read-token");
        assert_eq!(query, trogon_connector_relay::LINEAR_IDENTITY_QUERY);
        Ok(ProviderHttpResponse::new(
            200,
            br#"{"data":{"viewer":{"id":"viewer-1","organization":{"id":"org-1"}}}}"#.to_vec(),
        ))
    }
}

impl TenantDirectory for FixtureTenants {
    type Error = Infallible;

    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        Ok(NodeId {
            value: self.tenant.clone(),
        })
    }
}

#[tokio::test]
async fn native_broker_runtime_acquires_through_the_protected_transport() {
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
        jetstream {{ store_dir: "/tmp/connector-broker-acceptance" }}
        accounts {{
            PLATFORM {{
                jetstream: enabled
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
    let executor_xkey = ExecutorXkey::generate();
    let broker_xkey = XKey::new();
    let request = request();
    let request_digest = RequestDigest::of(&request.encode_to_vec()).as_digest().clone();
    let stores = BrokerStores::open(async_nats::jetstream::new(server.clone()), BrokerStoreConfig::default())
        .await
        .expect("protected broker stores");
    let restore_authority = JetStreamTestServer::start().await;
    let restore_js = restore_authority.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("create restore authority bucket");
    RestoreFence::new(restore_bucket)
        .advance()
        .await
        .expect("initialize restore fence");
    let restore_fence = RestoreFence::open(&restore_js).await.expect("open fence");
    let material_calls = Arc::new(AtomicUsize::new(0));
    let custody = CustodyRuntime::new(
        stores.custody,
        FixtureCustodyAdmission { request_digest },
        FixtureCustody {
            broker_xkey: broker_xkey.clone(),
            executor_public: executor_xkey.public_key(),
            calls: material_calls.clone(),
        },
        FixtureKeyPolicy,
    );
    let custody = CommittedCustody::new(stores.acquisition.clone(), custody);
    let runtime = BrokerRuntime::new(
        stores.acquisition,
        FixtureAdmission {
            executor_public: executor_xkey.public_key(),
        },
        custody,
        FixtureKeyPolicy,
        FixtureTenants { tenant: tenant.clone() },
        restore_fence,
    );
    let shutdown = CancellationToken::new();
    let serving = tokio::spawn(serve(
        server,
        Arc::new(runtime),
        AdmissionLimit::default(),
        shutdown.clone(),
    ));
    let route = BrokerRoute::new(&tenant, SERVICE).unwrap();
    let config = BrokerAcquisitionConfig::new(
        route,
        BrokerServiceXkey::from_public_key(&broker_xkey.public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let client = BrokerAcquisitionClient::new(executor, config);
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.acquire(&request).await {
                Ok(outcome) => break outcome,
                Err(trogon_connector_relay::AcquisitionClientError::Transport(error))
                    if error.kind() == async_nats::RequestErrorKind::NoResponders =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => panic!("native broker acceptance failed: {error}"),
            }
        }
    })
    .await
    .unwrap();
    let AcquisitionOutcome::Credential(credential) = outcome else {
        panic!("expected credential");
    };
    assert_eq!(credential.material().as_bearer(), Some(b"linear-read-token".as_slice()));
    assert_eq!(credential.credential_generation(), 1);
    let identity = LinearReadClient::new(FixtureLinear)
        .read_identity(&credential)
        .await
        .unwrap();
    assert_eq!(identity.viewer_id(), "viewer-1");
    assert_eq!(identity.organization_id(), "org-1");
    let retry = client.acquire(&request).await.expect("recover acquisition status");
    assert!(matches!(retry, AcquisitionOutcome::Status(_)));
    assert_eq!(material_calls.load(Ordering::SeqCst), 1);
    shutdown.cancel();
    serving.await.unwrap().unwrap();
}
