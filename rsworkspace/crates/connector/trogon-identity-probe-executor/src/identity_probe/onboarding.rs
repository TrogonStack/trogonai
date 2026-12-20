//! Composition of the scoped OAuth callback continuation and protected stores.

use std::time::SystemTime;

use trogon_connector_control::authorization_attempts::callback_gateway::{
    StagedCallbackContinuation, VerifiedGatewaySession,
};
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AuthorizationAttemptStore, CallbackError, IdentityError, IdentityProbeRequest,
    JetStreamPostExchangeStore, NatsSecretExchangeClient, NatsStageCustody, PostExchangeRequest, PostExchangeService,
    ReleaseReader, RuntimeReleaseReader, StageCustody,
};
use trogonai_proto::connections::authorization_attempts::v1alpha1::AuthorizationAttemptPhase;
use trogonai_proto::connections::types::v1alpha1::{PrincipalId, ProjectResourceParent};
use trogonai_proto::hierarchy::v1alpha1::NodeId;

use super::{
    AttemptIdentityProbeAudit, AuthorizedIdentityProbe, IdentityProbeAuditContext, IdentityProbeAuthority,
    IdentityProbeWorker, NatsIdentityProbeExchange, NatsIdentityProbeExecutor, ReqwestIdentityTransport,
};

/// One deployment-selected tenant and custody project.
pub struct OnboardingProject {
    pub tenant_account: String,
    pub tenant: NodeId,
    pub parent: ProjectResourceParent,
}

/// An OAuth continuation using protected histories and separate NATS clients
/// for custody metadata and the worker's staged credential operations.
pub struct NatsOnboardingContinuation {
    pub project: OnboardingProject,
    pub attempts: AuthorizationAttemptStore,
    pub post_exchange: JetStreamPostExchangeStore,
    pub connections_exchange: NatsSecretExchangeClient,
    pub worker_exchange: NatsIdentityProbeExchange,
    pub worker: IdentityProbeWorker,
    pub audit: AttemptIdentityProbeAudit,
    pub provider: ReqwestIdentityTransport,
}

impl StagedCallbackContinuation for NatsOnboardingContinuation {
    fn continue_staged<'a>(
        &'a self,
        session: &'a VerifiedGatewaySession,
        request: PostExchangeRequest,
    ) -> futures::future::BoxFuture<'a, Result<(), CallbackError>> {
        Box::pin(self.continue_verified(session, request))
    }
}

impl NatsOnboardingContinuation {
    async fn continue_verified(
        &self,
        session: &VerifiedGatewaySession,
        request: PostExchangeRequest,
    ) -> Result<(), CallbackError> {
        if session.tenant_account_id() != self.project.tenant_account {
            return Err(CallbackError::InvalidRequest(
                "callback belongs to another tenant".into(),
            ));
        }
        if self.connections_exchange.tenant() != self.project.tenant_account
            || self.worker_exchange.route().tenant().as_str() != self.project.tenant_account
        {
            return Err(CallbackError::InvalidRequest(
                "custody clients belong to another tenant".into(),
            ));
        }
        let stage = NatsStageCustody::new(self.connections_exchange.clone());
        let releases = self.post_exchange.release_reader();
        let authority = CallbackProbeAuthority {
            parent: self.project.parent.clone(),
            audit_tenant: self.project.tenant.clone(),
            principal: PrincipalId {
                value: session.principal_id().into(),
            },
            callback: request.clone(),
            attempts: self.attempts.clone(),
            stage: stage.clone(),
            releases: releases.clone(),
            worker_id: self.worker.worker_id.clone(),
            worker_xkey: self.worker.key.public_key(),
        };
        let identity = NatsIdentityProbeExecutor::new(
            self.worker.clone(),
            authority,
            self.audit.clone(),
            self.provider.clone(),
            self.worker_exchange.clone(),
            self.connections_exchange.clone(),
        );
        let service = PostExchangeService::new(
            self.project.parent.clone(),
            self.post_exchange.clone(),
            identity,
            stage,
            releases,
        );
        service.continue_exchange(request).await.map_err(|_| {
            CallbackError::Unavailable("OAuth setup could not continue from the staged credential".into())
        })?;
        Ok(())
    }
}

