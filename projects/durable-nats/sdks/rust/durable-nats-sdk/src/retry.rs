//! Application retry policy for durable functions.
//!
//! When a registered function returns `Err(_)`, the worker checks the retry
//! policy attached to that function name. If attempts remain, it calls
//! `task.release` so the server re-enqueues the task after a calculated delay.
//! The worker counts failed attempts per task in its own process, so resumes
//! after a suspension and releases after an infrastructure failure do not
//! spend attempts.
//!
//! This budget is separate from transport recovery, which releases a task
//! when the engine or broker is unreachable, and from replacement, which
//! replays the journal on another worker. An engine that advertises
//! `task.retry_accounting.v1` retains the failure count run-wide; without that
//! capability the counter remains worker-local and a replacement worker
//! starts with a fresh budget.

use std::sync::Mutex as StdMutex;
use std::time::Duration;

use rand::Rng;
use sha2::{Digest, Sha256};

use crate::engine::{EngineInfo, TASK_RETRY_ACCOUNTING_CAPABILITY};
use crate::error::ClientError;
use crate::network::Transport;
use crate::wire::{RetryFailureClass, RetryPolicyId, RETRY_AFTER_MAX_MS};

/// Process-local resolution of the run-wide retry accounting capability.
#[derive(Debug, Default)]
pub(crate) struct RetryAccounting {
    available: StdMutex<Option<bool>>,
    discovery: tokio::sync::Mutex<()>,
}

impl RetryAccounting {
    pub(crate) fn mode(&self) -> RetryAttemptScope {
        let available = *self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if available == Some(true) {
            RetryAttemptScope::RunWide
        } else {
            RetryAttemptScope::WorkerLocal
        }
    }

    pub(crate) fn observe_engine_info(&self, info: &EngineInfo) {
        *self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(info.supports(TASK_RETRY_ACCOUNTING_CAPABILITY));
    }

    pub(crate) fn reset(&self) {
        *self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Resolve once. Direct network answers and discovery failures are final
    /// for this worker process so the mode never changes mid-run.
    pub(crate) async fn resolve(
        &self,
        transport: &Transport,
        allow_discovery: bool,
    ) -> RetryAttemptScope {
        if let Some(available) = transport.network().retry_accounting_capability() {
            *self
                .available
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(available);
            return self.mode();
        }
        if !allow_discovery {
            return self.mode();
        }
        let _guard = self.discovery.lock().await;
        if self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
        {
            let available = match crate::engine::discover_engine(transport).await {
                Ok(info) => info.supports(TASK_RETRY_ACCOUNTING_CAPABILITY),
                Err(_) => false,
            };
            *self
                .available
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(available);
        }
        self.mode()
    }
}

/// Where the application retry budget for one execution is accounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetryAttemptScope {
    RunWide,
    WorkerLocal,
}

impl RetryAttemptScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunWide => "run-wide",
            Self::WorkerLocal => "worker-local",
        }
    }

    pub const fn is_run_wide(self) -> bool {
        matches!(self, Self::RunWide)
    }
}

impl std::fmt::Display for RetryAttemptScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub(crate) fn seeded_rng() -> rand::rngs::StdRng {
    use rand::SeedableRng;
    rand::rngs::StdRng::from_entropy()
}

pub(crate) fn jitter_half_to_full(
    base: std::time::Duration,
    rng: &mut impl Rng,
) -> std::time::Duration {
    let upper_ms = base.as_millis() as u64;
    if upper_ms < 2 {
        return base;
    }
    let lower_ms = upper_ms / 2;
    std::time::Duration::from_millis(rng.gen_range(lower_ms..=upper_ms))
}

pub(crate) fn jitter_full_to_double(
    base: std::time::Duration,
    rng: &mut impl Rng,
) -> std::time::Duration {
    let base_ms = base.as_millis() as u64;
    if base_ms < 2 {
        return base;
    }
    std::time::Duration::from_millis(base_ms + rng.gen_range(0..base_ms))
}

/// Number of times a task's function has failed in this worker process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct FailedAttempts(u32);

impl FailedAttempts {
    pub const NONE: Self = Self(0);

    pub fn new(count: u32) -> Self {
        Self(count)
    }

    pub fn count(self) -> u32 {
        self.0
    }

    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Exponential-backoff retry policy.
///
/// `base_delay_ms * multiplier^attempt`, capped at `max_delay_ms`, plus uniform
/// jitter in `[0, base_delay_ms)`. The cap applies before jitter, so the
/// result can exceed `max_delay_ms` by up to `base_delay_ms`. The server
/// re-delivers the task after its own retry interval (5 s by default,
/// configurable server-side), so the delay here is advisory / best-effort.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Maximum number of total attempts (including the first). `0` means no retries.
    pub max_attempts: u32,
    /// Base delay in milliseconds.
    pub base_delay_ms: u64,
    /// Maximum delay in milliseconds.
    pub max_delay_ms: u64,
    /// Backoff multiplier (e.g. `2.0` for doubling).
    pub multiplier: f64,
    /// Explicit identity for the run-wide retry budget.
    ///
    /// When absent, the id is a stable digest of the policy configuration.
    /// Set it when the policy id must stay fixed across a deliberate config
    /// change, or to make the ownership explicit in code review.
    pub policy_id: Option<String>,
}

