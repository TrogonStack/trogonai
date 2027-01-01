use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use buffa::MessageField;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandExecution, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamEvent, StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialOperationId, Digest, InvocationId,
    ProxyBindingRef,
};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionId, AcquisitionPurpose, AcquisitionRecipient, ConnectorCredentialUse, acquisition_purpose,
    connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::UnsettledRefresh;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialSubject, TokenBundle};

use super::*;
use crate::broker::acquisition::{AcceptAcquisition, RecordDispatch, RecordOutcomeUnknown};
use crate::broker::admission::UnavailableFacts;
use crate::broker::admission::tests as admission_fixture;
use crate::broker_material::RegisteredRecipient;

struct NoExecutor;

impl CustodyExecutorAuthority for NoExecutor {
    async fn resolve(&self, _query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

struct FixtureExecutors {
    facts: admission_fixture::FakeFacts,
    caller: ReleaseCaller,
}

impl ExecutorRegistry for FixtureExecutors {
    async fn registration(&self, caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        self.facts.registration(caller).await
    }
}

impl CustodyExecutorAuthority for FixtureExecutors {
    async fn resolve(&self, _query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
        Ok(DurableExecutor {
            registration: self.registration(&self.caller).await?,
            tenant_account: self.caller.tenant().clone(),
        })
    }
}

struct FixtureRecipient(RequesterXkey);

impl RecipientKeySource for FixtureRecipient {
    async fn resolve_recipient(
        &self,
        _acquisition: &trogonai_credential_broker_proto::v1alpha1::AcquisitionRef,
        recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        Ok(RegisteredRecipient {
            principal_id: recipient
                .principal_id
                .as_option()
                .cloned()
                .ok_or(RecipientError::NotFound)?,
            registration_revision: 1,
            recovery_fence: 1,
            xkey: self.0.clone(),
        })
    }
}

struct FixtureCredentials(ConnectionRef);

impl CustodyCredentialHistory for FixtureCredentials {
    type Error = Infallible;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> Result<Option<Credential>, Self::Error> {
        let mut credential = metadata(parent, secret_ref);
        let (_, subject) = credential_scope(&self.0).expect("fixture credential scope");
        credential.subject.get_or_insert_default().subject =
            Some(credential_subject::Subject::ConnectionRef(Box::new(subject)));
        Ok(Some(credential))
    }
}

struct FixtureTenants(TenantAccount);

impl TenantDirectory for FixtureTenants {
    type Error = AdmissionError;

    async fn tenant_node(&self, tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        if tenant != &self.0 {
            return Err(AdmissionError::Unavailable);
        }
        Ok(admission_fixture::node("tenant-node"))
    }
}

struct NoRecipients;

impl RecipientKeySource for NoRecipients {
    async fn resolve_recipient(
        &self,
        _acquisition: &trogonai_credential_broker_proto::v1alpha1::AcquisitionRef,
        _recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        Err(RecipientError::Unavailable)
    }
}

struct NoCredentials;

impl CustodyCredentialHistory for NoCredentials {
    type Error = Infallible;

    async fn load(
        &self,
        _parent: &CredentialResourceParent,
        _secret_ref: &SecretRef,
    ) -> Result<Option<Credential>, Self::Error> {
        Ok(None)
    }
}

struct NoTenants;

impl TenantDirectory for NoTenants {
    type Error = AdmissionError;

    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        Err(AdmissionError::Unavailable)
    }
}

type TestAdmission = CommittedCustodyAdmission<
    TestStore,
    UnavailableFacts,
    NoExecutor,
    UnavailableFacts,
    UnavailableFacts,
    UnavailableFacts,
    UnavailableFacts,
    NoRecipients,
    NoCredentials,
    NoTenants,
>;

#[derive(Clone, Default)]
struct TestStore(Arc<Mutex<HashMap<String, Vec<StreamEvent>>>>);

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
enum TestStoreError {
    #[error("stream moved")]
    Conflict,
}

impl StreamRead<str> for TestStore {
    type Error = TestStoreError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        let events = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(request.stream_id)
            .cloned()
            .unwrap_or_default();
        let current_position = events.last().map(|event| event.stream_position);
        let events = match request.from {
            ReadFrom::Beginning => events,
            ReadFrom::Position(position) => events
                .into_iter()
                .filter(|event| event.stream_position >= position)
                .collect(),
        };
        Ok(ReadStreamResponse {
            current_position,
            events,
        })
    }
}

