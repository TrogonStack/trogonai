//! Turning the profile ledger and whatever a crash left behind into one report.
//!
//! So the two are merged, and the merge is where honesty about the difference
//! lives. A recovered generation the ledger already has is nothing new. One the
//! ledger does not have is real spending the runtime cannot yet prove, so the window is
//! marked pending at the moment it happened, and the report says so rather than
//! quietly counting it as settled. The same holds for a marker naming a
//! generation nobody ever settled.
//!
//! A recovered record stamped at or after the moment the report is taken is a
//! different problem: the window is closed at its start and open at its end, so
//! such a record belongs to no window this report could mark. It becomes an
//! unknown instead, and an unknown marks the window incomplete just before the
//! moment it was taken, which is the latest point inside it.
//!
//! Coverage moves too. The report may not claim to have started watching later
//! than the earliest thing it is about to report, so every recovered moment
//! pulls the start back.
//!
//! The runtime around that is what a run actually holds: the profile's ledger
//! once it has been opened, and the last reason it refused. A run with no
//! profile directory keeps that pair empty and goes on reporting nothing, which
//! is why failing to open is an answer here and not an error.

use std::sync::Arc;

use crate::report::{
    BuildError, Incident, IncidentKind, PendingMarker, ProfileEvent, Scope, Snapshot, build_rolling_snapshot,
};
use crate::session::publication::{ProfilePublisher, PublishError};
use async_trait::async_trait;
use futures_util::lock::Mutex;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{CancelToken, Clock, PrivateStore, Timer};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationId, GenerationRecord};

use crate::profile::store::{AppendOutcome, LedgerError, Loaded, Store};

mod constants;
use constants::TRACE_SCOPE;

/// Whether a profile ledger could be opened at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitializeOutcome {
    /// There is a ledger to read and write.
    Available,
    /// There is not, and usage reporting goes on without one.
    Unavailable,
}

/// What a session left behind that the ledger never got.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recovery {
    /// Generations recovered with their full account.
    pub facts: Vec<GenerationRecord>,
    /// Moments already known to have broken the account.
    pub incidents: Vec<Incident>,
    /// Generations recovered by identity alone.
    pub pending: Vec<PendingMarker>,
    /// Whether something was billed that recovery could not describe at all.
    pub unknown_pending: bool,
}

/// Builds the profile's rolling report from the ledger and what was recovered.
///
/// # Errors
///
/// [`BuildError::InvalidSnapshotTime`] when the scope is not a window, which a
/// session scope is not: a session reports on itself and has no profile ledger
/// to read. Otherwise whatever building the report answers.
pub fn rolling_snapshot(
    scope: Scope,
    snapshot_time: UnixMillis,
    loaded: &Loaded,
    recovery: &Recovery,
) -> Result<Snapshot, BuildError> {
    if scope == Scope::Session {
        return Err(BuildError::InvalidSnapshotTime);
    }

    let mut coverage_started_at = loaded.coverage_started_at;
    let recovered_moments = recovery
        .facts
        .iter()
        .map(|fact| UnixMillis::new(fact.created_at.as_millis()))
        .chain(recovery.incidents.iter().map(|incident| incident.occurred_at))
        .chain(recovery.pending.iter().map(|marker| marker.observed_at));
    for moment in recovered_moments {
        coverage_started_at = Some(match coverage_started_at {
            Some(started_at) => started_at.min(moment),
            None => moment,
        });
    }

    let mut facts = loaded.facts.clone();
    facts.extend(recovery.facts.iter().cloned());

    let mut unknown_pending = recovery.unknown_pending;
    let mut incidents = loaded.incidents.clone();
    incidents.extend(recovery.incidents.iter().copied());

    let durable = |id: &GenerationId| loaded.facts.iter().any(|fact| &fact.id == id);

    let unsettled = recovery
        .facts
        .iter()
        .map(|fact| (&fact.id, UnixMillis::new(fact.created_at.as_millis())))
        .chain(
            loaded
                .pending
                .iter()
                .chain(&recovery.pending)
                .map(|marker| (&marker.id, marker.observed_at)),
        );
    for (id, occurred_at) in unsettled {
        if durable(id) {
            continue;
        }
        if occurred_at >= snapshot_time {
            unknown_pending = true;
            continue;
        }
        incidents.push(Incident {
            occurred_at,
            kind: IncidentKind::Pending,
        });
    }

    if unknown_pending {
        incidents.push(Incident {
            occurred_at: UnixMillis::new(snapshot_time.as_millis().saturating_sub(1).max(0)),
            kind: IncidentKind::Incomplete,
        });
    }

    build_rolling_snapshot(scope, snapshot_time, coverage_started_at, &facts, &incidents)
}

