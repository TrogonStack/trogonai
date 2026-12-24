//! What a child is set up to be.

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ReasoningEffort;

use crate::name::SubagentName;
use crate::notification::NotificationPolicy;

/// Which of its parent's tools a child may reach.
///
/// A role that can only take authority away: whatever the parent may do is the
/// ceiling, and [`ChildAccess::ReadOnly`] narrows it to the tools plan mode
/// allows. There is no variant that adds a tool, so no
/// value of this type can widen a child past its parent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildAccess {
    /// Every tool the parent may hand down, which is what a child got before
    /// access could be chosen.
    #[default]
    Full,
    /// Only the parent's tools the host's read-only (plan) mode admits, and
    /// no integration tool, because nothing vouches for what one of those does.
    ReadOnly,
}

impl ChildAccess {
    /// Every access there is, in the order they are offered.
    pub const ALL: [Self; 2] = [Self::Full, Self::ReadOnly];

    /// The spelling this access is written, read and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ReadOnly => "read_only",
        }
    }

    /// The access spelled `raw`, if it is one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|access| access.label() == raw)
    }

    /// The narrower of two accesses.
    ///
    /// Used where several records each have a say, such as every child on a
    /// parent chain: any one of them narrowing is enough.
    #[must_use]
    pub const fn narrowest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Full, Self::Full) => Self::Full,
            _ => Self::ReadOnly,
        }
    }

    /// Whether this is the access a child had before access could be chosen.
    ///
    /// Written and hashed records leave the full access out, so that every
    /// record and fingerprint taken before this existed still reads the same.
    /// It takes a reference because serde's `skip_serializing_if` calls it.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Where a child's file changes land.
///
/// Only one way to share is offered next to one way not to: a child either
/// works in its parent's checkout, or in a git worktree of its own that the
/// parent reviews afterwards. Nothing is ever merged back on the child's
/// behalf, so neither value lets a child change its parent's files unseen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildIsolation {
    /// The parent's own checkout, which is where every child worked before
    /// isolation could be chosen.
    #[default]
    Shared,
    /// A git worktree of the parent's repository on a branch of its own,
    /// started from the parent's current commit.
    Worktree,
}

impl ChildIsolation {
    /// Every isolation there is, in the order they are offered.
    pub const ALL: [Self; 2] = [Self::Shared, Self::Worktree];

    /// The spelling this isolation is written, read and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Worktree => "worktree",
        }
    }

    /// The isolation spelled `raw`, if it is one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|isolation| isolation.label() == raw)
    }

    /// Whether this is how every child worked before isolation could be chosen.
    ///
    /// Written and hashed records leave the shared value out, so every record
    /// and fingerprint taken before this existed still reads the same. It
    /// takes a reference because serde's `skip_serializing_if` calls it.
    #[must_use]
    pub const fn is_shared(&self) -> bool {
        matches!(self, Self::Shared)
    }
}

/// Everything about a child that outlives any one thing it was asked to do.
///
/// The permission mode defaults to [`PermissionMode::Yolo`] because a child has
/// nobody to ask: it runs with no terminal in front of it, so a mode that stops
/// to ask would stop forever. What bounds a child instead is the authority its
/// parent captured for it, which is [`crate::AdmissionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configuration {
    /// What the child is called.
    pub name: SubagentName,
    /// Which model it runs on, or its parent's when nobody said.
    pub model: Option<ModelId>,
    /// How hard that model should think, or its parent's when nobody said.
    pub effort: Option<ReasoningEffort>,
    /// What it does when something wants approval.
    pub permission_mode: PermissionMode,
    /// When it is supposed to say something back.
    pub notifications: NotificationPolicy,
    /// Which of its parent's tools it may reach.
    pub access: ChildAccess,
    /// Whether its file changes land in its parent's checkout or its own worktree.
    pub isolation: ChildIsolation,
}

impl Configuration {
    /// A child called `name` set up the way nobody saying anything sets it up.
    #[must_use]
    pub fn new(name: SubagentName) -> Self {
        Self {
            name,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::default(),
            access: ChildAccess::Full,
            isolation: ChildIsolation::Shared,
        }
    }
}

#[cfg(test)]
mod tests;
