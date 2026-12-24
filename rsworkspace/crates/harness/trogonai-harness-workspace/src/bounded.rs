//! Resolving a mutation target one open directory at a time.
//!
//! A link found part-way through is not followed here either. It is expanded
//! into a new path and the whole walk starts over from the root, which is what
//! keeps the containment check meaningful: the rewritten path is checked before
//! anything is opened along it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::{Child, Directory, DirectoryTree, FsError};
use trogonai_harness_types::{MAX_FILE_TARGET_COMPONENTS, PathSpan, path};

use crate::resolve::{Anchor, PathResolver, ResolveError, ResolveMode, TRIMMED};
use crate::root::WorkspaceRoot;

mod constants;
pub use constants::MAX_SYMBOLIC_LINK_EXPANSIONS;

/// Where a mutation target is, and what authorizes reaching it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedTarget {
    canonical_path: String,
    anchor_path_end: usize,
    anchor_is_external: bool,
    relative_components: Vec<PathSpan>,
}

impl BoundedTarget {
    /// The path the mutation would touch, fully resolved.
    #[must_use]
    pub fn canonical_path(&self) -> &str {
        &self.canonical_path
    }

    /// How much of the canonical path the anchor directory covers.
    #[must_use]
    pub const fn anchor_path_end(&self) -> usize {
        self.anchor_path_end
    }

    /// The anchor's own path.
    #[must_use]
    pub fn anchor_path(&self) -> &str {
        &self.canonical_path[..self.anchor_path_end]
    }

    /// Whether the anchor sits outside the workspace.
    #[must_use]
    pub const fn anchor_is_external(&self) -> bool {
        self.anchor_is_external
    }

    /// The components below the anchor, in order, tiling the rest of the path.
    #[must_use]
    pub fn relative_components(&self) -> &[PathSpan] {
        &self.relative_components
    }

    /// One component's text.
    #[must_use]
    pub fn component(&self, span: PathSpan) -> &str {
        &self.canonical_path[span.start..span.end]
    }

    /// The canonical path, consuming the target.
    #[must_use]
    pub fn into_canonical_path(self) -> String {
        self.canonical_path
    }
}

/// Why a bounded resolution failed.
#[derive(Debug, thiserror::Error)]
pub enum BoundedResolveError {
    /// The input was unusable, escaped the workspace, or the host refused.
    #[error(transparent)]
    Path(#[from] ResolveError),
    /// The path has more components than the proof will carry.
    #[error("the path has more than {0} components")]
    TooManyPathComponents(usize),
    /// Links led back to where they started, or nested too deeply.
    #[error("too many symbolic links while resolving the path")]
    SymLinkLoop,
}

/// What one pass over the path produced.
enum Step {
    /// A link was expanded; this is the path to walk instead.
    Restart(String),
    /// The walk reached the target.
    Complete {
        path: String,
        anchor_path_end: usize,
        components: Vec<PathSpan>,
    },
}

/// Resolves mutation targets by walking open directories.
pub struct BoundedResolver {
    tree: Arc<dyn DirectoryTree>,
    home: Option<PathBuf>,
    component_limit: usize,
}

impl BoundedResolver {
    /// Builds a resolver with no home directory, so `~` cannot be expanded.
    #[must_use]
    pub fn new(tree: Arc<dyn DirectoryTree>) -> Self {
        Self {
            tree,
            home: None,
            component_limit: MAX_FILE_TARGET_COMPONENTS,
        }
    }

    /// Supplies the directory `~` expands to.
    ///
    /// Passed in rather than read from the environment, for the same reason
    /// [`PathResolver::with_home`] takes it: the resolver runs on hosts that have no
    /// environment.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Lowers how many components below the anchor a target may have.
    ///
    /// Values above [`MAX_FILE_TARGET_COMPONENTS`] are clamped to it, because the proof that
    /// consumes the result refuses anything longer regardless.
    #[must_use]
    pub const fn with_component_limit(mut self, limit: usize) -> Self {
        self.component_limit = if limit > MAX_FILE_TARGET_COMPONENTS {
            MAX_FILE_TARGET_COMPONENTS
        } else {
            limit
        };
        self
    }

