//! Reading the roots, and turning what is there into a catalog.
//!
//! A root that is simply not there is the normal case: most workspaces define no
//! skills at all, and a directory that does not exist is not a problem anybody
//! wants told about. A root that exists and could not be read is the opposite,
//! because an unknown number of skills are missing behind it. The whole shape of
//! this module is that distinction, applied twice: once to a root and once to
//! each candidate directory inside it.
//!
//! Nothing here fails. A walk over somebody's home directory meets unreadable
//! directories, dangling links and files with the wrong name in them, and none
//! of that is a reason to hand back no catalog at all. Every refusal becomes a
//! diagnostic beside the skills that did load.
//!
//! Every kind is read without following a link, so a name that is a link is a
//! link here and not the directory it leads to. That is what makes the read
//! authority mean anything: a link is followed only where an ancestor of the
//! root said it may be, and only as far as that ancestor. Names only decide
//! which directory a skill is in: the `SKILL.md` inside is judged again once it
//! is open, so a link swapped in meanwhile is not followed either.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::FileKind;

use crate::authority::{SymlinkAuthorities, canonical_path_has_read_authority};
use crate::contract::{
    InvalidMetadataCause, MetadataPrefixError, RootPolicy, SkillMetadataResult, parse_skill_file,
    read_opened_metadata_prefix, resolve_metadata,
};
use crate::diagnostic::{SKILL_FILE_NAME, SkillDiagnostic, SkillDiagnosticCause, SkillDiagnosticScope};
use crate::roots::{SkillRoot, visible_skill_roots_within};
use crate::skill::{Skill, SkillName};
use crate::skill_host::{OpenedSkillFile, SkillDirectory, SkillHost};

/// Everything one walk over the visible roots found, and everything it lost.
///
/// The two lists are independent: a walk can produce skills and diagnostics
/// both, and usually does, because one unreadable candidate says nothing about
/// the rest of its root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkillDiscovery {
    /// The catalog, in root order and then in name order within each root.
    pub skills: Vec<Skill>,
    /// What could not be read, in the order it was met.
    pub diagnostics: Vec<SkillDiagnostic>,
}

/// Reads every root a session can see and returns what is in them.
///
/// The roots are [`visible_skill_roots_within`]; this only reads them. A caller that
/// wants to know where discovery would look without touching the filesystem
/// asks that function directly.
pub async fn load_visible_skills(
    host: SkillHost<'_>,
    workspace_root: Option<&Path>,
    home: Option<&Path>,
    managed_skills_dir: &Path,
    policy: &RootPolicy<'_>,
) -> SkillDiscovery {
    load_visible_skills_with_authorities(
        host,
        workspace_root,
        home,
        managed_skills_dir,
        policy,
        &SymlinkAuthorities::default(),
    )
    .await
}

/// Reads only the explicitly supplied `roots`, without probing workspace,
/// managed, or home roots or widening symlink authorities.
///
/// Relative root paths are refused with a root diagnostic rather than resolved
/// against ambient process state. Duplicate root paths are scanned once in
/// caller order.
pub async fn load_explicit_skill_roots(host: SkillHost<'_>, roots: &[SkillRoot]) -> SkillDiscovery {
    load_explicit_skill_roots_with_authorities(host, roots, &SymlinkAuthorities::default()).await
}

/// Like [`load_explicit_skill_roots`], admitting linked candidates that resolve
/// into `authorities` when a root carries a read authority.
pub async fn load_explicit_skill_roots_with_authorities(
    host: SkillHost<'_>,
    roots: &[SkillRoot],
    authorities: &SymlinkAuthorities,
) -> SkillDiscovery {
    let mut discovery = SkillDiscovery::default();
    let mut canonical_skill_paths = CanonicalSkillPaths::default();
    let mut seen_roots: HashSet<&Path> = HashSet::new();
    for root in roots {
        if !seen_roots.insert(root.path.as_path()) {
            continue;
        }
        if !root.path.is_absolute() {
            discovery.diagnostics.push(SkillDiagnostic::new(
                root.path.clone(),
                root.source,
                SkillDiagnosticScope::Root,
                SkillDiagnosticCause::Unreadable,
            ));
            continue;
        }
        append_skills_from_root(host, authorities, &mut discovery, &mut canonical_skill_paths, root).await;
    }
    discovery
}

