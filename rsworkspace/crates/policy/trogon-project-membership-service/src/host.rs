//! The Execute endpoint as a decider-host query handler:
//! `project_membership.{kind}.{id}.ProjectMembershipService.Execute`. The
//! principal comes from the subject tokens (ADR#0082).

use std::sync::Arc;

use buffa_types::google::protobuf::Any;
use futures::future::BoxFuture;
use trogon_decider_nats_server::status::{self, FaultClass};
use trogon_decider_nats_server::{
    QueryDispatcher, QueryEndpoint, QueryEndpointError, QueryHandler, QueryReply, QueryRequest, SubjectPrefix,
    TenantPosition,
};
use trogon_decider_runtime::CommandPrincipal;
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};

use crate::constants::{ERROR_DOMAIN, EXECUTE_METHOD_NAME, MAX_ERROR_TEXT_BYTES, REQUEST_SUBJECT_PREFIX, SERVICE_NAME};
use crate::error::ServiceError;
use crate::service::{MembershipService, MembershipStore};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error(transparent)]
    Prefix(#[from] trogon_nats::subject_token_violation::SubjectTokenViolationError),
    #[error(transparent)]
    Endpoint(#[from] QueryEndpointError),
}

pub struct ExecuteHandler<S> {
    endpoint: QueryEndpoint,
    service: MembershipService<S>,
}

pub fn execute_dispatcher<S: MembershipStore>(service: &MembershipService<S>) -> Result<QueryDispatcher, HostError> {
    let endpoint = QueryEndpoint::new(
        SubjectPrefix::new(REQUEST_SUBJECT_PREFIX)?,
        TenantPosition::Absent,
        SERVICE_NAME,
        EXECUTE_METHOD_NAME,
    )?;
    Ok(QueryDispatcher::new(Arc::new(ExecuteHandler {
        endpoint,
        service: service.clone(),
    })))
}

impl<S: MembershipStore> QueryHandler for ExecuteHandler<S> {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            match self.service.execute(principal, request.payload()).await {
                Ok(accepted) => QueryReply::response(&accepted),
                Err(error) => reply_for(&error),
            }
        })
    }
}

fn error_status(code: Code, reason: &str, message: String) -> Status {
    let info = ErrorInfo {
        reason: reason.to_owned(),
        domain: ERROR_DOMAIN.to_owned(),
        ..ErrorInfo::default()
    };
    Status {
        code: code as i32,
        message: bounded(message),
        details: vec![Any::pack(&info, <ErrorInfo as buffa::MessageName>::TYPE_URL)],
    }
}

fn bounded(mut text: String) -> String {
    if text.len() > MAX_ERROR_TEXT_BYTES {
        let mut end = MAX_ERROR_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// A service error as the reply that carries it. Refusals are
/// `FAILED_PRECONDITION` with the domain's reason code.
pub fn reply_for(error: &ServiceError) -> QueryReply {
    match error {
        ServiceError::Refused { code, message } => {
            QueryReply::from_status(status::rejected(ERROR_DOMAIN, code, bounded(message.clone()), &[]))
        }
        ServiceError::Denied(message) => QueryReply::from_status(error_status(
            Code::PERMISSION_DENIED,
            "PRINCIPAL_UNAUTHORIZED",
            message.clone(),
        )),
        ServiceError::Overloaded(message) => {
            QueryReply::from_status(error_status(Code::RESOURCE_EXHAUSTED, "OVERLOADED", message.clone()))
        }
        ServiceError::InvalidRequest(_) => QueryReply::invalid_request(error),
        ServiceError::Conflict(_) => QueryReply::faulted(FaultClass::Conflict, error),
        ServiceError::Storage(_) => QueryReply::faulted(FaultClass::Storage, error),
        ServiceError::Internal(_) => QueryReply::faulted(FaultClass::Internal, error),
    }
}
