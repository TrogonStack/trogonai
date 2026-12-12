use std::collections::HashSet;
use std::num::NonZeroU32;

use trogon_sandbox_contract::{
    CredentialAuditEvent, CredentialError, CredentialId, CredentialIssueRequest, CredentialProvider, CredentialScope,
    DispatchAttemptId, DispatchTarget, GitCredentialOperation, GitRepositoryUrl, LeaseAccounting, LeaseAttemptIdentity,
    LeaseDispatchAttempt, LeaseEpoch, PolicyFence, PullSecretId, ServiceAccountId,
};
use trogon_sandbox_credential_broker::{
    CommittedPolicyWriter, CredentialBroker, CredentialMaterial, CredentialStore, FenceMode, GitCredentialBinding,
    InMemoryAuditLogger, InMemoryCommittedPolicies, InMemoryCredentialStore, InMemoryTokenStore, InProcessKey,
};

use super::*;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(test_module_naming, reason = "the test module is named for the behavior it covers")
)]
mod relay;

const FIXTURE_TOKEN: &str = "synthetic-upstream-material";

struct GitCredentialFixture {
    core: Arc<BrokerCore>,
    credentials: Arc<CredentialBroker>,
    policies: Arc<InMemoryCommittedPolicies>,
    audit: Arc<InMemoryAuditLogger>,
    record: LeaseRecord,
    binding: GitCredentialBinding,
    request: CredentialIssueRequest,
}

async fn git_credential_fixture(operation: GitCredentialOperation) -> Result<GitCredentialFixture, Box<dyn Error>> {
    let core = Arc::new(make_core(mock_provider_response()?)?);
    let tenant = TenantId::new("git-fixture")?;
    let lease_id = LeaseId::new("git-fixture-lease");
    let mut record = running_source_record(&tenant, &lease_id)?;
    let target = DispatchTarget {
        worker_id: WorkerId::new("fixture-worker")?,
        attempt_id: DispatchAttemptId::new("fixture-attempt")?,
        epoch: Some(LeaseEpoch::FIRST),
    };
    record.worker_id = Some(target.worker_id.clone());
    record.epoch = target.epoch;
    record.dispatch_attempt = Some(LeaseDispatchAttempt {
        required_cpu_time_limit: Default::default(),
        id: target.attempt_id.clone(),
        epoch: target.epoch,
        idempotency_key: LeaseRequestKey::new("fixture-key")?,
        accounting: LeaseAccounting::Tenant,
        cleanup_reason: None,
        cleanup_started_at: None,
        sandbox_lost: false,
        pending_dispatch: None,
    });
    core.active_leases.put(&record).await?;

    let repository = GitRepositoryUrl::try_from("https://git.example.test/team/project.git".to_string())?;
    let reference = PullSecretId::new("git-fixture-ref");
    let binding = GitCredentialBinding {
        tenant: tenant.clone(),
        attempt: LeaseAttemptIdentity {
            lease_id: lease_id.clone(),
            provider: record.provider,
            target,
        },
        reference: reference.clone(),
        repository: repository.clone(),
        operation,
    };
    let policies = Arc::new(InMemoryCommittedPolicies::new());
    let revision = policies
        .commit(&tenant, &lease_id, HashSet::from([reference.clone()]))
        .await?;
    let store = Arc::new(InMemoryCredentialStore::new(Arc::new(InProcessKey::from_bytes(
        [9; 32],
    ))));
    store
        .put_credential(
            CredentialProvider::Git,
            &tenant,
            &CredentialId::new("git-fixture-ref"),
            &CredentialMaterial::GitHttpToken {
                repository: repository.clone(),
                operation,
                token: FIXTURE_TOKEN.to_string(),
            },
        )
        .await?;
    let audit = Arc::new(InMemoryAuditLogger::new());
    let credentials = Arc::new(
        CredentialBroker::new(store, Arc::new(InMemoryTokenStore::new()), audit.clone())
            .with_policy_fence(policies.clone(), FenceMode::Optional),
    );
    let request = CredentialIssueRequest {
        pull_secret_id: reference.clone(),
        scope: CredentialScope::GitRepository {
            repository: repository.clone(),
            operation,
        },
        ttl_seconds: NonZeroU32::new(15).ok_or("invalid fixture TTL")?,
        requester: ServiceAccountId::new("git-fixture-relay"),
        fence: Some(PolicyFence {
            lease_id: lease_id.clone(),
            policy_revision: revision,
        }),
    };

    Ok(GitCredentialFixture {
        core,
        credentials,
        policies,
        audit,
        record,
        binding,
        request,
    })
}