/// Reads every visible root, letting linked skills also resolve into `authorities`.
pub async fn load_visible_skills_with_authorities(
    host: SkillHost<'_>,
    workspace_root: Option<&Path>,
    home: Option<&Path>,
    managed_skills_dir: &Path,
    policy: &RootPolicy<'_>,
    authorities: &SymlinkAuthorities,
) -> SkillDiscovery {
    let mut discovery = SkillDiscovery::default();
    let mut canonical_skill_paths = CanonicalSkillPaths::default();
    let project_boundary = match workspace_root {
        Some(workspace_root) => project_boundary(host.files(), workspace_root, home).await,
        None => None,
    };
    for root in visible_skill_roots_within(
        workspace_root,
        home,
        managed_skills_dir,
        policy,
        project_boundary.as_deref(),
    ) {
        append_skills_from_root(host, authorities, &mut discovery, &mut canonical_skill_paths, &root).await;
    }
    discovery
}

/// Where the workspace walk must stop when home is not above the workspace.
///
/// Home then marks no boundary, so the nearest directory holding a `.git` entry
/// stands in for it, a file included because a linked worktree has one. With no
/// such directory the workspace root is the whole project. `None` means home
/// does bound the walk, or there is no home, and the walk is left as it was.
async fn project_boundary(files: &dyn FileSystem, workspace_root: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    if workspace_root.starts_with(home) {
        return None;
    }
    for directory in workspace_root.ancestors() {
        if files.entry_exists(&directory.join(".git")).await.unwrap_or(false) {
            return Some(directory.to_path_buf());
        }
    }
    Some(workspace_root.to_path_buf())
}

/// Deduplicates filesystem aliases without collapsing distinct skills that share
/// metadata names. Ordered discovery makes the first logical root the stable
/// source and display path for each canonical candidate directory.
#[derive(Debug, Default)]
struct CanonicalSkillPaths {
    paths: HashSet<PathBuf>,
}

impl CanonicalSkillPaths {
    /// Remembers a candidate's canonical directory, or says it was seen already.
    fn remember(&mut self, directory: &SkillDirectory) -> bool {
        self.paths.insert(directory.real().to_path_buf())
    }
}

/// Why a directory discovery meant to read was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Nothing is there, which is not worth telling anybody about.
    Absent,
    /// Something is there and it could not be read as a directory.
    Unreadable,
}

/// Why a candidate directory could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateDirectoryError {
    /// Nothing is there, which is not worth telling anybody about.
    Absent,
    /// A non-linked candidate could not be read as a directory.
    Unreadable,
    /// A linked candidate could not be resolved inside its read authority.
    LinkedUnavailable,
}

fn refusal_for(error: &FsError) -> Refusal {
    match error {
        FsError::NotFound(_) => Refusal::Absent,
        _ => Refusal::Unreadable,
    }
}

/// An entry of a root that may be a skill's directory.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ListedCandidate {
    name: String,
    /// Whether the entry was a link when the root was listed.
    linked: bool,
}

