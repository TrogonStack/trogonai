use std::sync::Arc;

use async_nats::jetstream::{self, Context};
use buffa::{Message as _, MessageName as _};
use trogon_connector_control::admin::{AdminAction, AdminContext, AdminNamespace, AdminParent};
use trogon_connector_control::operator_admission::{ActionAuthority, AuthorityError, AuthorityEvaluator};
use trogon_decider::Evolve;
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_identity_types::SubjectPrincipalId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ProjectResourceParent, connection_owner::Owner,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectEvent, ProjectId, project_event::Event,
};

use super::super::{BrokerStartupError, NativeBroker};
use super::{ConnectorAuthoritiesError, HistoryLocation};
use crate::broker::admission::{AdmissionError, OwnerQuery, ProjectStanding, ProjectStandingSource};
use crate::broker::store::hex;

#[derive(Default)]
pub(super) struct NativeProjectStanding {
    store: Option<Box<JetStreamStore<ProjectSubjects>>>,
    people: Option<Arc<dyn ActionAuthority>>,
}

impl NativeBroker {
    /// Install the host's live Connector policy reader before opening
    /// Connector startup or serving stored OAuth. Each use requires a fresh
    /// ProjectAccess decision for the person and an active custody project.
    /// Without this reader, personal connections remain unavailable.
    pub fn with_personal_project_authority(
        mut self,
        authority: Arc<dyn ActionAuthority>,
    ) -> Result<Self, BrokerStartupError> {
        let config = self
            .connector_authorities
            .as_mut()
            .ok_or(BrokerStartupError::ConnectorAuthoritiesNotConfigured)?;
        if config.locations.projects.is_none() {
            return Err(ConnectorAuthoritiesError::MissingPersonalProjectHistory.into());
        }
        config.personal_project_authority = Some(authority);
        Ok(self)
    }
}

impl NativeProjectStanding {
    pub(super) async fn open(
        js: &Context,
        location: HistoryLocation,
        people: Option<Arc<dyn ActionAuthority>>,
    ) -> Result<Self, ConnectorAuthoritiesError> {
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
        Ok(Self {
            store: Some(Box::new(
                JetStreamStore::builder(js.clone(), events, snapshots).with_subject_resolver(ProjectSubjects(scope)),
            )),
            people,
        })
    }

    fn require_person_access(
        &self,
        tenant: &str,
        person: SubjectPrincipalId,
        parent: &ProjectResourceParent,
    ) -> Result<(), AdmissionError> {
        let authority = self.people.as_ref().ok_or(AdmissionError::Unavailable)?;
        let context = AdminContext {
            namespace: AdminNamespace::Tenant(tenant.to_owned()),
            principal: person.to_string(),
        };
        let parent = AdminParent::Connection(parent.clone());
        // This action requires live person, tenant, project and ProjectAccess.
        // Delegation, account binding and credential release are separate checks.
        let action = AdminAction::ReadConnection;
        let facts = authority
            .action_facts(&context, action, &parent)
            .map_err(|error| match error {
                AuthorityError::Denied => AdmissionError::Denied("person project access"),
                AuthorityError::Unavailable => AdmissionError::Unavailable,
            })?;
        AuthorityEvaluator::authorize(&context, action, &parent, &facts)
            .map_err(|_| AdmissionError::Denied("person project access"))
    }
}

impl ProjectStandingSource for NativeProjectStanding {
    async fn project_standing(&self, query: &OwnerQuery) -> Result<ProjectStanding, AdmissionError> {
        let store = self.store.as_ref().ok_or(AdmissionError::Unavailable)?;
        let parent = query
            .connection_ref
            .resource_parent
            .as_option()
            .ok_or(AdmissionError::Denied("connection project"))?;
        let project = parent
            .project_id
            .as_option()
            .filter(|project| !project.value.is_empty())
            .ok_or(AdmissionError::Denied("connection project"))?;
        if query.tenant_id.value.is_empty() {
            return Err(AdmissionError::Denied("project owner"));
        }
        let person = match query.owner.owner.as_ref() {
            Some(Owner::Project(owner)) if owner.project_id.as_option() == Some(project) => None,
            Some(Owner::Project(_)) => return Err(AdmissionError::Denied("project owner")),
            Some(Owner::Person(owner)) => {
                let id = owner
                    .principal_id
                    .as_option()
                    .ok_or(AdmissionError::Denied("person owner"))?;
                Some(SubjectPrincipalId::from_token(&id.value).map_err(|_| AdmissionError::Denied("person owner"))?)
            }
            _ => return Err(AdmissionError::Unavailable),
        };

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
        if !project_active {
            return Ok(ProjectStanding {
                project_active: false,
                owner_access: false,
            });
        }
        if let Some(person) = person {
            self.require_person_access(&query.tenant_id.value, person, parent)?;
        }
        Ok(ProjectStanding {
            project_active: true,
            owner_access: true,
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
pub(super) mod tests;