#[tokio::test]
async fn git_credential_requires_the_exact_running_attempt_and_authorized_repository_operation() -> TestResult {
    let GitCredentialFixture {
        core,
        credentials,
        policies,
        audit,
        mut record,
        binding,
        request,
    } = git_credential_fixture(GitCredentialOperation::Fetch).await?;
    let tenant = binding.tenant.clone();
    let repository = binding.repository.clone();
    let reference = binding.reference.clone();
    let lease_id = binding.attempt.lease_id.clone();
    let revision = request.fence.as_ref().ok_or("missing fixture fence")?.policy_revision;
    let response = core
        .issue_git_credential(&credentials, &tenant, &binding, request.clone())
        .await?;
    assert!(response.expose_secret() == FIXTURE_TOKEN);
    assert!(!format!("{response:?}").contains(FIXTURE_TOKEN));
    assert!(response.expires_at <= record.deadline);
    assert!(
        credentials
            .issue(CredentialProvider::Git, &tenant, request.clone())
            .await
            .is_err()
    );
    assert!(
        credentials
            .issue(CredentialProvider::Registry, &tenant, request.clone())
            .await
            .is_err()
    );

    let mut wrong_operation = request.clone();
    wrong_operation.scope = CredentialScope::GitRepository {
        repository: repository.clone(),
        operation: GitCredentialOperation::Push,
    };
    let mut wrong_repo = request.clone();
    wrong_repo.scope = CredentialScope::GitRepository {
        repository: GitRepositoryUrl::try_from("https://git.example.test/team/other.git".to_string())?,
        operation: GitCredentialOperation::Fetch,
    };
    let mut unfenced = request.clone();
    unfenced.fence = None;
    let mut wrong_lease_fence = request.clone();
    wrong_lease_fence.fence = Some(PolicyFence {
        lease_id: LeaseId::new("other"),
        policy_revision: revision,
    });
    let mut excessive_ttl = request.clone();
    excessive_ttl.ttl_seconds = NonZeroU32::MAX;
    let mut wrong_reference = request.clone();
    wrong_reference.pull_secret_id = PullSecretId::new("other");
    for rejected in [
        wrong_operation.clone(),
        wrong_repo,
        unfenced,
        wrong_lease_fence,
        excessive_ttl,
        wrong_reference,
    ] {
        assert!(matches!(
            core.issue_git_credential(&credentials, &tenant, &binding, rejected)
                .await,
            Err(CredentialError::ScopeDenied { .. })
        ));
    }

    let wrong_tenant = TenantId::new("other-tenant")?;
    let mut wrong_attempt = binding.clone();
    wrong_attempt.attempt.target.attempt_id = DispatchAttemptId::new("old-attempt")?;
    let mut wrong_epoch = binding.clone();
    wrong_epoch.attempt.target.epoch = Some(LeaseEpoch::new(2)?);
    let mut wrong_worker = binding.clone();
    wrong_worker.attempt.target.worker_id = WorkerId::new("other-worker")?;
    for (owner, grant) in [
        (&wrong_tenant, &binding),
        (&tenant, &wrong_attempt),
        (&tenant, &wrong_epoch),
        (&tenant, &wrong_worker),
    ] {
        assert!(matches!(
            core.issue_git_credential(&credentials, owner, grant, request.clone())
                .await,
            Err(CredentialError::ScopeDenied { .. })
        ));
    }

    let mut push_binding = binding.clone();
    push_binding.operation = GitCredentialOperation::Push;
    assert!(matches!(
        core.issue_git_credential(&credentials, &tenant, &push_binding, wrong_operation)
            .await,
        Err(CredentialError::ScopeDenied { .. })
    ));
    policies
        .amend(
            &tenant,
            &lease_id,
            HashSet::from([reference, PullSecretId::new("new-reference")]),
        )
        .await?;
    assert!(matches!(
        core.issue_git_credential(&credentials, &tenant, &binding, request.clone())
            .await,
        Err(CredentialError::PolicyFenceRefused { .. })
    ));
    record.status = LeaseStatus::Cancelling;
    core.active_leases.put(&record).await?;
    assert!(matches!(
        core.issue_git_credential(&credentials, &tenant, &binding, request)
            .await,
        Err(CredentialError::ScopeDenied { .. })
    ));
    assert!(matches!(
        &audit.events().await[..],
        [CredentialAuditEvent::GitIssued {
            lease_id, provider, worker_id, attempt_id, epoch, repository, operation: GitCredentialOperation::Fetch, ..
        }]
            if lease_id == &binding.attempt.lease_id
                && provider == &binding.attempt.provider
                && worker_id == &binding.attempt.target.worker_id
                && attempt_id == &binding.attempt.target.attempt_id
                && epoch == &binding.attempt.target.epoch
                && repository == &binding.repository
    ));
    Ok(())
}

#[tokio::test]
async fn git_relay_credential_caps_the_requested_ttl_to_its_owned_lease() -> TestResult {
    let fixture = git_credential_fixture(GitCredentialOperation::Fetch).await?;
    let mut request = fixture.request;
    request.ttl_seconds = NonZeroU32::MAX;
    let granted = fixture
        .core
        .issue_git_relay_credential(&fixture.credentials, &fixture.binding.tenant, &fixture.binding, request)
        .await?;
    assert!(granted.expires_at <= fixture.record.deadline);
    Ok(())
}