/// Why the profile's ledger could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    /// There is no ledger to read or write, and there was not one to open.
    #[error("this run has no profile usage ledger")]
    Unavailable,
    /// The ledger already says something else about the same generation.
    #[error("the usage ledger already says otherwise about this generation")]
    Conflicting,
    /// The ledger on disk refused.
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    /// What the ledger holds would not make a report.
    #[error(transparent)]
    Report(#[from] BuildError),
}

impl RuntimeError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Unavailable => "ProfileUsageUnavailable",
            Self::Conflicting => "ConflictingUsagePublication",
            Self::Ledger(error) => error.name(),
            Self::Report(BuildError::InvalidGenerationFact) => "InvalidGenerationFact",
            Self::Report(BuildError::InvalidSnapshotTime) => "InvalidUsageScope",
            Self::Report(BuildError::UsageCapacityExceeded) => "UsageCapacityExceeded",
            Self::Report(BuildError::UsageOverflow) => "UsageOverflow",
        }
    }
}

/// The profile ledger a run reads and publishes to, and why it last would not.
///
/// Here they are behind `&mut self`, which leaves whoever owns the runtime to decide how it is
/// shared.
///
/// A runtime with no store is not an error state: a run with no profile
/// directory keeps working and simply has nothing to report against, which is
/// why [`Runtime::initialize`] answers [`InitializeOutcome::Unavailable`] rather
/// than refusing.
#[derive(Clone, Default)]
pub struct Runtime {
    store: Option<Store>,
    last_error: Option<RuntimeError>,
}

/// A live publication endpoint sharing one profile runtime with its session.
///
/// Clones retain the same runtime. Publication is serialized because an
/// interactive turn and recovery reconciliation may both offer events.
#[derive(Clone)]
pub struct Publisher {
    runtime: Arc<Mutex<Runtime>>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
}

impl Publisher {
    /// A publisher handing events to `runtime`, waiting with `timer` and
    /// stopping when `cancel` fires.
    #[must_use]
    pub fn new(
        runtime: Arc<Mutex<Runtime>>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
    ) -> Self {
        Self {
            runtime,
            clock,
            timer,
            cancel,
        }
    }
}

#[async_trait]
impl ProfilePublisher for Publisher {
    async fn publish(&self, event: &ProfileEvent) -> Result<(), PublishError> {
        self.runtime
            .lock()
            .await
            .publish_event(event, self.clock.as_ref(), self.timer.as_ref(), &self.cancel)
            .await
            .map_err(|error| PublishError::new(error.to_string()))
    }
}

