//! Comparing what documents say with what the workspace holds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use trogonai_harness_config::{Limit, Limits, Name};
use trogonai_harness_text::estimate::StreamingEstimator;
use trogonai_harness_types::TokenCount;

use trogonai_harness_skills::{WORKSPACE_ROOTS, workspace_skill_file_source};

use crate::facts::{PackageManager, Walk, WalkLimit, WorkspaceFacts};
use crate::scan::{Document, DocumentKind, Position, Reference, Runner, Stance};

/// How much a finding should stop someone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The file says something the workspace refutes, or the model will not
    /// see part of it.
    Error,
    /// Probably wrong, but a person should look before changing it.
    Warning,
}

impl Severity {
    /// The stable name used in output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// What kind of problem a finding is. The names are stable: they appear in
/// output and are what a person would search for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Code {
    /// A markdown link to a local file that is not there.
    BrokenLink,
    /// A path in a code span that is not there, under a directory that is.
    MissingPath,
    /// `mise run`, `pnpm run` and friends naming a task that is not defined.
    MissingTask,
    /// `cargo -p` naming a package that is not in the workspace.
    MissingCargoPackage,
    /// A package-manager instruction the lockfiles contradict.
    LockfileConflict,
    /// Two guidance files asking for different package managers.
    ConflictingInstructions,
    /// An instruction file longer than the agent will load.
    InstructionTruncated,
    /// A `CLAUDE.md` with no `AGENTS.md` beside it, which this agent never reads.
    UnreadInstructions,
    /// A `SKILL.md` the skill loader refuses, so the skill never loads.
    InvalidSkill,
    /// A `SKILL.md` outside `<skill root>/<skill>/`, which the loader never opens.
    UnreadSkill,
    /// Two skills the loader reads that resolve to the same name.
    DuplicateSkill,
    /// The skill roots hold more entries than one run lists, so some skills
    /// or duplicate names went unchecked.
    IncompleteSkillCheck,
    /// The workspace holds more entries than one run walks, so guidance files
    /// past where the walk stopped went unchecked.
    IncompleteGuidanceCheck,
    /// A guidance file found by walking that links out of the workspace, so
    /// lint did not read it.
    OutsideWorkspace,
    /// An `AGENTS.md` link whose target leaves the directory holding it, which
    /// the agent refuses to load, so lint did not read it either.
    UnloadedInstructions,
}

impl Code {
    /// The stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BrokenLink => "broken-link",
            Self::MissingPath => "missing-path",
            Self::MissingTask => "missing-task",
            Self::MissingCargoPackage => "missing-cargo-package",
            Self::LockfileConflict => "lockfile-conflict",
            Self::ConflictingInstructions => "conflicting-instructions",
            Self::InstructionTruncated => "instruction-truncated",
            Self::UnreadInstructions => "unread-instructions",
            Self::InvalidSkill => "invalid-skill",
            Self::UnreadSkill => "unread-skill",
            Self::DuplicateSkill => "duplicate-skill",
            Self::IncompleteSkillCheck => "incomplete-skill-check",
            Self::IncompleteGuidanceCheck => "incomplete-guidance-check",
            Self::OutsideWorkspace => "outside-workspace",
            Self::UnloadedInstructions => "unloaded-instructions",
        }
    }

    /// How serious this kind of problem is.
    #[must_use]
    pub const fn severity(self) -> Severity {
        match self {
            Self::BrokenLink
            | Self::MissingTask
            | Self::MissingCargoPackage
            | Self::InstructionTruncated
            | Self::InvalidSkill
            | Self::IncompleteSkillCheck
            | Self::IncompleteGuidanceCheck => Severity::Error,
            Self::MissingPath
            | Self::LockfileConflict
            | Self::ConflictingInstructions
            | Self::UnreadInstructions
            | Self::UnreadSkill
            | Self::DuplicateSkill
            | Self::OutsideWorkspace
            | Self::UnloadedInstructions => Severity::Warning,
        }
    }
}

/// One problem in one document.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// The document, relative to the workspace root.
    pub path: PathBuf,
    /// Where in it.
    pub at: Position,
    /// What kind of problem.
    pub code: Code,
    /// What is wrong, in one sentence.
    pub message: String,
    /// What to do about it, when there is something specific to say.
    pub hint: Option<String>,
}

impl Finding {
    /// How serious it is.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        self.code.severity()
    }
}

/// The limits the checks hold documents to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Bytes of one instruction file the agent loads before truncating it.
    pub instruction_file_bytes: Option<usize>,
}

