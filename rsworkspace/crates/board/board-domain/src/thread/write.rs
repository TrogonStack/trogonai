use super::{
    ChannelPath, Content, ConversationActionCase, Labels, TaskCommand, TaskError, ThreadAction, ThreadCommand,
    ThreadError, ThreadWrite, validate_connector_source_context, validate_content, validate_label,
};
use std::collections::BTreeSet;

impl<'a> ThreadWrite<'a> {
    pub fn new(command: &'a ThreadCommand, live_run_details: bool) -> Result<Self, ThreadError> {
        if command.actor.trim().is_empty() {
            return Err(ThreadError::Invalid("actor"));
        }
        if command.thread_id.trim().is_empty() {
            return Err(ThreadError::Invalid("thread id"));
        }
        if command
            .idempotency_key
            .as_deref()
            .is_some_and(|key| key.trim().is_empty())
        {
            return Err(ThreadError::Invalid("idempotency key"));
        }
        let action = match &command.action {
            ThreadAction::ImportConnectorChange {
                action, source_context, ..
            } => {
                if command.idempotency_key.is_some()
                    || !matches!(
                        action.as_ref(),
                        ThreadAction::Edit { .. }
                            | ThreadAction::EditTaskRoot { .. }
                            | ThreadAction::Delete { .. }
                            | ThreadAction::React { .. }
                            | ThreadAction::VercelLabels { .. }
                            | ThreadAction::ConnectorLinks { .. }
                    )
                {
                    return Err(ThreadError::Invalid("connector change"));
                }
                if let Some(context) = source_context {
                    validate_connector_source_context(context)?;
                }
                action.as_ref()
            }
            action => action,
        };
        check_action(command, action)?;
        let fingerprint = command
            .idempotency_key
            .as_ref()
            .map(|_| command.fingerprint())
            .transpose()?;
        Ok(Self {
            command,
            action,
            live_run_details,
            fingerprint,
        })
    }

    pub fn creates_root(&self) -> bool {
        matches!(
            self.action,
            ThreadAction::Post { .. }
                | ThreadAction::PostWithSync { .. }
                | ThreadAction::ImportSlackRoot { .. }
                | ThreadAction::ImportConnectorRoot { .. }
                | ThreadAction::CreateTask { .. }
                | ThreadAction::StartVercelTask { root: Some(_), .. }
        )
    }

    pub fn command(&self) -> &'a ThreadCommand {
        self.command
    }

    pub fn fingerprint(&self) -> Result<[u8; 32], ThreadError> {
        self.fingerprint.map_or_else(|| self.command.fingerprint(), Ok)
    }
}

fn check_channel(path: &str) -> Result<(), ThreadError> {
    path.parse::<ChannelPath>()
        .map(|_| ())
        .map_err(|_| ThreadError::Invalid("channel path"))
}

fn check_message(content: &Content, labels: &Labels) -> Result<(), ThreadError> {
    validate_content(content)?;
    for key in labels.keys() {
        validate_label(key)?;
    }
    Ok(())
}

