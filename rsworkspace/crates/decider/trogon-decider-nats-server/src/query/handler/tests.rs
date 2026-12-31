use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_nats::HeaderMap;
use futures::future::BoxFuture;
use trogon_decider_runtime::{AuthorizationDeniedError, CommandPrincipal, PrincipalKind, UnauthorizedError};
use trogonai_base_proto::google::rpc::Code;

use super::{QueryDispatcher, QueryHandler};
use crate::constants::{CONTENT_TYPE_HEADER, DEFAULT_SUBJECT_PREFIX};
use crate::endpoint::SubjectPrefix;
use crate::query::{QueryEndpoint, QueryReply, QueryRequest};
use crate::status::find_detail;
use crate::tenant_position::TenantPosition;
use trogonai_base_proto::google::rpc::ErrorInfo;

struct Echo {
    endpoint: QueryEndpoint,
    called: Arc<AtomicBool>,
}

impl Echo {
    fn new() -> Self {
        Self {
            endpoint: endpoint(),
            called: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn endpoint() -> QueryEndpoint {
    QueryEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("a token"),
        TenantPosition::Absent,
        "FileImportService",
        "GetFileImport",
    )
    .expect("a conformant subject")
}

struct ServiceOnly {
    endpoint: QueryEndpoint,
}

impl QueryHandler for ServiceOnly {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, _request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        let allowed = principal.kind() == PrincipalKind::Service;
        Box::pin(async move {
            if allowed {
                QueryReply::bytes(Vec::new())
            } else {
                QueryReply::denied(&UnauthorizedError::Denied(AuthorizationDeniedError::new(
                    "service principals only",
                )))
            }
        })
    }
}

impl QueryHandler for Echo {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, _principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        self.called.store(true, Ordering::SeqCst);
        Box::pin(async move { QueryReply::bytes(request.payload().to_vec()) })
    }
}

#[tokio::test]
async fn the_principal_is_derived_before_the_payload_is_read() {
    let echo = Echo::new();
    let called = Arc::clone(&echo.called);
    let dispatcher = QueryDispatcher::new(Arc::new(echo));
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, "application/json");

    let reply = dispatcher
        .dispatch(
            "decider.robot.alice.FileImportService.GetFileImport",
            b"payload",
            Some(&headers),
        )
        .await;

    assert!(!called.load(Ordering::SeqCst));
    let status = reply.status().expect("a service error");
    assert_eq!(status.code, Code::UNAUTHENTICATED as i32);
    assert_eq!(
        find_detail::<ErrorInfo>(status).expect("an ErrorInfo").reason,
        "PRINCIPAL_MISSING"
    );
}

#[tokio::test]
async fn a_registered_handler_answers_its_endpoint() {
    let echo = Echo::new();
    let called = Arc::clone(&echo.called);
    let dispatcher = QueryDispatcher::new(Arc::new(echo));

    let reply = dispatcher
        .dispatch(
            "decider.service.board.FileImportService.GetFileImport",
            b"payload",
            None,
        )
        .await;

    assert!(called.load(Ordering::SeqCst));
    assert!(reply.status().is_none());
    assert_eq!(reply.into_body(), b"payload");
}

#[tokio::test]
async fn a_bad_content_type_is_refused_before_the_handler() {
    let echo = Echo::new();
    let called = Arc::clone(&echo.called);
    let dispatcher = QueryDispatcher::new(Arc::new(echo));
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, "application/json");

    let reply = dispatcher
        .dispatch(
            "decider.service.board.FileImportService.GetFileImport",
            b"payload",
            Some(&headers),
        )
        .await;

    assert!(!called.load(Ordering::SeqCst));
    let status = reply.status().expect("a service error");
    assert_eq!(status.code, Code::INVALID_ARGUMENT as i32);
    assert_eq!(
        find_detail::<ErrorInfo>(status).expect("an ErrorInfo").reason,
        "QUERY_REQUEST_MALFORMED"
    );
}

#[tokio::test]
async fn the_handler_receives_the_principal_the_subject_named() {
    let dispatcher = QueryDispatcher::new(Arc::new(ServiceOnly { endpoint: endpoint() }));

    let denied = dispatcher
        .dispatch("decider.agent.alice.FileImportService.GetFileImport", b"", None)
        .await;
    assert_eq!(
        denied.status().expect("a service error").code,
        Code::PERMISSION_DENIED as i32
    );

    let allowed = dispatcher
        .dispatch("decider.service.board.FileImportService.GetFileImport", b"", None)
        .await;
    assert!(allowed.status().is_none());
}
