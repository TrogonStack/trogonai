//! The six things anybody can ask the subagent manager to do.
//!
//! Each one arrives as an `*Input` holding what was sent, and becomes a
//! `*Command` holding what survived being checked. The two are separate types
//! rather than one type with a `validated` flag, so a function that takes a
//! command cannot be handed one nobody checked.

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, SessionId};

use crate::configuration::{ChildAccess, ChildIsolation, Configuration};
use crate::lifecycle::{LifecycleAction, Mode, State};
use crate::limits::{MAX_INSPECT_WAIT_MS, MAX_MESSAGE_BYTES, MAX_PROMPT_BYTES};
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};
use crate::paging::{Cursor, PageLimit};
use crate::validation::{ValidationError, validate_bounded_text, validate_id, validate_model};

/// Whether any item appears twice.
fn has_duplicate<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .any(|(index, item)| items[..index].contains(item))
}

/// One part of what there is to know about a child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectSection {
    /// What the child is doing now.
    Status,
    /// What has been said to it and by it.
    Messages,
    /// Which tools it has run.
    ToolActivity,
    /// What has happened to it.
    Events,
    /// What it was set up to be.
    Configuration,
    /// Who its parent is.
    Relationship,
}

impl InspectSection {
    /// Every section there is, which is also how many may be asked for at once.
    pub const ALL: [Self; 6] = [
        Self::Status,
        Self::Messages,
        Self::ToolActivity,
        Self::Events,
        Self::Configuration,
        Self::Relationship,
    ];

    /// The spelling this section is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Messages => "messages",
            Self::ToolActivity => "tool_activity",
            Self::Events => "events",
            Self::Configuration => "configuration",
            Self::Relationship => "relationship",
        }
    }
}

/// What an inspection is willing to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectWaitUntil {
    /// The child stops doing anything on its own.
    Settled,
}

impl InspectWaitUntil {
    /// The spelling this condition is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Settled => "settled",
        }
    }
}

/// A request to wait, before any of it was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InspectWaitInput {
    /// What to wait for.
    pub until: Option<InspectWaitUntil>,
    /// Wait for something that happens after this many changes.
    pub after_generation: Option<u64>,
    /// How long to wait before answering anyway.
    pub timeout_ms: Option<u64>,
}

/// A request to wait, checked and settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InspectWait {
    /// What to wait for.
    pub until: InspectWaitUntil,
    /// Wait for something that happens after this many changes.
    pub after_generation: Option<u64>,
    /// How long to wait before answering anyway.
    pub timeout_ms: u64,
}

impl InspectWait {
    /// Whether one look at the child is enough to answer.
    #[must_use]
    pub fn satisfied_by(self, generation: u64, state: State) -> bool {
        if self.after_generation.is_some_and(|after| generation <= after) {
            return false;
        }
        match self.until {
            InspectWaitUntil::Settled => state.is_settled(),
        }
    }
}

/// Which way a child is being moved under or out from under a parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationshipAction {
    /// Give the child a parent.
    Attach,
    /// Take its parent away.
    Detach,
    /// Give it a different parent.
    Reparent,
}

impl RelationshipAction {
    /// The spelling this action is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::Detach => "detach",
            Self::Reparent => "reparent",
        }
    }
}

/// A request to start a child, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateInput {
    /// What to call it.
    pub name: Option<String>,
    /// Whether it outlives the prompt that started it.
    pub mode: Option<Mode>,
    /// What to ask it first.
    pub prompt: Option<String>,
    /// Which model it runs on.
    pub model: Option<String>,
    /// How hard that model should think.
    pub effort: Option<ReasoningEffort>,
    /// What it does when something wants approval.
    pub permission_mode: Option<PermissionMode>,
    /// When it is supposed to say something back.
    pub notifications: Option<NotificationPolicyInput>,
    /// Which of its parent's tools it may reach, or all of them when nobody
    /// said.
    pub access: Option<ChildAccess>,
    /// Whether it works in its own worktree, or its parent's checkout when
    /// nobody said.
    pub isolation: Option<ChildIsolation>,
}

