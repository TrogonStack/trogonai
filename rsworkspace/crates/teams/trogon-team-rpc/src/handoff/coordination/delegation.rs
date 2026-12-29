use super::{Host, Membership, audit, now_ms};
use buffa::Message;
use trogon_team_nats::{DelegationBoundView, GrantOperatorDelegation, RevokeOperatorDelegation, TeamDelegationApi};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error};
use trogonai_proto::teams::{self as wire, GetTeamRequest};

fn bound(view: DelegationBoundView) -> wire::DelegationBound {
    wire::DelegationBound {
        roles: view.roles,
        capabilities: view.capabilities,
        claim_capacity: Some(view.claim_capacity),
        expires_at_ms: Some(view.expires_at),
    }
}

enum Command {
    Read,
    Grant(wire::GrantDelegationRequest),
    Reduce(wire::ReduceDelegationRequest),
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
        "GetDelegation" => {
            let request = wire::GetDelegationRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Read)
        }
        "GrantDelegation" => {
            let request = wire::GrantDelegationRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Grant(request))
        }
        "ReduceDelegation" => {
            let request = wire::ReduceDelegationRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Reduce(request))
        }
        "RevokeDelegation" => {
            let request = wire::RevokeDelegationRequest::decode_from_slice(body).map_err(invalid)?;
            target!(request, Command::Revoke(positive(request.expected_revision)?))
        }
        _ => return Err(Error::NotFound),
    })
}

impl Host {
    pub(crate) async fn person_delegation(
        &self,
        service: &Membership,
        caller: &TeamCaller,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let owner = self.coordination.as_ref().ok_or(Error::NotFound)?;
        if !owner.manages_roles || !owner.roles.role_policy_enabled() {
            return Err(Error::NotFound);
        }
        let api = TeamDelegationApi::new(&owner.roles, &self.administrators);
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
        let _guard = match command {
            Command::Read => None,
            _ => Some(owner.admission.lock().await),
        };
        let actor = caller.principal();
        let headers = audit(actor.kind(), actor.id().as_str())?;
        let reply = match command {
            Command::Read => {
                let observed_at = now_ms()?;
                let view = api.get(caller, team, &agent, pin, observed_at).await?;
                wire::GetDelegationResponse {
                    policy_revision: Some(view.policy_revision),
                    ceiling: view.ceiling.map(bound).into(),
                    grant: view.grant.map(bound).into(),
                    closed: Some(view.closed),
                    can_modify_grant: Some(view.can_modify_grant),
                    observed_at_ms: Some(view.observed_at),
                }
                .encode_to_vec()
            }
            Command::Grant(request) => {
                let expires_at = positive(request.expires_at_ms)?;
                let now = now_ms()?;
                if expires_at <= now {
                    return Err(Error::InvalidInput);
                }
                let view = api
                    .grant(
                        caller,
                        &GrantOperatorDelegation {
                            team_id: team.into(),
                            agent_id: agent,
                            agent_revision: pin,
                            expected_revision: positive(request.expected_revision)?,
                            roles: request.roles,
                            capabilities: request.capabilities,
                            claim_capacity: request.claim_capacity.ok_or(Error::InvalidInput)?,
                            expires_at,
                        },
                        now,
                        headers,
                    )
                    .await?;
                wire::GrantDelegationResponse {
                    policy_revision: Some(view.policy_revision),
                    grant: view.grant.map(bound).into(),
                }
                .encode_to_vec()
            }
            Command::Reduce(request) => {
                let expires_at = positive(request.expires_at_ms)?;
                let now = now_ms()?;
                if expires_at <= now {
                    return Err(Error::InvalidInput);
                }
                let view = api
                    .reduce(
                        caller,
                        &GrantOperatorDelegation {
                            team_id: team.into(),
                            agent_id: agent,
                            agent_revision: pin,
                            expected_revision: positive(request.expected_revision)?,
                            roles: request.roles,
                            capabilities: request.capabilities,
                            claim_capacity: request.claim_capacity.ok_or(Error::InvalidInput)?,
                            expires_at,
                        },
                        now,
                        headers,
                    )
                    .await?;
                wire::ReduceDelegationResponse {
                    policy_revision: Some(view.policy_revision),
                    grant: view.grant.map(bound).into(),
                }
                .encode_to_vec()
            }
            Command::Revoke(expected_revision) => {
                let view = api
                    .revoke(
                        caller,
                        &RevokeOperatorDelegation {
                            team_id: team.into(),
                            agent_id: agent,
                            agent_revision: pin,
                            expected_revision,
                        },
                        now_ms()?,
                        headers,
                    )
                    .await?;
                wire::RevokeDelegationResponse {
                    policy_revision: Some(view.policy_revision),
                    grant: view.grant.map(bound).into(),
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