async fn append_skills_from_root(
    host: SkillHost<'_>,
    authorities: &SymlinkAuthorities,
    discovery: &mut SkillDiscovery,
    canonical_skill_paths: &mut CanonicalSkillPaths,
    root: &SkillRoot,
) {
    let files = host.files();
    let listing = match root_directory(files, authorities, root).await {
        Ok(listing) => listing,
        Err(Refusal::Absent) => return,
        Err(Refusal::Unreadable) => {
            discovery.diagnostics.push(SkillDiagnostic::new(
                root.path.clone(),
                root.source,
                SkillDiagnosticScope::Root,
                SkillDiagnosticCause::Unreadable,
            ));
            return;
        }
    };

    let Ok(entries) = files.read_dir(listing.path()).await else {
        discovery.diagnostics.push(SkillDiagnostic::new(
            root.path.clone(),
            root.source,
            SkillDiagnosticScope::Root,
            SkillDiagnosticCause::Unreadable,
        ));
        return;
    };

    let mut candidates = Vec::new();
    for entry in entries {
        let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // An entry that cannot be described any more is an entry that went away
        // between the listing and the question, which is nothing to report.
        let Ok(identity) = files.entry_identity(&entry).await else {
            continue;
        };
        let linked = identity.kind == FileKind::SymLink;
        if identity.kind != FileKind::Directory && !(linked && root.read_authority.is_some()) {
            continue;
        }
        candidates.push(ListedCandidate {
            name: name.to_owned(),
            linked,
        });
    }
    candidates.sort();

    for candidate in &candidates {
        append_skill_candidate(
            host,
            authorities,
            discovery,
            canonical_skill_paths,
            root,
            &listing,
            candidate,
        )
        .await;
    }
}

/// The directory a root's entries are listed from, or why there is none.
///
/// A root carrying a read authority is resolved first and refused if it leads
/// outside that authority, which is the only place a link above a skill is ever
/// followed. A root without one is read exactly where it was named, so a link
/// standing in its place is refused rather than followed.
async fn root_directory(
    files: &dyn FileSystem,
    authorities: &SymlinkAuthorities,
    root: &SkillRoot,
) -> Result<SkillDirectory, Refusal> {
    match &root.read_authority {
        Some(authority) => authorized_directory(files, authorities, authority, &root.path).await,
        None => unlinked_root(files, &root.path).await,
    }
}

/// The directory `path` resolves to, when it stays within `read_authority`.
async fn authorized_directory(
    files: &dyn FileSystem,
    authorities: &SymlinkAuthorities,
    read_authority: &Path,
    path: &Path,
) -> Result<SkillDirectory, Refusal> {
    let canonical = files.canonicalize(path).await.map_err(|error| refusal_for(&error))?;
    if !canonical_path_has_read_authority(authorities, read_authority, &canonical) {
        return Err(Refusal::Unreadable);
    }
    directory_at(files, &canonical).await?;
    Ok(SkillDirectory::resolved(canonical))
}

/// A root with no read authority, which is read exactly where it was named.
///
/// Links above it are whoever named it's own business; a link in its place is not.
/// A host confined strictly to `path` denies reading `parent`; in that case
/// `path` is accepted only when it is already a canonical non-symlink directory.
async fn unlinked_root(files: &dyn FileSystem, path: &Path) -> Result<SkillDirectory, Refusal> {
    let parent = path.parent().ok_or(Refusal::Unreadable)?;
    match files.canonicalize(parent).await {
        Ok(real_parent) => unlinked_directory(files, path, &real_parent).await,
        Err(FsError::PermissionDenied(_)) => {
            directory_at(files, path).await?;
            let real = files.canonicalize(path).await.map_err(|error| refusal_for(&error))?;
            if real != path {
                return Err(Refusal::Unreadable);
            }
            Ok(SkillDirectory::resolved(real))
        }
        Err(error) => Err(refusal_for(&error)),
    }
}

/// The directory at `path`, when it is no link and really is in `real_parent`.
///
/// The second question catches a link put in its place after the first one.
async fn unlinked_directory(
    files: &dyn FileSystem,
    path: &Path,
    real_parent: &Path,
) -> Result<SkillDirectory, Refusal> {
    directory_at(files, path).await?;
    let real = files.canonicalize(path).await.map_err(|error| refusal_for(&error))?;
    if real.parent() != Some(real_parent) {
        return Err(Refusal::Unreadable);
    }
    Ok(SkillDirectory::new(path.to_path_buf(), real))
}

