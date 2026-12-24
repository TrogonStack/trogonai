//! Tools bound to one workspace root, served again at another.
//!
//! Some tools learn their root when they are built rather than from each call:
//! the file-tool components are admitted to one directory and see nothing
//! outside it. A child agent working in a worktree of its own needs those
//! tools admitted to its worktree, not to the checkout the launch composed
//! them for, or its reads and edits land in its parent's files while its shell
//! runs in its own.

use std::path::Path;

use trogonai_harness_tooling::Registry;

/// Why a registry could not be served at another workspace root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the workspace tools cannot be served at {root}: {reason}")]
pub struct WorkspaceToolsUnavailableError {
    /// The root they were asked for.
    pub root: String,
    /// What the composition said went wrong.
    pub reason: String,
}

/// Former name of [`WorkspaceToolsUnavailableError`].
pub type WorkspaceToolsUnavailable = WorkspaceToolsUnavailableError;

/// Rebuilds the root-bound tools of a registry for another workspace root.
///
/// Supplied by the composition that built those tools, since only it knows
/// which tools are bound to a root and how to bind them again.
pub trait WorkspaceTools {
    /// `registry`, with every tool bound to a workspace root replaced by one
    /// admitted to `root` alone, and every other tool as it was.
    ///
    /// # Errors
    ///
    /// [`WorkspaceToolsUnavailableError`] when the replacements cannot be built.
    fn rooted_at(&self, registry: &Registry, root: &Path) -> Result<Registry, WorkspaceToolsUnavailableError>;
}

/// The registry a child rooted at `child_root` runs with.
///
/// A child that works where the launch does gets `registry` unchanged. One
/// rooted anywhere else gets the root-bound tools rebuilt there, and with no
/// way to rebuild them it gets nothing: a child isolated from its parent's
/// checkout must never be handed tools that still reach into it.
///
/// # Errors
///
/// [`WorkspaceToolsUnavailableError`] when the child's root differs and the tools
/// cannot be rebuilt for it.
pub fn registry_for_root(
    registry: &Registry,
    launch_root: &Path,
    child_root: &Path,
    tools: Option<&dyn WorkspaceTools>,
) -> Result<Registry, WorkspaceToolsUnavailableError> {
    if child_root == launch_root {
        return Ok(registry.clone());
    }
    match tools {
        Some(tools) => tools.rooted_at(registry, child_root),
        None => Err(WorkspaceToolsUnavailableError {
            root: child_root.display().to_string(),
            reason: "this host cannot rebind its workspace tools".to_owned(),
        }),
    }
}

/// `registry`, with each tool it holds that `replacements` also names swapped
/// for the replacement.
///
/// A replacement `registry` does not hold is left out, so rebinding never
/// offers a child a tool its parent was not offered.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "a name just removed from the registry is free to register again"
)]
pub fn replacing(registry: &Registry, replacements: &Registry) -> Registry {
    let mut rebound = registry.clone();
    for tool in replacements.tools() {
        let name = &tool.spec().name;
        if rebound.remove(name).is_some() {
            rebound
                .register(std::sync::Arc::clone(tool))
                .expect("the name was just freed");
        }
    }
    rebound
}

#[cfg(test)]
mod tests;
