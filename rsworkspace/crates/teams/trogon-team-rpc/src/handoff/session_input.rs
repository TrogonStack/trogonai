//! A review choice is independent from both delivery controls and tool access.
mod detach;
mod live;
mod view;

use std::num::{NonZeroU32, NonZeroU64};

use async_nats::jetstream;
use buffa::Message;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_peer::TrustedPeerOwner;
use trogon_team::input::{
    AnswerSessionInput, AnswerSessionInputParams, InputPhase, InputState, InputStreamId, PersonId, RequestSessionInput,
    RequestSessionInputParams, UnixMillis,
};
use trogon_team_nats::{SessionInputGrants, SessionInputs};
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::teams::{
    AnswerSessionInputRequest, AnswerSessionInputResponse, GetSessionInputRequest, GetSessionInputResponse,
    RequestSessionInputRequest, RequestSessionInputResponse, TeamScope, TenantId,
};

use super::Host;
use live::{AttachmentGate, Proof, ReviewAttachment};

pub(super) struct Inputs {
    history: SessionInputs,
    grants: SessionInputGrants,
}

fn now() -> Result<UnixMillis, Error> {
    let value = chrono::Utc::now()
        .timestamp_millis()
        .try_into()
        .map_err(|_| Error::Unavailable)?;
    Ok(UnixMillis::new(value))
}

