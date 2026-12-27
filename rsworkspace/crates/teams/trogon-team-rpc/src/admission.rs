use std::{future::Future, pin::Pin, sync::Arc};

use buffa::Message;
use grpc_nats_micro::{ContentType, EndpointAdmission, EndpointHandler, RequestMetadata, ServiceFault};
use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsToken, validate_published_subject};
use trogon_team_service::{AgentDirectory, ScopedTeamStore, TeamCaller, TeamPolicy, TeamService};
use trogonai_proto::teams::TenantId;

use crate::fault::fault;

use crate::constants::SERVICE;

#[derive(Clone, Copy)]
pub(crate) enum Method {
    CreateTeam,
    AddMember,
    RemoveMember,
    GetTeam,
}

impl Method {
    pub(crate) const ALL: [Self; 4] = [Self::CreateTeam, Self::AddMember, Self::RemoveMember, Self::GetTeam];

    pub(crate) fn terminal(self) -> &'static str {
        match self {
            Self::CreateTeam => "CreateTeam",
            Self::AddMember => "AddMember",
            Self::RemoveMember => "RemoveMember",
            Self::GetTeam => "GetTeam",
        }
    }

    fn caller(self, tenant: &NatsToken, metadata: RequestMetadata<'_>) -> Option<TeamCaller> {
        let reply = metadata.reply?;
        validate_published_subject(metadata.subject).ok()?;
        validate_published_subject(reply).ok()?;
        let subject: Vec<_> = metadata.subject.split('.').collect();
        let [account, "teams", "v1", kind, id, SERVICE, terminal] = subject.as_slice() else {
            return None;
        };
        if *account != tenant.as_str() || *terminal != self.terminal() {
            return None;
        }
        let actor = SubjectPrincipal::from_tokens(kind, id).ok()?;
        let inbox: Vec<_> = reply.split('.').collect();
        let ["_INBOX", owner, role, recipient, connection, nonce] = inbox.as_slice() else {
            return None;
        };
        if owner != account || role != kind || recipient != id {
            return None;
        }
        NatsToken::new(connection).ok()?;
        NatsToken::new(nonce).ok()?;
        Some(TeamCaller::new(
            TenantId {
                value: (*account).into(),
            },
            CommandPrincipal::new(actor.kind(), actor.principal_id()),
        ))
    }
}

pub(crate) struct Admission<S, P, D> {
    pub(crate) tenant: NatsToken,
    pub(crate) method: Method,
    pub(crate) service: Arc<TeamService<S, P, D>>,
}

impl<S, P, D> EndpointAdmission for Admission<S, P, D>
where
    S: ScopedTeamStore + Send + Sync,
    P: TeamPolicy + Send + Sync,
    D: AgentDirectory + Send + Sync,
{
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let caller = self.method.caller(&self.tenant, metadata)?;
        Some(Box::new(Handler {
            service: &self.service,
            method: self.method,
            caller,
        }))
    }
}

struct Handler<'a, S, P, D> {
    service: &'a TeamService<S, P, D>,
    method: Method,
    caller: TeamCaller,
}

impl<S, P, D> EndpointHandler for Handler<'_, S, P, D>
where
    S: ScopedTeamStore + Send + Sync,
    P: TeamPolicy + Send + Sync,
    D: AgentDirectory + Send + Sync,
{
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            if encoding != ContentType::Protobuf {
                return Err(ServiceFault::invalid_argument("expected a protobuf team request"));
            }
            let service = self.service;
            let caller = &self.caller;
            match self.method {
                Method::CreateTeam => execute(bytes, |r| service.create_team(caller, r)).await,
                Method::AddMember => execute(bytes, |r| service.add_member(caller, r)).await,
                Method::RemoveMember => execute(bytes, |r| service.remove_member(caller, r)).await,
                Method::GetTeam => execute(bytes, |r| service.get_team(caller, r)).await,
            }
        })
    }
}

async fn execute<
    Request: Message,
    Response: Message,
    F: Future<Output = Result<Response, trogon_team_service::TeamServiceError>>,
>(
    bytes: &[u8],
    dispatch: impl FnOnce(Request) -> F,
) -> Result<Vec<u8>, ServiceFault> {
    let request =
        Request::decode_from_slice(bytes).map_err(|_| ServiceFault::invalid_argument("invalid team request"))?;
    Ok(dispatch(request).await.map_err(fault)?.encode_to_vec())
}

#[cfg(test)]
mod tests;