    /// Resolves one mutation target.
    ///
    /// # Errors
    ///
    /// Returns [`BoundedResolveError`] when the input is unusable, when a
    /// workspace-scoped path lands outside the workspace, when the target has
    /// more components than the proof carries, or when the host refuses.
    pub async fn resolve(
        &self,
        root: &WorkspaceRoot,
        input: &str,
        mode: ResolveMode,
    ) -> Result<BoundedTarget, BoundedResolveError> {
        let cleaned = input.trim_matches(TRIMMED);
        if cleaned.is_empty() {
            return Err(ResolveError::Empty.into());
        }

        let (mut pending, external_intent) = self.anchor(root, cleaned)?;
        let mut expansions = 0_usize;

        loop {
            let step = self.traverse(root, &pending, mode, &mut expansions).await?;
            match step {
                Step::Restart(rewritten) => {
                    Self::require_inside(root, external_intent, &rewritten)?;
                    pending = rewritten;
                }
                Step::Complete {
                    path,
                    anchor_path_end,
                    components,
                } => {
                    Self::require_inside(root, external_intent, &path)?;
                    return Ok(BoundedTarget {
                        anchor_is_external: !root.contains(Path::new(&path[..anchor_path_end])),
                        canonical_path: path,
                        anchor_path_end,
                        relative_components: components,
                    });
                }
            }
        }
    }

    /// The absolute path an input names, and whether it asked to leave.
    fn anchor(&self, root: &WorkspaceRoot, cleaned: &str) -> Result<(String, bool), ResolveError> {
        let (absolute, external) = match PathResolver::classify(cleaned)? {
            Anchor::Absolute(absolute) => (path::normalize(Path::new(absolute)), true),
            Anchor::Home(relative) => {
                let home = self.home.as_ref().ok_or(ResolveError::HomeNotSet)?;
                if home.as_os_str().is_empty() || !path::is_absolute(home) {
                    return Err(ResolveError::InvalidPath {
                        path: home.display().to_string(),
                        reason: "home directory is not absolute",
                    });
                }
                (path::resolve_against(home, Path::new(relative)), true)
            }
            Anchor::Workspace(relative) => {
                let absolute = root.join(relative);
                let external = !root.contains(&absolute);
                (absolute, external)
            }
        };

        let text = absolute
            .into_os_string()
            .into_string()
            .map_err(|raw| ResolveError::InvalidPath {
                path: PathBuf::from(raw).display().to_string(),
                reason: "path is not valid UTF-8",
            })?;
        Ok((text, external))
    }

    /// Refuses a path that left the workspace without the input asking to.
    fn require_inside(root: &WorkspaceRoot, external_intent: bool, candidate: &str) -> Result<(), ResolveError> {
        if external_intent || root.contains(Path::new(candidate)) {
            return Ok(());
        }
        Err(ResolveError::PathOutsideWorkspace(PathBuf::from(candidate)))
    }

    /// Walks the path from the root, opening every directory along the way.
    async fn traverse(
        &self,
        root: &WorkspaceRoot,
        absolute: &str,
        mode: ResolveMode,
        expansions: &mut usize,
    ) -> Result<Step, BoundedResolveError> {
        let mut path = String::from("/");
        let mut components: Vec<PathSpan> = Vec::new();
        let workspace_target = root.contains(Path::new(absolute));
        // A workspace at the filesystem root is its own anchor before a single
        // component is walked, because no component can make the path enter it.
        let mut workspace_anchor_end = (workspace_target && root.as_path() == Path::new("/")).then_some(1_usize);

        let mut current = self.tree.root().await.map_err(ResolveError::Fs)?;

        let names: Vec<&str> = absolute.split('/').filter(|name| !name.is_empty()).collect();
        let Some((last, leading)) = names.split_last() else {
            return Ok(Step::Complete {
                path,
                anchor_path_end: 1,
                components,
            });
        };

        for (index, name) in leading.iter().enumerate() {
            let parent_path_end = path.len();
            let span = append_component(&mut path, name);

            let child = match current.open_child(name).await {
                Ok(child) => child,
                Err(FsError::NotFound(_)) => {
                    if mode == ResolveMode::Existing {
                        return Err(ResolveError::Fs(FsError::NotFound(PathBuf::from(path))).into());
                    }
                    self.push(&mut components, span)?;
                    for missing in leading[index + 1..].iter().chain(std::iter::once(last)) {
                        let missing_span = append_component(&mut path, missing);
                        self.push(&mut components, missing_span)?;
                    }
                    let anchor_path_end = anchor_end(workspace_target, workspace_anchor_end, parent_path_end, &path)?;
                    return Ok(Step::Complete {
                        path,
                        anchor_path_end,
                        components,
                    });
                }
                Err(other) => return Err(ResolveError::Fs(other).into()),
            };

            let next = match child {
                Child::Directory(next) => next,
                Child::SymLink => {
                    let suffix = &names[index + 1..];
                    let rewritten =
                        expand_link(current.as_ref(), name, &path[..parent_path_end], suffix, expansions).await?;
                    return Ok(Step::Restart(rewritten));
                }
            };
            current = next;

            if workspace_target {
                if workspace_anchor_end.is_none() {
                    if Path::new(&path) == root.as_path() {
                        workspace_anchor_end = Some(path.len());
                    }
                } else {
                    self.push(&mut components, span)?;
                }
            }
        }

        let parent_path_end = path.len();
        let span = append_component(&mut path, last);

        match current.child_identity(last).await {
            Ok(_) => {}
            Err(FsError::NotFound(_)) => {
                if mode == ResolveMode::Existing {
                    return Err(ResolveError::Fs(FsError::NotFound(PathBuf::from(path))).into());
                }
                self.push(&mut components, span)?;
                let anchor_path_end = anchor_end(workspace_target, workspace_anchor_end, parent_path_end, &path)?;
                return Ok(Step::Complete {
                    path,
                    anchor_path_end,
                    components,
                });
            }
            Err(other) => return Err(ResolveError::Fs(other).into()),
        }

        // The workspace root named as the target is its own anchor with nothing
        // below it, which is a shape the mutation proof refuses outright. The
        // refusal belongs to the proof rather than here, so the target is
        // reported as it is.
        if workspace_target && Path::new(&path) == root.as_path() {
            let anchor_path_end = path.len();
            return Ok(Step::Complete {
                path,
                anchor_path_end,
                components: Vec::new(),
            });
        }

        self.push(&mut components, span)?;
        let anchor_path_end = anchor_end(workspace_target, workspace_anchor_end, parent_path_end, &path)?;
        Ok(Step::Complete {
            path,
            anchor_path_end,
            components,
        })
    }