/// A request to look at a child, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InspectInput {
    /// Which child.
    pub id: Option<String>,
    /// Which parts of it.
    pub sections: Vec<InspectSection>,
    /// Where the last page left off.
    pub cursor: Option<String>,
    /// How many items to hand back.
    pub limit: Option<usize>,
    /// Whether to wait for something before answering.
    pub wait: Option<InspectWaitInput>,
}

/// A request to say something to a child, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSendInput {
    /// Which child.
    pub id: String,
    /// What to say to it.
    pub content: String,
}

/// A child reporting that it reached a named point, before it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageMilestoneInput {
    /// Which point it reached.
    pub name: String,
}

/// A request to say something, or to report having got somewhere.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageInput {
    /// Something to say to a child.
    pub send: Option<MessageSendInput>,
    /// A point a child reached.
    pub milestone: Option<MessageMilestoneInput>,
}

/// A request to move a child under a parent, before it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipInput {
    /// Which way it is being moved.
    pub action: RelationshipAction,
    /// Which child.
    pub id: String,
    /// Which parent, where the move needs one.
    pub parent_id: Option<String>,
}

/// A request to change what a child is, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigureInput {
    /// Which child.
    pub id: String,
    /// A new name for it.
    pub name: Option<String>,
    /// A new model for it.
    pub model: Option<String>,
    /// A new effort for it.
    pub effort: Option<ReasoningEffort>,
    /// A new answer to approval prompts.
    pub permission_mode: Option<PermissionMode>,
    /// A new answer to when it says something back.
    pub notifications: Option<NotificationPolicyInput>,
}

/// A request to move a child through its lifecycle, before it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleInput {
    /// Which child.
    pub id: String,
    /// What to do to it.
    pub action: LifecycleAction,
}

/// Whatever somebody asked for, before any of it was checked.
///
/// Exactly one of these is expected to be set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandInput {
    /// Start a child.
    pub create: Option<CreateInput>,
    /// Look at one.
    pub inspect: Option<InspectInput>,
    /// Say something to one, or report a point one reached.
    pub message: Option<MessageInput>,
    /// Move one under a parent.
    pub relationship: Option<RelationshipInput>,
    /// Change what one is.
    pub configure: Option<ConfigureInput>,
    /// Move one through its lifecycle.
    pub lifecycle: Option<LifecycleInput>,
}

/// A request to start a child, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCommand {
    /// What the child will be.
    pub configuration: Configuration,
    /// Whether it outlives the prompt that started it.
    pub mode: Mode,
    /// What to ask it first.
    pub prompt: Option<String>,
    /// Whether the permission mode was asked for rather than defaulted.
    ///
    /// Kept because an operation committed before child permission modes were
    /// configurable has to keep fingerprinting the way it did then.
    pub permission_mode_explicit: bool,
}

/// A request to look at a child, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectCommand {
    /// Which child.
    pub id: SessionId,
    /// Which parts of it.
    pub sections: Vec<InspectSection>,
    /// Where the last page left off.
    pub cursor: Option<Cursor>,
    /// How many items to hand back.
    pub limit: PageLimit,
    /// What to wait for before answering.
    pub wait: Option<InspectWait>,
}

/// A request to say something, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageCommand {
    /// Something to say to a child.
    Send {
        /// Which child.
        id: SessionId,
        /// What to say to it.
        content: String,
    },
    /// A point a child reached.
    Milestone {
        /// Which point it reached.
        name: SubagentName,
    },
}

/// A request to move a child under a parent, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipCommand {
    /// Which way it is being moved.
    pub action: RelationshipAction,
    /// Which child.
    pub id: SessionId,
    /// Which parent, where the move has one.
    pub parent_id: Option<SessionId>,
}