impl Options {
    /// The limits a run resolved from settings and the command line, so the
    /// lint measures files against what the agent will actually load.
    #[must_use]
    pub fn from_limits(limits: &Limits) -> Self {
        Self {
            instruction_file_bytes: match limits.get(Name::ProjectInstructionFileBytes).limit {
                Limit::Bytes(bytes) => Some(bytes),
                Limit::Off => None,
            },
        }
    }
}

impl Default for Options {
    /// The limits this build ships.
    fn default() -> Self {
        Self::from_limits(&Limits::default())
    }
}

/// What one document costs and how it fared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSummary {
    /// The document.
    pub path: PathBuf,
    /// Which convention it follows.
    pub kind: DocumentKind,
    /// Its size.
    pub bytes: usize,
    /// About how many tokens it adds to a prompt that loads it.
    pub estimated_tokens: u64,
}

/// Everything a lint run found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// The documents checked, in path order.
    pub documents: Vec<DocumentSummary>,
    /// The problems, in path and position order.
    pub findings: Vec<Finding>,
}

impl Report {
    /// How many findings have `severity`.
    #[must_use]
    pub fn count(&self, severity: Severity) -> usize {
        self.findings.iter().filter(|f| f.severity() == severity).count()
    }

    /// Whether anything should fail a check.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.count(Severity::Error) > 0
    }
}

/// Checks every document against the workspace.
#[must_use]
pub fn lint(documents: &[Document], facts: &WorkspaceFacts, options: Options) -> Report {
    let mut findings = Vec::new();
    // The first instruction file, in path order, that asks for each manager.
    let mut claims: BTreeMap<PackageManager, (PathBuf, Position)> = BTreeMap::new();
    let mut summaries = Vec::new();

    for document in documents {
        let mut estimator = StreamingEstimator::new();
        estimator.consume(&document.text);
        summaries.push(DocumentSummary {
            path: document.path.clone(),
            kind: document.kind,
            bytes: document.bytes,
            estimated_tokens: tokens(estimator.estimate()),
        });

        size_findings(document, options, &mut findings);
        unread_findings(document, facts, &mut findings);
        skipped_skill_findings(document, facts, &mut findings);
        unread_skill_findings(document, &mut findings);
        duplicate_skill_findings(document, facts, &mut findings);

        for reference in &document.references {
            match reference {
                Reference::Link { at, target } => {
                    link_finding(document, facts, *at, target, &mut findings);
                }
                Reference::PathMention { at, path } => {
                    path_finding(document, facts, *at, path, &mut findings);
                }
                Reference::Task { at, runner, name } => {
                    task_finding(document, facts, *at, *runner, name, &mut findings);
                }
                Reference::CargoPackage { at, name } => {
                    if facts.cargo_packages.lacks(name) {
                        findings.push(Finding {
                            path: document.path.clone(),
                            at: *at,
                            code: Code::MissingCargoPackage,
                            message: format!("cargo package `{name}` is not a member of this workspace"),
                            hint: Some("fix the package name, or remove the command if the crate is gone".to_owned()),
                        });
                    }
                }
                Reference::PackageManagerClaim { at, manager, stance } => {
                    lockfile_finding(document, facts, *at, *manager, *stance, &mut findings);
                    let instructions = matches!(
                        document.kind,
                        DocumentKind::Instructions | DocumentKind::ForeignInstructions
                    );
                    if *stance == Stance::Prescribed && instructions {
                        claims.entry(*manager).or_insert_with(|| (document.path.clone(), *at));
                    }
                }
            }
        }
    }

    conflict_findings(&claims, &mut findings);
    catalog_cut_finding(facts, &mut findings);
    walk_cut_finding(facts, &mut findings);
    outside_findings(facts, &mut findings);
    findings.sort();
    findings.dedup();
    summaries.sort_by(|a, b| a.path.cmp(&b.path));
    Report {
        documents: summaries,
        findings,
    }
}

