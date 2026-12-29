//! Bounded revocable plan-source authority from Agent revision history.
//!
//! Turns an authenticated [`AgentRevisionReader`] pin and independently
//! authorized project into a [`VerifiedPlanSourceLease`]. Authority stays live
//! only while one shared retained observation for that pin can re-read the
//! ACTIVE revision, original bytes, and genesis registry parent within a
//! bounded timeout. The last lease drop stops that observation.
//!
//! The genesis parent records the original placement. Hosts must separately
//! authorize current hierarchy placement and Session access. Replaying the last
//! archive position fences old leases even if the Agent was already restored.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use tokio::sync::watch;
use trogon_session_store::SessionAdmissionLease;

use crate::{
    AgentRevisionReadError, AgentRevisionReader, MAX_AGENT_CONFIGURATION_BYTES, MAX_AGENT_ID_BYTES, PlanError,
    VerifiedPlanSourceLease, owner::RuntimePlanInterpreter, wire::agent,
};

/// Upper bound for how long a lease may remain live from admit time.
pub const MAX_REVISION_SOURCE_LEASE_TTL: Duration = Duration::from_secs(60 * 60);

/// Default bound for one reader re-read and for end-to-end admit.
pub const DEFAULT_REVISION_SOURCE_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Default gap between retained observation re-reads for one pin.
pub const DEFAULT_REVISION_SOURCE_OBSERVE_INTERVAL: Duration = Duration::from_millis(250);

/// Strict timing limits for admit and retained observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRevisionSourceLimits {
    pub read_timeout: Duration,
    pub observe_interval: Duration,
    pub max_lease_ttl: Duration,
}

impl Default for AgentRevisionSourceLimits {
    fn default() -> Self {
        Self {
            read_timeout: DEFAULT_REVISION_SOURCE_READ_TIMEOUT,
            observe_interval: DEFAULT_REVISION_SOURCE_OBSERVE_INTERVAL,
            max_lease_ttl: MAX_REVISION_SOURCE_LEASE_TTL,
        }
    }
}

impl AgentRevisionSourceLimits {
    fn validated(self) -> Result<Self, PlanError> {
        if self.read_timeout.is_zero()
            || self.observe_interval.is_zero()
            || self.max_lease_ttl.is_zero()
            || self.max_lease_ttl > MAX_REVISION_SOURCE_LEASE_TTL
            || self.read_timeout > self.max_lease_ttl
            || self.observe_interval >= self.max_lease_ttl
        {
            return Err(PlanError::Limit);
        }
        Ok(self)
    }
}

// Limit the number of polling tasks a single source and its clones retain.
const MAX_OBSERVATIONS: usize = 256;

#[derive(PartialEq, Eq, Hash)]
struct PinKey {
    agent_id: String,
    revision_number: u64,
    configuration_digest: Vec<u8>,
    project_id: String,
    last_archive: u64,
}

#[derive(Default)]
struct PinRegistry {
    pins: Mutex<HashMap<PinKey, Weak<PinObservation>>>,
}

struct PinObservation {
    fresh_until: watch::Receiver<Instant>,
    expires_at: Arc<Mutex<Instant>>,
    task: tokio::task::JoinHandle<()>,
}

impl PinObservation {
    fn is_live(&self) -> bool {
        self.fresh_until.has_changed().is_ok() && Instant::now() < *self.fresh_until.borrow()
    }
}

impl Drop for PinObservation {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The authority lasts at most until the caller deadline, and ends on the
/// first failed, late or inconsistent observation of this Agent revision.
#[derive(Clone)]
pub struct AgentRevisionAuthorityLease {
    observation: Arc<PinObservation>,
    deadline: Instant,
}

impl SessionAdmissionLease for AgentRevisionAuthorityLease {
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        if Instant::now() >= self.deadline || !self.observation.is_live() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }

