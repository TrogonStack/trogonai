//! Routing one query delivery to the handler registered for its endpoint.

use std::sync::Arc;

use async_nats::HeaderMap;
use futures::future::BoxFuture;
use trogon_decider_runtime::CommandPrincipal;

use super::{QueryEndpoint, QueryReply, QueryRequest};

/// Answers one query method.
///
/// A handler owns its endpoint, so a dispatcher cannot subscribe one service
/// and route to a handler that believes it is another. Authorization belongs to
/// the handler: the host supplies the principal the subject named, and the
/// domain decides which principal kind and type may run the query.
pub trait QueryHandler: Send + Sync {
    /// The endpoint this handler answers.
    fn endpoint(&self) -> &QueryEndpoint;

    /// Answers one request from `principal`.
    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply>;
}

impl<H> QueryHandler for Arc<H>
where
    H: QueryHandler + ?Sized,
{
    fn endpoint(&self) -> &QueryEndpoint {
        (**self).endpoint()
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        (**self).answer(principal, request)
    }
}

/// The principal-deriving, request-parsing half of a query endpoint.
#[derive(Clone)]
pub struct QueryDispatcher {
    endpoint: QueryEndpoint,
    handler: Arc<dyn QueryHandler>,
}

impl QueryDispatcher {
    /// Binds a handler to its own endpoint.
    pub fn new(handler: Arc<dyn QueryHandler>) -> Self {
        let endpoint = handler.endpoint().clone();
        Self { endpoint, handler }
    }

    /// The endpoint this dispatcher subscribes and derives principals for.
    pub const fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    /// Resolves one delivery onto its handler.
    ///
    /// The principal is read from the subject before the payload, so a caller
    /// that named nobody is refused without its bytes being read.
    pub async fn dispatch(&self, subject: &str, payload: &[u8], headers: Option<&HeaderMap>) -> QueryReply {
        let principal = match self.endpoint.derive_principal(subject) {
            Ok(principal) => principal,
            Err(error) => return QueryReply::unauthenticated(&error),
        };
        let request = match QueryRequest::parse(payload, headers) {
            Ok(request) => request,
            Err(error) => return QueryReply::invalid_request(&error),
        };
        self.handler.answer(&principal, request).await
    }
}

#[cfg(test)]
mod tests;
