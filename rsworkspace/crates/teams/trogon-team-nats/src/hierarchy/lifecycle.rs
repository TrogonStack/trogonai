//! Authoritative Project lifecycle input for the trusted RESOURCE_HIERARCHY publisher.
//!
//! # Ownership (ADR 0066)
//!
//! The Project stream owns create, archive and unarchive. Hierarchy owns current
//! placement and moves. [`ProjectCreated::parent`](trogonai_proto::projects::projects::v1alpha1::ProjectCreated)
//! is birth placement only: this module never treats it as proof that the Project
//! is live or still under that node.
//!
//! # Feed contract
//!
//! [`ProjectLifecyclePublisher`] opens the tenant's protected Project history and
//! drives [`super::ResourceHierarchyProjection`]:
//!
//! | Project standing | RESOURCE_HIERARCHY mutation |
//! | --- | --- |
//! | Active, no key history | `publish_live_project(..., 0)` |
//! | Active, live Put | Confirm exact revision |
//! | Active, retained Delete | Authenticated Put at that exact revision |
//! | Archived, live Put | `close_project` at that exact revision |
//! | Archived, Delete or absent | Confirm or record a tombstone |
//!
//! Unarchive cannot use revision-zero create: close retains delete markers, so
//! reinstate must CAS against the observed Delete revision. That write lives
//! here because [`super::ResourceHierarchyProjection::publish_live_project`]
//! filters deletes and refuses resurrection through revision zero.
//!
//! # Concurrency fence
//!
//! [`ProjectLifecyclePublisher::apply`] observes the hierarchy target revision
//! before replaying Project history. It refuses a target or history head that
//! changes before the mutation, and rechecks both after writes and no-op
//! confirms so a delayed Active apply cannot overwrite a newer archive
//! tombstone, and a delayed Archived confirm cannot succeed after reinstate.

mod constants;

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamPosition, StreamRead};
use trogon_nats::jetstream::JetStreamKeyValueUpdate;
use trogon_team_service::TeamServiceError;
use trogonai_proto::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectEvent, ProjectId as ProtoProjectId, project_event::Event,
};
use trogonai_proto::teams::{ProjectId, TenantId};

#[cfg(test)]
use super::ObservationGate;

use super::constants::LIVE;
use super::{ResourceHierarchyProjection, exact_id, project_key, projection::delete_at};

/// Existing protected Project history the hierarchy owner may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectHistoryConfig {
    pub events_stream: String,
    pub snapshots_bucket: String,
    pub subject_prefix: String,
}

/// Current Project lifecycle after replaying the tenant-scoped history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectLifecycle {
    Active,
    Archived,
}

/// Trusted feed from Project history into `RESOURCE_HIERARCHY`.
///
/// Only the hierarchy owner constructs and drives this publisher. It never
/// creates the Project stream or the hierarchy bucket, and Team hosts do not
/// receive write access through it.
pub struct ProjectLifecyclePublisher {
    tenant: TenantId,
    history: JetStreamStore<ProjectSubjects>,
    projection: ResourceHierarchyProjection,
    #[cfg(test)]
    after_observation: std::sync::Mutex<Option<std::sync::Arc<ObservationGate>>>,
}

