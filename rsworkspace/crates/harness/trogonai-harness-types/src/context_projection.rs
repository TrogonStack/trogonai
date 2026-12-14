//! Placing context notes onto the messages a provider is shown.

use crate::chat::Message;
use crate::context_note::{ContextNoteKind, escape_context_tags};

/// Projects typed notes onto qualifying tool or ordinary-user carriers.
/// Returns the current user's index after internal notes have been removed.
#[must_use]
pub fn project_context_notes(messages: &[Message], current_user: usize) -> (Vec<Message>, usize) {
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
    (projected, current)
}
