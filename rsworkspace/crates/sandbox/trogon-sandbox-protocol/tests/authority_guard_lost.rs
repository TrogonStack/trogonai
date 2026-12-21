//! The authority guard reporting a worker's lost attempts and settling them as the broker answers.

use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, LostLeaseAnswer, LostLeaseOutcome,
    OwnedLease, ProviderCleanupRequest, ProviderKind, ProviderLease, SandboxId, TenantId, WorkerAuthorityRequest,
    WorkerAuthorityResponse,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityHost, AuthorityHostError, AuthorityMode, AuthorityOracle,
    AuthorityStats, HeldLease, LedgerAuthorityHost, LostBackend, OracleError, PurgeOutcome,
};

type TestResult = Result<(), Box<dyn Error>>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// A broker that owns every lease it is asked about and gives one verdict on every lost attempt.
struct ReportingBroker {
    outcome: Mutex<LostLeaseOutcome>,
    /// When set, every answer is about this attempt instead of the reported ones.
    answer_about: Mutex<Option<LeaseAttemptIdentity>>,
    requests: Mutex<Vec<WorkerAuthorityRequest>>,
}

impl ReportingBroker {
    fn new(outcome: LostLeaseOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
            answer_about: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn answers(&self, outcome: LostLeaseOutcome) {
        *locked(&self.outcome) = outcome;
    }

    fn requests(&self) -> Vec<WorkerAuthorityRequest> {
        locked(&self.requests).clone()
    }

    fn reported(&self) -> Vec<Vec<LeaseAttemptIdentity>> {
        self.requests().into_iter().map(|request| request.lost).collect()
    }
}

#[async_trait]
impl AuthorityOracle for ReportingBroker {
    async fn owned(&self, request: &WorkerAuthorityRequest) -> Result<WorkerAuthorityResponse, OracleError> {
        locked(&self.requests).push(request.clone());
        let outcome = *locked(&self.outcome);
        let about = locked(&self.answer_about).clone();
        Ok(WorkerAuthorityResponse {
            owned: request
                .lease_ids
                .iter()
                .map(|lease_id| OwnedLease {
                    lease_id: lease_id.clone(),
                    epoch: Some(LeaseEpoch::FIRST),
                })
                .collect(),
            not_assigned: Vec::new(),
            lost: request
                .lost
                .iter()
                .map(|identity| LostLeaseAnswer {
                    identity: about.clone().unwrap_or_else(|| identity.clone()),
                    outcome,
                })
                .collect(),
        })
    }
}

struct Worker {
    _dir: tempfile::TempDir,
    ledger: Arc<AttemptLedger>,
}

impl Worker {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let ledger = Arc::new(AttemptLedger::open(
            dir.path().join("ledger.sqlite3"),
            ProviderKind::Fly,
            None,
        )?);
        Ok(Self { _dir: dir, ledger })
    }

    fn identity(&self, lease: &str) -> Result<LeaseAttemptIdentity, Box<dyn Error>> {
        Ok(LeaseAttemptIdentity {
            lease_id: LeaseId::new(lease),
            provider: ProviderKind::Fly,
            target: DispatchTarget {
                worker_id: self.ledger.worker_id().clone(),
                attempt_id: DispatchAttemptId::new(format!("attempt-{lease}"))?,
                epoch: Some(LeaseEpoch::FIRST),
            },
        })
    }

    async fn ready(&self, lease: &str) -> Result<LeaseAttemptIdentity, Box<dyn Error>> {
        let identity = self.identity(lease)?;
        let sandbox = SandboxId::new(format!("backend-{lease}"))?;
        self.ledger
            .dispatch(&identity, &TenantId::new("t")?, || async {
                Ok::<_, trogon_sandbox_protocol::AttemptLedgerError>(ProviderLease {
                    epoch: None,
                    sandbox_id: sandbox,
                    evidence_subject: format!("sandbox.evidence.{lease}"),
                    worker_id: None,
                    attempt_id: None,
                })
            })
            .await?;
        Ok(identity)
    }

