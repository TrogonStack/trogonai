//! Authorize the native protocol against the same live account as the
//! Session worker. The Connector journal owns delivery for these calls.
use super::*;
use crate::provider_connection::settings_rpc::Caller;
use futures_util::{StreamExt, stream};
use std::sync::Arc;
use trogon_decider_runtime::CommandId;
use trogon_session_store::ReadyPlanAuthority;
use trogonai_harness_host::http::HttpError;
use uuid::Uuid;

pub(crate) struct NativeTarget {
    pub project: String,
    pub connection: String,
    pub revision: Option<u64>,
    pub id: Uuid,
    pub observe_responses: Option<fn(&str)>,
}

/// The relay journal key for a native Responses request with this idempotency key.
pub fn responses_invocation_id(id: Uuid) -> Uuid {
    CommandId::derive(&id, b"trogonai.native.responses.generate.v1").as_uuid()
}

impl NativeTarget {
    fn invocation(&self, request: &NativeRequest) -> Uuid {
        let domain = match request.protocol {
            oauth::PersonalProtocol::Responses => return responses_invocation_id(self.id),
            oauth::PersonalProtocol::Messages if request.count => b"trogonai.native.messages.count.v1".as_slice(),
            oauth::PersonalProtocol::Messages => b"trogonai.native.messages.generate.v1".as_slice(),
        };
        // The relay journal scopes invocation IDs to the grant and binding.
        CommandId::derive(&self.id, domain).as_uuid()
    }
}

fn interrupted() -> HttpError {
    HttpError::Transport {
        message: "managed stream interrupted".into(),
        possibly_delivered: true,
    }
}

impl<E: ReadyEvidenceReader + 'static, L: ReadyLaunchAuthority + 'static> SessionRoutes<E, L>
where
    L::Lease: 'static,
{
    pub(crate) async fn native_messages<S, A, C>(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        caller: &Caller,
        target: NativeTarget,
        request: NativeRequest,
        host: &TurnHost,
    ) -> Result<NativeReply, TurnError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
    {
        if caller.person.kind() != trogon_identity_types::PrincipalKind::Person
            || caller.tenant != self.tenant
            || caller.tenant != access.tenant
            || caller.person != access.reader
            || request.protocol != oauth::PersonalProtocol::Messages
            || request.model != access.model
            || !self.supports_messages(&request.model)
            || host.installed_driver != access.driver
            || host.audience != access.audience
        {
            return Err(TurnError::Denied);
        }
        let oauth = self.oauth.as_ref().ok_or(TurnError::Denied)?;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let grant = self
            .issue_primary(runtime, &caller.person, &access.key, &access.attempt, &digest, access)
            .await?;
        let reply = grant
            .during_turn(async {
                let route = grant.revalidate().await?;
                let identity = route.identity();
                if identity.project_id().value != target.project
                    || identity.primary().route.connection_id.value != target.connection
                    || route.oauth_revision.is_none()
                    || target.revision.is_some_and(|rev| Some(rev) != route.oauth_revision)
                    || !host.supervisor.confirms(&route).await
                {
                    return Err(TurnError::Denied);
                }
                let id = target.invocation(&request);
                let reply = oauth
                    .relay
                    .native(id, request)
                    .await
                    .map_err(|_| TurnError::OutcomeUnknown)?;
                grant.revalidate().await?;
                Ok::<_, TurnError>(reply)
            })
            .await??;
        let NativeReply::Stream(body) = reply else {
            return Ok(reply);
        };
        let guarded = stream::try_unfold((grant, body), |(grant, mut body)| async move {
            match grant.during_turn(body.next()).await.map_err(|_| interrupted())? {
                Some(chunk) => Ok(Some((chunk?, (grant, body)))),
                None => {
                    grant.revalidate().await.map_err(|_| interrupted())?;
                    Ok(None)
                }
            }
        });
        Ok(NativeReply::Stream(Box::pin(guarded)))
    }
}

impl oauth::GatewayAccount {
    pub(crate) async fn dispatch(
        &self,
        caller: &Caller,
        target: NativeTarget,
        request: NativeRequest,
    ) -> Result<NativeReply, TurnError> {
        let relay = self
            .authorize(caller, &target.project, &target.connection, target.revision, &request)
            .await
            .map_err(|_| TurnError::Denied)?;
        if request.protocol == oauth::PersonalProtocol::Responses
            && let Some(observe) = target.observe_responses
        {
            observe(&request.model);
        }
        let reply = relay
            .native(target.invocation(&request), request)
            .await
            .map_err(|_| TurnError::OutcomeUnknown)?;
        self.check().await.map_err(|_| TurnError::OutcomeUnknown)?;
        let NativeReply::Stream(body) = reply else {
            return Ok(reply);
        };
        let guarded = stream::try_unfold((self.clone(), body), |(account, mut body)| async move {
            match body.next().await {
                Some(chunk) => Ok(Some((chunk?, (account, body)))),
                None => {
                    account.check().await.map_err(|_| interrupted())?;
                    Ok(None)
                }
            }
        });
        Ok(NativeReply::Stream(Box::pin(guarded)))
    }
}