fn handoff(value: Option<&str>) -> Result<&str, Error> {
    value
        .filter(|id| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        .ok_or(Error::InvalidInput)
}

impl Host {
    pub(crate) async fn with_session_input(
        mut self,
        js: jetstream::Context,
        capacity: NonZeroU32,
    ) -> anyhow::Result<Self> {
        let tenant = TenantId {
            value: self.tenant.as_str().to_owned(),
        };
        let grants = SessionInputGrants::open(&js, tenant).await?;
        let history = SessionInputs::open(js, self.tenant.as_str(), capacity).await?;
        self.inputs = Some(Inputs { history, grants });
        Ok(self)
    }

    pub(crate) async fn worker_input(
        &self,
        owner: &TrustedPeerOwner,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let inputs = self.inputs.as_ref().ok_or(Error::NotFound)?;
        let _guard = self.preparation.read().await;
        let binding = self.binding(owner).await?;
        let invalid = |_| Error::InvalidInput;
        let (id, proof, create) = match method {
            "RequestSessionInput" => {
                let request = RequestSessionInputRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    request.handoff_id,
                    Proof::new(request.peer_id, request.connector_id, request.generation)?,
                    true,
                )
            }
            "GetSessionInput" => {
                let request = GetSessionInputRequest::decode_from_slice(body).map_err(invalid)?;
                if request.team_id.value.as_deref() != Some(&binding.team)
                    || request.project_id.as_option() != Some(&self.project)
                {
                    return Err(Error::Denied);
                }
                (
                    request.handoff_id,
                    Proof::new(request.peer_id, request.connector_id, request.generation)?,
                    false,
                )
            }
            _ => return Err(Error::Denied),
        };
        let id = handoff(id.as_deref())?;
        let verify = || async {
            let (stream, _) = self
                .open_review_stream(&binding.team, id, AttachmentGate::Worker(owner, &proof))
                .await?;
            Ok::<_, Error>(stream)
        };
        let stream = verify().await?;
        let state = if create {
            inputs.request(&stream).await?
        } else {
            inputs.history.read(&stream).await?
        };
        if verify().await? != stream {
            return Err(Error::Denied);
        }
        if let trogon_team::input::InputPhase::Answered {
            person_id, decision, ..
        } = state.phase()
            && decision.choice().is_some()
        {
            // The decision is evidence of who answered. Recheck live access
            // before releasing a trusted instruction to the connector.
            let scope = stream.scope();
            let tenant = TenantId {
                value: scope.tenant_id.clone(),
            };
            let person = TeamCaller::new(
                tenant.clone(),
                CommandPrincipal::new(
                    PrincipalKind::Person,
                    PrincipalId::new(person_id.as_str()).map_err(|_| Error::InvalidHistory)?,
                ),
            );
            self.admin(
                &person,
                &TeamScope {
                    tenant_id: tenant.into(),
                    project_id: self.project.clone().into(),
                    team_id: trogonai_proto::teams::TeamId {
                        value: Some(scope.team_id.clone()),
                    }
                    .into(),
                },
            )
            .await?;
            inputs
                .grants
                .require(&person, &scope.project_id, &scope.team_id, scope.agent_id.as_str())
                .await?;
        }
        let input = view::project(&stream, &state, now()?)?.into();
        if create {
            Ok(RequestSessionInputResponse { input }.encode_to_vec())
        } else {
            Ok(GetSessionInputResponse { input }.encode_to_vec())
        }
    }

    pub(crate) async fn person_input(&self, caller: &TeamCaller, method: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        let inputs = self.inputs.as_ref().ok_or(Error::NotFound)?;
        // Serialize a signed decision with the next turn reservation and detach.
        let _guard = self.preparation.write().await;
        let invalid = |_| Error::InvalidInput;
        let (project_id, team_id, id, answer) = match method {
            "GetSessionInput" => {
                let request = GetSessionInputRequest::decode_from_slice(body).map_err(invalid)?;
                if request.peer_id.is_some() || request.connector_id.is_some() || request.generation.is_some() {
                    return Err(Error::InvalidInput);
                }
                (request.project_id, request.team_id, request.handoff_id, None)
            }
            "AnswerSessionInput" => {
                let request = AnswerSessionInputRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    request.project_id.clone(),
                    request.team_id.clone(),
                    request.handoff_id.clone(),
                    Some(request),
                )
            }
            _ => return Err(Error::Denied),
        };
        if project_id.as_option() != Some(&self.project) || caller.tenant().value != self.tenant.as_str() {
            return Err(Error::Denied);
        }
        let scope = TeamScope {
            tenant_id: caller.tenant().clone().into(),
            project_id,
            team_id,
        };
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let id = handoff(id.as_deref())?;
        let verify = || async {
            self.admin(caller, &scope).await?;
            let gate = if answer.is_some() {
                AttachmentGate::PersonAnswer
            } else {
                AttachmentGate::PersonRead
            };
            let (stream, attachment) = self.open_review_stream(team, id, gate).await?;
            inputs
                .grants
                .require(caller, &self.project.value, team, stream.scope().agent_id.as_str())
                .await?;
            Ok::<_, Error>((stream, attachment))
        };
        let access = verify().await?;
        let (stream, attachment) = &access;
        let state = if let Some(request) = answer.as_ref() {
            if request.request_id.as_deref() != Some(stream.scope().request_id.as_str()) {
                return Err(Error::Conflict);
            }
            let command = AnswerSessionInput::new(AnswerSessionInputParams {
                stream: stream.clone(),
                expected_revision: request
                    .expected_revision
                    .and_then(NonZeroU64::new)
                    .ok_or(Error::InvalidInput)?,
                person_id: PersonId::new(caller.principal().id().as_str()).map_err(|_| Error::Denied)?,
                authorized: true,
                decision: view::decision(request.decision.as_deref())?,
                now: now()?,
            });
            inputs.history.answer(&command, caller.principal()).await?
        } else {
            let state = inputs.history.read(stream).await?;
            if matches!(attachment, ReviewAttachment::Detached)
                && !matches!(state.phase(), InputPhase::Withdrawn { .. })
            {
                return Err(Error::Denied);
            }
            state
        };
        if verify().await? != access {
            return Err(Error::Denied);
        }
        let input = view::project(stream, &state, now()?)?.into();
        if answer.is_some() {
            Ok(AnswerSessionInputResponse { input }.encode_to_vec())
        } else {
            Ok(GetSessionInputResponse { input }.encode_to_vec())
        }
    }
}

impl Inputs {
    async fn request(&self, stream: &InputStreamId) -> Result<InputState, Error> {
        let current = self.history.read(stream).await?;
        if current.revision().is_some() {
            return Ok(current);
        }
        let actor = CommandPrincipal::new(
            PrincipalKind::Agent,
            PrincipalId::new(stream.scope().agent_id.as_str()).map_err(|_| Error::Denied)?,
        );
        let at = now()?;
        let request = RequestSessionInput::new(RequestSessionInputParams {
            stream: stream.clone(),
            now: at,
            expires_at: UnixMillis::new(at.get().checked_add(30_000).ok_or(Error::Unavailable)?),
        });
        match self.history.request(&request, &actor).await {
            // A concurrent open may have won with an earlier host timestamp.
            Err(Error::Conflict) => self.history.read(stream).await,
            result => result,
        }
    }
}
