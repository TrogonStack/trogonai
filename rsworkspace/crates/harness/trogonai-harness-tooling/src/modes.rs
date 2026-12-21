//! Which tools a named mode lets the model reach.
//!
//! The two consequences have to be drawn from one place, because they are asked
//! at different moments by different callers. Advertisement asks before the turn
//! and decides what the model is told exists; admission asks per call and decides
//! what runs. A mode that advertises a mutating tool and then refuses it wastes a
//! turn; one that hides it and then runs it means the restriction was never real.
//! [`Modes::scope`] and [`Modes::admits`] are the same policy read twice.

use std::collections::BTreeSet;

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_types::{ModeId, ToolName};

use crate::advertisement::AdvertisedScope;
use crate::registry::Registry;

mod constants;
pub use constants::DEFAULT_DENIAL_MESSAGE;

/// What a mode does to the tool list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ToolPolicy {
    /// Every registered tool, as the host and the user's rules allow.
    #[default]
    Full,
    /// Only the tools that read.
    ReadOnly,
}

/// The names a read-only mode still admits.
///
/// It is a set rather than a slice because every reader asks whether one name is in it, and
/// because a name listed twice is not a different policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyTools {
    names: BTreeSet<ToolName>,
}

impl ReadOnlyTools {
    /// Nothing reads, which is what an unconfigured role means.
    ///
    /// Kept: a role that never said which of its tools read has not thereby said all of them
    /// do.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The named tools, and only those.
    pub fn only(names: impl IntoIterator<Item = ToolName>) -> Self {
        Self {
            names: names.into_iter().collect(),
        }
    }

    /// Whether this name is one of them.
    #[must_use]
    pub fn contains(&self, name: &ToolName) -> bool {
        self.names.contains(name)
    }

    /// Every name, in advertised order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.names.iter()
    }
}

/// One mode a person can switch into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mode {
    id: ModeId,
    name: String,
    description: String,
    permission_mode: PermissionMode,
    tool_policy: ToolPolicy,
    denial_message: Option<String>,
}

impl Mode {
    /// A mode that changes nothing but the name on the screen.
    ///
    /// A mode that does not say what it confirms confirms everything.
    pub fn new(id: ModeId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            description: String::new(),
            permission_mode: PermissionMode::Ask,
            tool_policy: ToolPolicy::Full,
            denial_message: None,
        }
    }

    /// The same mode, described for the person choosing it.
    #[must_use]
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The same mode, confirming what `permission_mode` confirms.
    #[must_use]
    pub fn confirming(mut self, permission_mode: PermissionMode) -> Self {
        self.permission_mode = permission_mode;
        self
    }

    /// The same mode, restricted to the tools that read.
    #[must_use]
    pub fn reading_only(mut self) -> Self {
        self.tool_policy = ToolPolicy::ReadOnly;
        self
    }

    /// The same mode, refusing a blocked call in its own words.
    #[must_use]
    pub fn refusing_with(mut self, message: impl Into<String>) -> Self {
        self.denial_message = Some(message.into());
        self
    }

    /// What settings and the mode switcher call this.
    #[must_use]
    pub fn id(&self) -> &ModeId {
        &self.id
    }

    /// What a person reads.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What a person reads underneath the name. Empty when the mode has none.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// What a turn in this mode confirms.
    #[must_use]
    pub const fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    /// What this mode does to the tool list.
    #[must_use]
    pub const fn tool_policy(&self) -> ToolPolicy {
        self.tool_policy
    }

    /// Why this mode refused, in its own words or in the general one.
    #[must_use]
    pub fn denial_message(&self) -> &str {
        self.denial_message.as_deref().unwrap_or(DEFAULT_DENIAL_MESSAGE)
    }
}

/// Why a call was refused before it was dispatched.
///
/// It is a value here so the mode says what it refused and why, and the one place that knows
/// how a tool failure is spelled to the model does the spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDenial {
    tool_name: ToolName,
    reason: String,
}