    async fn lost(&self, lease: &str, backend: LostBackend) -> Result<LeaseAttemptIdentity, Box<dyn Error>> {
        self.ready(lease).await?;
        self.ledger
            .record_lease_lost(&LeaseId::new(lease), backend)
            .await?
            .ok_or_else(|| "the attempt was not recorded lost".into())
    }

    fn guard(&self, mode: AuthorityMode, broker: &Arc<ReportingBroker>) -> AuthorityGuard {
        let host = LedgerAuthorityHost::new(self.ledger.clone(), |_: ProviderCleanupRequest| async {
            Err(AuthorityHostError::ConfirmationMissing)
        });
        AuthorityGuard::new(
            AuthorityConfig::new(mode),
            self.ledger.worker_id().clone(),
            broker.clone(),
            Arc::new(host),
        )
    }
}

async fn advance(secs: u64) {
    tokio::time::advance(Duration::from_secs(secs)).await;
}

#[tokio::test(start_paused = true)]
async fn a_lost_attempt_is_reported_alone_when_nothing_is_held_and_rests_while_releasing() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Releasing);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    let requests = broker.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].lease_ids.is_empty(), "a gone backend is not held");
    assert_eq!(requests[0].lost, vec![lost.clone()]);

    advance(60).await;
    guard.tick().await;
    assert_eq!(broker.requests().len(), 1, "the broker's cleanup is on its way");

    advance(60).await;
    guard.tick().await;
    assert_eq!(broker.reported(), vec![vec![lost.clone()], vec![lost]]);
    assert_eq!(AuthorityStats::get(&guard.stats().lost_reported), 2);
    assert_eq!(worker.ledger.lost_leases().await?.len(), 1, "releasing settles nothing");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_gone_attempt_the_broker_ended_is_settled() -> TestResult {
    let worker = Worker::new()?;
    worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    assert!(worker.ledger.lost_leases().await?.is_empty());
    assert_eq!(AuthorityStats::get(&guard.stats().lost_settled), 1);

    guard.tick().await;
    assert_eq!(broker.requests().len(), 1, "nothing is left to report");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_unknown_attempt_is_settled_only_after_the_confirmations() -> TestResult {
    let worker = Worker::new()?;
    worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Unknown);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    assert_eq!(
        worker.ledger.lost_leases().await?.len(),
        1,
        "one unknown answer is not enough"
    );
    broker.answers(LostLeaseOutcome::Retry);
    guard.tick().await;
    broker.answers(LostLeaseOutcome::Unknown);
    guard.tick().await;
    assert_eq!(
        worker.ledger.lost_leases().await?.len(),
        1,
        "the unknown answers must be consecutive"
    );

    guard.tick().await;
    assert!(worker.ledger.lost_leases().await?.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_retry_is_reported_again_on_the_next_check() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Retry);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    guard.tick().await;
    assert_eq!(broker.reported(), vec![vec![lost.clone()], vec![lost]]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_ended_attempt_whose_backend_may_exist_stays_held_and_rests() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("unsure", LostBackend::Unknown).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    let first = &broker.requests()[0];
    assert_eq!(first.lease_ids, vec![lost.lease_id.clone()], "the lease is still held");
    assert_eq!(first.lost, vec![lost.clone()], "and reported in the same request");
    assert_eq!(worker.ledger.held_leases().await?, [lost.lease_id.clone()].into());

    guard.tick().await;
    assert_eq!(
        broker.reported()[1],
        Vec::new(),
        "reporting it again would change nothing"
    );
    assert_eq!(AuthorityStats::get(&guard.stats().lost_settled), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_answer_about_an_attempt_that_was_not_reported_is_ignored() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut other = lost.clone();
    other.target.epoch = Some(LeaseEpoch::new(2)?);
    *locked(&broker.answer_about) = Some(other);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    assert_eq!(worker.ledger.lost_leases().await?.len(), 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn off_mode_still_reports_lost_attempts_but_never_asks_about_held_leases() -> TestResult {
    let worker = Worker::new()?;
    worker.ready("held").await?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = worker.guard(AuthorityMode::Off, &broker);

    guard.tick().await;
    let requests = broker.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].lease_ids.is_empty());
    assert_eq!(requests[0].lost, vec![lost]);
    assert!(worker.ledger.lost_leases().await?.is_empty());

    guard.tick().await;
    assert_eq!(broker.requests().len(), 1, "with nothing lost, off mode asks nothing");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_guard_over_a_ledger_host_reports_its_losses_without_being_told() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = AuthorityGuard::new(
        AuthorityConfig::new(AuthorityMode::Enforce),
        worker.ledger.worker_id().clone(),
        broker.clone(),
        Arc::new(LedgerAuthorityHost::new(
            worker.ledger.clone(),
            |_: ProviderCleanupRequest| async { Err(AuthorityHostError::ConfirmationMissing) },
        )),
    );

    guard.tick().await;
    assert_eq!(broker.reported(), vec![vec![lost]]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_ledger_host_without_loss_reports_reports_none() -> TestResult {
    let worker = Worker::new()?;
    worker.lost("expiring", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let host = LedgerAuthorityHost::new(worker.ledger.clone(), |_: ProviderCleanupRequest| async {
        Err(AuthorityHostError::ConfirmationMissing)
    })
    .without_loss_reports();
    let mut guard = AuthorityGuard::new(
        AuthorityConfig::new(AuthorityMode::Enforce),
        worker.ledger.worker_id().clone(),
        broker.clone(),
        Arc::new(host),
    );

    guard.tick().await;
    assert!(broker.reported().iter().all(Vec::is_empty));
    assert_eq!(worker.ledger.lost_leases().await?.len(), 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn at_most_the_cap_is_reported_in_one_check() -> TestResult {
    let worker = Worker::new()?;
    for n in 0..=trogon_sandbox_protocol::MAX_LOST_PER_REQUEST {
        worker.lost(&format!("gone-{n:03}"), LostBackend::Gone).await?;
    }
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = worker.guard(AuthorityMode::Enforce, &broker);

    guard.tick().await;
    assert_eq!(
        broker.reported()[0].len(),
        trogon_sandbox_protocol::MAX_LOST_PER_REQUEST
    );
    guard.tick().await;
    assert_eq!(broker.reported()[1].len(), 1, "the rest goes on the next check");
    assert!(worker.ledger.lost_leases().await?.is_empty());
    Ok(())
}

/// A host that cannot list what it holds.
/// A host whose inventory always fails, over `ledger`.
struct UnlistableHost(Arc<AttemptLedger>);

#[async_trait]
impl AuthorityHost for UnlistableHost {
    async fn held_leases(&self) -> Result<Vec<HeldLease>, AuthorityHostError> {
        Err(AuthorityHostError::ConfirmationMissing)
    }

    async fn purge(&self, _: &HeldLease) -> Result<PurgeOutcome, AuthorityHostError> {
        Err(AuthorityHostError::ConfirmationMissing)
    }

    fn loss_ledger(&self) -> Option<Arc<AttemptLedger>> {
        Some(Arc::clone(&self.0))
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_attempt_is_reported_while_the_held_inventory_fails() -> TestResult {
    let worker = Worker::new()?;
    let lost = worker.lost("gone", LostBackend::Gone).await?;
    let broker = ReportingBroker::new(LostLeaseOutcome::Ended);
    let mut guard = AuthorityGuard::new(
        AuthorityConfig::new(AuthorityMode::Enforce),
        worker.ledger.worker_id().clone(),
        broker.clone(),
        Arc::new(UnlistableHost(worker.ledger.clone())),
    );

    guard.tick().await;
    assert_eq!(broker.reported(), vec![vec![lost]]);
    assert!(worker.ledger.lost_leases().await?.is_empty());

    guard.tick().await;
    assert_eq!(
        broker.requests().len(),
        1,
        "with nothing lost, a failed inventory asks nothing"
    );
    Ok(())
}
