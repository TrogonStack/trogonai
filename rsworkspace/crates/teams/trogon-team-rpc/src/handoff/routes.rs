use std::collections::BTreeSet;

use buffa::Message;
use trogon_team_nats::{RouteCommand, RouteError, RouteState};
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::teams::{
    AgentId, GetDirectRoutesRequest, GetDirectRoutesResponse, GetTeamRequest, SetDirectRoutesRequest,
    SetDirectRoutesResponse,
};

use super::{
    Host,
    directory::{Binding, Directory},
};
use crate::Membership;

fn failure(error: RouteError) -> Error {
    match error {
        RouteError::Conflict => Error::Conflict,
        RouteError::InvalidInput => Error::InvalidInput,
        RouteError::HistoryLimit => Error::HistoryLimit,
        RouteError::InvalidHistory | RouteError::Unavailable => Error::Unavailable,
    }
}

fn allowed(routes: &RouteState, source: &Binding, target: &Binding) -> bool {
    source.team == target.team
        && source.collaboration == target.collaboration
        && (source.identity == target.identity
            || routes
                .supervisor
                .as_ref()
                .is_none_or(|lead| &source.agent == lead || &target.agent == lead))
}

impl Host {
    // The caller holds the preparation read lock until the operation finishes.
    pub(super) async fn direct_directory(&self, binding: &Binding) -> Result<Directory, Error> {
        let routes = self
            .routes
            .read(&self.project.value, &binding.team)
            .await
            .map_err(failure)?;
        let mut directory = self.directory(Some(&binding.team)).await?;
        // Two reports may both send to the supervisor without seeing one
        // another. Keep only the congestion signal when filtering the senders.
        let mut pending = BTreeSet::new();
        for sender in &directory.0 {
            if sender.binding.collaboration != binding.collaboration {
                continue;
            }
            for entry in &sender.history.state().outbox {
                if !entry.settlement.is_set() {
                    pending.insert(entry.message.recipient_peer_id.clone().ok_or(Error::InvalidHistory)?);
                }
            }
        }
        directory.0.retain(|member| allowed(&routes, binding, &member.binding));
        for member in &mut directory.0 {
            member.pending_delivery = pending.contains(member.id().as_str());
        }
        Ok(directory)
    }

    pub(super) async fn direct_allowed(&self, source: &Binding, target: &Binding) -> Result<bool, Error> {
        let routes = self
            .routes
            .read(&self.project.value, &source.team)
            .await
            .map_err(failure)?;
        Ok(allowed(&routes, source, target))
    }

    pub(crate) async fn direct_routes(
        &self,
        service: &Membership,
        caller: &TeamCaller,
        write: bool,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let invalid = |_| Error::InvalidInput;
        let (query, change) = if write {
            let command = SetDirectRoutesRequest::decode_from_slice(body).map_err(invalid)?;
            (
                GetTeamRequest {
                    project_id: command.project_id.clone(),
                    team_id: command.team_id.clone(),
                },
                Some(command),
            )
        } else {
            let query = GetDirectRoutesRequest::decode_from_slice(body).map_err(invalid)?;
            (
                GetTeamRequest {
                    project_id: query.project_id,
                    team_id: query.team_id,
                },
                None,
            )
        };
        if query.project_id.as_option() != Some(&self.project) {
            return Err(Error::Denied);
        }
        let _gate = if write {
            Some(self.preparation.write().await)
        } else {
            None
        };
        let team = service.get_team(caller, query).await?.team;
        let scope = team.scope.as_option().ok_or(Error::InvalidHistory)?;
        self.admin(caller, scope).await?;
        let id = scope.team_id.value.as_deref().ok_or(Error::InvalidHistory)?;
        let state = if let Some(change) = change {
            let supervisor = match (change.mode.as_deref(), change.supervisor_agent_id.as_option()) {
                (Some("mesh"), None) => None,
                (Some("supervisor"), Some(agent)) if team.member_ids.contains(agent) => Some(agent.value.clone()),
                _ => return Err(Error::InvalidInput),
            };
            self.routes
                .set(RouteCommand {
                    project: self.project.value.clone(),
                    team: id.to_owned(),
                    actor: caller.principal().id().as_str().to_owned(),
                    expected_revision: change.expected_revision.ok_or(Error::InvalidInput)?,
                    request_id: change
                        .request_id
                        .filter(|id| super::opaque(id))
                        .ok_or(Error::InvalidInput)?,
                    supervisor,
                })
                .await
                .map_err(failure)?
        } else {
            self.routes.read(&self.project.value, id).await.map_err(failure)?
        };
        self.admin(caller, scope).await?;
        let mode = Some(
            if state.supervisor.is_some() {
                "supervisor"
            } else {
                "mesh"
            }
            .to_owned(),
        );
        let revision = Some(state.revision);
        let supervisor_agent_id = state.supervisor.map(|value| AgentId { value }).into();
        if write {
            Ok(SetDirectRoutesResponse {
                revision,
                mode,
                supervisor_agent_id,
            }
            .encode_to_vec())
        } else {
            Ok(GetDirectRoutesResponse {
                revision,
                mode,
                supervisor_agent_id,
            }
            .encode_to_vec())
        }
    }
}
