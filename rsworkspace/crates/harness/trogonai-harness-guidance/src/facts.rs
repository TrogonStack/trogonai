//! What the workspace holds that a guidance file's references are checked against.
//!
//! Every fact is optional in the sense that matters: a fact that could not be
//! established is recorded as unknown rather than empty, and a check against an
//! unknown fact reports nothing. A missing `package.json` means "cannot say
//! whether `pnpm run build` exists", not "it does not".

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use trogonai_harness_skills::SkillDiagnosticCause;

/// A JavaScript package manager, told apart by the lockfile it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackageManager {
    /// `pnpm`, `pnpm-lock.yaml`.
    Pnpm,
    /// `npm`, `package-lock.json`.
    Npm,
    /// `yarn`, `yarn.lock`.
    Yarn,
    /// `bun`, `bun.lock` or `bun.lockb`.
    Bun,
}

impl PackageManager {
    /// Every manager, in a fixed order.
    pub const ALL: [Self; 4] = [Self::Pnpm, Self::Npm, Self::Yarn, Self::Bun];

    /// The manager a program name runs.
    #[must_use]
    pub fn from_program(program: &str) -> Option<Self> {
        match program {
            "pnpm" => Some(Self::Pnpm),
            "npm" => Some(Self::Npm),
            "yarn" => Some(Self::Yarn),
            "bun" => Some(Self::Bun),
            _ => None,
        }
    }

    /// The program name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pnpm => "pnpm",
            Self::Npm => "npm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }

    /// The lockfiles this manager writes.
    #[must_use]
    pub const fn lockfiles(self) -> &'static [&'static str] {
        match self {
            Self::Pnpm => &["pnpm-lock.yaml"],
            Self::Npm => &["package-lock.json", "npm-shrinkwrap.json"],
            Self::Yarn => &["yarn.lock"],
            Self::Bun => &["bun.lock", "bun.lockb"],
        }
    }
}

/// The names one task runner knows, or that they could not be determined.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Known {
    /// The full set.
    Names(BTreeSet<String>),
    /// Not established: no manifest, an unreadable one, or one that pulls in
    /// definitions from elsewhere.
    #[default]
    Unknown,
}

impl Known {
    /// Whether `name` is known to be absent. `false` when the set is unknown.
    #[must_use]
    pub fn lacks(&self, name: &str) -> bool {
        match self {
            Self::Names(names) => !names.contains(name),
            Self::Unknown => false,
        }
    }
}

/// What the workspace holds, as far as guidance checks need to know.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceFacts {
    /// Workspace-relative paths that exist, files and directories alike.
    pub existing: BTreeSet<PathBuf>,
    /// Workspace-relative paths that were looked for and are not there.
    pub missing: BTreeSet<PathBuf>,
    /// `package.json` scripts, keyed by the directory holding the manifest.
    /// Every manifest in the workspace is here: guidance says "run from
    /// `packages/client`" in prose, so any of them may be the one meant.
    pub package_scripts: BTreeMap<PathBuf, Known>,
    /// mise tasks for the workspace root.
    pub mise_tasks: Known,
    /// Cargo package names in the workspace.
    pub cargo_packages: Known,
    /// Lockfiles at the workspace root, by the manager that writes them.
    pub lockfiles: BTreeMap<PackageManager, String>,
    /// Directory names the workspace ignores (`target`, `node_modules`, ...),
    /// under which a missing path is a build output, not a stale reference.
    pub ignored_names: BTreeSet<String>,
    /// Skill files the skill loader would skip, and why, keyed by the
    /// workspace-relative `SKILL.md` path.
    pub skipped_skills: BTreeMap<PathBuf, SkillDiagnosticCause>,
    /// Skills that share a name with another skill the loader reads, keyed by
    /// the workspace-relative `SKILL.md` path.
    pub duplicate_skills: BTreeMap<PathBuf, DuplicateSkill>,
    /// Where listing the skill roots stopped at the walk budget, when it did.
    pub skill_catalog_cut: Option<SkillCatalogCut>,
    /// Where a walk stopped short of a limit (the entry budget, the depth
    /// limit, or both), and what it was looking for.
    pub walk_cuts: Vec<WalkCut>,
    /// Guidance files found by walking that resolve outside the workspace
    /// through a link, so they were not read.
    pub outside_workspace: BTreeSet<PathBuf>,
    /// `AGENTS.md` links whose target leaves the directory holding them, which
    /// the agent's instruction loader refuses, so lint did not read them.
    pub unloaded_instructions: BTreeSet<PathBuf>,
}

/// A walk stopped at a limit, so files past where it stopped were not seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkCut {
    /// The workspace-relative directory where the walk stopped; `.` for the
    /// workspace root. For the depth limit, the first directory not entered.
    pub at: PathBuf,
    /// Which limit stopped it.
    pub limit: WalkLimit,
    /// What the walk was looking for.
    pub walk: Walk,
}

/// What one walk of the workspace looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Walk {
    /// Guidance files to lint.
    Guidance,
    /// `package.json` files, for the scripts package tasks name.
    PackageManifests,
    /// mise task files.
    MiseTasks,
}

/// A limit on how far one lint run walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkLimit {
    /// The budget of directory entries looked at, in total.
    Entries(usize),
    /// Directory levels below the root.
    Depth(usize),
}

