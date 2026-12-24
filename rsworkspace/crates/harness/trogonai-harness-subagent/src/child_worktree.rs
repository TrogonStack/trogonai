//! The git worktree an isolated child works in, as the runtime remembers and
//! reports it.
//!
//! What git does lives in `trogonai_harness_workspace::worktree`; this module
//! holds what has to outlive the call that made the worktree. The child's
//! control record keeps a [`ChildWorktree`], so a restarted runtime still knows
//! which branch to inspect, which commit the child started from and which
//! checkout to run cleanup from. The parent is told about it through a
//! [`WorktreeReport`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use trogonai_harness_session::WorkspaceRoot;
use trogonai_harness_workspace::worktree::{
    BRANCH_PREFIX, CommitId, IsolationUnavailableError, MAX_REPORTED_PATHS, ProvisionedWorktree, WorktreeBranch,
    WorktreeChanges, WorktreeChildId, WorktreePlan,
};

use crate::control_store::{LoadError, exact_object, require_array, require_bool, require_string};

mod constants;

pub use constants::ISOLATION_UNAVAILABLE;
use constants::{
    BASE_COMMIT_FIELD, BRANCH_FIELD, MAX_BRIEFED_PATHS, PARENT_DIRTY_FIELD, PARENT_DIRTY_TRUNCATED_FIELD,
    PARENT_ROOT_FIELD, PATH_FIELD, RECORD_FIELDS, RECORD_FIELDS_IN_SUBDIRECTORY, REMOVED_FIELD, SUBDIRECTORY_FIELD,
};

/// A worktree record that does not describe one the runtime could have made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the worktree record is not one the runtime writes")]
pub struct InvalidWorktreeRecordError;

/// The former name of [`InvalidWorktreeRecordError`].
pub type InvalidWorktreeRecord = InvalidWorktreeRecordError;

/// The worktree one isolated child was given, as its control record keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildWorktree {
    /// Where the checkout is, which is also the child session's workspace root.
    pub path: PathBuf,
    /// The branch it is on.
    pub branch: WorktreeBranch,
    /// The commit it started from.
    pub base_commit: CommitId,
    /// The top level of the parent's working tree, which cleanup runs from.
    pub parent_root: PathBuf,
    /// Where the parent works within `parent_root`, relative and empty at the
    /// top; the child works in the same place within `path`.
    pub subdirectory: PathBuf,
    /// What the parent had not committed when the child started, and so
    /// never reached the child.
    pub parent_dirty: Vec<String>,
    /// Whether the parent had more uncommitted paths than are named.
    pub parent_dirty_truncated: bool,
    /// Whether cleanup removed the worktree and its branch, because the
    /// child left nothing in them.
    pub removed: bool,
}

impl ChildWorktree {
    /// The record of a worktree just made from `plan`.
    #[must_use]
    pub fn provisioned(plan: &WorktreePlan, worktree: ProvisionedWorktree) -> Self {
        Self {
            path: worktree.path,
            branch: worktree.branch,
            base_commit: worktree.base_commit,
            parent_root: worktree.parent_root,
            subdirectory: plan.subdirectory.clone(),
            parent_dirty: plan.parent_dirty.clone(),
            parent_dirty_truncated: plan.parent_dirty_truncated,
            removed: false,
        }
    }

    /// The worktree as the git operations take it.
    #[must_use]
    pub fn as_provisioned(&self) -> ProvisionedWorktree {
        ProvisionedWorktree {
            path: self.path.clone(),
            branch: self.branch.clone(),
            base_commit: self.base_commit.clone(),
            parent_root: self.parent_root.clone(),
        }
    }