impl StreamAppend<str> for TestStore {
    type Error = TestStoreError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        let mut streams = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let events = streams.entry(request.stream_id.to_owned()).or_default();
        let current = events.last().map(|event| event.stream_position);
        let allowed = match request.stream_write_precondition {
            StreamWritePrecondition::Any => true,
            StreamWritePrecondition::StreamExists => current.is_some(),
            StreamWritePrecondition::NoStream => current.is_none(),
            StreamWritePrecondition::At(position) => current == Some(position),
        };
        if !allowed {
            return Err(TestStoreError::Conflict);
        }
        let mut position = current.map_or(0, StreamPosition::as_u64);
        for event in request.events {
            position += 1;
            events.push(StreamEvent {
                stream_id: request.stream_id.to_owned(),
                event,
                stream_position: StreamPosition::try_new(position).map_err(|_| TestStoreError::Conflict)?,
                recorded_at: Default::default(),
            });
        }
        let stream_position = StreamPosition::try_new(position).map_err(|_| TestStoreError::Conflict)?;
        Ok(AppendStreamResponse { stream_position })
    }
}

fn admission(store: TestStore) -> TestAdmission {
    CommittedCustodyAdmission::new(
        store,
        UnavailableFacts,
        NoExecutor,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        NoRecipients,
        NoCredentials,
        NoTenants,
    )
}

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

fn reference() -> AcquisitionRef {
    AcquisitionRef {
        tenant_id: MessageField::some(NodeId {
            value: "tenant-node".to_owned(),
        }),
        resource_parent: MessageField::some(project("execution")),
        acquisition_id: MessageField::some(AcquisitionId { sha256: vec![4; 32] }),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: "grant-1".to_owned(),
        }),
        resource_parent: MessageField::some(project("execution")),
    }
}

fn acceptance() -> AcquisitionEvidence {
    AcquisitionEvidence {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref()),
                    ..Default::default()
                },
            ))),
        }),
        granted_use: MessageField::some(GrantedUse {
            grant_ref: MessageField::some(grant_ref()),
            ..Default::default()
        }),
        recipient: MessageField::some(AcquisitionRecipient {
            principal_id: MessageField::some(PrincipalId {
                value: "executor-1".to_owned(),
            }),
            registration_revision: 1,
            recovery_fence: 1,
            reply_key_sha256: vec![7; 32],
        }),
        correlation_id: MessageField::some(AuditCorrelationId {
            value: "correlation-1".to_owned(),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        request_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }),
        deadline: MessageField::some(Timestamp {
            seconds: 4_000_000_000,
            ..Default::default()
        }),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        ..Default::default()
    }
}

fn operation() -> CustodyOperationRef {
    CustodyOperationRef {
        acquisition_ref: MessageField::some(reference()),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-1".to_owned(),
        }),
    }
}

fn context() -> CustodyCallContext {
    CustodyCallContext {
        operation: operation(),
        correlation_id: AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    }
}

async fn append<C>(store: &TestStore, command: &C)
where
    C: trogon_decider::Decider<
            StreamId = str,
            State = crate::broker::acquisition::AcquisitionState,
            Event = crate::broker::codec::AcquisitionEvent,
        > + Sync,
{
    CommandExecution::new(store, command).execute().await.expect("append");
}

#[tokio::test]
async fn only_the_exact_dispatched_operation_is_admitted() {
    let store = TestStore::default();
    let stream_id = acquisition_stream_id(&reference()).expect("stream id");
    append(
        &store,
        &AcceptAcquisition {
            stream_id: stream_id.clone(),
            acquisition_ref: reference(),
            acceptance: acceptance(),
        },
    )
    .await;
    append(
        &store,
        &RecordDispatch {
            stream_id: stream_id.clone(),
            acquisition_ref: reference(),
            credential_operation_id: CredentialOperationId {
                value: "custody-1".to_owned(),
            },
        },
    )
    .await;
    let admission = admission(store.clone());
    assert!(admission.load_dispatched(&context()).await.is_ok());

    let mut wrong = context();
    wrong.operation.credential_operation_id = MessageField::some(CredentialOperationId {
        value: "custody-2".to_owned(),
    });
    assert!(admission.load_dispatched(&wrong).await.is_err());

    append(
        &store,
        &RecordOutcomeUnknown {
            stream_id,
            acquisition_ref: reference(),
            credential_operation_id: CredentialOperationId {
                value: "custody-1".to_owned(),
            },
        },
    )
    .await;
    assert!(admission.load_dispatched(&context()).await.is_err());
}

