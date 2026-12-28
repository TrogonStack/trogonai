mod forwards;

use std::cmp::Reverse;

use trogon_team_nats::{ControlCommand, ControlError};
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::{
    convert::datetime_from_timestamp,
    peers::v1alpha1::{OutboxEntry, PrivateWorkStatus},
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

fn activity(sender: &Member, recipient: &Member, entry: &OutboxEntry) -> Result<HandoffActivity, Error> {
    let message = entry.message.as_option().ok_or(Error::InvalidHistory)?;
    let id = message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
    let accepted = datetime_from_timestamp(message.accepted_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    Ok(HandoffActivity {
        handoff_id: Some(id.to_owned()),
        sender_agent_id: Some(sender.binding.agent.clone()),
        recipient_agent_id: Some(recipient.binding.agent.clone()),
        status: Some(recipient.delivery_status(id).into()),
        reply_to: message.reply_to_message_id.clone(),
        forwarded_from: None,
        reserved_turns: Some(recipient.history.state().turn_attempts(id)),
        turn_limit: Some(trogon_peer::MANAGED_TURN_LIMIT),
        timestamp_ms: Some(accepted.timestamp_millis()),
        revision: Some(1),
        automatic_task_id: None,
        automatic_work_status: None,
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
                entries.push(forwards::Row {
                    entry: activity(sender, recipient, entry)?,
                    sender,
                    recipient,
                    outbox: entry,
                    evidence: None,
                });
            }
        }
        entries.sort_by_key(|row| Reverse((row.entry.timestamp_ms, row.entry.handoff_id.clone())));
        entries.truncate(ACTIVITY_LIMIT);
        for row in &mut entries {
            let entry = &mut row.entry;
            let id = entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
            let control = self
                .controls
                .read(&self.project.value, team, id)
                .await
                .map_err(|_| Error::Unavailable)?;
            // Enrich only the bounded signed activity page. History and
            // intervention must remain usable during a Work store outage.
            if selected.is_none()
                && entry.requested_work.is_set()
                && let Some(task) = self.automatic_task(row.recipient, id).await?
            {
                entry.automatic_task_id = Some(task.id);
                row.evidence = task.reply_evidence;
                entry.automatic_work_status = Some(
                    match task.status {
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED => "offered",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED => "claimed",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED => "lease_expired",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED => "completed",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED => "cancelled",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED => "retries_exhausted",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED => "delivery_failed",
                        PrivateWorkStatus::PRIVATE_WORK_STATUS_UNSPECIFIED => return Err(Error::InvalidHistory),
                    }
                    .into(),
                );
            }
            // Keep the application acknowledgment authoritative. A final
            // reserved attempt may still be running or awaiting its receipt.
            if entry.status.as_deref() == Some("prepared")
                && entry.reserved_turns == Some(trogon_peer::MANAGED_TURN_LIMIT)
            {
                entry.status = Some("turns_exhausted".into());
            }
            entry.revision = Some(control.revision);
            if control.status != "active" {
                entry.status = Some(control.status);
            }
        }
        if selected.is_none() {
            forwards::link(&mut entries, directory);
        }
        Ok(entries.into_iter().map(|row| row.entry).collect())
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
            Some("accepted" | "queued" | "paused" | "awaiting_review" | "cancelled")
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
            // Resume and approval restore the actual delivery stage.
            entry = self.entries(team, Some(&id)).await?.pop().ok_or(Error::NotFound)?;
        } else {
            entry.status = Some(state.status);
        }
        Ok(ControlHandoffResponse { entry: entry.into() })
    }
}