struct CallbackProbeAuthority {
    parent: ProjectResourceParent,
    audit_tenant: NodeId,
    principal: PrincipalId,
    callback: PostExchangeRequest,
    attempts: AuthorizationAttemptStore,
    stage: NatsStageCustody,
    releases: RuntimeReleaseReader,
    worker_id: String,
    worker_xkey: String,
}

impl IdentityProbeAuthority for CallbackProbeAuthority {
    async fn authorize(&self, request: &IdentityProbeRequest) -> Result<AuthorizedIdentityProbe, IdentityError> {
        if request.attempt_ref.resource_parent.as_option() != Some(&self.parent)
            || request.attempt_ref.attempt_id.as_option() != Some(&self.callback.attempt_id)
            || request.staged_bundle_ref != self.callback.staged_bundle_ref
            || request.correlation_id != self.callback.correlation_id
        {
            return Err(invalid("probe differs from the verified callback"));
        }
        let (state, revision) = self
            .attempts
            .load_attempt(&self.parent, &self.callback.attempt_id.value)
            .await
            .map_err(|_| unavailable("authorization attempt history"))?;
        let attempt = state
            .present()
            .filter(|attempt| {
                revision.is_some_and(|revision| revision > 0)
                    && attempt.phase.as_known() == Some(AuthorizationAttemptPhase::Exchanging)
                    && attempt.captured.is_unset()
            })
            .ok_or_else(|| invalid("authorization attempt is not ready for probing"))?;
        let target = attempt
            .target
            .as_option()
            .ok_or_else(|| invalid("missing authorization target"))?;
        if target.connector_release.as_option() != Some(&request.connector_release) {
            return Err(invalid("probe release differs from the authorization target"));
        }
        let issuer = attempt
            .request
            .as_option()
            .and_then(|request| request.expected_issuer.as_option())
            .ok_or_else(|| invalid("attempt issuer is required"))?;
        let expires_at = attempt
            .expires_at
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("attempt expiration is required"))?;
        let attempt_expires_at =
            SystemTime::try_from(expires_at).map_err(|_| invalid("attempt expiration is invalid"))?;
        let connection_id = target
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("attempt connection is required"))?;
        let staged = self
            .stage
            .staged(&request.attempt_ref, Some(&request.staged_bundle_ref))
            .await
            .map_err(|_| unavailable("staged credential metadata"))?
            .ok_or_else(|| invalid("staged credential is absent"))?;
        let stage_written_at = staged.recorded_at.ok_or_else(|| unavailable("stage write time"))?;
        let connector_release = self
            .releases
            .release(&request.connector_release)
            .await
            .map_err(|_| unavailable("connector release history"))?
            .ok_or_else(|| invalid("connector release is absent"))?;
        Ok(AuthorizedIdentityProbe {
            worker_id: self.worker_id.clone(),
            worker_xkey: self.worker_xkey.clone(),
            audit: IdentityProbeAuditContext {
                tenant: self.audit_tenant.clone(),
                initiating_principal: self.principal.clone(),
                connection_id,
            },
            attempt_ref: request.attempt_ref.clone(),
            staged_bundle_ref: staged.staged_bundle_ref,
            connector_release,
            issuer: issuer.clone(),
            correlation_id: request.correlation_id.clone(),
            stage_written_at,
            attempt_expires_at,
        })
    }
}

fn invalid(detail: &'static str) -> IdentityError {
    IdentityError::Invalid(detail.into())
}

fn unavailable(detail: &'static str) -> IdentityError {
    IdentityError::Unavailable(detail.into())
}
