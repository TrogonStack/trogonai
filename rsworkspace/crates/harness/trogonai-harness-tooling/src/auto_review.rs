//! Which changes a reviewer may be asked about instead of a person.
//!
//! Two different questions live here. A change may be *reviewed* by a model
//! when nothing about it was singled out by the user, and it may *skip* the
//! reviewer entirely when it is also an ordinary write to an ordinary file
//! inside the workspace. The second question is the one that lets a write
//! happen with nobody watching, so it asks for more.

use std::path::Path;

use trogonai_harness_contracts::Tool;
use trogonai_harness_contracts::mutation::{FileApprovalIntent, PermissionTargetKind, PolicyEvaluatedFileTargets};
use trogonai_harness_contracts::permission::RuleDecision;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, RoleTarget, TargetRole};
use trogonai_harness_workspace::{AccessScope, PathResolver, ResolveMode};

use crate::mutation::FileExecutionAuthorization;

mod constants;
use constants::SENSITIVE_COMPONENTS;

/// Whether the user wrote a rule that asks about one of these targets.
///
/// A grant already given for the session answers the rule, so a target it
/// covers is not something the user is still being asked about.
#[must_use]
pub fn targets_contain_configured_ask(targets: &PolicyEvaluatedFileTargets) -> bool {
    targets
        .items()
        .iter()
        .any(|target| target.rule == RuleDecision::Ask && !target.session_grant_allowed)
}

/// Whether a reviewer may be asked about this change instead of a person.
///
/// Either the change was prepared here, or the host staged it and its preview
/// is what the reviewer is shown.
#[must_use]
pub fn may_use_auto_review(authorization: &FileExecutionAuthorization<'_>) -> bool {
    (authorization.prepared().is_some() || authorization.retained().is_some())
        && authorization.approval_intent() == Some(FileApprovalIntent::Mutation)
        && !targets_contain_configured_ask(authorization.policy_targets())
}

/// Whether this change may go ahead without a reviewer or a person.
///
/// A native prepared change or host-retained preview must describe a mutation
/// without a configured Ask rule. The change must not disclose file contents,
/// must land inside a directory the session may reach, and must not target a
/// file that decides what runs next.
#[must_use]
pub fn may_bypass_auto_review(scope: &AccessScope, authorization: &FileExecutionAuthorization<'_>) -> bool {
    let target_path = authorization.policy_targets().canonical_target_path();
    authorization.preview().is_some()
        && authorization.approval_intent() == Some(FileApprovalIntent::Mutation)
        && !targets_contain_configured_ask(authorization.policy_targets())
        && !authorization.read_disclosure_required()
        && scope.contains(Path::new(target_path))
        && !sensitive_auto_write_target(target_path)
}

/// Whether a call that only makes a directory may go ahead unwatched.
///
/// Every other structured change the runtime admits without asking is a read; this is the one write that
/// qualifies, because an empty directory is undone by removing it.
///
/// The directory is resolved before it is judged, in create mode, because the
/// question is about where the call lands and not about what the model typed:
/// `../.git/hooks` and `/w/.git/hooks` name the same place and only one of them
/// looks like it. A path that cannot be resolved at all is not admitted here,
/// which leaves the call to the rest of the ladder rather than letting a
/// resolution failure decide it.
pub async fn creation_may_bypass_auto_review(
    scope: &AccessScope,
    resolver: &PathResolver,
    tool: &dyn Tool,
    arguments: &serde_json::Value,
) -> bool {
    let Some(requested) = tool.created_directory(arguments) else {
        return false;
    };
    let Ok(resolved) = scope.resolve(resolver, &requested, ResolveMode::Create).await else {
        return false;
    };
    !sensitive_auto_write_target(&resolved.as_path().to_string_lossy())
}

/// Whether writing here would change what runs the next time something ordinary
/// happens.
#[must_use]
pub fn sensitive_auto_write_target(path: &str) -> bool {
    if path_enters_git_control(path) {
        return true;
    }
    SENSITIVE_COMPONENTS
        .iter()
        .any(|expected| path_contains_component_sequence(path, expected))
}

/// Whether the path names a `.git` entry or anything below one.
///
/// A repository keeps files that decide what runs next well below the top of
/// its git directory: a submodule's `.git/modules/<name>/config` and hooks, a
/// linked worktree's `.git/worktrees/<name>/config.worktree`. A submodule's own
/// `.git` is a file whose `gitdir:` line says which of those directories git
/// reads, so rewriting it points git at any config the writer likes. Listing
/// each of those places would miss the next one, so every path through a `.git`
/// component counts. The comparison ignores ASCII case because `.GIT/hooks` is
/// `.git/hooks` on a case-insensitive filesystem.
fn path_enters_git_control(path: &str) -> bool {
    path.split(is_separator)
        .any(|component| component.eq_ignore_ascii_case(".git"))
}

/// Whether the path walks through these components in order, one after another.
///
/// Matching on whole components is the point: a directory named `.gitignore`
/// does not contain the component `.git`, and a file named `zshrc-backup` is
/// not `.zshrc`.
#[must_use]
pub fn path_contains_component_sequence(path: &str, expected: &[&str]) -> bool {
    let Some(first) = expected.first() else {
        return false;
    };
    let mut matched = 0;
    for component in path.split(is_separator).filter(|part| !part.is_empty()) {
        if component == expected[matched] {
            matched += 1;
            if matched == expected.len() {
                return true;
            }
        } else {
            matched = usize::from(component == *first);
        }
    }
    false
}

/// The targets a reviewer or a rule writer is shown for this change.
#[must_use]
#[expect(clippy::expect_used, reason = "evaluated file targets always name the target itself")]
pub fn file_mutation_permission_targets(targets: &PolicyEvaluatedFileTargets) -> CallTargets {
    let mut items = targets
        .items()
        .iter()
        .map(|item| RoleTarget::new(role_of(item.kind), CallTarget::new(targets.permission_path(item))));
    let primary = items
        .next()
        .expect("evaluated file targets always name the target itself");
    CallTargets::of(primary, items.collect())
}

/// What part one evaluated target plays in the call.
const fn role_of(kind: PermissionTargetKind) -> TargetRole {
    match kind {
        PermissionTargetKind::Target => TargetRole::Target,
        PermissionTargetKind::Parent => TargetRole::Parent,
    }
}

/// Whether this byte ends a path component.
///
/// Both are treated as separators here rather than only the one this build happens to run on,
/// because a path carrying a backslash must not smuggle a component past the check.
const fn is_separator(byte: char) -> bool {
    byte == '/' || byte == '\\'
}
