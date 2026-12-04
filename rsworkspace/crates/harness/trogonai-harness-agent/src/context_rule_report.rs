//! What became of each project instruction file a gather looked at, in the
//! shape telemetry reports it.
//!
//! The provider knows which files it showed the model, which it cut short and
//! which it left out, and why. Without this that knowledge ends at the
//! provider: the model sees tags naming the files, a person sees a notice only
//! when something was left out, and nothing an operator can query says which
//! rules a turn ran under. Each report here becomes one
//! `trogonai.context.rule` event.
//!
//! Paths are made relative before they leave the provider, because an
//! absolute path names whoever's machine it is and telemetry leaves the
//! machine.

use std::path::{Component, Path};

use trogonai_harness_types::path::{is_absolute, path_inside, relative};

pub use trogonai_harness_telemetry::{ContextRuleAction, ContextRuleOmission, ContextRuleScope};

use crate::context_contract::OmissionReason;
use crate::project_context::{InstructionScopeMetadata, StructuredProviderContext};

/// One instruction file and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRuleReport {
    /// What the provider calls the file, to tell two reports apart when
    /// their paths read alike. It stays in the process; only `path` is sent.
    pub source: String,
    /// The file, relative to the workspace, `~/` for one under home, or
    /// `../` for one above the workspace.
    pub path: String,
    /// Which rules it holds, when the provider got far enough to know.
    pub scope: Option<ContextRuleScope>,
    /// What became of it.
    pub action: ContextRuleAction,
}

/// The reports for a selection: every file shown and every file left out.
///
/// `shown` limits which included files count as shown, for a later selection
/// that drops what the turn has already seen; `None` keeps them all.
#[must_use]
pub fn reports(
    structured: &StructuredProviderContext,
    shown: Option<&[String]>,
    workspace_root: &Path,
    home: Option<&str>,
) -> Vec<ContextRuleReport> {
    // Sources under home are spelled from home as the provider resolved it,
    // which differs from the configured spelling when a parent is a link.
    let homes: Vec<&str> = structured.home_root.as_deref().into_iter().chain(home).collect();
    let relative = |source: &str| relative_path(source, workspace_root, &homes);
    let mut reports: Vec<ContextRuleReport> = structured
        .included
        .iter()
        .filter(|rule| shown.is_none_or(|shown| shown.contains(&rule.source)))
        .map(|rule| {
            let bytes = u64::try_from(rule.included_bytes).unwrap_or(u64::MAX);
            let revision = structured
                .context
                .source_stamps
                .iter()
                .find(|stamp| stamp.source == rule.source)
                .map_or_else(
                    || trogonai_harness_types::hex::encode(&rule.content_revision),
                    |stamp| stamp.revision.to_string(),
                );
            let observed_bytes = structured
                .truncations
                .iter()
                .find(|cut| cut.source == rule.source)
                .map(|cut| u64::try_from(cut.observed_bytes).unwrap_or(u64::MAX));
            let action = ContextRuleAction::shown(bytes, revision, observed_bytes);
            ContextRuleReport {
                source: rule.source.clone(),
                path: relative(&rule.source),
                scope: Some(rule_scope(&rule.scope)),
                action,
            }
        })
        .collect();
    reports.extend(structured.omissions.iter().map(|omission| ContextRuleReport {
        source: omission.source.clone(),
        path: relative(&omission.source),
        scope: None,
        action: ContextRuleAction::Omitted(omission_reason(omission.reason)),
    }));
    reports
}

const fn rule_scope(scope: &InstructionScopeMetadata) -> ContextRuleScope {
    match scope {
        InstructionScopeMetadata::Global => ContextRuleScope::Global,
        InstructionScopeMetadata::Ancestor(_) => ContextRuleScope::Ancestor,
        InstructionScopeMetadata::Workspace => ContextRuleScope::Workspace,
        InstructionScopeMetadata::Subtree(_) => ContextRuleScope::Subtree,
    }
}

const fn omission_reason(reason: OmissionReason) -> ContextRuleOmission {
    match reason {
        OmissionReason::HomeUnavailable => ContextRuleOmission::HomeUnavailable,
        OmissionReason::HomeOutsideWorkspace => ContextRuleOmission::HomeOutsideWorkspace,
        OmissionReason::UnsafeTarget => ContextRuleOmission::UnsafeTarget,
        OmissionReason::Unreadable => ContextRuleOmission::Unreadable,
        OmissionReason::Oversized => ContextRuleOmission::Oversized,
        OmissionReason::NonRegular => ContextRuleOmission::NonRegular,
        OmissionReason::Symlink => ContextRuleOmission::Symlink,
        OmissionReason::SelectionCap => ContextRuleOmission::SelectionCap,
        OmissionReason::TotalLimit => ContextRuleOmission::TotalLimit,
    }
}

/// `source` without the part of it that names the machine.
///
/// Inside the workspace it is relative to the workspace, and the workspace
/// itself is `.`; home itself is `~`; above the workspace it climbs with
/// `../`; elsewhere under home (any of `homes`, the spellings of one home
/// directory) it starts with `~/`. Anywhere else only the
/// file name is kept, and so it is for a relative path or one that climbs
/// with `..`, whose place cannot be told without the file system. A label
/// that is not a path, such as `HOME`, is kept as it is.
#[must_use]
pub fn relative_path(source: &str, workspace_root: &Path, homes: &[&str]) -> String {
    let path = Path::new(source);
    if !source.contains(['/', '\\']) {
        return source.to_owned();
    }
    if !is_absolute(path)
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return file_name(source);
    }
    // A filesystem root is no anchor: everything is below it, so a path
    // relative to it is the whole path again.
    let homes = homes.iter().filter(|home| Path::new(home).parent().is_some());
    if workspace_root.parent().is_none() {
        return file_name(source);
    }
    if homes.clone().any(|home| path == Path::new(home)) {
        return "~".to_owned();
    }
    // Inside the workspace, or in a directory the workspace sits below.
    if path_inside(workspace_root, path) || path.parent().is_some_and(|parent| path_inside(parent, workspace_root)) {
        let inside = slashed(&relative(workspace_root, path));
        // The workspace itself, the source of an omission about the workspace.
        return if inside.is_empty() { ".".to_owned() } else { inside };
    }
    if let Some(under) = homes.filter_map(|home| path.strip_prefix(home).ok()).next() {
        return format!("~/{}", slashed(under));
    }
    file_name(source)
}

/// The last part of `source`, split at either separator, so a Windows path
/// named on another system keeps only its name too. A trailing separator,
/// as on a directory, is skipped.
fn file_name(source: &str) -> String {
    source
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