/// Every workspace-relative path [`lint`] will ask [`WorkspaceFacts`] about,
/// with each one's ancestors, so a gatherer can establish them up front and
/// the checks stay free of I/O.
#[must_use]
pub fn probes(documents: &[Document]) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut add = |path: PathBuf| {
        let mut current = Some(path.as_path());
        while let Some(p) = current {
            if p.as_os_str().is_empty() {
                break;
            }
            out.insert(p.to_path_buf());
            current = p.parent();
        }
    };
    for document in documents {
        if document.kind == DocumentKind::ForeignInstructions {
            add(document.directory().join("AGENTS.md"));
        }
        for reference in &document.references {
            match reference {
                Reference::Link { target, .. } => {
                    if let Some(resolved) = resolve(document.directory(), target) {
                        add(resolved);
                    }
                }
                Reference::PathMention { path, .. } => {
                    for base in mention_bases(document) {
                        if let Some(resolved) = resolve(&base, path) {
                            add(resolved);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

const fn tokens(count: TokenCount) -> u64 {
    match count {
        TokenCount::Estimated(n) | TokenCount::Exact(n) => n,
    }
}

fn size_findings(document: &Document, options: Options, findings: &mut Vec<Finding>) {
    let Some(limit) = options.instruction_file_bytes else {
        return;
    };
    if document.kind != DocumentKind::Instructions || document.bytes <= limit {
        return;
    }
    // The line holding the first byte past the limit is the first one the model
    // loses, which is the line a person needs to see.
    let cut = document.text.get(..limit.min(document.text.len())).unwrap_or("");
    let line = cut.matches('\n').count() + 1;
    findings.push(Finding {
        path: document.path.clone(),
        at: Position { line, column: 1 },
        code: Code::InstructionTruncated,
        message: format!(
            "{} bytes exceeds the {limit}-byte instruction limit; the agent drops everything from here on",
            document.bytes
        ),
        hint: Some(
            "move detail into a skill or a linked doc, or raise the `project_instruction_file_bytes` context limit"
                .to_owned(),
        ),
    });
}

fn unread_findings(document: &Document, facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    if document.kind != DocumentKind::ForeignInstructions {
        return;
    }
    let sibling = document.directory().join("AGENTS.md");
    if facts.exists(&sibling) {
        return;
    }
    findings.push(Finding {
        path: document.path.clone(),
        at: Position { line: 1, column: 1 },
        code: Code::UnreadInstructions,
        message: "trogonai-agent reads AGENTS.md, not CLAUDE.md, so these instructions never reach it".to_owned(),
        hint: Some(format!(
            "rename it to {} and symlink CLAUDE.md to it, so every agent reads one file",
            sibling.display()
        )),
    });
}

fn skipped_skill_findings(document: &Document, facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    let Some(cause) = facts.skipped_skills.get(&document.path) else {
        return;
    };
    findings.push(Finding {
        path: document.path.clone(),
        at: Position { line: 1, column: 1 },
        code: Code::InvalidSkill,
        message: format!("the agent skips this skill because {}", cause.reason()),
        hint: None,
    });
}

fn unread_skill_findings(document: &Document, findings: &mut Vec<Finding>) {
    if document.kind != DocumentKind::Skill || workspace_skill_file_source(&document.path).is_some() {
        return;
    }
    findings.push(Finding {
        path: document.path.clone(),
        at: Position { line: 1, column: 1 },
        code: Code::UnreadSkill,
        message: "the agent never reads this skill file: it opens only `<skill>/SKILL.md` directly under a skill root"
            .to_owned(),
        hint: Some(format!(
            "move it to `<skill root>/<skill>/SKILL.md`, such as `.agents/skills/<skill>/SKILL.md`; the roots are {}",
            WORKSPACE_ROOTS
                .iter()
                .map(|spec| format!("`{}`", spec.path.as_path().display()))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    });
}

fn duplicate_skill_findings(document: &Document, facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    let Some(duplicate) = facts.duplicate_skills.get(&document.path) else {
        return;
    };
    // A file name can hold a newline or a terminal escape; shown raw it would
    // forge report lines or drive the terminal.
    let mut others = duplicate
        .others
        .iter()
        .map(|p| format!("`{}`", escape_control(&p.display().to_string())))
        .collect::<Vec<_>>()
        .join(", ");
    if duplicate.omitted > 0 {
        others.push_str(&format!(" and {} more", duplicate.omitted));
    }
    findings.push(Finding {
        path: document.path.clone(),
        at: Position { line: 1, column: 1 },
        code: Code::DuplicateSkill,
        message: format!(
            "skill `{}` is also defined by {others}; the agent keeps and lists every one, but a request by name matches none of them",
            duplicate.name
        ),
        hint: Some("give each skill its own name, or delete the copies".to_owned()),
    });
}

/// A run that stopped listing skills cannot pass as if it had checked them all.
fn catalog_cut_finding(facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    let Some(cut) = &facts.skill_catalog_cut else {
        return;
    };
    let (unchecked, hint) = if cut.skills_unchecked {
        (
            "skills listed after this point were not checked, and no skill was checked for a duplicate name",
            "remove skill directories nobody uses, or lint the rest by naming their `SKILL.md` files",
        )
    } else {
        (
            "no named skill was checked for a duplicate name",
            "remove skill directories nobody uses",
        )
    };
    findings.push(Finding {
        path: cut.root.clone(),
        at: Position { line: 1, column: 1 },
        code: Code::IncompleteSkillCheck,
        message: format!(
            "the skill roots hold more than {} entries, the most one run lists; {unchecked}",
            cut.limit
        ),
        hint: Some(hint.to_owned()),
    });
}

/// A run whose walk stopped early cannot pass as if it had checked every file.
fn walk_cut_finding(facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    for cut in &facts.walk_cuts {
        let unseen = match cut.walk {
            Walk::Guidance => "guidance files from here on were not checked",
            Walk::PackageManifests => {
                "`package.json` files from here on were not read, so a package script named in guidance may be reported missing"
            }
            Walk::MiseTasks => {
                "mise task files from here on were not read, so a mise task named in guidance may be reported missing"
            }
        };
        let message = match cut.limit {
            WalkLimit::Entries(limit) => {
                format!("the workspace holds more than {limit} entries, the most one run walks; {unseen}")
            }
            WalkLimit::Depth(limit) => {
                format!("this directory is more than {limit} levels deep, the deepest one run walks; {unseen}")
            }
        };
        let hint = match (cut.walk, cut.limit) {
            (Walk::Guidance, WalkLimit::Entries(_)) => {
                "ignore large generated directories in `.gitignore`, or lint the rest by naming their directories"
            }
            (Walk::Guidance, WalkLimit::Depth(_)) => "lint them by naming this directory",
            (_, WalkLimit::Entries(_)) => "ignore large generated directories in `.gitignore`",
            (_, WalkLimit::Depth(_)) => "ignore deep generated directories in `.gitignore`",
        };
        findings.push(Finding {
            path: cut.at.clone(),
            at: Position { line: 1, column: 1 },
            code: Code::IncompleteGuidanceCheck,
            message,
            hint: Some(hint.to_owned()),
        });
    }
}

fn outside_findings(facts: &WorkspaceFacts, findings: &mut Vec<Finding>) {
    for path in &facts.outside_workspace {
        findings.push(Finding {
            path: path.clone(),
            at: Position { line: 1, column: 1 },
            code: Code::OutsideWorkspace,
            message: "this file links out of the workspace, so lint did not read it".to_owned(),
            hint: Some(
                "the agent does not load an instruction file that links out of its directory either; copy the file into the workspace"
                    .to_owned(),
            ),
        });
    }
    for path in &facts.unloaded_instructions {
        findings.push(Finding {
            path: path.clone(),
            at: Position { line: 1, column: 1 },
            code: Code::UnloadedInstructions,
            message: "this file links out of its own directory, so the agent does not load it and lint did not read it"
                .to_owned(),
            hint: Some("replace the link with a regular file, or link to a file in the same directory".to_owned()),
        });
    }
}

/// `text` with control characters written as `\u{..}` escapes.
fn escape_control(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// `base` joined with `relative`, with `.` and `..` folded. `None` when the
/// result would leave the workspace.
fn resolve(base: &Path, relative: &str) -> Option<PathBuf> {
    let joined = if let Some(rooted) = relative.strip_prefix('/') {
        PathBuf::from(rooted)
    } else {
        base.join(relative)
    };
    fold(&joined)
}

/// `path` with `.` and `..` folded. `None` when it would leave its start or is
/// rooted.
pub(crate) fn fold(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn link_finding(document: &Document, facts: &WorkspaceFacts, at: Position, target: &str, findings: &mut Vec<Finding>) {
    let Some(resolved) = resolve(document.directory(), target) else {
        return;
    };
    if resolved.as_os_str().is_empty() || !facts.missing.contains(&resolved) {
        return;
    }
    findings.push(Finding {
        path: document.path.clone(),
        at,
        code: Code::BrokenLink,
        message: format!("link target `{target}` does not exist"),
        hint: deepest_existing(facts, &resolved).map(|dir| moved_hint(&dir)),
    });
}

fn path_finding(document: &Document, facts: &WorkspaceFacts, at: Position, path: &str, findings: &mut Vec<Finding>) {
    // A path in prose is written from some directory between the document and
    // the workspace root. It is stale only if none of them holds it.
    let bases = mention_bases(document);
    if bases.iter().filter_map(|b| resolve(b, path)).any(|c| facts.exists(&c)) {
        return;
    }
    // Report only a path that still matches the tree for two segments from
    // one of those directories: `crates/core/old.rs` under an existing
    // `crates/core` is this workspace's path gone stale. One shared segment
    // is not enough; `docs/x.md` in a skill about another package names that
    // package's `docs/`.
    let Some(anchor) = bases.iter().find_map(|base| {
        let candidate = resolve(base, path)?;
        let ancestor = deepest_existing(facts, &candidate)?;
        let depth = ancestor.strip_prefix(base).ok()?.components().count();
        let ignored = candidate
            .strip_prefix(base)
            .ok()?
            .components()
            .any(|c| facts.ignored_names.contains(c.as_os_str().to_string_lossy().as_ref()));
        (depth >= 2 && !ignored && facts.missing.contains(&candidate)).then_some(ancestor)
    }) else {
        return;
    };
    findings.push(Finding {
        path: document.path.clone(),
        at,
        code: Code::MissingPath,
        message: format!("`{path}` does not exist"),
        hint: Some(moved_hint(&anchor)),
    });
}

/// The document's directory and each of its ancestors up to the workspace root.
fn mention_bases(document: &Document) -> Vec<PathBuf> {
    let mut bases = Vec::new();
    let mut current = Some(document.directory());
    while let Some(dir) = current {
        bases.push(dir.to_path_buf());
        if dir.as_os_str().is_empty() {
            break;
        }
        current = dir.parent();
    }
    bases
}

/// The deepest proper ancestor of `path` known to exist.
fn deepest_existing(facts: &WorkspaceFacts, path: &Path) -> Option<PathBuf> {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() {
            return None;
        }
        if facts.exists(dir) {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

/// "`crates/core/` exists": the deepest ancestor that is still there, which is
/// usually where the thing moved from.
fn moved_hint(dir: &Path) -> String {
    format!("`{}/` exists; the file may have moved or been renamed", dir.display())
}

fn task_finding(
    document: &Document,
    facts: &WorkspaceFacts,
    at: Position,
    runner: Runner,
    name: &str,
    findings: &mut Vec<Finding>,
) {
    let (missing, message, hint) = match runner {
        Runner::Mise => (
            facts.mise_tasks.lacks(name),
            format!("mise task `{name}` is not defined"),
            "run `mise tasks` to list the tasks this workspace defines",
        ),
        Runner::Package(manager) => (
            facts.no_package_defines(name),
            format!(
                "{} script `{name}` is not defined in any package.json",
                manager.as_str()
            ),
            "check the `scripts` of the package the command runs in",
        ),
    };
    if missing {
        findings.push(Finding {
            path: document.path.clone(),
            at,
            code: Code::MissingTask,
            message,
            hint: Some(hint.to_owned()),
        });
    }
}

fn lockfile_finding(
    document: &Document,
    facts: &WorkspaceFacts,
    at: Position,
    manager: PackageManager,
    stance: Stance,
    findings: &mut Vec<Finding>,
) {
    let own = facts.lockfiles.get(&manager);
    let others: Vec<&String> = facts
        .lockfiles
        .iter()
        .filter(|(m, _)| **m != manager)
        .map(|(_, file)| file)
        .collect();
    let message = match stance {
        Stance::Prescribed if own.is_none() && !others.is_empty() => format!(
            "asks for {} but the workspace is locked by {}",
            manager.as_str(),
            join(&others)
        ),
        Stance::Forbidden if own.is_some() && others.is_empty() => format!(
            "forbids {} but {} is the only lockfile in the workspace",
            manager.as_str(),
            own.map_or("", String::as_str)
        ),
        _ => return,
    };
    findings.push(Finding {
        path: document.path.clone(),
        at,
        code: Code::LockfileConflict,
        message,
        hint: Some(
            "update the instruction or the lockfile, so the model is not told one thing and shown another".to_owned(),
        ),
    });
}

fn join(items: &[&String]) -> String {
    items.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ")
}

/// Instruction files that ask for different package managers. Each is
/// reported at its own line, naming the others.
fn conflict_findings(claims: &BTreeMap<PackageManager, (PathBuf, Position)>, findings: &mut Vec<Finding>) {
    if claims.len() < 2 {
        return;
    }
    for (manager, (path, at)) in claims {
        let others: Vec<String> = claims
            .iter()
            .filter(|(m, _)| *m != manager)
            .map(|(m, (p, a))| format!("{} at {}:{}", m.as_str(), p.display(), a.line))
            .collect();
        findings.push(Finding {
            path: path.clone(),
            at: *at,
            code: Code::ConflictingInstructions,
            message: format!(
                "asks for {} while other instructions ask for {}",
                manager.as_str(),
                others.join(", ")
            ),
            hint: Some(
                "the agent follows the narrowest file, so the answer depends on which file it is under; pick one"
                    .to_owned(),
            ),
        });
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
