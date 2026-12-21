//! The operator's side of the command endpoint: sends one membership command
//! as the principal the subject names (ADR#0082) and reads the typed outcome.
//! Nothing here carries a secret; the NATS credentials that let the sender
//! publish under that principal's subject belong to the connection.

use std::time::Duration;

use async_nats::{Client, HeaderMap};
use buffa::Message as _;
use bytes::Bytes;
use trogon_decider_nats_server::{PrincipalPrefix, PrincipalPrefixError, SubjectPrefix, find_detail};
use trogon_decider_runtime::{PrincipalId, PrincipalIdError, PrincipalKind};
use trogon_nats::subject_token_violation::SubjectTokenViolationError;
use trogonai_proto::google::rpc::{ErrorInfo, Status};
use trogonai_proto::project_memberships::service_v1alpha1 as proto;
use trogonai_proto::project_memberships::{ProjectMembershipRequestCase, v1alpha1};

use crate::constants::{ERROR_DOMAIN, EXECUTE_METHOD_NAME, REQUEST_SUBJECT_PREFIX, SERVICE_NAME};

const NATS_SERVICE_ERROR_CODE_HEADER: &str = "Nats-Service-Error-Code";
const PROTOBUF_CONTENT_TYPE: &str = "application/protobuf";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const ALREADY_ESTABLISHED: &str = "MEMBERSHIP_ALREADY_ESTABLISHED";

/// The role a grant hands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum GrantedRole {
    Administrator,
    Member,
}

/// One command an operator sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// Names a project's first administrator. Sent as the service principal.
    Establish {
        project: String,
        administrator: String,
        service_principal: String,
    },
    /// Grants a role. Sent as the acting administrator.
    Grant {
        project: String,
        principal: String,
        role: GrantedRole,
        acting_administrator: String,
    },
    /// Revokes a role. Sent as the acting administrator.
    Revoke {
        project: String,
        principal: String,
        acting_administrator: String,
    },
}

/// What the service answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Established {
        project: String,
    },
    AlreadyEstablished {
        project: String,
    },
    Granted {
        project: String,
    },
    Revoked {
        project: String,
    },
    /// The domain or the authorizer said no. `reason` is the stable code.
    Refused {
        reason: String,
        message: String,
    },
    /// Any other failure the service reported, by its `google.rpc.Code`.
    Failed {
        code: i32,
        message: String,
    },
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Established { project } => write!(f, "established: project '{project}' has its first administrator"),
            Self::AlreadyEstablished { project } => {
                write!(
                    f,
                    "already established: project '{project}' already has an administrator"
                )
            }
            Self::Granted { project } => write!(f, "granted: role recorded on project '{project}'"),
            Self::Revoked { project } => write!(f, "revoked: role removed from project '{project}'"),
            Self::Refused { reason, message } => write!(f, "refused ({reason}): {message}"),
            Self::Failed { code, message } => write!(f, "failed (code {code}): {message}"),
        }
    }
}

impl Outcome {
    /// Whether the operator's intent holds afterwards: a repeated establish
    /// counts, because the project has an administrator either way.
    pub const fn is_success(&self) -> bool {
        matches!(
            self,
            Self::Established { .. } | Self::AlreadyEstablished { .. } | Self::Granted { .. } | Self::Revoked { .. }
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid principal id: {0}")]
    Principal(#[from] PrincipalIdError),
    #[error(transparent)]
    Prefix(#[from] SubjectTokenViolationError),
    #[error(transparent)]
    Subject(#[from] PrincipalPrefixError),
    #[error("the request was not answered: {0}")]
    Request(String),
    #[error("the reply could not be read: {0}")]
    Reply(String),
}

impl Operation {
    fn project(&self) -> &str {
        match self {
            Self::Establish { project, .. } | Self::Grant { project, .. } | Self::Revoke { project, .. } => project,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Establish,
    Grant,
    Revoke,
}

/// Sends `operation` and reads the answer.
pub async fn send(nats: &Client, operation: Operation) -> Result<Outcome, ClientError> {
    let project = operation.project().to_owned();
    let (kind, principal_kind, sender, command) = split(operation);
    let prefix = PrincipalPrefix::new(
        &SubjectPrefix::new(REQUEST_SUBJECT_PREFIX)?,
        principal_kind,
        &PrincipalId::new(sender)?,
    )?;
    let subject = format!("{prefix}.{SERVICE_NAME}.{EXECUTE_METHOD_NAME}");
    let payload = proto::ProjectMembershipRequest { command: Some(command) }.encode_to_vec();
    let mut headers = HeaderMap::new();
    headers.insert("Content-Type", PROTOBUF_CONTENT_TYPE);
    let reply = tokio::time::timeout(
        REQUEST_TIMEOUT,
        nats.request_with_headers(subject, headers, Bytes::from(payload)),
    )
    .await
    .map_err(|_| ClientError::Request("timed out".to_owned()))?
    .map_err(|error| ClientError::Request(error.to_string()))?;

    if reply
        .headers
        .as_ref()
        .is_some_and(|headers| headers.get(NATS_SERVICE_ERROR_CODE_HEADER).is_some())
    {
        let status =
            Status::decode_from_slice(&reply.payload).map_err(|error| ClientError::Reply(error.to_string()))?;
        return Ok(failure(kind, project, &status));
    }
    let accepted = proto::ProjectMembershipAccepted::decode_from_slice(&reply.payload)
        .map_err(|error| ClientError::Reply(error.to_string()))?;
    let project = accepted.project_id.unwrap_or_default();
    Ok(match kind {
        Kind::Establish => Outcome::Established { project },
        Kind::Grant => Outcome::Granted { project },
        Kind::Revoke => Outcome::Revoked { project },
    })
}

fn split(operation: Operation) -> (Kind, PrincipalKind, String, ProjectMembershipRequestCase) {
    match operation {
        Operation::Establish {
            project,
            administrator,
            service_principal,
        } => (
            Kind::Establish,
            PrincipalKind::Service,
            service_principal,
            ProjectMembershipRequestCase::EstablishMembership(Box::new(proto::EstablishProjectMembershipRequest {
                project_id: project,
                administrator_principal_id: administrator,
            })),
        ),
        Operation::Grant {
            project,
            principal,
            role,
            acting_administrator,
        } => (
            Kind::Grant,
            PrincipalKind::Person,
            acting_administrator,
            ProjectMembershipRequestCase::GrantRole(Box::new(proto::GrantProjectRoleRequest {
                project_id: project,
                principal_id: principal,
                role: match role {
                    GrantedRole::Administrator => v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR,
                    GrantedRole::Member => v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER,
                }
                .into(),
            })),
        ),
        Operation::Revoke {
            project,
            principal,
            acting_administrator,
        } => (
            Kind::Revoke,
            PrincipalKind::Person,
            acting_administrator,
            ProjectMembershipRequestCase::RevokeRole(Box::new(proto::RevokeProjectRoleRequest {
                project_id: project,
                principal_id: principal,
            })),
        ),
    }
}

fn failure(kind: Kind, project: String, status: &Status) -> Outcome {
    let message = status.message.clone();
    match find_detail::<ErrorInfo>(status) {
        Some(info) if info.reason == ALREADY_ESTABLISHED && matches!(kind, Kind::Establish) => {
            Outcome::AlreadyEstablished { project }
        }
        Some(info) if info.domain == ERROR_DOMAIN => Outcome::Refused {
            reason: info.reason,
            message,
        },
        _ => Outcome::Failed {
            code: status.code,
            message,
        },
    }
}