async fn append_skill_candidate(
    host: SkillHost<'_>,
    authorities: &SymlinkAuthorities,
    discovery: &mut SkillDiscovery,
    canonical_skill_paths: &mut CanonicalSkillPaths,
    root: &SkillRoot,
    listing: &SkillDirectory,
    candidate: &ListedCandidate,
) {
    let ListedCandidate { name, linked } = candidate;
    let files = host.files();
    let candidate_path = root.path.join(name);

    let directory = match candidate_directory(files, authorities, root, listing, &candidate_path, *linked).await {
        Ok(directory) => directory,
        Err(CandidateDirectoryError::Absent) => return,
        Err(CandidateDirectoryError::Unreadable) => {
            return refuse_candidate(discovery, root, candidate_path, SkillDiagnosticCause::Unreadable);
        }
        Err(CandidateDirectoryError::LinkedUnavailable) => {
            return refuse_candidate(
                discovery,
                root,
                candidate_path,
                SkillDiagnosticCause::LinkedCandidateUnavailable,
            );
        }
    };

    match skill_file_entry(files, &directory).await {
        SkillFileEntry::Regular => {}
        SkillFileEntry::Absent => return,
        SkillFileEntry::NotRegular => {
            return refuse_candidate(discovery, root, candidate_path, SkillDiagnosticCause::Unreadable);
        }
    }

    match inspect_skill_file(host, &directory, name).await {
        Inspection::Valid { name, description } => {
            if !canonical_skill_paths.remember(&directory) {
                return;
            }
            let skill = Skill::new(name, description, candidate_path, root.source);
            discovery.skills.push(match &root.read_authority {
                Some(authority) => skill.with_read_authority(authority.clone()),
                None => skill,
            });
        }
        Inspection::Invalid(cause) => refuse_candidate(
            discovery,
            root,
            candidate_path,
            SkillDiagnosticCause::InvalidMetadata(cause),
        ),
        Inspection::Unreadable => {
            refuse_candidate(discovery, root, candidate_path, SkillDiagnosticCause::Unreadable);
        }
        Inspection::Oversized => {
            refuse_candidate(discovery, root, candidate_path, SkillDiagnosticCause::Oversized);
        }
    }
}

fn refuse_candidate(discovery: &mut SkillDiscovery, root: &SkillRoot, path: PathBuf, cause: SkillDiagnosticCause) {
    discovery.diagnostics.push(SkillDiagnostic::new(
        path,
        root.source,
        SkillDiagnosticScope::Candidate,
        cause,
    ));
}

/// The directory one candidate is read from, or why there is none.
///
/// A candidate reached through a link is resolved and bounded exactly as a
/// linked root is, and every refusal along that way is worth reporting: the
/// entry was listed a moment ago, so its absence now is a broken link rather
/// than an empty directory. A candidate that is not a link is read where it
/// was named, and one that has since gone is passed over in silence.
async fn candidate_directory(
    files: &dyn FileSystem,
    authorities: &SymlinkAuthorities,
    root: &SkillRoot,
    listing: &SkillDirectory,
    candidate_path: &Path,
    linked: bool,
) -> Result<SkillDirectory, CandidateDirectoryError> {
    if !linked {
        return unlinked_directory(files, candidate_path, listing.real())
            .await
            .map_err(|refusal| match refusal {
                Refusal::Absent => CandidateDirectoryError::Absent,
                Refusal::Unreadable => CandidateDirectoryError::Unreadable,
            });
    }

    let Some(authority) = root.read_authority.as_ref() else {
        return Err(CandidateDirectoryError::Absent);
    };
    authorized_directory(files, authorities, authority, candidate_path)
        .await
        .map_err(|_| CandidateDirectoryError::LinkedUnavailable)
}

/// Why discovery would skip the skill directory at `candidate_path`, reached
/// through a link under a root whose read authority is `read_authority`, or
/// `None` when it would open it.
///
/// This is the verdict discovery reaches for a linked candidate before it
/// looks at the `SKILL.md` inside, which [`skill_file_refusal`] judges, so a
/// checker that reports skipped skills agrees with the loader about the
/// directory too.
pub async fn linked_candidate_refusal(
    files: &dyn FileSystem,
    authorities: &SymlinkAuthorities,
    read_authority: &Path,
    candidate_path: &Path,
) -> Option<SkillDiagnosticCause> {
    match authorized_directory(files, authorities, read_authority, candidate_path).await {
        Ok(_) => None,
        Err(_) => Some(SkillDiagnosticCause::LinkedCandidateUnavailable),
    }
}