impl RetryPolicy {
    /// A sensible default: up to 3 attempts, 1 s base, 30 s max, factor 2.
    pub fn default_policy() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 1_000,
            max_delay_ms: 30_000,
            multiplier: 2.0,
            policy_id: None,
        }
    }

    /// No retries - any error is final.
    pub fn no_retry() -> Self {
        Self {
            max_attempts: 1,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        }
    }

    /// Set an explicit stable identity for the run-wide retry budget.
    pub fn with_policy_id(mut self, policy_id: impl Into<String>) -> Self {
        self.policy_id = Some(policy_id.into());
        self
    }

    /// Resolve the explicit id, or derive one from every policy input.
    ///
    /// The digest covers the retry limit, delay bounds, and multiplier bits.
    /// Changing any of them changes the id. The only policy behaviour is the
    /// arithmetic in this type, so no code outside the digest can alter it.
    pub fn resolve_policy_id(&self) -> std::result::Result<RetryPolicyId, String> {
        if let Some(explicit) = &self.policy_id {
            return RetryPolicyId::new(explicit.clone());
        }

        let mut digest = Sha256::new();
        digest.update(b"durable-nats-sdk/retry-policy/v1\0");
        digest.update(self.max_attempts.to_be_bytes());
        digest.update(self.base_delay_ms.to_be_bytes());
        digest.update(self.max_delay_ms.to_be_bytes());
        digest.update(self.multiplier.to_bits().to_be_bytes());
        RetryPolicyId::new(format!("retry-v1:{:x}", digest.finalize()))
    }

    /// Whether an execution may start with `charged` failures already
    /// retained. Exhaustion rejects before invoking the function.
    pub fn may_execute(&self, charged: FailedAttempts) -> bool {
        if self.max_attempts == 0 {
            charged.count() == 0
        } else {
            charged.count() < self.max_attempts
        }
    }

    /// Returns `true` if the attempt count (0-based from `task.version`) is still
    /// within the max.
    pub fn should_retry(&self, attempt: u32) -> bool {
        self.max_attempts > 0 && attempt + 1 < self.max_attempts
    }

    /// Whether a task that has failed `failed` times may be released for another attempt.
    pub fn retries_after(&self, failed: FailedAttempts) -> bool {
        failed.count() < self.max_attempts
    }

    /// The delay to wait before releasing a task that has failed `failed` times.
    pub fn delay_after(&self, failed: FailedAttempts) -> Duration {
        self.next_delay(failed.count().saturating_sub(1))
    }

    /// Compute the next delay for `attempt` (0-based).
    pub fn next_delay(&self, attempt: u32) -> Duration {
        if self.base_delay_ms == 0 {
            return Duration::ZERO;
        }
        let factor = self.multiplier.powi(attempt as i32);
        let base = (self.base_delay_ms as f64 * factor) as u64;
        let capped = base.min(self.max_delay_ms);
        // Add uniform jitter in [0, base_delay_ms)
        let jitter = rand::thread_rng().gen_range(0..self.base_delay_ms.max(1));
        Duration::from_millis(capped.saturating_add(jitter))
    }
}

/// Map an SDK failure to the engine's retry envelope vocabulary.
///
/// Lease loss, infrastructure faults, suspension, and replay divergence are
/// normally released without a decision. These arms cover values that reach
/// the application retry path, including values a function catches and
/// returns itself. Worker-observed run cancellation uses `cancellation` and
/// is handled without charging a retry.
pub fn classify_retry_failure(error: &ClientError) -> RetryFailureClass {
    match error {
        ClientError::Interrupted { .. } => RetryFailureClass::UnknownProviderOutcome,
        ClientError::LeaseLost(_) => RetryFailureClass::LeaseLoss,
        ClientError::RunCanceled { .. } | ClientError::ParentCanceled { .. } => {
            RetryFailureClass::Cancellation
        }
        ClientError::AwaitTimeout
        | ClientError::RequestTimeout { .. }
        | ClientError::PromiseTimedOut { .. } => RetryFailureClass::Timeout,
        _ if error.is_infrastructure() => RetryFailureClass::Infrastructure,
        _ => RetryFailureClass::Business,
    }
}

