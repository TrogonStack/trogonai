//! Targeted dispatch on the provider: each attempt is leased once and recorded in the dispatch ledger, and a cleanup
//! is confirmed only once its sandbox is gone, so a failed terminate is retried. Each sandbox is created tagged and
//! named for its attempt, so a cleanup finds it even when the allocation never recorded a receipt.

mod support;

use std::sync::Arc;

use serde_json::json;
use support::*;
use tempfile::TempDir;
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderLease, WorkerAuthorityRequest, WorkerAuthorityResponse, WorkerId,
};
use trogon_sandbox_modal_worker::{ATTEMPT_TAG, AttemptLabel, ModalDispatchError, ModalProvider};
use trogon_sandbox_protocol::{
    AttemptLedgerError, AuthorityConfig, AuthorityMode, AuthorityOracle, LifecycleEmitter, OracleError,
};

const WORKER: &str = "modal-worker-1";

struct Silent;

#[async_trait::async_trait]
impl LifecycleEmitter for Silent {
    async fn emit(&self, _event: trogon_sandbox_contract::LifecycleEvent) {}
}

/// A provider with a dispatch ledger over the fake Modal API.
struct Rig {
    env: Env,
    directory: TempDir,
}

impl Rig {
    fn start() -> Boxed<Self> {
        let rig = Self {
            env: Env::start()?,
            directory: tempfile::tempdir()?,
        };
        rig.attach_ledger()?;
        Ok(rig)
    }

    fn attach_ledger(&self) -> TestResult {
        let ledger = open_ledger(self.directory.path(), WORKER)?;
        self.env.provider.configure_dispatch_ledger(ledger)?;
        Ok(())
    }

    /// The same worker after a restart: a new provider, with nothing in memory, on the ledger the last one kept.
    fn restarted(mut self) -> Boxed<Self> {
        self.env.provider = Arc::new(ModalProvider::new(
            self.env.api.clone(),
            self.env.stores.clone(),
            config()?,
        ));
        self.attach_ledger()?;
        Ok(self)
    }

    fn provider(&self) -> &ModalProvider {
        &self.env.provider
    }

    async fn dispatch(&self, lease: &str, attempt: &str) -> Boxed<Result<ProviderLease, ModalDispatchError>> {
        Ok(self
            .provider()
            .lease_dispatch(&Silent, &dispatch(lease, attempt)?)
            .await)
    }

    async fn cleanup(&self, lease: &str, attempt: &str) -> Boxed<ProviderCleanupResponse> {
        Ok(self.provider().cleanup_dispatch(&cleanup(lease, attempt)?, None).await)
    }

    fn created(&self) -> usize {
        self.env.api.with(|state| state.created.len())
    }

    fn terminated(&self) -> Vec<String> {
        self.env.api.with(|state| state.terminated.clone())
    }
}

fn dispatch(lease: &str, attempt: &str) -> Boxed<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": lease,
        "request": request_json(),
        "target": target_json(WORKER, attempt),
    }))?)
}