impl ProjectLifecyclePublisher {
    /// Opens existing Project history and the tenant-scoped hierarchy projection.
    pub async fn open(
        js: &jetstream::Context,
        tenant: TenantId,
        history: ProjectHistoryConfig,
    ) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        if history.events_stream.is_empty() || history.snapshots_bucket.is_empty() || history.subject_prefix.is_empty()
        {
            return Err(TeamServiceError::InvalidInput);
        }
        let events = js
            .get_stream(&history.events_stream)
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        let scope = SubjectScope::new(history.subject_prefix.as_str()).map_err(|_| TeamServiceError::InvalidInput)?;
        require_history(&events.cached_info().config, &scope)?;
        let snapshots = js
            .get_key_value(&history.snapshots_bucket)
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        Ok(Self {
            tenant: tenant.clone(),
            history: JetStreamStore::builder(js.clone(), events, snapshots)
                .with_subject_resolver(ProjectSubjects(scope)),
            projection: ResourceHierarchyProjection::open(js, tenant).await?,
            #[cfg(test)]
            after_observation: std::sync::Mutex::new(None),
        })
    }

    /// Replay only this tenant’s Project history and confirm its head.
    pub async fn standing(&self, project: &ProjectId) -> Result<ProjectLifecycle, TeamServiceError> {
        let standing = self.replay(project).await?;
        self.require_history_head(project, standing.head).await?;
        Ok(standing.lifecycle)
    }

    /// Align `RESOURCE_HIERARCHY` with the Project stream for one Project.
    ///
    /// Observes the hierarchy target revision before replaying history, refuses
    /// a target or history head that moves before the mutation, and rechecks
    /// both after writes and no-op confirms. Returns the live Put revision when
    /// the Project is Active, or the Delete marker revision when it is Archived.
    pub async fn apply(&self, project: &ProjectId) -> Result<u64, TeamServiceError> {
        if !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = project_key(&self.tenant, project);
        // Target first: a delayed Active must not decide from a later Delete.
        let observed = self.projection.store.read_revision(&key).await?;
        let observed_mark = RevisionMark::from_entry(observed.as_ref());
        let standing = self.replay(project).await?;
        #[cfg(test)]
        self.pause_after_observation().await;
        let current = self.projection.store.read_revision(&key).await?;
        if RevisionMark::from_entry(current.as_ref()) != observed_mark {
            return Err(TeamServiceError::Conflict);
        }
        self.require_history_head(project, standing.head).await?;
        let revision = match standing.lifecycle {
            ProjectLifecycle::Active => self.apply_active(project, &key, current).await?,
            ProjectLifecycle::Archived => self.apply_archived(project, current).await?,
        };
        self.require_history_head(project, standing.head).await?;
        self.require_applied_mark(project, standing.lifecycle, revision).await?;
        Ok(revision)
    }

    async fn apply_active(
        &self,
        project: &ProjectId,
        key: &str,
        current: Option<kv::Entry>,
    ) -> Result<u64, TeamServiceError> {
        match current {
            None => self.projection.publish_live_project(project, 0).await,
            Some(entry) if entry.operation == kv::Operation::Put => {
                if entry.value.as_ref() != LIVE {
                    return Err(TeamServiceError::Denied);
                }
                self.projection.publish_live_project(project, entry.revision).await
            }
            Some(entry) if entry.operation == kv::Operation::Delete => {
                reinstate_at(self.projection.store.bucket(), key, entry.revision).await
            }
            Some(_) => Err(TeamServiceError::Denied),
        }
    }

    async fn apply_archived(&self, project: &ProjectId, current: Option<kv::Entry>) -> Result<u64, TeamServiceError> {
        let key = project_key(&self.tenant, project);
        match current {
            // A first replay may already see an archive. Fence delayed creates
            // with a conditional tombstone without briefly publishing access.
            None => delete_at(self.projection.store.bucket(), &key, 0).await?,
            Some(entry) if entry.operation == kv::Operation::Put => {
                self.projection.close_project(project, entry.revision).await?;
            }
            Some(entry) if entry.operation == kv::Operation::Delete => return Ok(entry.revision),
            Some(_) => return Err(TeamServiceError::Denied),
        }
        let closed = self
            .projection
            .store
            .read_revision(&key)
            .await?
            .ok_or(TeamServiceError::Unavailable)?;
        if closed.operation != kv::Operation::Delete {
            return Err(TeamServiceError::Conflict);
        }
        Ok(closed.revision)
    }

    async fn require_applied_mark(
        &self,
        project: &ProjectId,
        lifecycle: ProjectLifecycle,
        revision: u64,
    ) -> Result<(), TeamServiceError> {
        let after = self
            .projection
            .store
            .read_revision(&project_key(&self.tenant, project))
            .await?;
        match (lifecycle, after) {
            (ProjectLifecycle::Active, Some(entry))
                if entry.operation == kv::Operation::Put
                    && entry.value.as_ref() == LIVE
                    && entry.revision == revision =>
            {
                Ok(())
            }
            (ProjectLifecycle::Archived, Some(entry))
                if entry.operation == kv::Operation::Delete && entry.revision == revision =>
            {
                Ok(())
            }
            _ => Err(TeamServiceError::Conflict),
        }
    }

    async fn require_history_head(
        &self,
        project: &ProjectId,
        expected: StreamPosition,
    ) -> Result<(), TeamServiceError> {
        let stream_id = project_stream_id(&self.tenant, project);
        let state = self
            .history
            .subject_resolver()
            .resolve_subject_state(self.history.events_stream(), stream_id.as_str())
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        match state.current_position {
            Some(head) if head == expected => Ok(()),
            _ => Err(TeamServiceError::Conflict),
        }
    }

    async fn replay(&self, project: &ProjectId) -> Result<Standing, TeamServiceError> {
        if !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let stream_id = project_stream_id(&self.tenant, project);
        let history = self
            .history
            .read_stream(ReadStreamRequest {
                stream_id: stream_id.as_str(),
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        let head = history.current_position.ok_or(TeamServiceError::NotFound)?;
        if history.events.last().map(|event| event.stream_position) != Some(head) {
            return Err(TeamServiceError::Unavailable);
        }
        let mut lifecycle = Fold::Missing;
        for record in history.events {
            if record.event.r#type != ProjectEvent::FULL_NAME {
                return Err(TeamServiceError::Unavailable);
            }
            let body =
                ProjectEvent::decode_from_slice(&record.event.content).map_err(|_| TeamServiceError::Unavailable)?;
            let event = body.event.ok_or(TeamServiceError::Unavailable)?;
            if event_project(&event).is_none_or(|id| id.value != project.value) {
                return Err(TeamServiceError::Unavailable);
            }
            lifecycle = lifecycle.evolve(&event)?;
        }
        match lifecycle {
            Fold::Missing => Err(TeamServiceError::NotFound),
            Fold::Active => Ok(Standing {
                lifecycle: ProjectLifecycle::Active,
                head,
            }),
            Fold::Archived => Ok(Standing {
                lifecycle: ProjectLifecycle::Archived,
                head,
            }),
        }
    }

    #[cfg(test)]
    async fn pause_after_observation(&self) {
        let gate = self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(gate) = gate {
            gate.pause().await;
        }
    }

    #[cfg(test)]
    fn arm_after_observation(&self) -> std::sync::Arc<ObservationGate> {
        let gate = std::sync::Arc::new(ObservationGate::default());
        *self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::sync::Arc::clone(&gate));
        gate
    }
}

