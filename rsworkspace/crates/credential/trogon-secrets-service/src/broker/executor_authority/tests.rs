use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use nkeys::{KeyPair, XKey};
use sha2::Sha256;
use trogon_std::time::FixedEpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{PrincipalId, ProjectResourceParent};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;

#[tokio::test]
async fn recipient_lookup_requires_live_tenant_project_and_exact_registration() {
    let fixture = Fixture::new();
    let mut acquisition = AcquisitionRef {
        tenant_id: Some(fixture.query.tenant_id.clone()).into(),
        resource_parent: Some(fixture.query.project.clone()).into(),
        ..Default::default()
    };
    let expected = AcquisitionRecipient {
        principal_id: Some(fixture.query.principal_id.clone()).into(),
        registration_revision: 7,
        recovery_fence: 11,
        reply_key_sha256: Sha256::digest(fixture.xkey.as_str().as_bytes()).to_vec(),
    };
    let found = fixture
        .authority
        .resolve_recipient(&acquisition, &expected)
        .await
        .expect("live reply key");
    assert_eq!(found.xkey, fixture.xkey);

    acquisition.tenant_id = Some(node("different-tenant")).into();
    assert_eq!(
        fixture.authority.resolve_recipient(&acquisition, &expected).await.err(),
        Some(RecipientError::NotFound)
    );
    acquisition.tenant_id = Some(fixture.query.tenant_id.clone()).into();
    acquisition.resource_parent = Some(project("different-project")).into();
    assert_eq!(
        fixture.authority.resolve_recipient(&acquisition, &expected).await.err(),
        Some(RecipientError::NotFound)
    );
    acquisition.resource_parent = Some(fixture.query.project.clone()).into();
    let mut stale = expected.clone();
    stale.registration_revision -= 1;
    assert_eq!(
        fixture.authority.resolve_recipient(&acquisition, &stale).await.err(),
        Some(RecipientError::NotFound)
    );
    let mut wrong_key = expected.clone();
    wrong_key.reply_key_sha256.fill(0);
    assert_eq!(
        fixture
            .authority
            .resolve_recipient(&acquisition, &wrong_key)
            .await
            .err(),
        Some(RecipientError::NotFound)
    );
    fixture.owner.withdraw();
    assert_eq!(
        fixture.authority.resolve_recipient(&acquisition, &expected).await.err(),
        Some(RecipientError::NotFound)
    );
}

const NOW_SECS: u64 = 1_000_000;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECS)
}

fn node(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: buffa::MessageField::some(project_id(value)),
    }
}

fn project_id(value: &str) -> ProjectId {
    ProjectId {
        value: value.to_owned(),
    }
}

fn principal(value: &str) -> PrincipalId {
    PrincipalId {
        value: value.to_owned(),
    }
}

fn tenant_account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
}

fn requester_xkey() -> RequesterXkey {
    RequesterXkey::parse(&XKey::new().public_key()).expect("requester xkey")
}

#[derive(Clone)]
struct FakeOwner {
    record: Arc<Mutex<Option<AuthoritativeExecutorRegistration>>>,
    error: Arc<Mutex<Option<ExecutorRegistrationOwnerError>>>,
}

impl FakeOwner {
    fn new(record: AuthoritativeExecutorRegistration) -> Self {
        Self {
            record: Arc::new(Mutex::new(Some(record))),
            error: Arc::new(Mutex::new(None)),
        }
    }

    fn replace(&self, record: AuthoritativeExecutorRegistration) {
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = Some(record);
    }

    fn withdraw(&self) {
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn fail_with(&self, error: ExecutorRegistrationOwnerError) {
        *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
    }
}

impl ExecutorRegistrationOwner for FakeOwner {
    async fn current(
        &self,
        _key: ExecutorRegistrationKey,
    ) -> Result<Option<AuthoritativeExecutorRegistration>, ExecutorRegistrationOwnerError> {
        if let Some(error) = *self.error.lock().unwrap_or_else(PoisonError::into_inner) {
            return Err(error);
        }
        Ok(self.record.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }
}

#[derive(Clone)]
struct FakeTenants {
    result: Result<NodeId, TenantUnavailableError>,
}

impl FakeTenants {
    fn new() -> Self {
        Self {
            result: Ok(node("tenant-node")),
        }
    }

