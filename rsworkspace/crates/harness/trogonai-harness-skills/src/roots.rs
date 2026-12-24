//! Where discovery looks for skills, before it looks.
//!
//! Deciding where to look is separate from looking, because the answer depends
//! on nothing but the workspace, the home directory and the product's own
//! policy. A caller can print the list, a test can assert on it, and a host that
//! cannot read a directory at all can still say which directories it would have
//! read.
//!
//! Every root a workspace contributes carries the ancestor it was found under as
//! its read authority. A skill under `/work/.trogonai-agent/skills` may be a link, and the
//! link may lead anywhere; the authority is what decides whether following it
//! leaves the area the workspace was allowed to read. A root that is not a
//! workspace root has no such ancestor and carries no authority, which is why
//! the managed install directory never resolves a link at all.

use std::path::{Path, PathBuf};

use crate::contract::{RootPolicy, RootSpec, SkillSource};

mod constants;
pub use constants::{GLOBAL_ROOTS, ROOT_POLICY, WORKSPACE_ROOTS};

/// One directory discovery will read, and what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoot {
    /// The directory itself.
    pub path: PathBuf,
    /// Which convention the skills inside it follow.
    pub source: SkillSource,
    /// The directory a link inside this root may not lead out of.
    ///
    /// `None` means links are not followed here at all.
    pub read_authority: Option<PathBuf>,
}

/// Every directory discovery would read, nearest workspace root first.
///
/// The order is the order a person would expect their own catalog in: what the
/// workspace says, then what the product installed, then what the person's home
/// directory says. A directory named twice is read once, keeping the first
/// meaning it was given, so a workspace root that also appears as a global root
/// stays a workspace root.
#[must_use]
pub fn visible_skill_roots(
    workspace_root: Option<&Path>,
    home: Option<&Path>,
    managed_skills_dir: &Path,
    policy: &RootPolicy<'_>,
) -> Vec<SkillRoot> {
    visible_skill_roots_within(workspace_root, home, managed_skills_dir, policy, None)
}

/// Like [`visible_skill_roots`], with the outermost workspace directory named.
///
/// `project_boundary` is the last directory the workspace walk reads, for a
/// workspace whose home directory marks no boundary. Finding it takes a look at
/// the filesystem, which a pure function cannot take, so the caller decides and
/// says. `None` leaves the walk to stop at home or at the filesystem root.
#[must_use]
pub fn visible_skill_roots_within(
    workspace_root: Option<&Path>,
    home: Option<&Path>,
    managed_skills_dir: &Path,
    policy: &RootPolicy<'_>,
    project_boundary: Option<&Path>,
) -> Vec<SkillRoot> {
    let mut roots: Vec<SkillRoot> = Vec::new();

    if let Some(workspace_root) = workspace_root {
        append_workspace_roots(
            &mut roots,
            workspace_root,
            home,
            project_boundary,
            policy.workspace_roots,
        );
    }

    if let Some(source) = policy.managed_root_source {
        append_root(&mut roots, managed_skills_dir.to_path_buf(), source, None);
    }

    if let Some(home) = home {
        for spec in policy.global_roots {
            append_spec_root(&mut roots, home, *spec);
        }
    }

    roots
}

/// Every workspace root, from the workspace outward.
///
/// The walk climbs so that a skill defined nearer the work wins the picker's
/// order, and stops at the home directory rather than at the filesystem root:
/// past home the directories belong to the person rather than to the project,
/// and their skills arrive through the global roots with the home directory as
/// their authority instead.
///
/// When home is not above the workspace the walk never meets it, so the caller
/// may name a `project_boundary` to stop after instead.
fn append_workspace_roots(
    roots: &mut Vec<SkillRoot>,
    workspace_root: &Path,
    home: Option<&Path>,
    project_boundary: Option<&Path>,
    specs: &[RootSpec<'_>],
) {
    let mut current = Some(workspace_root);
    while let Some(directory) = current {
        if home == Some(directory) {
            break;
        }
        for spec in specs {
            append_spec_root(roots, directory, *spec);
        }
        if project_boundary == Some(directory) {
            break;
        }
        current = directory.parent();
    }
}

/// Which workspace skill root `relative` is, or lies under.
///
/// `relative` is taken from the workspace root. A link anywhere under one of
/// [`WORKSPACE_ROOTS`] may lead as far as the loader's read authorities allow,
/// while a link anywhere else is followed only within the workspace, so a
/// checker that follows links the way the loader does asks this rather than
/// restating the layout.
#[must_use]
pub fn workspace_skill_root_of(relative: &Path) -> Option<SkillSource> {
    WORKSPACE_ROOTS
        .iter()
        .find(|spec| relative.starts_with(spec.path.as_path()))
        .map(|spec| spec.source)
}

/// Which workspace root `relative` is a skill file of, when the loader reads it.
///
/// `relative` is taken from the workspace root. The loader reads exactly
/// `<root>/<skill>/SKILL.md` for each of [`WORKSPACE_ROOTS`], one directory
/// level under the root, so anything deeper or elsewhere is never read, even
/// when it is named `SKILL.md`. A checker that decides which files to look at
/// asks this rather than restating the layout.
#[must_use]
pub fn workspace_skill_file_source(relative: &Path) -> Option<SkillSource> {
    let skill_dir = relative.parent()?;
    if relative.file_name()? != crate::diagnostic::SKILL_FILE_NAME {
        return None;
    }
    let skill_root = skill_dir.parent()?;
    WORKSPACE_ROOTS
        .iter()
        .find(|spec| spec.path.as_path() == skill_root)
        .map(|spec| spec.source)
}

/// One root named relative to a base, authorized against that base.
fn append_spec_root(roots: &mut Vec<SkillRoot>, base: &Path, spec: RootSpec<'_>) {
    append_root(
        roots,
        base.join(spec.path.as_path()),
        spec.source,
        Some(base.to_path_buf()),
    );
}

/// Records a root, unless the same directory is already recorded.
fn append_root(roots: &mut Vec<SkillRoot>, path: PathBuf, source: SkillSource, read_authority: Option<PathBuf>) {
    if roots.iter().any(|root| root.path == path) {
        return;
    }
    roots.push(SkillRoot {
        path,
        source,
        read_authority,
    });
}

#[cfg(test)]
mod tests;