    fn push(&self, components: &mut Vec<PathSpan>, span: PathSpan) -> Result<(), BoundedResolveError> {
        if components.len() >= self.component_limit {
            return Err(BoundedResolveError::TooManyPathComponents(self.component_limit));
        }
        components.push(span);
        Ok(())
    }
}

/// Where the anchor ends, given what the walk saw.
///
/// A target inside the workspace anchors on the workspace, wherever the walk
/// entered it. A target outside anchors on its own parent, which is as far as
/// the walk can vouch for.
fn anchor_end(
    workspace_target: bool,
    workspace_anchor_end: Option<usize>,
    parent_path_end: usize,
    path: &str,
) -> Result<usize, ResolveError> {
    if !workspace_target {
        return Ok(parent_path_end);
    }
    workspace_anchor_end.ok_or_else(|| ResolveError::PathOutsideWorkspace(PathBuf::from(path)))
}

/// Rewrites the path with an intermediate link expanded in place.
///
/// The link's text is joined to the *parent* of the link rather than to the link
/// itself, and the untouched remainder of the original path is appended after
/// it. Nothing is opened here: the rewritten path goes back through the
/// containment check and is walked again from the root.
async fn expand_link(
    parent: &dyn Directory,
    name: &str,
    parent_path: &str,
    suffix: &[&str],
    expansions: &mut usize,
) -> Result<String, BoundedResolveError> {
    if *expansions >= MAX_SYMBOLIC_LINK_EXPANSIONS {
        return Err(BoundedResolveError::SymLinkLoop);
    }
    *expansions += 1;

    let target = parent.read_child_link(name).await.map_err(ResolveError::Fs)?;
    let target = target
        .to_str()
        .ok_or_else(|| invalid(&target.display().to_string(), "link target is not valid UTF-8"))?;
    if target.is_empty() {
        return Err(invalid(name, "link target is empty").into());
    }

    let mut resolved = if path::is_absolute(Path::new(target)) {
        String::from("/")
    } else {
        parent_path.to_owned()
    };
    extend_normalized(&mut resolved, target)?;
    for name in suffix {
        extend_normalized(&mut resolved, name)?;
    }
    Ok(resolved)
}

/// Appends one already-checked component and reports where it landed.
fn append_component(path: &mut String, name: &str) -> PathSpan {
    if path.len() > 1 {
        path.push('/');
    }
    let start = path.len();
    path.push_str(name);
    PathSpan { start, end: path.len() }
}

/// Appends a raw path fragment, resolving `.` and `..` as it goes.
///
/// Used for link text, which is whatever was written into the link and so may
/// climb, repeat separators, or name nothing.
fn extend_normalized(path: &mut String, raw: &str) -> Result<(), BoundedResolveError> {
    if raw.contains('\0') {
        return Err(invalid(raw, "path contains a NUL byte").into());
    }
    for name in raw.split('/') {
        match name {
            "" | "." => {}
            ".." => pop_component(path),
            _ => {
                append_component(path, name);
            }
        }
    }
    Ok(())
}

/// Drops the last component, stopping at the filesystem root.
fn pop_component(path: &mut String) {
    if path.len() <= 1 {
        return;
    }
    let cut = path.rfind('/').unwrap_or(0);
    path.truncate(if cut == 0 { 1 } else { cut });
}

fn invalid(path: &str, reason: &'static str) -> ResolveError {
    ResolveError::InvalidPath {
        path: path.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests;