    /// The object a control record keeps under `worktree`.
    #[must_use]
    pub fn render(&self) -> Value {
        let mut object = Map::new();
        object.insert(PATH_FIELD.to_owned(), path_text(&self.path).into());
        object.insert(BRANCH_FIELD.to_owned(), self.branch.as_str().into());
        object.insert(BASE_COMMIT_FIELD.to_owned(), self.base_commit.as_str().into());
        object.insert(PARENT_ROOT_FIELD.to_owned(), path_text(&self.parent_root).into());
        object.insert(
            PARENT_DIRTY_FIELD.to_owned(),
            Value::Array(self.parent_dirty.iter().cloned().map(Value::from).collect()),
        );
        object.insert(
            PARENT_DIRTY_TRUNCATED_FIELD.to_owned(),
            self.parent_dirty_truncated.into(),
        );
        object.insert(REMOVED_FIELD.to_owned(), self.removed.into());
        if !self.subdirectory.as_os_str().is_empty() {
            object.insert(SUBDIRECTORY_FIELD.to_owned(), path_text(&self.subdirectory).into());
        }
        Value::Object(object)
    }

    /// Reads back what [`Self::render`] wrote.
    ///
    /// # Errors
    ///
    /// [`InvalidWorktreeRecordError`] for anything else: a missing or extra field,
    /// a relative path, a subdirectory that is empty or not plainly below
    /// the top level, a branch the runtime would not have named, a commit
    /// that is not a full object id, or more uncommitted paths than are kept.
    pub fn parse(value: &Value) -> Result<Self, InvalidWorktreeRecordError> {
        // The control record's own strict readers, so the worktree is held to
        // exactly the rules the rest of the record is; whatever they refuse is
        // the one way this record can be wrong.
        let invalid = |_: LoadError| InvalidWorktreeRecordError;
        let fields = if value.get(SUBDIRECTORY_FIELD).is_some() {
            RECORD_FIELDS_IN_SUBDIRECTORY
        } else {
            RECORD_FIELDS
        };
        let object = exact_object(value, fields).map_err(invalid)?;
        let text = |key: &str| require_string(object, key).map_err(invalid);
        let flag = |key: &str| require_bool(object, key).map_err(invalid);
        let absolute = |key: &str| {
            let path = PathBuf::from(text(key)?);
            if path.has_root() {
                Ok(path)
            } else {
                Err(InvalidWorktreeRecordError)
            }
        };
        let child = text(BRANCH_FIELD)?
            .strip_prefix(BRANCH_PREFIX)
            .ok_or(InvalidWorktreeRecordError)?;
        let branch = WorktreeBranch::for_child(&WorktreeChildId::new(child).map_err(|_| InvalidWorktreeRecordError)?);
        let dirty = require_array(object, PARENT_DIRTY_FIELD).map_err(invalid)?;
        if dirty.len() > MAX_REPORTED_PATHS {
            return Err(InvalidWorktreeRecordError);
        }
        let parent_dirty = dirty
            .iter()
            .map(|path| path.as_str().map(str::to_owned).ok_or(InvalidWorktreeRecordError))
            .collect::<Result<Vec<_>, _>>()?;
        let subdirectory = if object.contains_key(SUBDIRECTORY_FIELD) {
            let subdirectory = PathBuf::from(text(SUBDIRECTORY_FIELD)?);
            if !is_plain_subdirectory(&subdirectory) {
                return Err(InvalidWorktreeRecordError);
            }
            subdirectory
        } else {
            PathBuf::new()
        };
        Ok(Self {
            path: absolute(PATH_FIELD)?,
            branch,
            base_commit: CommitId::new(text(BASE_COMMIT_FIELD)?).map_err(|_| InvalidWorktreeRecordError)?,
            parent_root: absolute(PARENT_ROOT_FIELD)?,
            subdirectory,
            parent_dirty,
            parent_dirty_truncated: flag(PARENT_DIRTY_TRUNCATED_FIELD)?,
            removed: flag(REMOVED_FIELD)?,
        })
    }

    /// Where in the worktree the child works: the same subdirectory its
    /// parent works in within its own checkout.
    #[must_use]
    pub fn child_root(&self) -> PathBuf {
        self.path.join(&self.subdirectory)
    }