fn check_action(command: &ThreadCommand, action: &ThreadAction) -> Result<(), ThreadError> {
    match action {
        ThreadAction::Post {
            channel,
            content,
            labels,
        }
        | ThreadAction::PostWithSync {
            channel,
            content,
            labels,
            ..
        }
        | ThreadAction::ImportConnectorRoot {
            channel,
            content,
            labels,
            ..
        }
        | ThreadAction::CreateTask {
            channel,
            content,
            labels,
            ..
        } => {
            check_channel(channel)?;
            check_message(content, labels)?;
            if let ThreadAction::CreateTask { needs, assignee, .. } = action {
                if needs.contains(&command.thread_id) {
                    return Err(ThreadError::Invalid("self-dependency"));
                }
                if assignee.as_deref().is_some_and(|name| name.trim().is_empty()) {
                    return Err(TaskError::InvalidActor.into());
                }
            }
        }
        ThreadAction::StartVercelTask { root, start } => {
            if let Some(root) = root {
                check_channel(&root.channel)?;
                check_message(&root.content, &root.labels)?;
            }
            if start.needs.contains(&command.thread_id) || !start.completed.is_subset(&start.needs) {
                return Err(TaskError::InvalidDependencies.into());
            }
        }
        ThreadAction::ImportSlackRoot { channel, content, .. } => {
            check_channel(channel)?;
            validate_content(content)?;
        }
        ThreadAction::Reply {
            id, content, labels, ..
        }
        | ThreadAction::ImportConnectorReply {
            id, content, labels, ..
        } => {
            if id.is_empty() {
                return Err(ThreadError::Invalid("message id"));
            }
            check_message(content, labels)?;
        }
        ThreadAction::ImportSlackReply { id, content, .. } => {
            if id.is_empty() {
                return Err(ThreadError::Invalid("message id"));
            }
            validate_content(content)?;
        }
        ThreadAction::Edit { content, .. } | ThreadAction::EditTaskRoot { content, .. } => {
            if let ThreadAction::EditTaskRoot { id, .. } = action
                && id != &command.thread_id
            {
                return Err(ThreadError::Invalid("task root"));
            }
            validate_content(content)?;
        }
        ThreadAction::CloseGraphEffect { proposal }
            if proposal.is_empty()
                || command
                    .idempotency_key
                    .as_deref()
                    .and_then(|key| key.strip_prefix("board.graph.close."))
                    != Some(proposal.as_str()) =>
        {
            return Err(ThreadError::Invalid("graph fence"));
        }
        ThreadAction::CloseClaimAttempt { request, attempt, .. }
            if command.idempotency_key.as_deref() != Some(request.as_str()) || *attempt == 0 =>
        {
            return Err(ThreadError::Invalid("claim fence"));
        }
        ThreadAction::RecordConnectorDelivery { delivery, .. }
            if !command.actor_is_workload
                || command.actor != delivery.owner().value.replace('%', "%25").replace('+', "%2B") =>
        {
            return Err(ThreadError::Invalid("connector receipt owner"));
        }
        ThreadAction::HandoffTask { assignee } if assignee.trim().is_empty() => {
            return Err(ThreadError::Invalid("workload assignee"));
        }
        ThreadAction::Task {
            command: TaskCommand::CompleteWithReply { id, markdown, .. },
            ..
        } => {
            if markdown.trim().is_empty() {
                return Err(ThreadError::Invalid("empty task reply"));
            }
            if id.is_empty() {
                return Err(ThreadError::Invalid("message id"));
            }
        }
        ThreadAction::Labels { changes, .. } => {
            if changes.is_empty() {
                return Err(ThreadError::Invalid("empty label changes"));
            }
            let mut touched = BTreeSet::new();
            for change in changes {
                validate_label(&change.key)?;
                if !touched.insert(&change.key) {
                    return Err(ThreadError::Invalid("duplicate label key"));
                }
            }
        }
        ThreadAction::VercelLabels { changes, .. } => {
            for key in changes.keys() {
                validate_label(key)?;
            }
        }
        ThreadAction::Collaborate(action) => match action.action.as_ref() {
            Some(ConversationActionCase::Lock(lock))
                if lock
                    .reason
                    .as_deref()
                    .is_some_and(|v| !matches!(v, "off-topic" | "too heated" | "resolved" | "spam")) =>
            {
                return Err(ThreadError::Invalid("lock reason"));
            }
            Some(ConversationActionCase::Pin(pin)) if pin.message == command.thread_id => {
                return Err(ThreadError::Invalid("pin a reply comment"));
            }
            Some(ConversationActionCase::AddReaction(reaction)) => check_reaction(&reaction.content)?,
            Some(ConversationActionCase::RemoveReaction(reaction)) => check_reaction(&reaction.content)?,
            _ => {}
        },
        _ => {}
    }
    Ok(())
}

fn check_reaction(content: &str) -> Result<(), ThreadError> {
    if !matches!(
        content,
        "+1" | "-1" | "laugh" | "hooray" | "confused" | "heart" | "rocket" | "eyes"
    ) {
        return Err(ThreadError::Invalid("reaction"));
    }
    Ok(())
}