struct Standing {
    lifecycle: ProjectLifecycle,
    head: StreamPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevisionMark {
    Absent,
    Live { revision: u64 },
    Deleted { revision: u64 },
    Other,
}

impl RevisionMark {
    fn from_entry(entry: Option<&kv::Entry>) -> Self {
        match entry {
            None => Self::Absent,
            Some(entry) if entry.operation == kv::Operation::Put && entry.value.as_ref() == LIVE => Self::Live {
                revision: entry.revision,
            },
            Some(entry) if entry.operation == kv::Operation::Delete => Self::Deleted {
                revision: entry.revision,
            },
            Some(_) => Self::Other,
        }
    }
}

enum Fold {
    Missing,
    Active,
    Archived,
}

impl Fold {
    fn evolve(self, event: &Event) -> Result<Self, TeamServiceError> {
        match (self, event) {
            (Self::Missing, Event::ProjectCreated(created))
                if created
                    .parent
                    .as_option()
                    .is_some_and(|parent| !parent.value.is_empty())
                    && matches!(
                        created.initial_access_preset.as_known(),
                        Some(ProjectAccessPreset::Inherited | ProjectAccessPreset::MembersOnly)
                    ) =>
            {
                // parent is genesis validity only; hierarchy owns current placement.
                Ok(Self::Active)
            }
            (Self::Active, Event::ProjectRenamed(_) | Event::ProjectGoalRestated(_))
            | (Self::Archived, Event::ProjectUnarchived(_)) => Ok(Self::Active),
            (Self::Active, Event::ProjectArchived(_)) => Ok(Self::Archived),
            _ => Err(TeamServiceError::Unavailable),
        }
    }
}

fn event_project(event: &Event) -> Option<&ProtoProjectId> {
    match event {
        Event::ProjectCreated(event) => event.project_id.as_option(),
        Event::ProjectRenamed(event) => event.project_id.as_option(),
        Event::ProjectGoalRestated(event) => event.project_id.as_option(),
        Event::ProjectArchived(event) => event.project_id.as_option(),
        Event::ProjectUnarchived(event) => event.project_id.as_option(),
    }
}

fn project_stream_id(tenant: &TenantId, project: &ProjectId) -> String {
    format!(
        "{}.{}",
        hex::encode(tenant.value.as_bytes()),
        hex::encode(project.value.as_bytes()),
    )
}

async fn reinstate_at(bucket: &kv::Store, key: &str, expected_revision: u64) -> Result<u64, TeamServiceError> {
    if expected_revision == 0 {
        return Err(TeamServiceError::InvalidInput);
    }
    JetStreamKeyValueUpdate::update(bucket, key, LIVE.into(), expected_revision)
        .await
        .map_err(|error| match error.kind() {
            kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
            _ => TeamServiceError::Unavailable,
        })
}

fn require_history(config: &jetstream::stream::Config, scope: &SubjectScope) -> Result<(), TeamServiceError> {
    require_protected_history(config).map_err(|_| TeamServiceError::Unavailable)?;
    if config.subjects != [scope.pattern()] || !crate::profile::isolated(config) {
        return Err(TeamServiceError::Unavailable);
    }
    Ok(())
}

#[derive(Clone)]
struct ProjectSubjects(SubjectScope);

impl StreamSubjectResolver<str> for ProjectSubjects {
    type Error = ProjectSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        events: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let current = events.get_info().await.map_err(|_| ProjectSubjectError::History)?;
        if current.created != events.cached_info().created {
            return Err(ProjectSubjectError::History);
        }
        require_history(&current.config, &self.0).map_err(|_| ProjectSubjectError::History)?;
        let subject = StreamSubject::new(format!("{}{stream_id}", self.0.as_prefix()))?;
        let current_position = subject_current_position(events, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum ProjectSubjectError {
    #[error("project history was replaced or lost its retention guarantees")]
    History,
    #[error("project subject is invalid")]
    Invalid(#[from] async_nats::SubjectError),
    #[error("project history position is unavailable")]
    Position(#[from] StreamStoreError),
}

mod feed;

pub use feed::{ApplyError, CatchUpFailure, CheckpointError, ProjectLifecycleFeed};

#[cfg(test)]
mod tests;