/// A request to change what a child is, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigureCommand {
    /// Which child.
    pub id: SessionId,
    /// A new name for it.
    pub name: Option<SubagentName>,
    /// A new model for it.
    pub model: Option<ModelId>,
    /// A new effort for it.
    pub effort: Option<ReasoningEffort>,
    /// A new answer to approval prompts.
    pub permission_mode: Option<PermissionMode>,
    /// A new answer to when it says something back.
    pub notifications: Option<NotificationPolicy>,
}

/// A request to move a child through its lifecycle, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleCommand {
    /// Which child.
    pub id: SessionId,
    /// What to do to it.
    pub action: LifecycleAction,
}

/// One thing somebody asked the manager to do, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Start a child.
    Create(CreateCommand),
    /// Look at one.
    Inspect(InspectCommand),
    /// Say something to one, or report a point one reached.
    Message(MessageCommand),
    /// Move one under a parent.
    Relationship(RelationshipCommand),
    /// Change what one is.
    Configure(ConfigureCommand),
    /// Move one through its lifecycle.
    Lifecycle(LifecycleCommand),
}

impl Command {
    /// The command somebody asked for, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with the request.
    pub fn validated(input: CommandInput) -> Result<Self, ValidationError> {
        let selected = usize::from(input.create.is_some())
            + usize::from(input.inspect.is_some())
            + usize::from(input.message.is_some())
            + usize::from(input.relationship.is_some())
            + usize::from(input.configure.is_some())
            + usize::from(input.lifecycle.is_some());
        if selected != 1 {
            return Err(ValidationError::InvalidBranchSelection);
        }
        if let Some(create) = input.create {
            return Ok(Self::Create(CreateCommand::validated(create)?));
        }
        if let Some(inspect) = input.inspect {
            return Ok(Self::Inspect(InspectCommand::validated(inspect)?));
        }
        if let Some(message) = input.message {
            return Ok(Self::Message(MessageCommand::validated(message)?));
        }
        if let Some(relationship) = input.relationship {
            return Ok(Self::Relationship(RelationshipCommand::validated(relationship)?));
        }
        if let Some(configure) = input.configure {
            return Ok(Self::Configure(ConfigureCommand::validated(configure)?));
        }
        let Some(lifecycle) = input.lifecycle else {
            return Err(ValidationError::InvalidBranchSelection);
        };
        Ok(Self::Lifecycle(LifecycleCommand::validated(lifecycle)?))
    }
}

impl CreateCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with it.
    pub fn validated(input: CreateInput) -> Result<Self, ValidationError> {
        let name = input.name.ok_or(ValidationError::MissingName)?;
        let mode = input.mode.ok_or(ValidationError::MissingMode)?;
        if mode == Mode::OneOff && input.prompt.is_none() {
            return Err(ValidationError::MissingOneOffPrompt);
        }
        let name = SubagentName::new(name)?;
        let model = input.model.as_deref().map(validate_model).transpose()?;
        if let Some(prompt) = input.prompt.as_deref() {
            validate_bounded_text(prompt, MAX_PROMPT_BYTES, ValidationError::InvalidPrompt)?;
        }
        let notifications = NotificationPolicy::validated(input.notifications.unwrap_or_default())?;
        Ok(Self {
            configuration: Configuration {
                name,
                model,
                effort: input.effort,
                permission_mode: input.permission_mode.unwrap_or(PermissionMode::Yolo),
                notifications,
                access: input.access.unwrap_or_default(),
                isolation: input.isolation.unwrap_or_default(),
            },
            mode,
            prompt: input.prompt,
            permission_mode_explicit: input.permission_mode.is_some(),
        })
    }
}