#[tokio::test]
async fn native_ports_recheck_registered_executor_before_custody() {
    check_live_custody(admission_fixture::fixture()).await;
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn gateway_authority_survives_committed_dispatch_and_requires_a_live_executor() {
    check_live_custody(admission_fixture::gateway_tests::gateway_fixture()).await;
}

async fn check_live_custody(mut fixture: admission_fixture::FakeState) {
    let store = TestStore::default();
    let key = RequesterXkey::parse(&nkeys::XKey::new().public_key()).expect("reply key");
    let credentials = FixtureCredentials(fixture.standing.connection.connection_ref.clone());
    fixture.executor.reply_key_sha256 = Sha256::digest(key.as_str().as_bytes()).to_vec();
    let facts = admission_fixture::FakeFacts::new(fixture);
    let ingress = admission_fixture::context();
    let ports = CommittedCustodyAdmission::new(
        store.clone(),
        facts.clone(),
        FixtureExecutors {
            facts: facts.clone(),
            caller: ingress.caller().clone(),
        },
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
        FixtureRecipient(key),
        credentials,
        FixtureTenants(ingress.caller().tenant().clone()),
    )
    .with_invocation_window(Duration::from_secs(120))
    .into_native_ports(UnavailableFacts, UnavailableFacts);
    let request = admission_fixture::request();
    let admitted = ports
        .admission
        .admit(&ingress, &request)
        .await
        .expect("ingress admission");
    let acquisition_ref = ingress.acquisition_ref().clone();
    let stream_id = acquisition_stream_id(&acquisition_ref).expect("stream id");
    let credential_operation_id = CredentialOperationId {
        value: "custody-1".to_owned(),
    };
    append(
        &store,
        &AcceptAcquisition {
            stream_id: stream_id.clone(),
            acquisition_ref: acquisition_ref.clone(),
            acceptance: admitted.acceptance.clone(),
        },
    )
    .await;
    append(
        &store,
        &RecordDispatch {
            stream_id,
            acquisition_ref: acquisition_ref.clone(),
            credential_operation_id: credential_operation_id.clone(),
        },
    )
    .await;
    let dispatch = CustodyCallContext {
        operation: CustodyOperationRef {
            acquisition_ref: MessageField::some(acquisition_ref),
            credential_operation_id: MessageField::some(credential_operation_id),
        },
        correlation_id: request.correlation_id.as_option().cloned().expect("correlation"),
    };
    let grant = ports
        .custody_admission
        .authorize(&dispatch)
        .await
        .expect("custody admission");
    assert_eq!(grant.acceptance, admitted.acceptance);
    assert_eq!(grant.credential_generation, 3);

    facts.update(|fixture| fixture.executor.recovery_fence += 1);
    assert!(ports.custody_admission.authorize(&dispatch).await.is_err());
}

fn metadata(parent: &CredentialResourceParent, secret_ref: &SecretRef) -> Credential {
    let (_, subject) = credential_scope(&admission_fixture::connection_ref()).expect("fixture credential scope");
    let version = SecretVersionRef {
        secret: MessageField::some(secret_ref.clone()),
        version: 1,
    };
    Credential {
        secret_ref: MessageField::some(secret_ref.clone()),
        resource_parent: MessageField::some(parent.clone()),
        subject: MessageField::some(CredentialSubject {
            subject: Some(credential_subject::Subject::ConnectionRef(Box::new(subject))),
        }),
        kind: CredentialKind::OauthTokenSet.into(),
        purpose: CredentialPurpose::Live.into(),
        lifecycle: CredentialLifecycle::Active.into(),
        current_version: MessageField::some(version.clone()),
        bundle: MessageField::some(TokenBundle {
            secret_version_ref: MessageField::some(version),
            ..Default::default()
        }),
        bundle_generation: Some(3),
        ..Default::default()
    }
}

#[test]
fn oauth_generation_uses_live_metadata_only() {
    let secret_ref = SecretRef {
        id: "secret-1".to_owned(),
    };
    let (parent, subject) = credential_scope(&admission_fixture::connection_ref()).expect("fixture credential scope");
    assert_eq!(
        validate_oauth_metadata(&parent, &subject, &secret_ref, &metadata(&parent, &secret_ref)),
        Ok(3)
    );

    let mut unsettled = metadata(&parent, &secret_ref);
    unsettled.unsettled_refresh = MessageField::some(UnsettledRefresh {
        expected_bundle_generation: 3,
        fence: 1,
        ..Default::default()
    });
    assert!(validate_oauth_metadata(&parent, &subject, &secret_ref, &unsettled).is_err());

    let mut stale = metadata(&parent, &secret_ref);
    stale.bundle_generation = Some(0);
    assert!(validate_oauth_metadata(&parent, &subject, &secret_ref, &stale).is_err());

    let mut other_subject = subject.clone();
    other_subject.connection_id = MessageField::default();
    assert!(validate_oauth_metadata(&parent, &other_subject, &secret_ref, &metadata(&parent, &secret_ref)).is_err());
}
