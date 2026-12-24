use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{EgressViolationReason, RefusedRequest};

use super::ActivityLog;
use crate::request_filter::DeniedRequestObserver;

/// Notes each denied request in the lease's activity before passing it on to
/// the observer that was there already.
pub(crate) struct NotedDenials {
    pub(crate) activity: Arc<ActivityLog>,
    pub(crate) then: Option<Arc<dyn DeniedRequestObserver>>,
}

#[async_trait]
impl DeniedRequestObserver for NotedDenials {
    async fn request_denied(&self, host: &str, port: u16, request: RefusedRequest, reason: EgressViolationReason) {
        self.activity.denied(host, port);
        if let Some(then) = &self.then {
            then.request_denied(host, port, request, reason).await;
        }
    }
}
