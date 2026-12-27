//! Targeted dispatch on the provider: each attempt is leased once and recorded in the dispatch ledger, and a cleanup
//! is confirmed only once its session is gone, so a failed delete is retried. The session is recorded before it
//! exists, so a failed allocation and a restart both leave enough to delete it.

mod support;

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use support::TestResult;
use support::lease::Lease;
use support::local_backends::LocalBackends;
use support::provider::{Fixture, config};
use tempfile::TempDir;
use trogon_sandbox_aca_worker::{AcaDispatchError, AcaWorkerProvider};
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ShortLivedToken, TenantId, WorkerAuthorityRequest, WorkerAuthorityResponse, WorkerId,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AttemptLedgerError, AuthorityConfig, AuthorityMode, AuthorityOracle, OracleError,
};

type Boxed = Box<dyn std::error::Error>;

const WORKER: &str = "aca-worker-1";
const TENANT: &str = "acme";

fn ledger(directory: &Path) -> Result<Arc<AttemptLedger>, Boxed> {
    Ok(Arc::new(AttemptLedger::open(
        directory.join("ledger.sqlite3"),
        ProviderKind::AzureContainerApps,
        Some(WorkerId::new(WORKER)?),
    )?))
}

/// A provider with a dispatch ledger, wired to in-process fakes.
struct Rig {
    fixture: Fixture,
    directory: TempDir,
    login: Option<wiremock::MockServer>,
}

impl Rig {
    /// A provider that uses a fixed data plane bearer.
    fn start() -> Result<Self, Boxed> {
        let rig = Self {
            fixture: Fixture::new()?,
            directory: tempfile::tempdir()?,
            login: None,
        };
        rig.fixture
            .provider
            .configure_dispatch_ledger(ledger(rig.directory.path())?)?;
        Ok(rig)
    }

    /// A provider that exchanges a service principal issued for the lease's tenant for each bearer.
    async fn exchanging() -> Result<Self, Boxed> {
        let login = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({ "access_token": "exchanged" })))
            .mount(&login)
            .await;
        let rig = Self {
            fixture: Fixture::exchanging(&login.uri())?,
            directory: tempfile::tempdir()?,
            login: Some(login),
        };
        rig.fixture
            .provider
            .configure_dispatch_ledger(ledger(rig.directory.path())?)?;
        Ok(rig)
    }

    /// The same worker after a restart: a new provider, with nothing in memory, on the ledger the last one kept.
    fn restarted(mut self) -> Result<Self, Boxed> {
        let login = self
            .login
            .as_ref()
            .map_or_else(|| "http://login.invalid".to_owned(), wiremock::MockServer::uri);
        let mut provider = AcaWorkerProvider::with_emitter(
            self.fixture.emitter.clone(),
            config(&login)?,
            self.fixture.issuer.clone(),
        )
        .with_client(self.fixture.aca.clone())
        .with_volume_backends(Arc::new(LocalBackends {
            root: self.fixture.volume_root(),
        }));
        if self.login.is_none() {
            provider = provider.with_auth_bypass(ShortLivedToken::new("bypass"));
        }
        self.fixture.provider = Arc::new(provider);
        self.fixture
            .provider
            .configure_dispatch_ledger(ledger(self.directory.path())?)?;
        Ok(self)
    }

    fn provider(&self) -> &AcaWorkerProvider {
        &self.fixture.provider
    }

    /// The sessions the data plane was asked about, each once.
    fn sessions(&self) -> Vec<String> {
        let mut sessions = self.fixture.aca.sessions();
        sessions.dedup();
        sessions
    }

    fn deleted(&self) -> Vec<String> {
        self.fixture.aca.deleted()
    }
}

fn target(attempt: &str) -> serde_json::Value {
    json!({"worker_id": WORKER, "attempt_id": attempt, "epoch": 1})
}

fn dispatch(lease: &str, attempt: &str) -> Result<ProviderDispatchPayload, Boxed> {
    dispatch_of(Lease::empty(), lease, attempt)
}

fn dispatch_of(request: Lease, lease: &str, attempt: &str) -> Result<ProviderDispatchPayload, Boxed> {
    Ok(serde_json::from_value(json!({
        "lease_id": lease,
        "request": request.tenant(TENANT).json(),
        "target": target(attempt),
    }))?)
}

fn cleanup(lease: &str, attempt: &str) -> Result<ProviderCleanupRequest, Boxed> {
    Ok(serde_json::from_value(json!({
        "identity": {"lease_id": lease, "provider": "azure_container_apps", "target": target(attempt)},
        "intent": "release",
    }))?)
}