impl PolicyDenial {
    /// The call that was refused.
    #[must_use]
    pub const fn tool_name(&self) -> &ToolName {
        &self.tool_name
    }

    /// What the model is told.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// A startup permission policy that no registered mode enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("No registered mode matches startup permission {0:?}")]
pub struct UnrepresentedPermissionError(pub PermissionMode);
/// Former name of [`UnrepresentedPermissionError`].
pub type UnrepresentedPermission = UnrepresentedPermissionError;

/// Every mode a person can switch between, and which one starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Modes {
    default_mode: Option<ModeId>,
    read_only: ReadOnlyTools,
    modes: Vec<Mode>,
}

impl Modes {
    /// Modes drawn from `modes`, starting in `default_mode`, where a read-only
    /// mode admits `read_only`.
    pub fn new(default_mode: ModeId, read_only: ReadOnlyTools, modes: impl IntoIterator<Item = Mode>) -> Self {
        Self {
            default_mode: Some(default_mode),
            read_only,
            modes: modes.into_iter().collect(),
        }
    }

    /// Which mode a session starts in, if any is configured.
    #[must_use]
    pub const fn default_mode(&self) -> Option<&ModeId> {
        self.default_mode.as_ref()
    }

    /// The mode that preserves startup permission, preferring a matching
    /// registry default and then the first canonical registered match.
    ///
    /// # Errors
    ///
    /// Refuses an unrepresented policy rather than changing session authority.
    pub fn initial_mode(&self, permission: PermissionMode) -> Result<&Mode, UnrepresentedPermissionError> {
        let matches = |mode: &&Mode| mode.permission_mode() == permission;
        self.default_mode()
            .and_then(|id| self.lookup(id))
            .filter(matches)
            .or_else(|| self.iter().filter_map(|mode| self.lookup(mode.id())).find(matches))
            .ok_or(UnrepresentedPermissionError(permission))
    }

    /// The names a read-only mode admits.
    #[must_use]
    pub const fn read_only_tools(&self) -> &ReadOnlyTools {
        &self.read_only
    }

    /// Every mode, in the order they were configured.
    pub fn iter(&self) -> impl Iterator<Item = &Mode> {
        self.modes.iter()
    }

    /// The mode of this id, if there is one.
    #[must_use]
    pub fn lookup(&self, id: &ModeId) -> Option<&Mode> {
        self.modes.iter().find(|mode| mode.id() == id)
    }

    /// What a turn in this mode may be told exists.
    ///
    /// A mode that was removed from the configuration must not silently become the strictest
    /// one.
    #[must_use]
    pub fn scope(&self, id: &ModeId) -> AdvertisedScope {
        match self.lookup(id).map(Mode::tool_policy) {
            None | Some(ToolPolicy::Full) => AdvertisedScope::Everything,
            Some(ToolPolicy::ReadOnly) => AdvertisedScope::only(self.read_only.names().cloned()),
        }
    }

    /// Whether this mode lets a call to `name` through.
    ///
    /// The refusal a model reads should say the tool does not exist rather than that a mode
    /// blocked it.
    #[must_use]
    pub fn admits(&self, registry: &Registry, id: &ModeId, name: &ToolName) -> bool {
        if registry.get(name).is_none() {
            return true;
        }
        match self.lookup(id).map(Mode::tool_policy) {
            None | Some(ToolPolicy::Full) => true,
            Some(ToolPolicy::ReadOnly) => self.read_only.contains(name),
        }
    }

    /// Why this mode refused a call to `name`, or nothing when it did not.
    #[must_use]
    pub fn denial(&self, registry: &Registry, id: &ModeId, name: &ToolName) -> Option<PolicyDenial> {
        if self.admits(registry, id, name) {
            return None;
        }
        Some(PolicyDenial {
            tool_name: name.clone(),
            reason: self.lookup(id)?.denial_message().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests;
