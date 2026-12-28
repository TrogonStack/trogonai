use super::{Host, Membership, now_ms};
use buffa::Message;
use trogon_team_nats::{ReduceRoleGrant, RevokeRoleGrant, RoleGrantView};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error};
use trogonai_proto::teams::{self as wire, GetTeamRequest};

fn grant(view: RoleGrantView) -> wire::RoleGrantView {
    wire::RoleGrantView {
        agent_id: wire::AgentId { value: view.agent_id }.into(),
        agent_revision: Some(view.agent_revision),
        revision: Some(view.revision),
        roles: view.roles,
        capabilities: view.capabilities,
        claim_capacity: Some(view.claim_capacity),
        expires_at_ms: Some(view.expires_at),
    }
}

enum Command {
    Read,
    Reduce(wire::ReduceRoleGrantRequest),
    Revoke(u64),
}

struct Target {
    query: GetTeamRequest,
    agent: String,
    pin: u64,
    command: Command,
}

fn positive(value: Option<u64>) -> Result<u64, Error> {
    value.filter(|v| *v > 0).ok_or(Error::InvalidInput)
}

macro_rules! target {
    ($request:ident, $body:expr) => {{
        Target {
            query: GetTeamRequest {
                project_id: $request.project_id.clone(),
                team_id: $request.team_id.clone(),
            },
            agent: $request
                .agent_id
                .as_option()
                .filter(|id| !id.value.is_empty())
                .ok_or(Error::InvalidInput)?
                .value
                .clone(),
            pin: positive($request.agent_revision)?,
            command: $body,
        }
    }};
}

fn parse(method: &str, body: &[u8]) -> Result<Target, Error> {
    let invalid = |_| Error::InvalidInput;
    Ok(match method {
        "GetRoleGrant" => {
            let request = wire::GetRoleGrantRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Read)
        }
        "ReduceRoleGrant" => {
            let request = wire::ReduceRoleGrantRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Reduce(request))
        }
        "RevokeRoleGrant" => {
            let request = wire::RevokeRoleGrantRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Revoke(positive(request.expected_revision)?))
        }
        _ => return Err(Error::NotFound),
    })
}

impl Host {
    pub(crate) async fn person_role(
        &self,
        service: &Membership,
        caller: &TeamCaller,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        if !owner.manages_roles {
            return Err(Error::NotFound);
        }
        let api = trogon_team_nats::TeamRoleGrantApi::new(&owner.roles, &self.administrators);
        let Target {
            query,
            agent,
            pin,
            command,
        } = parse(method, body)?;
        if query.project_id.as_option() != Some(&self.project) {
            return Err(Error::Denied);
        }
        let roster = service.get_team(caller, query).await?.team;
        let scope = roster.scope.as_option().ok_or(Error::InvalidHistory)?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidHistory)?;
        self.administrators
            .authorize(caller.principal(), scope, TeamOperation::ManageRoles)
            .await?;
        // Serialize administrative changes with the single host's claim and renewal checks.
        let _guard = match command {
            Command::Read => None,
            _ => Some(owner.admission.lock().await),
        };
        let reply = match command {
            Command::Read => {
                let view = api.get(caller, team, &agent, pin).await?;
                let observed_at = now_ms()?;
                if view.expires_at <= observed_at {
                    return Err(Error::NotFound);
                }
                self.administrators
                    .authorize(caller.principal(), scope, TeamOperation::ManageWork)
                    .await?;
                let assignment = owner.roles.resolve(team, &agent, observed_at).await?;
                if assignment.agent_revision != pin {
                    return Err(Error::Conflict);
                }
                // The display is advisory. Never hold admission or turn an
                // incomplete Work scan into a claim of zero reservations.
                let reserved = if let Ok(_observation) = owner.reservation_observation.try_lock() {
                    // Finish within one inspection refresh interval even on a slow store.
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        super::work::reserved_budget(&owner.tasks, &assignment, observed_at),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                } else {
                    None
                };
                let current = api.get(caller, team, &agent, pin).await?;
                if current.revision != view.revision {
                    return Err(Error::Conflict);
                }
                if current.expires_at <= now_ms()? {
                    return Err(Error::NotFound);
                }
                self.administrators
                    .authorize(caller.principal(), scope, TeamOperation::ManageWork)
                    .await?;
                wire::GetRoleGrantResponse {
                    grant: grant(current).into(),
                    reserved_claim_budget: reserved,
                    reservations_observed_at_ms: reserved.map(|_| observed_at),
                }
                .encode_to_vec()
            }
            Command::Reduce(request) => {
                let expires_at = positive(request.expires_at_ms)?;
                if expires_at <= now_ms()? {
                    return Err(Error::InvalidInput);
                }
                let view = api
                    .reduce(
                        caller,
                        &ReduceRoleGrant {
                            team_id: team.into(),
                            agent_id: agent,
                            agent_revision: pin,
                            expected_revision: positive(request.expected_revision)?,
                            roles: request.roles,
                            capabilities: request.capabilities,
                            claim_capacity: request.claim_capacity.ok_or(Error::InvalidInput)?,
                            expires_at,
                        },
                    )
                    .await?;
                wire::ReduceRoleGrantResponse {
                    grant: grant(view).into(),
                }
                .encode_to_vec()
            }
            Command::Revoke(expected_revision) => {
                let revision = api
                    .revoke(
                        caller,
                        &RevokeRoleGrant {
                            team_id: team.into(),
                            agent_id: agent,
                            agent_revision: pin,
                            expected_revision,
                        },
                    )
                    .await?;
                wire::RevokeRoleGrantResponse {
                    revision: Some(revision),
                }
                .encode_to_vec()
            }
        };
        self.administrators
            .authorize(caller.principal(), scope, TeamOperation::ManageRoles)
            .await?;
        Ok(reply)
    }
}