    /// [`Self::child_root`] as the workspace root its child's session is kept
    /// under.
    ///
    /// `None` only for a path that is not UTF-8, which the runtime never
    /// makes: it accepts only a UTF-8 agent home.
    #[must_use]
    pub fn workspace_root(&self) -> Option<WorkspaceRoot> {
        self.child_root().to_str().and_then(WorkspaceRoot::new)
    }

    /// What an inspection shows of the worktree: where it is and what it
    /// started from, with nothing read from git.
    ///
    /// No `changed_files`, because an inspection does not ask git; an empty
    /// list there would read as "nothing changed".
    #[must_use]
    pub fn render_summary(&self) -> Value {
        let mut object = Map::new();
        object.insert(BRANCH_FIELD.to_owned(), self.branch.as_str().into());
        object.insert(BASE_COMMIT_FIELD.to_owned(), self.base_commit.as_str().into());
        object.insert(
            PATH_FIELD.to_owned(),
            if self.removed {
                Value::Null
            } else {
                path_text(&self.path).into()
            },
        );
        object.insert(REMOVED_FIELD.to_owned(), self.removed.into());
        Value::Object(object)
    }

    /// What the child is told at the top of its first turn, so it knows
    /// where it works and what it does not have.
    #[must_use]
    pub fn briefing(&self) -> String {
        let mut text = format!(
            "You are working in your own git worktree at {}, on branch {}, started from commit {}.",
            path_text(&self.path),
            self.branch,
            self.base_commit
        );
        // A parent often writes its own checkout's absolute path into the
        // task. Without this, a model follows that path out of its worktree
        // (seen live: a child `cd`ed into the parent's checkout and committed
        // to the parent's branch).
        if self.subdirectory.as_os_str().is_empty() {
            let _ = write!(
                text,
                " Your parent's checkout is {0}; do not read, edit or run commands there. A path under {0} in your task means the same path under {1}.",
                path_text(&self.parent_root),
                path_text(&self.path)
            );
        } else {
            // The parent works in a subdirectory of its checkout, so the child
            // starts in the same one. The mapping is stated root to root and
            // relative paths are pinned to the child's root: told only that the
            // checkout tops correspond, a model read `svc.txt` from a parent
            // rooted at `svc/` as `svc/svc.txt` and wrote `svc/svc/svc.txt`.
            let _ = write!(
                text,
                " Your workspace root is {child}, which mirrors your parent's {parent}. Relative paths, in your task and in your tool calls, are relative to your workspace root. Your parent's checkout is {top}; do not read, edit or run commands there. A path under {parent} in your task means the same path under {child}, and the rest of that checkout is mirrored under {worktree}.",
                child = path_text(&self.child_root()),
                parent = path_text(&self.parent_root.join(&self.subdirectory)),
                top = path_text(&self.parent_root),
                worktree = path_text(&self.path)
            );
        }
        if self.parent_dirty.is_empty() && !self.parent_dirty_truncated {
            text.push_str(" Your parent had no uncommitted changes when you started.");
        } else {
            text.push_str(
                " Your parent's uncommitted changes were not copied here, so these paths may differ from what your parent sees:",
            );
            for path in self.parent_dirty.iter().take(MAX_BRIEFED_PATHS) {
                let _ = write!(text, " {path};");
            }
            if self.parent_dirty.len() > MAX_BRIEFED_PATHS || self.parent_dirty_truncated {
                text.push_str(" and more.");
            } else {
                text.pop();
                text.push('.');
            }
        }
        text.push_str(
            " Leave your changes in this worktree, committed on this branch or not; your parent reviews them there. Nothing is merged for you.",
        );
        // Removal goes by what git counts as a change, and git does not count
        // ignored files: build output or notes under an ignored path would go
        // with an otherwise unchanged worktree without the child knowing.
        text.push_str(
            " Files git ignores are deleted with this worktree when nothing else changed; commit or un-ignore anything you need to keep.",
        );
        text
    }

    /// `content` with the briefing in front of it.
    #[must_use]
    pub fn brief(&self, content: &str) -> String {
        format!("{}\n\n{content}", self.briefing())
    }
}