/// What one `SKILL.md` turned out to say.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Inspection {
    /// The frontmatter named a usable skill.
    Valid {
        /// What the skill is called.
        name: SkillName,
        /// What it says it does.
        description: String,
    },
    /// The frontmatter parsed and said something unusable.
    Invalid(InvalidMetadataCause),
    /// The file could not be read, or is not a regular file.
    Unreadable,
    /// The frontmatter does not close inside the bound.
    Oversized,
}

/// Why discovery would skip the skill file in `directory`, or `None` when it
/// would load it.
///
/// This is the verdict discovery itself reaches for one `SKILL.md` once its
/// candidate directory is open, so a checker that reports skipped skills
/// agrees with the loader about that file. It does not judge the directory:
/// [`linked_candidate_refusal`] does that for a linked candidate. `fallback_name` is the
/// candidate directory's own name.
pub async fn skill_file_refusal(
    host: SkillHost<'_>,
    directory: &SkillDirectory,
    fallback_name: &str,
) -> Option<SkillDiagnosticCause> {
    match skill_file_entry(host.files(), directory).await {
        SkillFileEntry::Regular => {}
        SkillFileEntry::Absent => return None,
        SkillFileEntry::NotRegular => return Some(SkillDiagnosticCause::Unreadable),
    }
    match inspect_skill_file(host, directory, fallback_name).await {
        Inspection::Valid { .. } => None,
        Inspection::Invalid(cause) => Some(SkillDiagnosticCause::InvalidMetadata(cause)),
        Inspection::Unreadable => Some(SkillDiagnosticCause::Unreadable),
        Inspection::Oversized => Some(SkillDiagnosticCause::Oversized),
    }
}

/// What the name `SKILL.md` itself is, before anything is read through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillFileEntry {
    /// A regular file, which is the only kind discovery reads.
    Regular,
    /// Nothing is there, so the directory is not a skill and nothing is reported.
    Absent,
    /// A link, a directory, or an entry the host would not describe.
    NotRegular,
}

/// Asks about the entry rather than its target, so a link is never followed.
async fn skill_file_entry(files: &dyn FileSystem, directory: &SkillDirectory) -> SkillFileEntry {
    match files.entry_identity(&directory.path().join(SKILL_FILE_NAME)).await {
        Ok(identity) if identity.kind == FileKind::File => SkillFileEntry::Regular,
        Err(FsError::NotFound(_)) => SkillFileEntry::Absent,
        Ok(_) | Err(_) => SkillFileEntry::NotRegular,
    }
}

/// Reads only as much of a skill file as its frontmatter needs.
///
/// `fallback_name` is the candidate directory's own name, which is what a file
/// written before frontmatter existed is called.
async fn inspect_skill_file(host: SkillHost<'_>, directory: &SkillDirectory, fallback_name: &str) -> Inspection {
    let Ok(OpenedSkillFile { file, .. }) = host.open(directory, Path::new(SKILL_FILE_NAME)).await else {
        return Inspection::Unreadable;
    };

    let content = match read_opened_metadata_prefix(file.as_ref()).await {
        Ok(content) => content,
        Err(MetadataPrefixError::StreamTooLong) => return Inspection::Oversized,
        Err(_) => return Inspection::Unreadable,
    };

    match resolve_metadata(parse_skill_file(&content), fallback_name) {
        SkillMetadataResult::Invalid(cause) => Inspection::Invalid(cause),
        SkillMetadataResult::Valid(metadata) => match SkillName::new(metadata.name()) {
            Ok(name) => Inspection::Valid {
                name,
                description: metadata.description().into_owned(),
            },
            Err(_) => Inspection::Invalid(InvalidMetadataCause::InvalidName),
        },
    }
}