    async fn withdrawn(&self) {
        let mut fresh_until = self.observation.fresh_until.clone();
        loop {
            let expiry = self.deadline.min(*fresh_until.borrow_and_update());
            if Instant::now() >= expiry {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep_until(expiry.into()) => {
                    if self.require_live().is_err() {
                        return;
                    }
                }
                result = fresh_until.changed() => {
                    if result.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// Reads exact revision pins and shares their monitors across clones.
#[derive(Clone)]
pub struct AgentRevisionPlanSource<I> {
    reader: AgentRevisionReader,
    interpreter: I,
    limits: AgentRevisionSourceLimits,
    registry: Arc<PinRegistry>,
}

impl<I> AgentRevisionPlanSource<I>
where
    I: RuntimePlanInterpreter + Clone + Send + Sync + 'static,
{
    pub fn new(reader: AgentRevisionReader, interpreter: I) -> Self {
        Self {
            reader,
            interpreter,
            limits: AgentRevisionSourceLimits::default(),
            registry: Arc::default(),
        }
    }

    pub fn with_limits(mut self, limits: AgentRevisionSourceLimits) -> Result<Self, PlanError> {
        self.limits = limits.validated()?;
        // Different settings must not join observations started under other limits.
        self.registry = Arc::default();
        Ok(self)
    }

    pub fn limits(&self) -> &AgentRevisionSourceLimits {
        &self.limits
    }

    /// Admits one independently authorized project and exact revision pin.
    ///
    /// Candidate / proposed Session data is never accepted as authority. The
    /// returned lease shares one retained observation with other admits of the
    /// same pin; dropping the last lease stops that observation.
    pub async fn admit(
        &self,
        project_id: impl Into<String>,
        revision: agent::AgentRevisionRef,
        deadline: Instant,
    ) -> Result<VerifiedPlanSourceLease<AgentRevisionAuthorityLease, I>, PlanError> {
        let project_id = project_id.into();
        let digest = validate_inputs(&project_id, &revision)?;
        let now = Instant::now();
        if deadline <= now {
            return Err(PlanError::AuthorityWithdrawn);
        }
        let max_deadline = now.checked_add(self.limits.max_lease_ttl).ok_or(PlanError::Limit)?;
        let deadline = deadline.min(max_deadline);

        let timeout = self.limits.read_timeout.min(deadline.duration_since(now));
        let (joined, last_archive) = read_for_project(&self.reader, &revision, &project_id, timeout).await?;
        if Instant::now() >= deadline {
            return Err(PlanError::AuthorityWithdrawn);
        }
        let original = joined.configuration_bytes();
        if original.is_empty() || original.len() > MAX_AGENT_CONFIGURATION_BYTES {
            return Err(PlanError::Limit);
        }
        let key = PinKey {
            agent_id: revision.agent_id.clone(),
            revision_number: revision.revision_number,
            configuration_digest: digest,
            project_id: project_id.clone(),
            last_archive,
        };
        let observation = self.retain_observation(key, &revision, deadline)?;
        let authority = AgentRevisionAuthorityLease { observation, deadline };
        VerifiedPlanSourceLease::new(
            authority,
            revision,
            original.to_vec(),
            None,
            project_id,
            self.interpreter.clone(),
        )
    }

    fn retain_observation(
        &self,
        key: PinKey,
        revision: &agent::AgentRevisionRef,
        deadline: Instant,
    ) -> Result<Arc<PinObservation>, PlanError> {
        let mut pins = self.registry.pins.lock().map_err(|_| PlanError::SourceUnavailable)?;
        if let Some(existing) = pins.get(&key).and_then(Weak::upgrade)
            && existing.is_live()
        {
            let mut expiry = existing.expires_at.lock().map_err(|_| PlanError::SourceUnavailable)?;
            if Instant::now() < *expiry {
                *expiry = (*expiry).max(deadline);
                drop(expiry);
                return Ok(existing);
            }
        }
        pins.retain(|_, pin| pin.upgrade().is_some_and(|observation| observation.is_live()));
        if pins.len() >= MAX_OBSERVATIONS && !pins.contains_key(&key) {
            return Err(PlanError::Limit);
        }

        let expires_at = Arc::new(Mutex::new(deadline));
        let (sender, fresh_until) = watch::channel(freshness_deadline(&self.limits));
        let task = tokio::spawn(observe_pin(
            sender,
            Arc::clone(&expires_at),
            self.reader.clone(),
            revision.clone(),
            key.project_id.clone(),
            key.last_archive,
            self.limits.clone(),
        ));
        let observation = Arc::new(PinObservation {
            fresh_until,
            expires_at,
            task,
        });
        pins.insert(key, Arc::downgrade(&observation));
        Ok(observation)
    }
}

fn freshness_deadline(limits: &AgentRevisionSourceLimits) -> Instant {
    Instant::now() + limits.observe_interval + limits.read_timeout
}

// The task owns the only sender. Returning, cancellation and panic all
// withdraw authority by closing the channel. No task owns its own monitor.
async fn observe_pin(
    sender: watch::Sender<Instant>,
    expires_at: Arc<Mutex<Instant>>,
    reader: AgentRevisionReader,
    revision: agent::AgentRevisionRef,
    project_id: String,
    last_archive: u64,
    limits: AgentRevisionSourceLimits,
) {
    loop {
        tokio::time::sleep(limits.observe_interval).await;
        if !expires_at.lock().is_ok_and(|expiry| Instant::now() < *expiry) {
            return;
        }
        let Ok((_, observed_archive)) = read_for_project(&reader, &revision, &project_id, limits.read_timeout).await
        else {
            return;
        };
        if observed_archive != last_archive {
            return;
        }
        // A stalled monitor cannot renew a lease whose evidence already expired.
        if !sender.send_if_modified(|fresh_until| {
            if Instant::now() >= *fresh_until {
                return false;
            }
            *fresh_until = freshness_deadline(&limits);
            true
        }) {
            return;
        }
    }
}

async fn read_for_project(
    reader: &AgentRevisionReader,
    revision: &agent::AgentRevisionRef,
    project_id: &str,
    read_timeout: Duration,
) -> Result<(crate::AgentRevisionConfiguration, u64), PlanError> {
    match tokio::time::timeout(
        read_timeout,
        reader.read_active_configuration_for_project(revision, project_id),
    )
    .await
    {
        Ok(Ok(joined)) => Ok(joined),
        Ok(Err(error)) => Err(map_read_error(error)),
        Err(_) => Err(PlanError::SourceUnavailable),
    }
}

fn validate_inputs(project_id: &str, revision: &agent::AgentRevisionRef) -> Result<Vec<u8>, PlanError> {
    if project_id.is_empty() || project_id.len() > MAX_AGENT_ID_BYTES {
        return Err(PlanError::InvalidPlan);
    }
    if revision.agent_id.is_empty() || revision.agent_id.len() > MAX_AGENT_ID_BYTES || revision.revision_number == 0 {
        return Err(PlanError::InvalidPlan);
    }
    let configuration = revision.configuration.as_option().ok_or(PlanError::InvalidPlan)?;
    let digest = configuration
        .configuration_digest
        .as_option()
        .ok_or(PlanError::InvalidPlan)?;
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(PlanError::InvalidPlan);
    }
    Ok(digest.value.clone())
}

fn map_read_error(error: AgentRevisionReadError) -> PlanError {
    match error {
        AgentRevisionReadError::InvalidReference => PlanError::InvalidPlan,
        AgentRevisionReadError::LifecycleNotActive
        | AgentRevisionReadError::RevisionMismatch
        | AgentRevisionReadError::RevisionNotFound
        | AgentRevisionReadError::StreamIdentityMismatch => PlanError::OriginalSourceMismatch,
        AgentRevisionReadError::TooManyEvents
        | AgentRevisionReadError::EventTooLarge
        | AgentRevisionReadError::HistoryTooLarge => PlanError::Limit,
        AgentRevisionReadError::MissingHistory
        | AgentRevisionReadError::IncompleteHistory
        | AgentRevisionReadError::UnknownEvent(_)
        | AgentRevisionReadError::Decode(_)
        | AgentRevisionReadError::Evolve(_)
        | AgentRevisionReadError::ConfigurationUnavailable
        | AgentRevisionReadError::History(_)
        | AgentRevisionReadError::Artifact(_) => PlanError::SourceUnavailable,
    }
}

#[cfg(test)]
mod limits_tests {
    use super::*;

    #[test]
    fn lease_must_allow_observation_before_expiry() {
        assert_eq!(
            AgentRevisionSourceLimits {
                observe_interval: MAX_REVISION_SOURCE_LEASE_TTL,
                ..AgentRevisionSourceLimits::default()
            }
            .validated(),
            Err(PlanError::Limit)
        );
    }

    #[test]
    fn zero_or_oversized_limits_are_rejected() {
        assert_eq!(
            AgentRevisionSourceLimits {
                read_timeout: Duration::ZERO,
                ..AgentRevisionSourceLimits::default()
            }
            .validated(),
            Err(PlanError::Limit)
        );
        assert_eq!(
            AgentRevisionSourceLimits {
                max_lease_ttl: MAX_REVISION_SOURCE_LEASE_TTL + Duration::from_secs(1),
                ..AgentRevisionSourceLimits::default()
            }
            .validated(),
            Err(PlanError::Limit)
        );
        assert_eq!(
            AgentRevisionSourceLimits {
                read_timeout: Duration::from_secs(2),
                max_lease_ttl: Duration::from_secs(1),
                ..AgentRevisionSourceLimits::default()
            }
            .validated(),
            Err(PlanError::Limit)
        );
        assert_eq!(
            AgentRevisionSourceLimits {
                observe_interval: Duration::from_secs(2),
                max_lease_ttl: Duration::from_secs(1),
                ..AgentRevisionSourceLimits::default()
            }
            .validated(),
            Err(PlanError::Limit)
        );
    }
}
