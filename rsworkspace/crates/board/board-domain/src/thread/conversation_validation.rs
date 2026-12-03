use super::{ThreadError, ThreadState};
use crate::conversation::{Conversation, ConversationAction, ConversationAction::*};

impl Conversation {
    pub fn validate(&self, state: &ThreadState, action: &ConversationAction, actor: &str) -> Result<(), ThreadError> {
        let root = state.thread_id.as_deref().ok_or(ThreadError::NoThread)?;
        let target = action.message(root);
        if state.messages.get(target).is_none_or(|m| m.is_deleted()) {
            return Err(ThreadError::NoMessage);
        }
        match action {
            Lock { reason } => {
                if reason
                    .as_deref()
                    .is_some_and(|v| !matches!(v, "off-topic" | "too heated" | "resolved" | "spam"))
                {
                    return Err(ThreadError::Invalid("lock reason"));
                }
                if self.locked && self.lock_reason == *reason {
                    return Err(ThreadError::NoChange);
                }
            }
            Unlock if !self.locked => return Err(ThreadError::NoChange),
            Pin { message } => {
                if message == root {
                    return Err(ThreadError::Invalid("pin a reply comment"));
                }
                if self.pinned.contains(message) {
                    return Err(ThreadError::NoChange);
                }
            }
            Unpin { message } if !self.pinned.contains(message) => {
                return Err(ThreadError::NoChange);
            }
            AddReaction { message, content } | RemoveReaction { message, content } => {
                if !matches!(
                    content.as_str(),
                    "+1" | "-1" | "laugh" | "hooray" | "confused" | "heart" | "rocket" | "eyes"
                ) {
                    return Err(ThreadError::Invalid("reaction"));
                }
                self.check_reaction(message, content, actor, matches!(action, RemoveReaction { .. }))?;
            }
            _ => {}
        }
        Ok(())
    }
}
