use std::cmp::Reverse;

use trogon_team_nats::{ControlCommand, ControlError};
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::{
    convert::datetime_from_timestamp,
    peers::v1alpha1::{OutboxEntry, PreparationOutcome},
    teams::{
        ControlHandoffRequest, ControlHandoffResponse, GetActivityResponse, GetHandoffHistoryResponse, HandoffActivity,
        HandoffDecision, HandoffWorkRequest, TeamScope,
    },
};

use super::{
    Host,
    constants::ACTIVITY_LIMIT,
    directory::{Directory, Member},
};

fn status(target: &Member, id: &str) -> &'static str {
    let state = target.history.state();
    let receipt = state.dispositions.iter().find(|r| r.message_id.as_deref() == Some(id));
    if let Some(r) = receipt {
        return match r.outcome.and_then(|o| o.as_known()) {
            Some(PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                if state
                    .batches
                    .iter()
                    .any(|b| b.batch_id == r.batch_id && b.acknowledged_at.is_set())
                {
                    "acknowledged"
                } else {
                    "prepared"
                }
            }
            Some(PreparationOutcome::PREPARATION_OUTCOME_EXPIRED) => "expired",
            Some(PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => "cancelled",
            _ => "unavailable",
        };
    }
    if state.inbox.iter().any(|e| e.message.message_id.as_deref() == Some(id)) {
        "queued"
    } else {
        "accepted"
    }
}

