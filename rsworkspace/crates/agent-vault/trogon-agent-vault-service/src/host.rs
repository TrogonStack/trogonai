//! Serves the Execute and Query endpoints as decider-host query handlers.
//!
//! Both endpoints are `agent_vault.{kind}.{id}.AgentVaultService.{method}`.
//! The principal comes from the subject tokens (ADR#0082); the service checks
//! it against the vault, item and grant before acting.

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

use crate::constants::{
    ERROR_DOMAIN, EXECUTE_METHOD_NAME, MAX_ERROR_TEXT_BYTES, QUERY_METHOD_NAME, REQUEST_SUBJECT_PREFIX, SERVICE_NAME,
};
use crate::error::ServiceError;
use crate::service::AgentVaultService;
use crate::store::VaultStore;
use crate::wire;

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error(transparent)]
    Prefix(#[from] trogon_nats::subject_token_violation::SubjectTokenViolationError),
    #[error(transparent)]
    Endpoint(#[from] QueryEndpointError),
}

fn endpoint(method: &'static str) -> Result<QueryEndpoint, HostError> {
    let prefix = SubjectPrefix::new(REQUEST_SUBJECT_PREFIX)?;
    Ok(QueryEndpoint::new(
        prefix,
        TenantPosition::Absent,
        SERVICE_NAME,
        method,
    )?)
}

pub struct ExecuteHandler<S> {
    endpoint: QueryEndpoint,
    service: AgentVaultService<S>,
}

pub struct QueryHandlerImpl<S> {
    endpoint: QueryEndpoint,
    service: AgentVaultService<S>,
}

/// Both endpoints' dispatchers and subscriptions.
pub struct Endpoints {
    pub execute: QueryDispatcher,
    pub query: QueryDispatcher,
}

impl Endpoints {
    pub fn execute_subscription(&self) -> &str {
        self.execute.endpoint().subscription()
    }

    pub fn query_subscription(&self) -> &str {
        self.query.endpoint().subscription()
    }
}

pub fn endpoints<S: VaultStore>(service: &AgentVaultService<S>) -> Result<Endpoints, HostError> {
    Ok(Endpoints {
        execute: QueryDispatcher::new(Arc::new(ExecuteHandler {
            endpoint: endpoint(EXECUTE_METHOD_NAME)?,
            service: service.clone(),
        })),
        query: QueryDispatcher::new(Arc::new(QueryHandlerImpl {
            endpoint: endpoint(QUERY_METHOD_NAME)?,
            service: service.clone(),
        })),
    })
}

impl<S: VaultStore> QueryHandler for ExecuteHandler<S> {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            match wire::execute(&self.service, principal, request.payload()).await {
                Ok(accepted) => QueryReply::response(&accepted),
                Err(error) => reply_for(&error),
            }
        })
    }
}

impl<S: VaultStore> QueryHandler for QueryHandlerImpl<S> {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            match wire::query(&self.service, principal, request.payload()).await {
                Ok(reply) => QueryReply::response(&reply),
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
/// `FAILED_PRECONDITION` with the domain's reason code; the rest use the
/// canonical codes the decider host reports for the same classes.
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
        ServiceError::NotFound(message) => {
            QueryReply::from_status(error_status(Code::NOT_FOUND, "NOT_FOUND", message.clone()))
        }
        ServiceError::Overloaded(message) => {
            QueryReply::from_status(error_status(Code::RESOURCE_EXHAUSTED, "OVERLOADED", message.clone()))
        }
        ServiceError::InvalidRequest(_) => QueryReply::invalid_request(error),
        ServiceError::Conflict(_) => QueryReply::faulted(FaultClass::Conflict, error),
        ServiceError::Storage(_) => QueryReply::faulted(FaultClass::Storage, error),
        ServiceError::Internal(_) => QueryReply::faulted(FaultClass::Internal, error),
    }
}
