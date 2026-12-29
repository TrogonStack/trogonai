//! A retirement and its audit record are one append on the recipient.
//! Never acknowledge a batch on behalf of an application.

use trogon_decider_runtime::{CommandError, CommandExecution, PrincipalKind};
use trogon_peer::RetireBatch;
use trogon_team_nats::ControlDecision;
use trogonai_proto::{
    convert::timestamp_from_datetime,
    peers::v1alpha1::{AttachmentStatus, PeerBatchRetired},
};

use super::{
    ControlError, ControlHandoffRequest, Directory, Error, HandoffActivity, Host, Member, OutboxEntry, TeamCaller,
    TeamScope, datetime_from_timestamp,
};

pub(in crate::handoff) fn participants<'a>(
    directory: &'a Directory,
    id: &str,
) -> Result<(&'a Member, &'a Member), Error> {
    let mut matches = directory
        .0
        .iter()
        .flat_map(|sender| &sender.history.state().outbox)
        .filter(|entry| entry.message.message_id.as_deref() == Some(id));
    let entry = matches.next().ok_or(Error::NotFound)?;
    if matches.next().is_some() {
        return Err(Error::InvalidHistory);
    }
    let sender = entry.message.sender_peer_id.as_deref().ok_or(Error::InvalidHistory)?;
    let recipient = entry
        .message
        .recipient_peer_id
        .as_deref()
        .ok_or(Error::InvalidHistory)?;
    Ok((
        directory.target(sender).ok_or(Error::NotFound)?,
        directory.target(recipient).ok_or(Error::NotFound)?,
    ))
}

pub(super) fn candidate(recipient: &Member, entry: &OutboxEntry, id: &str) -> bool {
    !entry.private_role.is_set()
        && entry.message.reply_to_message_id.is_none()
        && detached(recipient)
        && unresolved(recipient, entry, id)
}

pub(super) fn detached(recipient: &Member) -> bool {
    recipient.history.state().attachment.status.and_then(|s| s.as_known())
        == Some(AttachmentStatus::ATTACHMENT_STATUS_DETACHED)
}

pub(super) fn unresolved(recipient: &Member, entry: &OutboxEntry, id: &str) -> bool {
    let state = recipient.history.state();
    let key = format!("managed-reply-{id}");
    state.inbox.iter().any(|item| item.message == entry.message)
        && state
            .batches
            .iter()
            .any(|batch| state.batch_pending(batch) && batch.message_ids == [id])
        && !state.outbox.iter().any(|reply| {
            reply.idempotency_key.as_deref() == Some(key.as_str())
                || reply.message.reply_to_message_id.as_deref() == Some(id)
        })
}

pub(super) fn decision(event: &PeerBatchRetired) -> Result<ControlDecision, Error> {
    let at = datetime_from_timestamp(event.retired_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    Ok(ControlDecision {
        revision: event.revision.ok_or(Error::InvalidHistory)?,
        action: "retire".into(),
        actor_id: event.actor_id.clone().ok_or(Error::InvalidHistory)?,
        reason: event.reason.clone().ok_or(Error::InvalidHistory)?,
        timestamp_ms: at.timestamp_millis().try_into().map_err(|_| Error::InvalidHistory)?,
    })
}

impl Host {
    // The caller holds the exclusive preparation lock through control validation,
    // reauthorization and the conditional write. The recipient Decider checks
    // the attachment, reservations and absence of a committed reply again.
    pub(super) async fn retire(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        participants: (&Member, &Member),
        entry: &mut HandoffActivity,
        request: ControlHandoffRequest,
    ) -> Result<(), Error> {
        if caller.principal().kind() != PrincipalKind::Person {
            return Err(Error::Denied);
        }
        let (sender, recipient) = participants;
        let actor = caller.principal().id().as_str();
        let id = entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
        let expected = request.expected_revision.ok_or(Error::InvalidInput)?;
        let revision = expected.checked_add(1).ok_or(Error::InvalidInput)?;
        let key = request
            .request_id
            .filter(|v| !v.trim().is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
            .ok_or(Error::InvalidInput)?;
        let reason = request
            .reason
            .filter(|v| !v.trim().is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control))
            .ok_or(Error::InvalidInput)?;
        // A Work scan can outlive an Agent revision or a Session grant.
        for member in [sender, recipient] {
            if self.binding(member.binding.identity.owner()).await? != member.binding {
                return Err(Error::Denied);
            }
        }
        let state = recipient.history.state();
        if let Some(prior) = state.retirement(id) {
            self.admin(caller, scope).await?;
            if prior.actor_id.as_deref() == Some(actor)
                && prior.revision == Some(revision)
                && prior.request_id.as_deref() == Some(&key)
                && prior.reason.as_deref() == Some(&reason)
            {
                return Ok(());
            }
            return Err(Error::Conflict);
        }
        if entry.status.as_deref() != Some("retirement_ready") || entry.revision != Some(expected) {
            return Err(Error::Conflict);
        }
        self.controls
            .check_retirement(&self.project.value, &recipient.binding.team, id, expected, &key)
            .await
            .map_err(|error| match error {
                ControlError::Conflict => Error::Conflict,
                ControlError::Invalid => Error::InvalidInput,
                ControlError::Unavailable => Error::Unavailable,
            })?;
        let batch = state
            .batches
            .iter()
            .find(|batch| state.batch_pending(batch) && batch.message_ids == [id])
            .ok_or(Error::Conflict)?;
        self.admin(caller, scope).await?;
        let event = PeerBatchRetired {
            batch_id: batch.batch_id.clone(),
            message_id: Some(id.into()),
            actor_id: Some(actor.into()),
            request_id: Some(key),
            reason: Some(reason),
            revision: Some(revision),
            retired_at: timestamp_from_datetime(&chrono::Utc::now()).into(),
        };
        let command = RetireBatch::new(recipient.id().clone(), event);
        CommandExecution::new(&self.store, &command)
            .with_principal(caller.principal().clone())
            .with_replay_and_append_limit(trogon_peer_service::PEER_REPLAY_LIMIT)
            .execute()
            .await
            .map_err(|error| match error {
                CommandError::ReplayLimitExceeded(_) => Error::HistoryLimit,
                CommandError::Decide(_) | CommandError::PreconditionConflict(_) => Error::Conflict,
                _ => Error::Unavailable,
            })?;
        entry.revision = Some(revision);
        entry.status = Some("retired".into());
        Ok(())
    }
}