/// What became of a skill the catalog still advertises.
///
/// A catalog is a snapshot, and by the time somebody picks a row out of it the directory behind
/// that row may be gone, replaced, or edited into something else. The four answers are the four
/// things a caller does about it: read it, say it is gone, say it is now a different skill, or
/// report why it cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillCandidateOpening {
    /// Still there, and still the skill the catalog named.
    Current {
        /// The directory the skill's files are read from.
        directory: SkillDirectory,
        /// What it is called, read again rather than trusted.
        name: SkillName,
        /// What it says it does, read again rather than trusted.
        description: String,
    },
    /// Nothing is there any more.
    Missing,
    /// Something is there, and it is a different skill.
    NameMismatch,
    /// It is there and cannot be used, for the reason discovery would give.
    Skipped(SkillDiagnosticCause),
}

/// Checks that an advertised skill is still the skill it was advertised as.
///
/// Nothing here rescans the roots: the catalog already said which directory this is, and the
/// question is only whether that directory still holds the same skill. The metadata is read
/// again rather than carried over from discovery, because a name that changed underneath the
/// catalog is exactly the case that must not be acted on.
///
/// A skill with no read authority is checked at its parent as well as at
/// itself, so a link put in place of either since discovery is refused rather
/// than followed.
pub async fn open_validated_skill_candidate(host: SkillHost<'_>, skill: &Skill) -> SkillCandidateOpening {
    open_validated_skill_candidate_with_authorities(host, skill, &SymlinkAuthorities::default()).await
}

/// Checks an advertised skill against the filesystem under the authorities discovery used.
pub async fn open_validated_skill_candidate_with_authorities(
    host: SkillHost<'_>,
    skill: &Skill,
    authorities: &SymlinkAuthorities,
) -> SkillCandidateOpening {
    let Some(candidate_name) = skill.path().file_name().and_then(|name| name.to_str()) else {
        return SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable);
    };

    let files = host.files();
    let directory = match advertised_directory(files, authorities, skill).await {
        Ok(directory) => directory,
        Err(Refusal::Absent) => return SkillCandidateOpening::Missing,
        Err(Refusal::Unreadable) => {
            return SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable);
        }
    };

    match skill_file_entry(files, &directory).await {
        SkillFileEntry::Regular => {}
        SkillFileEntry::Absent => return SkillCandidateOpening::Missing,
        SkillFileEntry::NotRegular => {
            return SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable);
        }
    }

    match inspect_skill_file(host, &directory, candidate_name).await {
        Inspection::Valid { name, description } => {
            if &name != skill.name() {
                return SkillCandidateOpening::NameMismatch;
            }
            SkillCandidateOpening::Current {
                directory,
                name,
                description,
            }
        }
        Inspection::Invalid(cause) => SkillCandidateOpening::Skipped(SkillDiagnosticCause::InvalidMetadata(cause)),
        Inspection::Unreadable => SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable),
        Inspection::Oversized => SkillCandidateOpening::Skipped(SkillDiagnosticCause::Oversized),
    }
}

async fn advertised_directory(
    files: &dyn FileSystem,
    authorities: &SymlinkAuthorities,
    skill: &Skill,
) -> Result<SkillDirectory, Refusal> {
    let Some(authority) = skill.read_authority() else {
        let root = unlinked_root(files, skill.path().parent().ok_or(Refusal::Unreadable)?).await?;
        return unlinked_directory(files, skill.path(), root.real()).await;
    };
    authorized_directory(files, authorities, authority, skill.path()).await
}

/// Whether the host confirms a directory is what is at `path`.
///
/// The kind is read without following a link, so a link standing where a
/// directory was is refused rather than resolved.
async fn directory_at(files: &dyn FileSystem, path: &Path) -> Result<(), Refusal> {
    match files.entry_identity(path).await {
        Ok(identity) if identity.kind == FileKind::Directory => Ok(()),
        Ok(_) => Err(Refusal::Unreadable),
        Err(error) => Err(refusal_for(&error)),
    }
}

#[cfg(test)]
mod tests;
