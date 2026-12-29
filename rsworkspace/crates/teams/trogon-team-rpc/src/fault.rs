use buffa::Enumeration as _;
use grpc_nats_micro::{ServiceErrorCode, ServiceFault};
use trogon_team::TeamError;
use trogon_team_service::TeamServiceError;
use trogonai_proto::google::rpc::{Code, Status};

pub(crate) fn fault(error: TeamServiceError) -> ServiceFault {
    let (code, message) = match error {
        TeamServiceError::Denied => (Code::PERMISSION_DENIED, "team access denied"),
        TeamServiceError::InvalidInput
        | TeamServiceError::Membership(
            TeamError::InvalidRevision | TeamError::InvalidScope | TeamError::InvalidMember,
        ) => (Code::INVALID_ARGUMENT, "invalid team request"),
        TeamServiceError::AgentUnavailable => (Code::FAILED_PRECONDITION, "agent unavailable for membership"),
        TeamServiceError::NotFound | TeamServiceError::Membership(TeamError::MissingTeam) => {
            (Code::NOT_FOUND, "team not found")
        }
        TeamServiceError::Conflict | TeamServiceError::Membership(TeamError::StaleRevision) => {
            (Code::ABORTED, "team revision changed")
        }
        TeamServiceError::Unavailable => (Code::UNAVAILABLE, "team service unavailable"),
        TeamServiceError::HistoryLimit | TeamServiceError::Membership(TeamError::HistoryLimit) => {
            (Code::RESOURCE_EXHAUSTED, "team history limit reached")
        }
        TeamServiceError::Membership(TeamError::AlreadyCreated | TeamError::AlreadyMember) => {
            (Code::ALREADY_EXISTS, "team or membership already exists")
        }
        TeamServiceError::Membership(TeamError::NotMember) => (Code::NOT_FOUND, "membership not found"),
        TeamServiceError::InvalidHistory
        | TeamServiceError::Membership(TeamError::MissingEvent | TeamError::InvalidSnapshot | TeamError::WrongStream) => {
            (Code::INTERNAL, "invalid team history")
        }
    };
    ServiceFault::with_code(
        ServiceErrorCode::new(code.to_i32()).unwrap_or(ServiceErrorCode::INTERNAL),
        Status {
            message: message.into(),
            ..Default::default()
        },
    )
}