impl InspectCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with it.
    pub fn validated(input: InspectInput) -> Result<Self, ValidationError> {
        let id = input.id.ok_or(ValidationError::MissingInspectId)?;
        let id = validate_id(&id)?;
        if input.sections.is_empty()
            || input.sections.len() > InspectSection::ALL.len()
            || has_duplicate(&input.sections)
        {
            return Err(ValidationError::InvalidInspectSections);
        }
        let limit = input.limit.map_or(Ok(PageLimit::DEFAULT), PageLimit::new)?;
        let cursor = input.cursor.as_deref().map(Cursor::parse).transpose()?;
        let wait = match input.wait {
            None => None,
            Some(requested) => {
                if cursor.is_some() || !input.sections.contains(&InspectSection::Status) {
                    return Err(ValidationError::InvalidInspectWait);
                }
                let until = requested.until.ok_or(ValidationError::InvalidInspectWait)?;
                let timeout_ms = requested.timeout_ms.ok_or(ValidationError::InvalidInspectWait)?;
                if timeout_ms == 0 || timeout_ms > MAX_INSPECT_WAIT_MS {
                    return Err(ValidationError::InvalidInspectWait);
                }
                Some(InspectWait {
                    until,
                    after_generation: requested.after_generation,
                    timeout_ms,
                })
            }
        };
        Ok(Self {
            id,
            sections: input.sections,
            cursor,
            limit,
            wait,
        })
    }
}

impl MessageCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with it.
    pub fn validated(input: MessageInput) -> Result<Self, ValidationError> {
        match (input.send, input.milestone) {
            (Some(send), None) => {
                let id = validate_id(&send.id)?;
                validate_bounded_text(&send.content, MAX_MESSAGE_BYTES, ValidationError::InvalidMessage)?;
                Ok(Self::Send {
                    id,
                    content: send.content,
                })
            }
            (None, Some(milestone)) => Ok(Self::Milestone {
                name: SubagentName::new(milestone.name)?,
            }),
            _ => Err(ValidationError::InvalidNestedBranchSelection),
        }
    }
}

impl RelationshipCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with it.
    pub fn validated(input: RelationshipInput) -> Result<Self, ValidationError> {
        let id = validate_id(&input.id)?;
        let parent_id = input.parent_id.as_deref().map(validate_id).transpose()?;
        match input.action {
            RelationshipAction::Attach => {}
            RelationshipAction::Detach if parent_id.is_some() => {
                return Err(ValidationError::InvalidRelationship);
            }
            RelationshipAction::Reparent if parent_id.is_none() => {
                return Err(ValidationError::InvalidRelationship);
            }
            RelationshipAction::Detach | RelationshipAction::Reparent => {}
        }
        if parent_id.as_ref() == Some(&id) {
            return Err(ValidationError::InvalidRelationship);
        }
        Ok(Self {
            action: input.action,
            id,
            parent_id,
        })
    }
}

impl ConfigureCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError`] naming the first thing wrong with it.
    pub fn validated(input: ConfigureInput) -> Result<Self, ValidationError> {
        let id = validate_id(&input.id)?;
        if input.name.is_none()
            && input.model.is_none()
            && input.effort.is_none()
            && input.permission_mode.is_none()
            && input.notifications.is_none()
        {
            return Err(ValidationError::EmptyConfiguration);
        }
        let name = input.name.map(SubagentName::new).transpose()?;
        let model = input.model.as_deref().map(validate_model).transpose()?;
        let notifications = input.notifications.map(NotificationPolicy::validated).transpose()?;
        Ok(Self {
            id,
            name,
            model,
            effort: input.effort,
            permission_mode: input.permission_mode,
            notifications,
        })
    }
}

impl LifecycleCommand {
    /// The request somebody made, if it is one.
    ///
    /// # Errors
    ///
    /// [`ValidationError::InvalidId`] when the id could not name a child.
    pub fn validated(input: LifecycleInput) -> Result<Self, ValidationError> {
        Ok(Self {
            id: validate_id(&input.id)?,
            action: input.action,
        })
    }
}

#[cfg(test)]
mod tests;