    fn mapped_to(mut self, tenant_id: NodeId) -> Self {
        self.result = Ok(tenant_id);
        self
    }

    fn unavailable() -> Self {
        Self {
            result: Err(TenantUnavailableError),
        }
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("tenant directory unavailable")]
struct TenantUnavailableError;

impl TenantDirectory for FakeTenants {
    type Error = TenantUnavailableError;

    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, Self::Error> {
        self.result.clone()
    }
}

struct Fixture {
    owner: FakeOwner,
    authority: ExecutorRegistrationAuthority<FakeOwner, FakeTenants, FixedEpochClock>,
    query: CustodyExecutorQuery,
    caller: ReleaseCaller,
    tenant_account: TenantAccount,
    xkey: RequesterXkey,
}

impl Fixture {
    fn new() -> Self {
        let tenant_account = tenant_account();
        let xkey = requester_xkey();
        let query = CustodyExecutorQuery {
            tenant_id: node("tenant-node"),
            project: project("execution"),
            principal_id: principal("relay"),
        };
        let record = AuthoritativeExecutorRegistration {
            tenant_id: query.tenant_id.clone(),
            tenant_account: tenant_account.clone(),
            principal_id: query.principal_id.clone(),
            registration_revision: 7,
            recovery_fence: 11,
            reply_xkey: xkey.clone(),
            project_scope: ExecutorProjectScope::Only(vec![project_id("execution")]),
            issued_at: now() - Duration::from_secs(10),
            expires_at: now() + Duration::from_secs(300),
        };
        let owner = FakeOwner::new(record);
        let authority = ExecutorRegistrationAuthority::with_clock(
            owner.clone(),
            FakeTenants::new(),
            FixedEpochClock::from_secs(NOW_SECS),
        );
        let caller =
            ReleaseCaller::from_route_tokens(tenant_account.as_str(), "service", "relay").expect("release caller");
        Self {
            owner,
            authority,
            query,
            caller,
            tenant_account,
            xkey,
        }
    }

    fn record(&self) -> AuthoritativeExecutorRegistration {
        self.owner
            .record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .expect("live record")
    }

    fn update(&self, update: impl FnOnce(&mut AuthoritativeExecutorRegistration)) {
        let mut record = self.record();
        update(&mut record);
        self.owner.replace(record);
    }