/// The skill roots held more entries than one run lists, so some checks
/// covered only part of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCatalogCut {
    /// The workspace-relative skill root being listed when the budget ran out.
    pub root: PathBuf,
    /// The budget, in directory entries.
    pub limit: usize,
    /// Whether skills listed past the cut went unchecked, as in a default run.
    /// When `false` only duplicate names went unchecked.
    pub skills_unchecked: bool,
}

/// A skill whose name another skill under the workspace's skill roots also
/// resolves to.
///
/// The loader keeps every one of them in its catalog and lists them all, but
/// a request by name matches none of them: it is refused as ambiguous and the
/// caller must name a location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateSkill {
    /// The shared name.
    pub name: String,
    /// The other `SKILL.md` files with that name, in the order the loader
    /// lists them, at most `MAX_LISTED_DUPLICATES` of them.
    pub others: Vec<PathBuf>,
    /// How many more there are beyond `others`.
    pub omitted: usize,
}

impl WorkspaceFacts {
    /// Whether a workspace-relative path is known to exist.
    #[must_use]
    pub fn exists(&self, path: &Path) -> bool {
        self.existing.contains(path)
    }

    /// Whether no `package.json` in the workspace defines script `name`.
    /// `false` when there are none, or when any of them could not be read.
    #[must_use]
    pub fn no_package_defines(&self, name: &str) -> bool {
        !self.package_scripts.is_empty() && self.package_scripts.values().all(|scripts| scripts.lacks(name))
    }
}

/// The script names in a `package.json`.
#[must_use]
pub fn package_scripts(manifest: &str) -> Known {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(manifest) else {
        return Known::Unknown;
    };
    match value.get("scripts") {
        Some(serde_json::Value::Object(scripts)) => Known::Names(scripts.keys().cloned().collect()),
        Some(_) => Known::Unknown,
        None => Known::Names(BTreeSet::new()),
    }
}

/// The task names a mise config file defines inline.
///
/// This reads table headers and dotted keys only, which is how tasks are
/// declared in practice: `[tasks.build]`, `[tasks."lint:fix"]` and
/// `tasks.test = "..."`. A config that includes task files from elsewhere
/// (`task_config.includes`) answers unknown rather than guessing.
#[must_use]
pub fn mise_config_tasks(config: &str) -> Known {
    let mut names = BTreeSet::new();
    let mut table = String::new();
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let header = header.trim_matches(['[', ']']).trim();
            table = header.to_owned();
            if let Some(name) = header.strip_prefix("tasks.") {
                names.insert(unquote_key(first_key(name)));
            }
            continue;
        }
        let key = line.split('=').next().unwrap_or("").trim();
        if table == "task_config" && key == "includes" {
            return Known::Unknown;
        }
        if table == "tasks" && !key.is_empty() {
            names.insert(unquote_key(first_key(key)));
        } else if table.is_empty()
            && let Some(name) = key.strip_prefix("tasks.")
        {
            names.insert(unquote_key(first_key(name)));
        }
    }
    Known::Names(names)
}

/// The first segment of a dotted TOML key, keeping a quoted segment whole.
fn first_key(key: &str) -> &str {
    let key = key.trim();
    if let Some(rest) = key.strip_prefix('"') {
        return rest.find('"').map_or(key, |end| &key[..end + 2]);
    }
    key.split('.').next().unwrap_or(key).trim()
}

fn unquote_key(key: &str) -> String {
    key.trim().trim_matches('"').to_owned()
}

/// A mise file task's name from its path under a task directory:
/// `lint/fix` is `lint:fix`, and `build.sh` is `build`.
#[must_use]
pub fn mise_file_task_name(relative: &Path) -> Option<String> {
    let mut segments: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let last = segments.pop()?;
    let stem = last.split('.').next().unwrap_or(&last).to_owned();
    if stem.is_empty() {
        return None;
    }
    segments.push(stem);
    Some(segments.join(":"))
}

/// The `members` globs of a Cargo workspace manifest.
#[must_use]
pub fn cargo_workspace_members(manifest: &str) -> Option<Vec<String>> {
    let mut in_workspace = false;
    let mut collecting = false;
    let mut members = Vec::new();
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && !collecting {
            in_workspace = line == "[workspace]";
            continue;
        }
        if !in_workspace {
            continue;
        }
        let body = if collecting {
            line
        } else if let Some(rest) = line.strip_prefix("members") {
            let rest = rest.trim_start().strip_prefix('=')?.trim_start();
            let rest = rest.strip_prefix('[')?;
            collecting = true;
            rest
        } else {
            continue;
        };
        let (items, done) = match body.find(']') {
            Some(end) => (&body[..end], true),
            None => (body, false),
        };
        members.extend(
            items
                .split(',')
                .map(|item| item.trim().trim_matches('"').to_owned())
                .filter(|item| !item.is_empty()),
        );
        if done {
            return Some(members);
        }
    }
    in_workspace.then_some(members)
}

/// The `[package] name` of a Cargo manifest.
#[must_use]
pub fn cargo_package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = line.strip_prefix("name")
            && let Some(value) = rest.trim_start().strip_prefix('=')
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// Top-level names a `.gitignore` excludes outright: `target`, `/dist/`.
/// Patterns with globs or nested paths are left alone; this only needs the
/// common build-output directories.
#[must_use]
pub fn gitignore_roots(gitignore: &str) -> BTreeSet<String> {
    gitignore
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(['#', '!']))
        .map(|l| l.trim_start_matches('/').trim_end_matches('/'))
        .filter(|l| !l.is_empty() && !l.contains(['/', '*', '?', '[']))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[path = "facts_tests.rs"]
mod tests;
