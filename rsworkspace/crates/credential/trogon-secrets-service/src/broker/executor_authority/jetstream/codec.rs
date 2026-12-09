use std::convert::Infallible;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventType};
use trogonai_proto::connections::types::v1alpha1::PrincipalId;
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;

use super::super::history::ExecutorRegistrationEvent;
use super::super::{AuthoritativeExecutorRegistration, ExecutorProjectScope};
use crate::{RequesterXkey, TenantAccount};

const ISSUED: &str = "trogonai.secrets.broker.executor.v1alpha1.ExecutorRegistrationIssued";
const WITHDRAWN: &str = "trogonai.secrets.broker.executor.v1alpha1.ExecutorRegistrationWithdrawn";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationRecord {
    tenant: String,
    tenant_account: String,
    principal: String,
    revision: u64,
    recovery_fence: u64,
    reply_xkey: String,
    projects: ProjectScopeRecord,
    issued_at: SystemTime,
    expires_at: SystemTime,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProjectScopeRecord {
    AllProjects,
    Only(Vec<String>),
}

impl From<&AuthoritativeExecutorRegistration> for RegistrationRecord {
    fn from(registration: &AuthoritativeExecutorRegistration) -> Self {
        let projects = match &registration.project_scope {
            ExecutorProjectScope::AllProjects => ProjectScopeRecord::AllProjects,
            ExecutorProjectScope::Only(projects) => {
                ProjectScopeRecord::Only(projects.iter().map(|project| project.value.clone()).collect())
            }
        };
        Self {
            tenant: registration.tenant_id.value.clone(),
            tenant_account: registration.tenant_account.as_str().to_owned(),
            principal: registration.principal_id.value.clone(),
            revision: registration.registration_revision,
            recovery_fence: registration.recovery_fence,
            reply_xkey: registration.reply_xkey.as_str().to_owned(),
            projects,
            issued_at: registration.issued_at,
            expires_at: registration.expires_at,
        }
    }
}

impl TryFrom<RegistrationRecord> for AuthoritativeExecutorRegistration {
    type Error = RegistrationDecodeError;

    fn try_from(record: RegistrationRecord) -> Result<Self, Self::Error> {
        let project_scope = match record.projects {
            ProjectScopeRecord::AllProjects => ExecutorProjectScope::AllProjects,
            ProjectScopeRecord::Only(projects) => {
                ExecutorProjectScope::Only(projects.into_iter().map(|value| ProjectId { value }).collect())
            }
        };
        Ok(Self {
            tenant_id: NodeId { value: record.tenant },
            tenant_account: TenantAccount::parse(&record.tenant_account)
                .map_err(|_| RegistrationDecodeError::Account)?,
            principal_id: PrincipalId {
                value: record.principal,
            },
            registration_revision: record.revision,
            recovery_fence: record.recovery_fence,
            reply_xkey: RequesterXkey::parse(&record.reply_xkey).map_err(|_| RegistrationDecodeError::ReplyKey)?,
            project_scope,
            issued_at: record.issued_at,
            expires_at: record.expires_at,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RegistrationDecodeError {
    #[error("invalid executor registration event payload")]
    Payload(#[from] serde_json::Error),
    #[error("invalid executor tenant account")]
    Account,
    #[error("invalid executor reply key")]
    ReplyKey,
}

impl EventIdentity for ExecutorRegistrationEvent {}

impl EventType for ExecutorRegistrationEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Issued(_) => ISSUED,
            Self::Withdrawn(_) => WITHDRAWN,
        })
    }
}

impl EventEncode for ExecutorRegistrationEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(&RegistrationRecord::from(self.registration()))
    }
}

impl EventDecode for ExecutorRegistrationEvent {
    type Error = RegistrationDecodeError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event_from_registration = match event.event_type {
            ISSUED => Self::Issued,
            WITHDRAWN => Self::Withdrawn,
            _ => return Ok(EventDecodeOutcome::Skipped),
        };
        let record = serde_json::from_slice::<RegistrationRecord>(event.payload)?;
        Ok(EventDecodeOutcome::Decoded(event_from_registration(record.try_into()?)))
    }
}