    async fn resolve(&self) -> Result<DurableExecutor, AdmissionError> {
        self.authority.resolve(self.query.clone()).await
    }
}

#[tokio::test]
async fn durable_resolution_binds_the_exact_registration_and_reply_key() {
    let fixture = Fixture::new();

    let resolved = fixture.resolve().await.expect("resolved executor");

    assert_eq!(resolved.tenant_account, fixture.tenant_account);
    assert_eq!(resolved.registration.tenant_id, fixture.query.tenant_id);
    assert_eq!(resolved.registration.principal_id, fixture.query.principal_id);
    assert_eq!(resolved.registration.registration_revision, 7);
    assert_eq!(resolved.registration.recovery_fence, 11);
    assert_eq!(resolved.registration.project_scope, vec!["execution".to_owned()]);
    assert_eq!(resolved.registration.expires_at, Some(now() + Duration::from_secs(300)));
    assert_eq!(
        resolved.registration.reply_key_sha256,
        Sha256::digest(fixture.xkey.as_str().as_bytes()).to_vec()
    );
}

#[tokio::test]
async fn transport_registration_uses_the_authenticated_tenant_account() {
    let fixture = Fixture::new();

    let registration = fixture
        .authority
        .registration(&fixture.caller)
        .await
        .expect("registered executor");

    assert_eq!(registration.principal_id, fixture.query.principal_id);
    assert_eq!(registration.registration_revision, 7);
    assert_eq!(
        registration.reply_key_sha256,
        Sha256::digest(fixture.xkey.as_str().as_bytes()).to_vec()
    );
}

#[tokio::test]
async fn a_withdrawn_registration_is_denied() {
    let fixture = Fixture::new();
    fixture.owner.withdraw();

    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn an_unavailable_owner_is_not_an_empty_allow() {
    let fixture = Fixture::new();
    fixture.owner.fail_with(ExecutorRegistrationOwnerError::Unavailable);

    assert_eq!(fixture.resolve().await.err(), Some(AdmissionError::Unavailable));
}

#[tokio::test]
async fn expired_and_not_yet_valid_leases_are_denied() {
    let fixture = Fixture::new();
    fixture.update(|record| record.expires_at = now());
    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );

    let fixture = Fixture::new();
    fixture.update(|record| record.issued_at = now() + Duration::from_secs(1));
    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn a_registration_outside_the_execution_project_is_denied() {
    let fixture = Fixture::new();
    fixture.update(|record| {
        record.project_scope = ExecutorProjectScope::Only(vec![project_id("another-project")]);
    });

    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn tenant_wide_scope_requires_an_explicit_owner_value() {
    let fixture = Fixture::new();
    fixture.update(|record| record.project_scope = ExecutorProjectScope::AllProjects);
    assert!(fixture.resolve().await.is_ok());

    fixture.update(|record| record.project_scope = ExecutorProjectScope::Only(Vec::new()));
    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn identity_and_version_fields_must_be_exact() {
    let fixture = Fixture::new();
    fixture.update(|record| record.tenant_id = node("another-tenant"));
    assert!(fixture.resolve().await.is_err());

    let fixture = Fixture::new();
    fixture.update(|record| record.principal_id = principal("another-service"));
    assert!(fixture.resolve().await.is_err());

    let fixture = Fixture::new();
    fixture.update(|record| record.registration_revision = 0);
    assert!(fixture.resolve().await.is_err());

    let fixture = Fixture::new();
    fixture.update(|record| record.recovery_fence = 0);
    assert!(fixture.resolve().await.is_err());
}

#[tokio::test]
async fn tenant_account_must_map_to_the_durable_tenant() {
    let fixture = Fixture::new();
    let authority = ExecutorRegistrationAuthority::with_clock(
        fixture.owner.clone(),
        FakeTenants::new().mapped_to(node("another-tenant")),
        FixedEpochClock::from_secs(NOW_SECS),
    );

    assert_eq!(
        authority.resolve(fixture.query.clone()).await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn unavailable_tenant_mapping_fails_closed() {
    let fixture = Fixture::new();
    let authority = ExecutorRegistrationAuthority::with_clock(
        fixture.owner.clone(),
        FakeTenants::unavailable(),
        FixedEpochClock::from_secs(NOW_SECS),
    );

    assert_eq!(
        authority.resolve(fixture.query.clone()).await.err(),
        Some(AdmissionError::Unavailable)
    );
}

#[tokio::test]
async fn transport_registration_rejects_an_account_substitution() {
    let fixture = Fixture::new();
    let other_account = tenant_account();
    fixture.update(|record| record.tenant_account = other_account);

    assert_eq!(
        fixture.authority.registration(&fixture.caller).await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn revisions_and_reply_keys_are_read_live_without_a_cache() {
    let fixture = Fixture::new();
    let first = fixture.resolve().await.expect("first registration");
    assert_eq!(first.registration.registration_revision, 7);

    let replacement_xkey = requester_xkey();
    fixture.update(|record| {
        record.registration_revision = 8;
        record.recovery_fence = 12;
        record.reply_xkey = replacement_xkey.clone();
    });
    let second = fixture.resolve().await.expect("replacement registration");
    assert_eq!(second.registration.registration_revision, 8);
    assert_eq!(second.registration.recovery_fence, 12);
    assert_eq!(
        second.registration.reply_key_sha256,
        Sha256::digest(replacement_xkey.as_str().as_bytes()).to_vec()
    );
    assert_ne!(
        second.registration.reply_key_sha256,
        first.registration.reply_key_sha256
    );

    fixture.owner.withdraw();
    assert_eq!(
        fixture.resolve().await.err(),
        Some(AdmissionError::Denied("executor registration"))
    );
}

#[tokio::test]
async fn malformed_project_scopes_are_denied() {
    let fixture = Fixture::new();
    fixture.update(|record| {
        record.project_scope = ExecutorProjectScope::Only(vec![project_id("")]);
    });
    assert!(fixture.resolve().await.is_err());

    let fixture = Fixture::new();
    fixture.update(|record| {
        record.project_scope = ExecutorProjectScope::Only(vec![project_id("execution"), project_id("execution")]);
    });
    assert!(fixture.resolve().await.is_err());
}
