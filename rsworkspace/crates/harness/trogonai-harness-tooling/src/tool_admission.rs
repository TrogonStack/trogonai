//! What admission asks about a call before any rule or person is consulted.

use trogonai_harness_contracts::{ApprovalPolicy, PermissionName, PermissionSubject, PermissionTarget};
use trogonai_harness_types::ToolName;

use crate::registry::Registry;

mod constants;
pub use constants::RUN_COMMAND_TOOL;
use constants::RUN_COMMAND_TOOL_NAME;

/// Who the permission rules are asked about, for one call.
///
/// One value settles the question once: a caller cannot end up judging a command under a tool's
/// own target kind, because that pair cannot be written down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallPermissionIdentity {
    /// The call spends the authority to run a command, whichever tool carried
    /// it.
    Command,
    /// The call is judged under the tool's own name and declared target.
    Named {
        /// The tool the model asked for.
        name: ToolName,
        /// What the rules are matched against.
        target: PermissionTarget,
        /// The permission category the tool declares, when its name does not decide it.
        category: Option<PermissionName>,
    },
}

impl CallPermissionIdentity {
    /// Who a call to `name` with these arguments is judged as.
    ///
    /// Refusing the call is somebody else's decision, and one that a permission rule naming the
    /// unknown tool should still be able to settle.
    ///
    /// A caller holding arguments that are not an object has a call that will be refused for
    /// that reason before any tool sees it.
    #[must_use]
    pub fn of(registry: &Registry, name: &ToolName, arguments: &serde_json::Value) -> Self {
        let Some(tool) = registry.get(name) else {
            return Self::Named {
                name: name.clone(),
                target: PermissionTarget::default(),
                category: None,
            };
        };
        if tool.uses_command_authority(arguments) {
            return Self::Command;
        }
        let spec = tool.spec();
        Self::Named {
            name: name.clone(),
            target: spec.permission_target,
            category: spec.permission_category.clone(),
        }
    }

    /// The tool name the rules are read under.
    #[must_use]
    pub fn tool_name(&self) -> ToolName {
        self.subject_name().clone()
    }

    /// What the rules are matched against.
    #[must_use]
    pub const fn target(&self) -> PermissionTarget {
        match self {
            Self::Command => PermissionTarget::CommandCwd,
            Self::Named { target, .. } => *target,
        }
    }

    /// Whether this call runs a command.
    #[must_use]
    pub const fn is_command(&self) -> bool {
        matches!(self, Self::Command)
    }
}

impl PermissionSubject for CallPermissionIdentity {
    fn subject_name(&self) -> &ToolName {
        match self {
            Self::Command => &RUN_COMMAND_TOOL_NAME,
            Self::Named { name, .. } => name,
        }
    }

    fn declared_permission(&self) -> Option<&PermissionName> {
        match self {
            Self::Command => None,
            Self::Named { category, .. } => category.as_ref(),
        }
    }
}

/// What admission knows about a call before any rule, prompt, or review.
///
/// Everything here comes from the registry and the call, so a caller that has
/// one of these has already asked the tool everything the tool can answer, and
/// what is left is the part that needs rules, a filesystem, or a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallAdmission {
    identity: CallPermissionIdentity,
    registered: bool,
    requires_approval: bool,
    approval_policy: ApprovalPolicy,
    reads_only: bool,
}

impl CallAdmission {
    /// Asks the registry everything admission starts from.
    #[must_use]
    pub fn of(registry: &Registry, name: &ToolName, arguments: &serde_json::Value) -> Self {
        let identity = CallPermissionIdentity::of(registry, name, arguments);
        let Some(tool) = registry.get(name) else {
            return Self {
                identity,
                registered: false,
                requires_approval: false,
                approval_policy: ApprovalPolicy::default(),
                reads_only: false,
            };
        };
        Self {
            identity,
            registered: true,
            requires_approval: tool.requires_approval(),
            approval_policy: tool.approval_policy(),
            reads_only: tool.call_reads_only(arguments),
        }
    }

    /// Who the rules are asked about.
    #[must_use]
    pub const fn identity(&self) -> &CallPermissionIdentity {
        &self.identity
    }

    /// Whether anything is registered under the name the model used.
    ///
    /// A call to a name nothing answers to has no contract to enforce, which is a different
    /// thing from a registered tool that happens to need no approval.
    #[must_use]
    pub const fn is_registered(&self) -> bool {
        self.registered
    }

    /// Whether a person has to settle this call, harmless or not.
    #[must_use]
    pub const fn requires_approval(&self) -> bool {
        self.requires_approval
    }

    /// What asking a person about this call is allowed to mean.
    #[must_use]
    pub const fn approval_policy(&self) -> ApprovalPolicy {
        self.approval_policy
    }

    /// Whether this call observes without changing anything.
    #[must_use]
    pub const fn reads_only(&self) -> bool {
        self.reads_only
    }
}
