use buffa::MessageField;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ProviderAccountRef, provider_account_ref,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use super::*;
use crate::execution::AuthorizedUse;

fn storage_redirect_binding() -> AdmittedHttpBinding {
    let mut binding = proxy_binding();
    binding.credential_role = MessageField::none();
    binding.upstream.as_option_mut().unwrap().host = "storage.example.invalid".to_owned();
    AdmittedHttpBinding::new_file_import(binding, grant_ref(), 1).unwrap()
}

fn download() -> TestRequest {
    TestRequest {
        path: "/assets/file".to_owned(),
        body: Vec::new(),
    }
}

fn import_invocation(provider_account: Option<ProviderAccountRef>) -> AdmittedInvocation {
    workload_invocation(WorkloadUse {
        grant_ref: grant_ref(),
        principal: WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/files/replica-1".to_owned(),
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
            role: WorkloadRole::Files.into(),
            application_id: None,
        },
        purpose: WorkloadPurpose::FileImport,
        file_import_id: Some(FileImportId {
            value: uuid::Uuid::new_v4().to_string(),
        }),
        provider_account,
    })
}

fn workload_invocation(workload: WorkloadUse) -> AdmittedInvocation {
    let invocation = admitted_invocation();
    AdmittedInvocation::from_authorized(
        AuthorizedUse::Workload(workload),
        http_use(BINDING),
        invocation.invocation_id().clone(),
        invocation.correlation_id().clone(),
        invocation.purpose().clone(),
        invocation.acceptance().clone(),
    )
    .unwrap()
}

#[tokio::test]
async fn storage_redirect_import_revalidates_without_contacting_custody() {
    let exec = JournaledHttpExecutor::new(
        DeciderJournal::new(InMemoryStore::new()),
        BrokerOnlyAcquisition::new(FakeAcquisition::failing()),
        FakeRevalidator::new(1),
        FakeEffect::new(),
        storage_redirect_binding(),
        TENANT,
    )
    .unwrap();
    let invocation = import_invocation(None);
    let outcome = exec.execute(&invocation, download(), 7).await.unwrap();
    assert_eq!(exec.acquisition().port().calls(), 0);
    assert!(matches!(outcome, JournaledHttpOutcome::Completed(_)));
    assert_eq!(exec.revalidator().calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        exec.execute(&invocation, download(), 7).await.unwrap(),
        JournaledHttpOutcome::Replay(ReplayStatus::Completed)
    );
    assert_eq!(exec.effect().calls(), 1);
    assert!(exec.effect().seen.lock().unwrap()[0].credential.is_none());
    let key = storage_redirect_binding()
        .journal_key(TENANT, invocation.invocation_id())
        .unwrap();
    let state = exec.load(&key).await.unwrap();
    assert!(state.is_workload());
    assert_eq!(
        state.workload_use(),
        Some(&invocation.workload_use().unwrap().files_audit())
    );
    let seen = exec.revalidator().seen.lock().unwrap();
    assert_eq!(seen[0].workload_use.as_ref(), invocation.workload_use());
    assert_eq!(seen[0].pinned_binding(), storage_redirect_binding().binding());
    let facts = seen[0].request_facts().unwrap();
    assert_eq!(facts.method(), "GET");
    assert!(facts.target_uri().ends_with("/assets/file"));
    assert_eq!(exec.acquisition().port().calls(), 0);
}

#[tokio::test]
async fn storage_redirect_import_revalidation_refusal_never_sends() {
    let exec = JournaledHttpExecutor::new(
        DeciderJournal::new(InMemoryStore::new()),
        BrokerOnlyAcquisition::new(FakeAcquisition::failing()),
        FakeRevalidator::failing(),
        FakeEffect::new(),
        storage_redirect_binding(),
        TENANT,
    )
    .unwrap();
    let outcome = exec.execute(&import_invocation(None), download(), 7).await.unwrap();
    assert_eq!(exec.acquisition().port().calls(), 0);
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::AuthorityUnavailable)
    );
    assert_eq!(exec.effect().calls(), 0);
}

#[test]
fn storage_redirect_import_requires_matching_holder_role_and_account() {
    let mut binding = proxy_binding();
    binding.credential_role = MessageField::none();
    assert!(AdmittedHttpBinding::new(binding.clone(), grant_ref(), 1).is_err());
    binding.credential_role = MessageField::some(CredentialRoleName::default());
    assert!(AdmittedHttpBinding::new_file_import(binding, grant_ref(), 1).is_err());
    let redirect = storage_redirect_binding();
    assert!(redirect.authorize(&admitted_invocation()).is_err());
    let credentialed = AdmittedHttpBinding::new_file_import(proxy_binding(), grant_ref(), 1).unwrap();
    let attributed = import_invocation(Some(account()));
    assert!(credentialed.authorize(&attributed).is_ok());
    assert!(redirect.authorize(&attributed).is_err());
    assert!(credentialed.authorize(&import_invocation(None)).is_err());
    assert!(admitted_binding().authorize(&attributed).is_err());
    assert!(credentialed.authorize(&admitted_invocation()).is_err());
}

#[tokio::test]
async fn storage_redirect_import_cannot_acquire_directly() {
    let broker = BrokerOnlyAcquisition::new(FakeAcquisition::failing());
    assert!(broker.acquire(&import_invocation(None)).await.is_err());
    assert_eq!(broker.port().calls(), 0);
}

fn account() -> ProviderAccountRef {
    ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId("T123".to_owned())),
    }
}

#[tokio::test]
async fn credentialed_import_requires_broker_success_before_sending() {
    let exec = JournaledHttpExecutor::new(
        DeciderJournal::new(InMemoryStore::new()),
        BrokerOnlyAcquisition::new(FakeAcquisition::failing()),
        FakeRevalidator::new(1),
        FakeEffect::new(),
        AdmittedHttpBinding::new_file_import(proxy_binding(), grant_ref(), 1).unwrap(),
        TENANT,
    )
    .unwrap();
    let outcome = exec
        .execute(&import_invocation(Some(account())), download(), 7)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::NotSent(NotSentReason::CredentialUnavailable)
    );
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.effect().calls(), 0);
}

#[tokio::test]
async fn gateway_without_a_provider_account_still_acquires_a_credential() {
    let invocation = workload_invocation(WorkloadUse {
        grant_ref: grant_ref(),
        principal: WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/gateway/replica-1".to_owned(),
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
            role: WorkloadRole::LlmGateway.into(),
            application_id: None,
        },
        purpose: WorkloadPurpose::ModelInference,
        file_import_id: None,
        provider_account: None,
    });
    let mut proxy = proxy_binding();
    proxy.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    let binding = AdmittedHttpBinding::new(proxy, grant_ref(), 1)
        .unwrap()
        .with_model_grant(9);
    assert!(storage_redirect_binding().authorize(&invocation).is_err());
    let exec = JournaledHttpExecutor::new(
        DeciderJournal::new(InMemoryStore::new()),
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator::new(1),
        FakeEffect::new(),
        binding,
        TENANT,
    )
    .unwrap();
    let outcome = exec
        .execute(
            &invocation,
            TestRequest {
                path: "/v1/messages".to_owned(),
                body: b"{}".to_vec(),
            },
            7,
        )
        .await
        .unwrap();
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert!(matches!(outcome, JournaledHttpOutcome::Completed(_)));
    assert!(exec.effect().seen.lock().unwrap()[0].credential.is_some());
    assert_eq!(exec.revalidator().seen.lock().unwrap()[0].model_grant_revision, Some(9));
}
