use crate::thread_error::ThreadError;
use ConversationAction::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationAction {
    Lock { reason: Option<String> },
    Unlock,
    Pin { message: String },
    Unpin { message: String },
    AddReaction { message: String, content: String },
    RemoveReaction { message: String, content: String },
}
impl ConversationAction {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Lock { .. } => "conversation.locked",
            Self::Unlock => "conversation.unlocked",
            Self::Pin { .. } => "comment.pinned",
            Self::Unpin { .. } => "comment.unpinned",
            Self::AddReaction { .. } => "reaction.added",
            Self::RemoveReaction { .. } => "reaction.removed",
        }
    }
    pub fn message<'a>(&'a self, root: &'a str) -> &'a str {
        match self {
            Self::Lock { .. } | Self::Unlock => root,
            Self::Pin { message }
            | Self::Unpin { message }
            | Self::AddReaction { message, .. }
            | Self::RemoveReaction { message, .. } => message,
        }
    }
    pub fn needs_management(&self) -> bool {
        matches!(
            self,
            Self::Lock { .. } | Self::Unlock | Self::Pin { .. } | Self::Unpin { .. }
        )
    }
}
pub type ReactionActors = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub locked: bool,
    pub lock_reason: Option<String>,
    pub pinned: Vec<String>,
    pub reactions: BTreeMap<String, ReactionActors>,
}
impl Conversation {
    pub fn check_reaction(&self, message: &str, content: &str, actor: &str, remove: bool) -> Result<(), ThreadError> {
        let reacted = self
            .reactions
            .get(message)
            .and_then(|entries| entries.get(content))
            .is_some_and(|actors| actors.contains(actor));
        if reacted != remove {
            return Err(ThreadError::NoChange);
        }
        Ok(())
    }

    pub fn apply(&mut self, action: &ConversationAction, actor: &str) {
        match action {
            Lock { reason } => {
                self.locked = true;
                self.lock_reason = reason.clone();
            }
            Unlock => {
                self.locked = false;
                self.lock_reason = None;
            }
            Pin { message } => self.pinned.push(message.clone()),
            Unpin { message } => self.pinned.retain(|id| id != message),
            AddReaction { message, content } => {
                self.reactions
                    .entry(message.clone())
                    .or_default()
                    .entry(content.clone())
                    .or_default()
                    .insert(actor.into());
            }
            RemoveReaction { message, content } => {
                if let Some(groups) = self.reactions.get_mut(message) {
                    if let Some(people) = groups.get_mut(content) {
                        people.remove(actor);
                        if people.is_empty() {
                            groups.remove(content);
                        }
                    }
                    if groups.is_empty() {
                        self.reactions.remove(message);
                    }
                }
            }
        }
    }
    pub fn forget(&mut self, message: &str) {
        self.pinned.retain(|id| id != message);
        self.reactions.remove(message);
    }
}
