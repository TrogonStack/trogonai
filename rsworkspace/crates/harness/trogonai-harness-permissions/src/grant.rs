//! Grants the user gave once, for this session only.

use serde::{Deserialize, Serialize};

pub use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_contracts::permission::SessionGrantTargetMatching;
use trogonai_harness_types::ToolName;

use crate::rule::{PermissionName, PermissionSubject, WEB_FETCH_PERMISSION, covers};
use crate::target::CallTargets;

mod constants;
use constants::LITERAL_TARGET_PERMISSIONS;

/// The `<cwd>::<command>` string a shell call is judged as.
///
/// The cwd is prefixed so a rule can be scoped to a directory, and stripped again
/// before the grant is stored so approving `cargo test` once does not have to be
/// repeated in every subdirectory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BashTarget<'a>(&'a str);

impl<'a> BashTarget<'a> {
    /// Marks a target that already names its shell and profile.
    pub const IDENTITY_PREFIX: &'static str = "@trogonai-terminal-env:";

    /// Wraps a raw target.
    #[must_use]
    pub fn new(target: &'a str) -> Self {
        Self(target)
    }

    /// Whether this target binds a specific shell rather than naming a bare command.
    #[must_use]
    pub fn is_explicit_identity(self) -> bool {
        self.0.starts_with(Self::IDENTITY_PREFIX)
    }

    /// What a session grant stores, and what an incoming call is compared as.
    ///
    /// An explicit identity is kept whole, because dropping the shell it names
    /// would widen the grant to every shell. Otherwise the leading `<cwd>::` is
    /// removed so the grant is directory-independent.
    #[must_use]
    pub fn grant_pattern(self) -> &'a str {
        if self.is_explicit_identity() {
            return self.0;
        }
        match self.0.find("::") {
            Some(separator) => &self.0[separator + 2..],
            None => self.0,
        }
    }
}

/// The target a session grant is keyed by, which is not always the raw target.
#[must_use]
pub fn grant_pattern_for<'a>(tool: &impl PermissionSubject, target: &'a str) -> &'a str {
    grant_pattern_under(&PermissionName::for_tool(tool), target)
}

/// The same key, for a caller that holds the permission rather than the tool.
fn grant_pattern_under<'a>(permission: &PermissionName, target: &'a str) -> &'a str {
    if permission.as_str() == "bash" {
        return BashTarget::new(target).grant_pattern();
    }
    target
}

/// Everything the user approved during this session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionGrants {
    grants: Vec<SessionGrant>,
}

impl SessionGrants {
    /// An empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self { grants: Vec::new() }
    }

    /// Records an approval, ignoring one already recorded.
    ///
    /// Deduplicated on the literal pair rather than by asking whether an existing
    /// grant already covers it: two grants can overlap without either subsuming
    /// the other, and dropping the narrower one would change what a later prompt
    /// offers to widen.
    pub fn allow(&mut self, grant: SessionGrant) {
        if !self.grants.contains(&grant) {
            self.grants.push(grant);
        }
    }

    /// Records an approval of one call, keyed the way a later call will look it up.
    pub fn allow_call(&mut self, tool: &impl PermissionSubject, target: &str) {
        let permission = PermissionName::for_tool(tool);
        let pattern = grant_pattern_for(tool, target);
        let grant = if permission.as_str() == "bash" {
            SessionGrant::new(permission.as_str(), pattern)
        } else {
            SessionGrant::exact(permission.as_str(), pattern)
        };
        self.allow(grant);
    }

    /// Every grant, in the order it was given.
    #[must_use]
    pub fn grants(&self) -> &[SessionGrant] {
        &self.grants
    }

    /// The grants still in force once the shell approvals `current` no longer
    /// vouches for are set aside.
    ///
    /// A change to the startup files a command runs under retires the shell approvals given
    /// before it, while every other grant stands.
    #[must_use]
    pub fn current(&self, current: impl Fn(&str) -> bool) -> Self {
        Self {
            grants: self
                .grants
                .iter()
                .filter(|grant| {
                    !LITERAL_TARGET_PERMISSIONS.contains(&grant.permission.as_str()) || current(grant.pattern.as_str())
                })
                .cloned()
                .collect(),
        }
    }

    /// Whether no grant has been given.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// Whether an approval already covers every target this call names.
    ///
    /// A call that names more than one thing needs all of them covered: a grant given for the
    /// entry a move starts from says nothing about where the move puts it.
    #[must_use]
    pub fn allows_all(&self, tool: &impl PermissionSubject, targets: &CallTargets) -> bool {
        targets.iter().all(|entry| self.allows(tool, entry.target.as_str()))
    }

    /// Whether an approval already covers this call.
    #[must_use]
    pub fn allows(&self, tool: &impl PermissionSubject, target: &str) -> bool {
        let permission = PermissionName::for_tool(tool);
        self.covers_target(
            &permission,
            grant_pattern_for(tool, target),
            Some(tool.subject_name()),
            SessionGrantTargetMatching::Literal,
        )
    }

    /// Whether an approval already covers everything `grant` would add.
    ///
    /// The same question [`Self::allows`] asks, for a grant that names its own
    /// permission rather than a tool. A suggested grant is keyed this way, so
    /// offering the workspace twice does not store it twice.
    #[must_use]
    pub fn already_covers(&self, grant: &SessionGrant) -> bool {
        let permission = PermissionName::new(grant.permission.as_str());
        let pattern = grant_pattern_under(&permission, grant.pattern.as_str());
        self.covers_target(&permission, pattern, None, grant.target_matching)
    }

    /// Records an approval nothing already covers, saying whether it was added.
    pub fn allow_uncovered(&mut self, grant: SessionGrant) -> bool {
        if self.already_covers(&grant) {
            return false;
        }
        self.grants.push(grant);
        true
    }

    /// Whether any grant reaches this permission and target.
    fn covers_target(
        &self,
        permission: &PermissionName,
        pattern: &str,
        tool: Option<&ToolName>,
        target_matching: SessionGrantTargetMatching,
    ) -> bool {
        if permission.as_str() == WEB_FETCH_PERMISSION {
            return self.allows_web_fetch(pattern);
        }

        let literal = LITERAL_TARGET_PERMISSIONS.contains(&permission.as_str());
        self.grants.iter().any(|grant| {
            covers(&grant.permission, permission, tool)
                && if !grant.target_matching.is_pattern() {
                    (literal || !target_matching.is_pattern() || !pattern.contains(['*', '?']))
                        && grant.pattern.as_str() == pattern
                } else if literal {
                    grant.pattern.as_str() == pattern
                } else {
                    grant.pattern.matches(pattern)
                }
        })
    }

    /// A fetch grant names one canonical domain and matches only that domain.
    ///
    /// The grant's permission is compared literally here, unlike every other
    /// permission: a `*` grant covering every tool must not silently authorize
    /// network fetches the user never saw a domain for.
    fn allows_web_fetch(&self, pattern: &str) -> bool {
        if !crate::DomainPattern::is_canonical(pattern) {
            return false;
        }
        self.grants.iter().any(|grant| {
            grant.permission.as_str() == WEB_FETCH_PERMISSION
                && crate::DomainPattern::is_canonical(grant.pattern.as_str())
                && grant.pattern.as_str() == pattern
        })
    }
}

#[cfg(test)]
mod tests;