fn activity(sender: &Member, recipient: &Member, entry: &OutboxEntry) -> Result<HandoffActivity, Error> {
    let message = entry.message.as_option().ok_or(Error::InvalidHistory)?;
    let id = message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
    let accepted = datetime_from_timestamp(message.accepted_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    Ok(HandoffActivity {
        handoff_id: Some(id.to_owned()),
        sender_agent_id: Some(sender.binding.agent.clone()),
        recipient_agent_id: Some(recipient.binding.agent.clone()),
        status: Some(status(recipient, id).into()),
        reply_to: message.reply_to_message_id.clone(),
        timestamp_ms: Some(accepted.timestamp_millis()),
        revision: Some(1),
        requested_work: entry
            .private_role
            .as_option()
            .map(|role| {
                buffa::MessageField::some(HandoffWorkRequest {
                    role_id: role.role_id.clone(),
                    budget: role.budget,
                    required_capabilities: role.required_capabilities.clone(),
                })
            })
            .unwrap_or_default(),
    })
}

impl Host {
    async fn entries(&self, team: &str, selected: Option<&str>) -> Result<Vec<HandoffActivity>, Error> {
        let directory = self.directory(Some(team)).await?;
        self.directory_entries(team, selected, &directory).await
    }

    async fn directory_entries(
        &self,
        team: &str,
        selected: Option<&str>,
        directory: &Directory,
    ) -> Result<Vec<HandoffActivity>, Error> {
        let mut entries = Vec::new();
        for sender in &directory.0 {
            for entry in &sender.history.state().outbox {
                if selected.is_some() && entry.message.message_id.as_deref() != selected {
                    continue;
                }
                let id = entry
                    .message
                    .recipient_peer_id
                    .as_deref()
                    .ok_or(Error::InvalidHistory)?;
                let Some(recipient) = directory.target(id) else {
                    continue;
                };
                if recipient.binding.collaboration != sender.binding.collaboration {
                    return Err(Error::InvalidHistory);
                }
                entries.push(activity(sender, recipient, entry)?);
            }
        }
        entries.sort_by_key(|e| Reverse((e.timestamp_ms, e.handoff_id.clone())));
        entries.truncate(ACTIVITY_LIMIT);
        for entry in &mut entries {
            let id = entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
            let control = self
                .controls
                .read(&self.project.value, team, id)
                .await
                .map_err(|_| Error::Unavailable)?;
            entry.revision = Some(control.revision);
            if control.status != "active" {
                entry.status = Some(control.status);
            }
        }
        Ok(entries)
    }

    pub(crate) async fn activity(&self, caller: &TeamCaller, scope: &TeamScope) -> Result<GetActivityResponse, Error> {
        // Even the participants in a direct exchange are private operational metadata.
        self.admin(caller, scope).await?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let directory = self.directory(Some(team)).await?;
        let entries = self.directory_entries(team, None, &directory).await?;
        self.admin(caller, scope).await?;
        let now = chrono::Utc::now().timestamp_millis();
        let mut agents = directory
            .0
            .iter()
            .map(|member| super::presence::observe(member, now))
            .collect::<Result<Vec<_>, _>>()?;
        agents.sort_by(|a, b| (&a.agent_id, a.agent_revision).cmp(&(&b.agent_id, b.agent_revision)));
        Ok(GetActivityResponse {
            agents,
            entries,
            can_control: Some(true),
            can_manage_work: Some(self.work_enabled()),
            can_manage_roles: Some(self.manages_roles()),
        })
    }

    pub(crate) async fn history(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        handoff_id: Option<&str>,
        before_revision: Option<u64>,
    ) -> Result<GetHandoffHistoryResponse, Error> {
        self.admin(caller, scope).await?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let id = handoff_id
            .filter(|value| super::opaque(value))
            .ok_or(Error::InvalidInput)?;
        if before_revision == Some(0) {
            return Err(Error::InvalidInput);
        }
        // A control stream is not proof that both participants are still visible in this Team.
        if self.entries(team, Some(id)).await?.len() != 1 {
            return Err(Error::NotFound);
        }
        let page = self
            .controls
            .history(&self.project.value, team, id, before_revision)
            .await
            .map_err(|_| Error::Unavailable)?;
        self.admin(caller, scope).await?;
        Ok(GetHandoffHistoryResponse {
            decisions: page
                .decisions
                .into_iter()
                .map(|decision| HandoffDecision {
                    revision: Some(decision.revision),
                    action: Some(decision.action),
                    actor_id: Some(decision.actor_id),
                    reason: Some(decision.reason),
                    timestamp_ms: Some(decision.timestamp_ms),
                })
                .collect(),
            next_before_revision: Some(page.next_before_revision),
        })
    }

    pub(crate) async fn control(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        request: ControlHandoffRequest,
    ) -> Result<ControlHandoffResponse, Error> {
        self.admin(caller, scope).await?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let id = request.handoff_id.ok_or(Error::InvalidInput)?;
        let _gate = self.preparation.write().await;
        let mut entries = self.entries(team, Some(&id)).await?;
        if entries.len() != 1 {
            return Err(Error::NotFound);
        }
        let mut entry = entries.pop().ok_or(Error::NotFound)?;
        if !matches!(
            entry.status.as_deref(),
            Some("accepted" | "queued" | "paused" | "cancelled")
        ) {
            return Err(Error::Conflict);
        }
        let command = ControlCommand {
            actor: caller.principal().id().as_str().to_owned(),
            expected_revision: request.expected_revision.ok_or(Error::InvalidInput)?,
            request_id: request.request_id.ok_or(Error::InvalidInput)?,
            action: request.action.ok_or(Error::InvalidInput)?,
            reason: request.reason.ok_or(Error::InvalidInput)?,
        };
        self.admin(caller, scope).await?;
        let state = self
            .controls
            .decide(&self.project.value, team, &id, command)
            .await
            .map_err(|error| match error {
                ControlError::Conflict => Error::Conflict,
                ControlError::Invalid => Error::InvalidInput,
                _ => Error::Unavailable,
            })?;
        entry.revision = Some(state.revision);
        if state.status == "active" {
            // Resume restores the actual delivery stage rather than inventing an activity status.
            entry = self.entries(team, Some(&id)).await?.pop().ok_or(Error::NotFound)?;
        } else {
            entry.status = Some(state.status);
        }
        Ok(ControlHandoffResponse { entry: entry.into() })
    }
}