fn cleanup(lease: &str, attempt: &str) -> Boxed<ProviderCleanupRequest> {
    Ok(serde_json::from_value(cleanup_json(
        lease,
        target_json(WORKER, attempt),
    ))?)
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

fn label(attempt: &str) -> Boxed<AttemptLabel> {
    Ok(AttemptLabel::new(
        &WorkerId::new(WORKER)?,
        &DispatchAttemptId::new(attempt)?,
    ))
}

#[tokio::test]
async fn a_targeted_sandbox_is_created_tagged_and_named_for_its_attempt() -> TestResult {
    let rig = Rig::start()?;

    let receipt = rig.dispatch("l1", "attempt-a").await??;

    assert_eq!(receipt.worker_id.as_ref().map(WorkerId::as_str), Some(WORKER));
    assert_eq!(receipt.attempt_id.as_ref().map(|id| id.as_str()), Some("attempt-a"));
    assert_eq!(receipt.epoch.map(|epoch| epoch.get()), Some(1));
    let label = label("attempt-a")?;
    let spec = rig.env.api.with(|state| state.created[0].clone());
    assert_eq!(spec.name, Some(label.sandbox_name()));
    assert!(
        spec.tags.contains(&(ATTEMPT_TAG.to_owned(), label.tag().to_owned())),
        "{:?}",
        spec.tags
    );
    assert_eq!(rig.provider().current_leases().await, 1);
    Ok(())
}

#[tokio::test]
async fn a_legacy_sandbox_carries_no_attempt_name_or_tag() -> TestResult {
    let env = Env::start()?;

    trogon_sandbox_protocol::Provider::lease(env.provider.as_ref(), &request()?, &lease_id("legacy")).await?;

    let spec = env.api.with(|state| state.created[0].clone());
    assert_eq!(spec.name, None);
    assert!(spec.tags.iter().all(|(key, _)| key != ATTEMPT_TAG), "{:?}", spec.tags);
    Ok(())
}

#[tokio::test]
async fn a_repeated_attempt_returns_the_first_receipt_without_a_second_sandbox() -> TestResult {
    let rig = Rig::start()?;

    let first = rig.dispatch("l1", "attempt-a").await??;
    let again = rig.dispatch("l1", "attempt-a").await??;

    assert_eq!(first, again);
    assert_eq!(rig.created(), 1);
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

    let foreign = rig.provider().lease_dispatch(&Silent, &foreign).await;
    let untargeted = rig.provider().lease_dispatch(&Silent, &untargeted).await;

    assert!(
        matches!(foreign, Err(ModalDispatchError::TargetMismatch)),
        "{foreign:?}"
    );
    assert!(
        matches!(untargeted, Err(ModalDispatchError::Untargeted)),
        "{untargeted:?}"
    );
    assert_eq!(rig.created(), 0);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_terminates_the_sandbox_once_and_a_repeat_is_confirmed_without_terminating() -> TestResult {
    let rig = Rig::start()?;
    let receipt = rig.dispatch("l1", "attempt-a").await??;

    let first = rig.cleanup("l1", "attempt-a").await?;
    let again = rig.cleanup("l1", "attempt-a").await?;

    assert!(cleaned(&first), "{first:?}");
    assert!(cleaned(&again), "{again:?}");
    assert_eq!(rig.terminated(), vec![receipt.sandbox_id.as_str().to_owned()]);
    assert_eq!(rig.provider().current_leases().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_failed_terminate_is_reported_and_a_retry_ends_the_sandbox() -> TestResult {
    let rig = Rig::start()?;
    rig.dispatch("l1", "attempt-a").await??;
    rig.env.api.with(|state| state.terminate_failure = Some(Failure::Other));

    let failed = rig.cleanup("l1", "attempt-a").await?;

    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }), "{failed:?}");
    assert_eq!(rig.provider().current_leases().await, 1, "the sandbox is still held");

    rig.env.api.with(|state| state.terminate_failure = None);
    let retried = rig.cleanup("l1", "attempt-a").await?;

    assert!(cleaned(&retried), "{retried:?}");
    assert_eq!(rig.terminated().len(), 2);
    assert_eq!(rig.provider().current_leases().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_sandbox_modal_already_ended_counts_as_cleaned() -> TestResult {
    let rig = Rig::start()?;
    rig.dispatch("l1", "attempt-a").await??;
    rig.env
        .api
        .with(|state| state.terminate_failure = Some(Failure::NotFound));

    let response = rig.cleanup("l1", "attempt-a").await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.provider().current_leases().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_after_its_cleanup_is_refused_without_a_sandbox() -> TestResult {
    let rig = Rig::start()?;
    let cleaned_up = rig.cleanup("l1", "attempt-a").await?;
    assert!(cleaned(&cleaned_up), "{cleaned_up:?}");

    let late = rig.dispatch("l1", "attempt-a").await?;

    assert!(
        matches!(late, Err(ModalDispatchError::Ledger(AttemptLedgerError::Cancelled))),
        "{late:?}"
    );
    assert_eq!(rig.created(), 0);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_after_a_restart_terminates_the_sandbox_the_receipt_names() -> TestResult {
    let rig = Rig::start()?;
    let receipt = rig.dispatch("l1", "attempt-a").await??;
    let rig = rig.restarted()?;
    assert_eq!(
        rig.provider().current_leases().await,
        1,
        "the restart lost the lease, but the sandbox still takes a slot"
    );

    let response = rig.cleanup("l1", "attempt-a").await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.terminated(), vec![receipt.sandbox_id.as_str().to_owned()]);
    assert_eq!(rig.provider().current_leases().await, 0);
    Ok(())
}

/// A failed allocation records no receipt. Its own best-effort terminate failed too, so the sandbox is still running;
/// the cleanup finds it by its attempt tag. The same holds after a restart, since the tag is Modal's, not the worker's.
#[tokio::test]
async fn a_failed_allocation_without_a_receipt_is_found_by_its_attempt_tag_and_ended() -> TestResult {
    for restart in [false, true] {
        let mut rig = Rig::start()?;
        rig.env.api.with(|state| {
            state.get_failure = Some(Failure::Other);
            state.terminate_failure = Some(Failure::Other);
        });
        let failed = rig.dispatch("l1", "attempt-a").await?;
        assert!(failed.is_err(), "{failed:?}");
        let orphans = rig
            .env
            .api
            .with(|state| state.sandboxes.keys().cloned().collect::<Vec<_>>());
        assert_eq!(orphans.len(), 1, "the failed allocation left its sandbox running");
        rig.env.api.with(|state| {
            state.get_failure = None;
            state.terminate_failure = None;
        });
        if restart {
            rig = rig.restarted()?;
        }

        let response = rig.cleanup("l1", "attempt-a").await?;

        assert!(cleaned(&response), "restart {restart}: {response:?}");
        assert!(
            rig.terminated().contains(&orphans[0]),
            "restart {restart}: {:?}",
            rig.terminated()
        );
        assert!(
            rig.env.api.with(|state| state.sandboxes.is_empty()),
            "restart {restart}"
        );
    }
    Ok(())
}

/// A failed tag lookup is reported, so the broker retries the cleanup instead of taking it as done.
#[tokio::test]
async fn a_failed_tag_lookup_is_reported_and_retried() -> TestResult {
    let rig = Rig::start()?;
    rig.env.api.with(|state| state.get_failure = Some(Failure::Other));
    let failed = rig.dispatch("l1", "attempt-a").await?;
    assert!(failed.is_err(), "{failed:?}");
    rig.env.api.with(|state| {
        state.get_failure = None;
        state.find_failure = Some(Failure::Other);
    });

    let response = rig.cleanup("l1", "attempt-a").await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    rig.env.api.with(|state| state.find_failure = None);
    let retried = rig.cleanup("l1", "attempt-a").await?;
    assert!(cleaned(&retried), "{retried:?}");
    Ok(())
}

#[tokio::test]
async fn an_attempt_label_is_stable_distinct_and_inside_modals_limits() -> TestResult {
    let long_worker = WorkerId::new("w".repeat(128))?;
    let long_attempt = DispatchAttemptId::new("a".repeat(128))?;
    let label = AttemptLabel::new(&long_worker, &long_attempt);

    assert_eq!(label, AttemptLabel::new(&long_worker, &long_attempt));
    assert_ne!(label, AttemptLabel::new(&long_worker, &DispatchAttemptId::new("b")?));
    assert_ne!(label, AttemptLabel::new(&WorkerId::new("v")?, &long_attempt));
    // A worker and attempt that run together must not label like another pair that does.
    assert_ne!(
        AttemptLabel::new(&WorkerId::new("ab")?, &DispatchAttemptId::new("c")?),
        AttemptLabel::new(&WorkerId::new("a")?, &DispatchAttemptId::new("bc")?)
    );
    let modal_charset = |text: &str| text.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    assert!(label.tag().len() <= 63 && modal_charset(label.tag()), "{}", label.tag());
    let name = label.sandbox_name();
    assert!(name.len() <= 64 && modal_charset(&name), "{name}");
    assert!(!name.starts_with("ap-"), "{name} could be read as an App id");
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
    rig.dispatch("l1", "attempt-a").await??;
    let rig = rig.restarted()?;
    let broker = Arc::new(RecordingBroker::default());
    let mut guard = rig.env.provider.authority_guard(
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
