//! Placing context notes onto the messages a provider is shown.

use crate::chat::Message;
use crate::context_note::{ContextNoteKind, escape_context_tags};

/// Projects typed notes onto qualifying tool or ordinary-user carriers.
/// Returns the current user's index after internal notes have been removed.
#[must_use]
pub fn project_context_notes(messages: &[Message], current_user: usize) -> (Vec<Message>, usize) {
    let (messages, index, _) = project_with_statuses(messages, current_user);
    (messages, index)
}

/// Source-free status notes indexed in the conversation after system messages
/// are partitioned out. An imported transcript has no such provenance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectedStatuses(std::collections::BTreeMap<usize, crate::context_note::ContextNote>);

impl ProjectedStatuses {
    /// Reattach source information for a hook which edits the request. A
    /// textual copy without the original position is still a user message.
    #[must_use]
    pub fn restore<'a>(&self, messages: &'a [Message]) -> std::borrow::Cow<'a, [Message]> {
        if self.0.is_empty() {
            return std::borrow::Cow::Borrowed(messages);
        }
        let mut restored = messages.to_vec();
        for (index, message) in restored
            .iter_mut()
            .filter(|m| !matches!(m, Message::System { .. }))
            .enumerate()
        {
            if let Message::User { content, images } = message
                && images.is_empty()
                && let Some(note) = self.0.get(&index)
                && note.render() == *content
            {
                *message = Message::ContextNote { note: note.clone() };
            }
        }
        std::borrow::Cow::Owned(restored)
    }

    /// Project only typed status records on an otherwise projected request.
    /// The hook must validate imported records before adding its own notes.
    #[must_use]
    pub fn project_statuses(messages: &mut [Message]) -> Self {
        let mut statuses = Self::default();
        for (index, message) in messages
            .iter_mut()
            .filter(|m| !matches!(m, Message::System { .. }))
            .enumerate()
        {
            if let Message::ContextNote { note } = message
                && matches!(note.kind, ContextNoteKind::StepStatus | ContextNoteKind::AnswerStatus)
                && note.sources.is_empty()
            {
                statuses.0.insert(index, note.clone());
                *message = Message::user(note.render());
            }
        }
        statuses
    }

    /// Return only runtime-authored text, never text parsed from a carrier.
    #[must_use]
    pub fn text_at(&self, index: usize, carrier: &str) -> Option<&str> {
        let note = self.0.get(&index)?;
        (note.render() == carrier).then_some(note.text.as_str())
    }
}

/// Project notes while retaining the origin of each standalone status.
#[must_use]
pub fn project_with_statuses(messages: &[Message], current_user: usize) -> (Vec<Message>, usize, ProjectedStatuses) {
    let mut projected = Vec::new();
    let mut origins = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if matches!(message, Message::ContextNote { .. } | Message::ContextSnapshot { .. }) {
            continue;
        }
        let mut message = message.clone();
        if let Message::ToolResult { content, .. } = &mut message {
            *content = escape_context_tags(content);
        }
        projected.push(message);
        origins.push(index);
    }
    for (index, message) in messages.iter().enumerate() {
        let Message::ContextNote { note } = message else {
            continue;
        };
        if matches!(note.kind, ContextNoteKind::StepStatus | ContextNoteKind::AnswerStatus) {
            let position = origins.partition_point(|origin| *origin < index);
            projected.insert(position, Message::user(note.render()));
            origins.insert(position, index);
            continue;
        }
        let boundary = messages[..index]
            .iter()
            .rposition(|item| matches!(item, Message::Assistant { .. }));
        let end = messages[index + 1..]
            .iter()
            .position(|item| matches!(item, Message::Assistant { .. } | Message::User { .. }))
            .map_or(messages.len(), |offset| index + 1 + offset);
        let user_boundary = messages[..index]
            .iter()
            .rposition(|item| matches!(item, Message::User { .. }));
        let tool = origins
            .iter()
            .enumerate()
            .rev()
            .find(|(_, origin)| {
                boundary.is_some_and(|boundary| **origin > boundary)
                    && user_boundary.is_none_or(|user| **origin > user)
                    && **origin < end
                    && matches!(messages[**origin], Message::ToolResult { .. })
            })
            .map(|(position, _)| position);
        let carrier = tool.or_else(|| {
            origins
                .iter()
                .enumerate()
                .rev()
                .find(|(_, origin)| **origin < index && matches!(messages[**origin], Message::User { .. }))
                .map(|(position, _)| position)
        });
        if let Some(carrier) = carrier {
            match &mut projected[carrier] {
                Message::ToolResult { content, .. } | Message::User { content, .. } => {
                    content.push_str("\n\n");
                    content.push_str(&note.render());
                }
                _ => unreachable!(),
            }
        } else {
            let position = origins
                .iter()
                .position(|origin| *origin > index)
                .unwrap_or(projected.len());
            projected.insert(position, Message::user(note.render()));
            origins.insert(position, index);
        }
    }
    let current = origins.iter().position(|origin| *origin == current_user).unwrap_or(0);
    let mut statuses = ProjectedStatuses::default();
    for (index, origin) in origins
        .into_iter()
        .filter(|&origin| !matches!(messages[origin], Message::System { .. }))
        .enumerate()
    {
        if let Message::ContextNote { note } = &messages[origin]
            && matches!(note.kind, ContextNoteKind::StepStatus | ContextNoteKind::AnswerStatus)
            && note.sources.is_empty()
        {
            statuses.0.insert(index, note.clone());
        }
    }
    (projected, current, statuses)
}
