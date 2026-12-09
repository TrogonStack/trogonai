use async_nats::jetstream::{self, Context};
use buffa::{Message as _, MessageName as _};
use trogon_decider::Evolve;
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_proto::connections::types::v1alpha1::connection_owner::Owner;
use trogonai_proto::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectEvent, ProjectId, project_event::Event,
};

use super::{ConnectorAuthoritiesError, HistoryLocation};
use crate::broker::admission::{AdmissionError, OwnerQuery, ProjectStanding, ProjectStandingSource};
use crate::broker::store::hex;

#[derive(Default)]
pub(super) struct NativeProjectStanding(Option<Box<JetStreamStore<ProjectSubjects>>>);

impl NativeProjectStanding {
    pub(super) async fn open(js: &Context, location: HistoryLocation) -> Result<Self, ConnectorAuthoritiesError> {
        let (events, snapshots) = location.open(js).await?;
        let config = &events.cached_info().config;
        require_protected_history(config).map_err(ConnectorAuthoritiesError::ProjectHistory)?;
        let scope =
            SubjectScope::new(location.subject_prefix.as_str()).map_err(ConnectorAuthoritiesError::ProjectScope)?;
        if config.subjects != [scope.pattern()]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(ConnectorAuthoritiesError::ProjectSubjects);
        }
        Ok(Self(Some(Box::new(
            JetStreamStore::builder(js.clone(), events, snapshots).with_subject_resolver(ProjectSubjects(scope)),
        ))))
    }
}

impl ProjectStandingSource for NativeProjectStanding {
    async fn project_standing(&self, query: &OwnerQuery) -> Result<ProjectStanding, AdmissionError> {
        let store = self.0.as_ref().ok_or(AdmissionError::Unavailable)?;
        let project = query
            .connection_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .filter(|project| !project.value.is_empty())
            .ok_or(AdmissionError::Denied("connection project"))?;
        let Some(Owner::Project(owner)) = query.owner.owner.as_ref() else {
            return Err(AdmissionError::Unavailable);
        };
        if owner.project_id.as_option() != Some(project) || query.tenant_id.value.is_empty() {
            return Err(AdmissionError::Denied("project owner"));
        }

        let stream_id = format!(
            "{}.{}",
            hex(query.tenant_id.value.as_bytes()),
            hex(project.value.as_bytes()),
        );
        let history = store
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let mut lifecycle = ProjectLifecycle::Missing;
        for record in history.events {
            if record.event.r#type != ProjectEvent::FULL_NAME {
                return Err(AdmissionError::Unavailable);
            }
            let body =
                ProjectEvent::decode_from_slice(&record.event.content).map_err(|_| AdmissionError::Unavailable)?;
            let event = body.event.ok_or(AdmissionError::Unavailable)?;
            if event_project(&event) != Some(project) {
                return Err(AdmissionError::Unavailable);
            }
            lifecycle = lifecycle.evolve(&event)?;
        }
        let project_active = match lifecycle {
            ProjectLifecycle::Missing => return Err(AdmissionError::Denied("project missing")),
            ProjectLifecycle::Active => true,
            ProjectLifecycle::Archived => false,
        };
        Ok(ProjectStanding {
            project_active,
            owner_access: project_active,
        })
    }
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
    #[error("project subject is invalid")]
    Invalid(#[from] async_nats::SubjectError),
    #[error("project history position is unavailable")]
    Position(#[from] StreamStoreError),
}

enum ProjectLifecycle {
    Missing,
    Active,
    Archived,
}

impl Evolve<Event> for ProjectLifecycle {
    type Error = AdmissionError;

    fn evolve(self, event: &Event) -> Result<Self, Self::Error> {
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
                Ok(Self::Active)
            }
            (Self::Active, Event::ProjectRenamed(_) | Event::ProjectGoalRestated(_))
            | (Self::Archived, Event::ProjectUnarchived(_)) => Ok(Self::Active),
            (Self::Active, Event::ProjectArchived(_)) => Ok(Self::Archived),
            _ => Err(AdmissionError::Unavailable),
        }
    }
}

fn event_project(event: &Event) -> Option<&ProjectId> {
    match event {
        Event::ProjectCreated(event) => event.project_id.as_option(),
        Event::ProjectRenamed(event) => event.project_id.as_option(),
        Event::ProjectGoalRestated(event) => event.project_id.as_option(),
        Event::ProjectArchived(event) => event.project_id.as_option(),
        Event::ProjectUnarchived(event) => event.project_id.as_option(),
    }
}

#[cfg(test)]
mod tests;