/// What the parent is told about an isolated child's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeReport {
    /// The branch the child worked on.
    pub branch: WorktreeBranch,
    /// The commit it started from.
    pub base_commit: CommitId,
    /// Where the worktree is, or `None` once it was removed.
    pub path: Option<PathBuf>,
    /// What the child changed since the base, when that was read.
    pub changed_files: Vec<String>,
    /// Whether more paths changed than are named.
    pub changed_files_truncated: bool,
    /// Whether the worktree and its branch are gone because nothing changed.
    pub removed: bool,
    /// Why the changes could not be read or the worktree removed, when that
    /// went wrong; the worktree is then left where it is.
    pub cleanup_error: Option<String>,
}

impl WorktreeReport {
    /// What the record says, with nothing read from git.
    #[must_use]
    pub fn recorded(worktree: &ChildWorktree) -> Self {
        Self {
            branch: worktree.branch.clone(),
            base_commit: worktree.base_commit.clone(),
            path: (!worktree.removed).then(|| worktree.path.clone()),
            changed_files: Vec::new(),
            changed_files_truncated: false,
            removed: worktree.removed,
            cleanup_error: None,
        }
    }

    /// The worktree as it stands, with what git said changed in it.
    #[must_use]
    pub fn with_changes(worktree: &ChildWorktree, changes: WorktreeChanges) -> Self {
        Self {
            changed_files: changes.changed_files,
            changed_files_truncated: changes.truncated,
            ..Self::recorded(worktree)
        }
    }

    /// The worktree as it stands, with why git could not be asked about it.
    #[must_use]
    pub fn with_error(worktree: &ChildWorktree, error: &impl std::fmt::Display) -> Self {
        Self {
            cleanup_error: Some(error.to_string()),
            ..Self::recorded(worktree)
        }
    }

    /// The object the parent reads under `worktree`.
    ///
    /// `changed_files_truncated` and `cleanup_error` appear only when they say
    /// something, so the common answer stays short.
    #[must_use]
    pub fn render(&self) -> Value {
        let mut object = Map::new();
        object.insert(BRANCH_FIELD.to_owned(), self.branch.as_str().into());
        object.insert(BASE_COMMIT_FIELD.to_owned(), self.base_commit.as_str().into());
        object.insert(
            PATH_FIELD.to_owned(),
            self.path.as_deref().map_or(Value::Null, |path| path_text(path).into()),
        );
        object.insert(
            "changed_files".to_owned(),
            Value::Array(self.changed_files.iter().cloned().map(Value::from).collect()),
        );
        if self.changed_files_truncated {
            object.insert("changed_files_truncated".to_owned(), true.into());
        }
        object.insert(REMOVED_FIELD.to_owned(), self.removed.into());
        if let Some(error) = &self.cleanup_error {
            object.insert("cleanup_error".to_owned(), error.as_str().into());
        }
        Value::Object(object)
    }
}

/// The sentence a refused isolation carries: what went wrong, under its
/// stable code, and what the model can do instead.
#[must_use]
pub fn isolation_refusal_reason(why: &IsolationUnavailableError) -> String {
    format!("{why} ({}). {}", why.code(), why.guidance())
}

/// `body`, one JSON object this crate rendered, with `report` added under
/// `worktree` as its last field.
///
/// Read back as a value rather than spliced as text: JSON objects keep their
/// field order in this workspace, and this crate renders strings and numbers
/// the way the value writes them again, so what was already there comes back
/// unchanged. A body that is not an object comes back as it was.
#[must_use]
pub fn append_worktree(body: &str, report: &WorktreeReport) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(mut object)) => {
            object.insert("worktree".to_owned(), report.render());
            Value::Object(object).to_string()
        }
        _ => body.to_owned(),
    }
}

/// Worktree paths are made from an agent home the runtime only accepts as
/// UTF-8, and from what git printed, which is read as UTF-8, so nothing is
/// lost here.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Whether `path` names a directory below a checkout's top level: relative,
/// not empty, and never climbing.
fn is_plain_subdirectory(path: &Path) -> bool {
    path.components().next().is_some()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

#[cfg(test)]
mod tests;