fn tenant() -> Result<TenantId, Boxed> {
    Ok(TenantId::new(TENANT)?)
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn a_targeted_dispatch_receipt_names_the_worker_attempt_epoch_and_session() -> TestResult {
    let rig = Rig::start()?;

    let receipt = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;

    assert_eq!(receipt.worker_id.as_ref().map(WorkerId::as_str), Some(WORKER));
    assert_eq!(receipt.attempt_id.as_ref().map(|id| id.as_str()), Some("attempt-a"));
    assert_eq!(receipt.epoch.map(|epoch| epoch.get()), Some(1));
    assert_eq!(rig.sessions(), vec![receipt.sandbox_id.as_str().to_owned()]);
    assert_eq!(rig.provider().active_lease_count().await, 1);
    Ok(())
}

#[tokio::test]
async fn a_repeated_attempt_returns_the_first_receipt_without_a_second_session() -> TestResult {
    let rig = Rig::start()?;

    let first = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;
    let again = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;

    assert_eq!(first, again);
    assert_eq!(rig.sessions().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_for_another_worker_or_without_an_attempt_is_refused() -> TestResult {
    let rig = Rig::start()?;
    let mut foreign = dispatch("l1", "attempt-a")?;
    if let Some(target) = foreign.target.as_mut() {
        target.worker_id = WorkerId::new("someone-else")?;
    }
    let mut untargeted = dispatch("l2", "attempt-b")?;
    untargeted.target = None;

    let foreign = rig.provider().lease_dispatch(&foreign).await;
    let untargeted = rig.provider().lease_dispatch(&untargeted).await;

    assert!(matches!(foreign, Err(AcaDispatchError::TargetMismatch)), "{foreign:?}");
    assert!(
        matches!(untargeted, Err(AcaDispatchError::Untargeted)),
        "{untargeted:?}"
    );
    assert!(rig.sessions().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_privileged_dispatch_is_refused_before_an_attempt_is_recorded() -> TestResult {
    let rig = Rig::start()?;

    let refused = rig
        .provider()
        .lease_dispatch(&dispatch_of(Lease::empty().privileged(), "l1", "attempt-a")?)
        .await;

    assert!(matches!(refused, Err(AcaDispatchError::Refused(_))), "{refused:?}");
    assert!(rig.sessions().is_empty());
    let ledger = rig.provider().dispatch_ledger().ok_or("no ledger")?;
    assert!(ledger.try_states().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_dispatch_for_another_guest_platform_is_refused_before_an_attempt_is_recorded() -> TestResult {
    let rig = Rig::start()?;

    let refused = rig
        .provider()
        .lease_dispatch(&dispatch_of(Lease::empty().guest("arm64"), "l1", "attempt-a")?)
        .await;

    assert!(matches!(refused, Err(AcaDispatchError::Guest(_))), "{refused:?}");
    assert!(rig.sessions().is_empty());
    let ledger = rig.provider().dispatch_ledger().ok_or("no ledger")?;
    assert!(ledger.try_states().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_vault_binding_dispatch_is_refused_before_an_attempt_is_recorded() -> TestResult {
    let rig = Rig::start()?;
    let mut payload = dispatch("l1", "attempt-a")?;
    let mut parts = payload.request.spec.into_parts();
    parts.vault_binding = Some(serde_json::from_value(
        json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}),
    )?);
    parts.network_policy = Some(serde_json::from_value(
        json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}}),
    )?);
    payload.request.spec = trogon_sandbox_contract::SandboxSpec::new(parts)?;

    let refused = rig.provider().lease_dispatch(&payload).await;

    assert!(
        matches!(refused, Err(AcaDispatchError::VaultBindingUnsupported(_))),
        "{refused:?}"
    );
    assert!(rig.sessions().is_empty());
    let ledger = rig.provider().dispatch_ledger().ok_or("no ledger")?;
    assert!(ledger.try_states().await?.is_empty());

    let plain = rig
        .provider()
        .lease_dispatch(&dispatch_of(
            Lease::empty().env(json!({ "PLAIN": "value" })),
            "l2",
            "attempt-b",
        )?)
        .await;
    assert!(
        !matches!(plain, Err(AcaDispatchError::VaultBindingUnsupported(_))),
        "{plain:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cleanup_deletes_the_session_once_and_a_repeat_is_confirmed_without_deleting() -> TestResult {
    let rig = Rig::start()?;
    let receipt = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;

    let first = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;
    let again = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(cleaned(&first), "{first:?}");
    assert!(cleaned(&again), "{again:?}");
    assert_eq!(rig.deleted(), vec![receipt.sandbox_id.as_str().to_owned()]);
    assert_eq!(rig.provider().active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_failed_cleanup_is_reported_and_a_retry_deletes_the_session() -> TestResult {
    let rig = Rig::start()?;
    rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;
    rig.fixture.aca.script_delete(Err(500));

    let failed = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }), "{failed:?}");
    assert_eq!(
        rig.provider().active_lease_count().await,
        1,
        "the session is still held"
    );

    let retried = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(cleaned(&retried), "{retried:?}");
    assert_eq!(rig.deleted().len(), 2);
    assert_eq!(rig.provider().active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_after_its_cleanup_is_refused_without_a_session() -> TestResult {
    let rig = Rig::start()?;
    let cleaned_up = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;
    assert!(cleaned(&cleaned_up), "{cleaned_up:?}");

    let late = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await;

    assert!(
        matches!(late, Err(AcaDispatchError::Ledger(AttemptLedgerError::Cancelled))),
        "{late:?}"
    );
    assert!(rig.sessions().is_empty());
    Ok(())
}

/// After a restart the worker holds nothing in memory, so the receipt names the session and the signed tenant pays
/// for the credential that deletes it.
#[tokio::test]
async fn a_cleanup_after_a_restart_deletes_the_receipts_session_with_the_signed_tenants_credential() -> TestResult {
    let rig = Rig::exchanging().await?;
    let receipt = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;
    let rig = rig.restarted()?;
    assert_eq!(
        rig.provider().active_lease_count().await,
        1,
        "the restart lost the lease, but the session still takes a slot"
    );

    let response = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deleted(), vec![receipt.sandbox_id.as_str().to_owned()]);
    assert_eq!(rig.fixture.issuer.tenants().last(), Some(&tenant()?));
    assert_eq!(rig.provider().active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_deletes_nothing() -> TestResult {
    let rig = Rig::start()?;
    rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;

    let refused = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &TenantId::new("other")?)
        .await;

    assert!(matches!(refused, ProviderCleanupResponse::Failed { .. }), "{refused:?}");
    assert!(rig.deleted().is_empty());
    assert_eq!(rig.provider().active_lease_count().await, 1);
    Ok(())
}

/// The session is recorded before it exists, so an allocation that failed, and whose own cleanup failed too, is still
/// deleted by the broker's cleanup after a restart.
#[tokio::test]
async fn a_failed_allocation_is_cleaned_up_by_its_receipt_after_a_restart() -> TestResult {
    let rig = Rig::start()?;
    rig.fixture.aca.fail_executions();
    rig.fixture.aca.script_delete(Err(500));
    let failed = rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await;
    assert!(failed.is_err(), "{failed:?}");
    let session = rig.sessions().first().cloned().ok_or("no session was asked for")?;
    let rig = rig.restarted()?;

    let response = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deleted().last(), Some(&session));
    assert_eq!(rig.provider().active_lease_count().await, 0);
    Ok(())
}

/// The session is recorded before the data plane hears of it, so an attempt that failed before recording one has
/// nothing to delete, and its cleanup is confirmed rather than refused on every retry.
#[tokio::test]
async fn a_cleanup_of_an_attempt_that_failed_before_naming_a_session_is_confirmed() -> TestResult {
    let rig = Rig::start()?;
    let ledger = rig.provider().dispatch_ledger().ok_or("no dispatch ledger")?;
    let identity = cleanup("l1", "attempt-a")?.identity;
    let failed = ledger
        .dispatch(&identity, &tenant()?, || async {
            Err::<trogon_sandbox_contract::ProviderLease, _>(AttemptLedgerError::Locked)
        })
        .await;
    assert!(failed.is_err(), "{failed:?}");

    let response = rig
        .provider()
        .cleanup_dispatch(&cleanup("l1", "attempt-a")?, &tenant()?)
        .await;

    assert!(cleaned(&response), "{response:?}");
    assert!(rig.deleted().is_empty(), "{:?}", rig.deleted());
    Ok(())
}

/// A broker that records every attempt reported lost and answers each check with nothing owned.
#[derive(Default)]
struct RecordingBroker(std::sync::Mutex<Vec<LeaseAttemptIdentity>>);

#[async_trait::async_trait]
impl AuthorityOracle for RecordingBroker {
    async fn owned(&self, request: &WorkerAuthorityRequest) -> Result<WorkerAuthorityResponse, OracleError> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(request.lost.iter().cloned());
        Ok(WorkerAuthorityResponse::default())
    }
}

#[tokio::test]
async fn a_restarted_worker_reports_the_attempt_it_lost_on_its_authority_check() -> TestResult {
    let rig = Rig::start()?;
    rig.provider().lease_dispatch(&dispatch("l1", "attempt-a")?).await?;
    let rig = rig.restarted()?;
    let broker = Arc::new(RecordingBroker::default());
    let mut guard = rig.fixture.provider.authority_guard(
        AuthorityConfig::new(AuthorityMode::Off),
        WorkerId::new(WORKER)?,
        broker.clone(),
    );

    guard.tick().await;

    let reported = broker
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(reported, vec![cleanup("l1", "attempt-a")?.identity]);
    Ok(())
}