/// Convert a policy delay to the engine's whole-millisecond retry window.
pub fn retry_after_ms(delay: Duration) -> i64 {
    let millis = delay.as_millis();
    if millis > i64::MAX as u128 {
        return RETRY_AFTER_MAX_MS;
    }
    (millis as i64).clamp(0, RETRY_AFTER_MAX_MS)
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::default_policy()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_retry_within_limit() {
        let p = RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 100,
            max_delay_ms: 10_000,
            multiplier: 2.0,
            policy_id: None,
        };
        assert!(p.should_retry(0)); // attempt 0, 1 more allowed
        assert!(p.should_retry(1)); // attempt 1, 1 more allowed
        assert!(!p.should_retry(2)); // attempt 2 is the 3rd, no more
    }

    #[test]
    fn no_retry_always_false() {
        let p = RetryPolicy::no_retry();
        assert!(!p.should_retry(0));
    }

    #[test]
    fn retries_after_allows_attempts_up_to_the_max() {
        let p = RetryPolicy::default_policy();
        assert!(p.retries_after(FailedAttempts::new(1)));
        assert!(p.retries_after(FailedAttempts::new(2)));
        assert!(!p.retries_after(FailedAttempts::new(3)));
        assert!(!RetryPolicy::no_retry().retries_after(FailedAttempts::new(1)));
    }

    #[test]
    fn delay_after_the_first_failure_uses_the_base_delay() {
        let p = RetryPolicy {
            max_attempts: 5,
            base_delay_ms: 100,
            max_delay_ms: 10_000,
            multiplier: 2.0,
            policy_id: None,
        };
        let d = p.delay_after(FailedAttempts::new(1));
        assert!(d.as_millis() >= 100 && d.as_millis() < 200, "{d:?}");
        let d = p.delay_after(FailedAttempts::new(3));
        assert!(d.as_millis() >= 400 && d.as_millis() < 500, "{d:?}");
    }

    #[test]
    fn next_delay_is_bounded() {
        let p = RetryPolicy {
            max_attempts: 10,
            base_delay_ms: 1_000,
            max_delay_ms: 5_000,
            multiplier: 2.0,
            policy_id: None,
        };
        for attempt in 0..10 {
            let d = p.next_delay(attempt);
            assert!(
                d.as_millis() <= 5_000 + 1_000 + 1,
                "delay too large at attempt {attempt}"
            );
        }
    }

    #[test]
    fn jitter_helpers_cover_their_bounds_across_three_seeds() {
        use rand::{rngs::StdRng, SeedableRng};

        for seed in 1..=3 {
            let mut rng = StdRng::seed_from_u64(seed);
            let half = jitter_half_to_full(Duration::from_secs(1), &mut rng);
            assert!(
                (500..=1_000).contains(&half.as_millis()),
                "seed {seed}: {half:?}"
            );
            let full = jitter_full_to_double(Duration::from_secs(1), &mut rng);
            assert!(
                (1_000..2_000).contains(&full.as_millis()),
                "seed {seed}: {full:?}"
            );
        }
    }

    #[test]
    fn jitter_helpers_vary_across_three_seeds() {
        use rand::{rngs::StdRng, SeedableRng};

        let half: std::collections::BTreeSet<u128> = (1..=3)
            .map(|seed| {
                jitter_half_to_full(Duration::from_secs(1), &mut StdRng::seed_from_u64(seed))
                    .as_millis()
            })
            .collect();
        let full: std::collections::BTreeSet<u128> = (1..=3)
            .map(|seed| {
                jitter_full_to_double(Duration::from_secs(1), &mut StdRng::seed_from_u64(seed))
                    .as_millis()
            })
            .collect();
        assert!(half.len() >= 2, "{half:?}");
        assert!(full.len() >= 2, "{full:?}");
    }

    #[tokio::test]
    async fn retry_accounting_mode_is_worker_local_without_the_capability() {
        let accounting = RetryAccounting::default();
        let transport = crate::network::Transport::new(
            std::sync::Arc::new(crate::local_network::LocalNetwork::new()),
            "retry-accounting-test",
        );

        assert_eq!(
            accounting.resolve(&transport, true).await,
            RetryAttemptScope::WorkerLocal
        );
        assert_eq!(accounting.mode(), RetryAttemptScope::WorkerLocal);
    }

    #[tokio::test]
    async fn retry_accounting_mode_is_run_wide_with_the_capability() {
        let accounting = RetryAccounting::default();
        let transport = crate::network::Transport::new(
            std::sync::Arc::new(
                crate::local_network::LocalNetwork::new().with_retry_accounting(true),
            ),
            "retry-accounting-test",
        );

        assert_eq!(
            accounting.resolve(&transport, true).await,
            RetryAttemptScope::RunWide
        );
        assert_eq!(accounting.mode(), RetryAttemptScope::RunWide);
    }
}