impl Runtime {
    /// Opens the profile's ledger, or goes on without one.
    ///
    /// Whatever was open before is dropped first, so initializing twice leaves
    /// the runtime describing the second profile and nothing of the first.
    pub async fn initialize(&mut self, home: Option<&PrivateStore>, tracer: &Tracer) -> InitializeOutcome {
        self.store = None;
        self.last_error = None;
        let Some(home) = home else {
            return InitializeOutcome::Unavailable;
        };
        match Store::open(home).await {
            Ok(store) => {
                self.store = Some(store);
                InitializeOutcome::Available
            }
            Err(error) => {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "profile usage initialization unavailable reason={}",
                    error.name()
                );
                self.last_error = Some(error.into());
                InitializeOutcome::Unavailable
            }
        }
    }

    /// Whether there is a ledger behind this runtime at all.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.store.is_some()
    }

    /// Why the ledger last refused, if the last thing it did was refuse.
    #[must_use]
    pub const fn last_error(&self) -> Option<&RuntimeError> {
        self.last_error.as_ref()
    }

    /// Builds every rolling window from one ledger read.
    ///
    /// # Errors
    ///
    /// Same as [`Runtime::snapshot`], except the session scope is not refused
    /// here because each answer is a profile window.
    pub async fn rolling_snapshots(
        &mut self,
        snapshot_time: UnixMillis,
        recovery: &Recovery,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<[Snapshot; 3], RuntimeError> {
        let store = self.store.as_mut().ok_or(RuntimeError::Unavailable)?;
        let loaded = match store.load(clock, timer, cancel).await {
            Ok(loaded) => {
                self.last_error = None;
                loaded
            }
            Err(error) => {
                let error = RuntimeError::from(error);
                self.last_error = Some(error.clone());
                return Err(error);
            }
        };
        Ok([
            rolling_snapshot(Scope::Days30, snapshot_time, &loaded, recovery)?,
            rolling_snapshot(Scope::Days7, snapshot_time, &loaded, recovery)?,
            rolling_snapshot(Scope::Hours24, snapshot_time, &loaded, recovery)?,
        ])
    }

    /// Builds the profile's rolling report from the ledger and what was recovered.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Report`] when the scope is not a window, which is decided
    /// before the ledger is touched, [`RuntimeError::Unavailable`] when there is
    /// no ledger, and [`RuntimeError::Ledger`] when there is one and it would
    /// not be read.
    pub async fn snapshot(
        &mut self,
        scope: Scope,
        snapshot_time: UnixMillis,
        recovery: &Recovery,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<Snapshot, RuntimeError> {
        if scope == Scope::Session {
            return Err(BuildError::InvalidSnapshotTime.into());
        }
        let store = self.store.as_mut().ok_or(RuntimeError::Unavailable)?;
        let loaded = match store.load(clock, timer, cancel).await {
            Ok(loaded) => {
                self.last_error = None;
                loaded
            }
            Err(error) => {
                let error = RuntimeError::from(error);
                self.last_error = Some(error.clone());
                return Err(error);
            }
        };
        Ok(rolling_snapshot(scope, snapshot_time, &loaded, recovery)?)
    }

    /// Adds one event to the profile's ledger.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::Unavailable`] when there is no ledger,
    /// [`RuntimeError::Conflicting`] when the ledger already says otherwise
    /// about the same generation, and [`RuntimeError::Ledger`] when the ledger
    /// would not be written.
    pub async fn publish_event(
        &mut self,
        event: &ProfileEvent,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<(), RuntimeError> {
        let store = self.store.as_mut().ok_or(RuntimeError::Unavailable)?;
        let started_ms = UnixMillis::from_system_time(clock.now())
            .unwrap_or(UnixMillis::new(0))
            .as_millis();
        let outcome = match store.append_event(event, clock, timer, cancel).await {
            Ok(outcome) => outcome,
            Err(error) => {
                let error = RuntimeError::from(error);
                self.last_error = Some(error.clone());
                return Err(error);
            }
        };
        let finished_ms = UnixMillis::from_system_time(clock.now())
            .unwrap_or(UnixMillis::new(0))
            .as_millis();
        trace_log!(
            Tracer::disabled(),
            "session",
            "usage profile append ms={} outcome={outcome:?}",
            finished_ms.saturating_sub(started_ms)
        );
        if outcome == AppendOutcome::Conflict {
            self.last_error = Some(RuntimeError::Conflicting);
            return Err(RuntimeError::Conflicting);
        }
        self.last_error = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
