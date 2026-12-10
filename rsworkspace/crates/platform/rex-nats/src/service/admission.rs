use std::sync::Arc;

use grpc_nats_micro::{EndpointAdmission, EndpointHandler, RequestMetadata};

use crate::authorizer::{AuthorizationRequest, Authorizer, Decision};
use crate::projection::Projection;
use crate::rex_client::RexClient;
use crate::subjects::{AdapterMethod, RequestSubject, inbox_prefix};

use super::RexAdapterServiceConfig;
use super::handler::{AuthorizationState, RexHandler};

pub(crate) struct RexAdmission {
    pub(crate) method: AdapterMethod,
    pub(crate) config: RexAdapterServiceConfig,
    pub(crate) rex_client: Arc<dyn RexClient>,
    pub(crate) projection: Arc<dyn Projection>,
    pub(crate) authorizer: Arc<dyn Authorizer>,
}

impl EndpointAdmission for RexAdmission {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let subject = RequestSubject::parse(metadata.subject).ok()?;
        if subject.host() != &self.config.host_alias || subject.method() != self.method {
            return None;
        }
        let principal = subject.principal().clone();
        let reply = metadata.reply?;
        if !reply.starts_with(&inbox_prefix(&principal)) {
            return None;
        }

        let request = AuthorizationRequest {
            principal: &principal,
            method: self.method,
            target: subject.target(),
        };
        let authorization = match self.authorizer.decide(request) {
            Decision::Allow => AuthorizationState::Allowed,
            Decision::Deny if self.authorizer.defers_to_session(request) => AuthorizationState::NeedsSession,
            Decision::Deny => AuthorizationState::Denied,
        };

        Some(Box::new(RexHandler {
            config: self.config.clone(),
            rex_client: self.rex_client.clone(),
            projection: self.projection.clone(),
            authorizer: self.authorizer.clone(),
            principal,
            target: subject.target().clone(),
            method: self.method,
            authorization,
        }))
    }
}
