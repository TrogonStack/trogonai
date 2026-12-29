mod cycle;
mod forwards;
mod page;
pub(super) mod retirement;
mod retry;

use page::{Page, Selection};
use std::collections::BTreeSet;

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
    async fn handoff(&self, team: &str, id: &str, directory: &Directory) -> Result<HandoffActivity, Error> {
        let mut page = self.directory_entries(team, Selection::One(id), directory).await?;
        page.entries.pop().ok_or(Error::NotFound)
    }

    async fn directory_entries(
        &self,
        team: &str,
        selection: Selection<'_>,
        directory: &Directory,
    ) -> Result<Page, Error> {
        let (mut entries, next_before_handoff_id) = page::visible(directory, selection)?;
        self.enrich(team, &mut entries, matches!(selection, Selection::Page { .. }))
            .await?;
        if matches!(selection, Selection::Page { .. }) {
            forwards::link(&mut entries, directory);
        }
        Ok(Page {
            entries: entries.into_iter().map(|row| row.entry).collect(),
            next_before_handoff_id,
        })
    }

    async fn enrich(&self, team: &str, entries: &mut [forwards::Row<'_>], include_work: bool) -> Result<(), Error> {
        let mut candidates = BTreeSet::new();
        for row in entries.iter_mut() {
            let entry = &mut row.entry;
            let id = entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
            let control = self
                .controls
                .read(&self.project.value, team, id)
                .await
                .map_err(|_| Error::Unavailable)?;
            // Enrich only the bounded signed activity page. History and
            // intervention must remain usable during a Work store outage.
            if include_work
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
            entry.revision = Some(control.revision);
            if let Some(retired) = row.recipient.history.state().retirement(id) {
                if control.status != "active" || control.revision.checked_add(1) != retired.revision {
                    return Err(Error::InvalidHistory);
                }
                entry.revision = retired.revision;
            } else if entry.status.as_deref() == Some("prepared")
                && entry.reserved_turns == Some(trogon_peer::MANAGED_TURN_LIMIT)
            {
                entry.status = Some("turns_exhausted".into());
                if control.status == "active" && retirement::candidate(row.recipient, row.outbox, id) {
                    candidates.insert(id.to_owned());
                }
            }
            if control.status != "active" {
                entry.status = Some(control.status);
            } else if self.require_turn_retry_approval {
                retry::project(row, control.approved_turn);
            }
        }
        if !candidates.is_empty() {
            let ready = self.without_work_offers(team, candidates).await;
            for row in entries {
                if row.entry.handoff_id.as_ref().is_some_and(|id| ready.contains(id)) {
                    row.entry.status = Some("retirement_ready".into());
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn activity(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        before: Option<&str>,
    ) -> Result<GetActivityResponse, Error> {
        // Even the participants in a direct exchange are private operational metadata.
        self.admin(caller, scope).await?;
        let team = scope.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let directory = self.directory(Some(team)).await?;
        let Page {
            entries,
            next_before_handoff_id,
        } = self
            .directory_entries(team, Selection::Page { before }, &directory)
            .await?;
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
            next_before_handoff_id,
            can_control: Some(true),
            can_manage_work: Some(self.work_enabled()),
            can_manage_roles: Some(self.manages_roles()),
            can_manage_delegations: Some(self.manages_delegations()),
            session_input_enabled: Some(self.session_input_enabled()),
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
        let directory = self.directory(Some(team)).await?;
        self.handoff(team, id, &directory).await?;
        let mut page = self
            .controls
            .history(&self.project.value, team, id, before_revision)
            .await
            .map_err(|_| Error::Unavailable)?;
        if let Some(event) = retirement::participants(&directory, id)?
            .1
            .history
            .state()
            .retirement(id)
        {
            page = page
                .with_retirement(retirement::decision(event)?, before_revision)
                .map_err(|_| Error::InvalidHistory)?;
        }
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
        let id = request.handoff_id.clone().ok_or(Error::InvalidInput)?;
        let _gate = self.preparation.write().await;
        let directory = self.directory(Some(team)).await?;
        let mut entry = self.handoff(team, &id, &directory).await?;
        if request.action.as_deref() == Some("retire") {
            let participants = retirement::participants(&directory, &id)?;
            self.retire(caller, scope, participants, &mut entry, request).await?;
            return Ok(ControlHandoffResponse { entry: entry.into() });
        }
        if let Some(attempt) = retry::requested(&request) {
            return self.approve_retry(caller, scope, team, entry, request, attempt).await;
        }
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
            let current = self.directory(Some(team)).await?;
            entry = self.handoff(team, &id, &current).await?;
        } else {
            entry.status = Some(state.status);
        }
        Ok(ControlHandoffResponse { entry: entry.into() })
    }
}
