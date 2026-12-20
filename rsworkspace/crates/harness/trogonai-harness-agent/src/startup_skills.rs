//! Reading a workspace's skill catalog once, at startup.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{Environment, FileSystem, profile_home, selected_profile};
use trogonai_harness_skills::{
    RootPolicy, Skill, SkillDiagnostic, SkillHost, SymlinkAuthorities, load_visible_skills_with_authorities,
};
use trogonai_harness_types::Profile;

/// A workspace's skill catalog, and everywhere discovery could not read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LoadedSkills {
    /// The managed install directory the catalog was read under.
    pub dir: PathBuf,
    /// The catalog, in root order and then in name order within each root.
    pub skills: Vec<Skill>,
    /// What could not be read, in the order it was met.
    pub diagnostics: Vec<SkillDiagnostic>,
}

/// Resolves the home directory skills discovery reads under.
///
/// A machine that names no home has nowhere managed skills could live. `HOME`
/// is canonicalized first, falling back to the configured value on any error,
/// so a symlinked home resolves the same read authority the rest of the
/// session uses.
pub async fn resolve_skills_home(environment: &dyn Environment, files: &dyn FileSystem) -> Option<PathBuf> {
    let configured_home = profile_home(environment)?.into_path_buf();
    Some(files.canonicalize(&configured_home).await.unwrap_or(configured_home))
}

/// Reads the managed skills directory under `HOME` and every other visible
/// root, admitting linked skills that resolve into `authorities`.
///
/// A machine that names no home has nowhere managed skills could live, so this
/// answers with the empty catalog rather than asking the filesystem anything.
pub async fn load_skills(
    environment: &dyn Environment,
    host: SkillHost<'_>,
    workspace_root: &Path,
    policy: &RootPolicy<'_>,
    authorities: &SymlinkAuthorities,
) -> LoadedSkills {
    let Some(profile) = selected_profile(environment).ok().flatten() else {
        return LoadedSkills::default();
    };
    let home = resolve_skills_home(environment, host.files()).await;
    let profile = if environment
        .var("TROGONAI_AGENT_HOME")
        .is_some_and(|value| !value.is_empty())
    {
        profile
    } else {
        home.as_ref().map_or(profile, Profile::in_home)
    };
    let dir = profile.managed_skills_dir();
    let discovery =
        load_visible_skills_with_authorities(host, Some(workspace_root), home.as_deref(), &dir, policy, authorities)
            .await;

    LoadedSkills {
        dir,
        skills: discovery.skills,
        diagnostics: discovery.diagnostics,
    }
}

#[cfg(test)]
mod tests;
