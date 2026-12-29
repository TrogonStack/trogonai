//! Explicit, bounded host-directory loading into SDK skill catalogs.
//!
//! Loading a directory here reads an explicit absolute host path into an
//! immutable [`SkillCatalog`] without granting the session any filesystem
//! rights to that directory, without following symlinks, and without probing
//! ambient home or workspace skill roots.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fcntl_getfl, fcntl_setfl, fstat, open, openat, statat};
use trogonai_harness_sdk::skills::{HostSkill, SkillCatalog, SkillError, SkillLimits};

const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;
const MAX_RESOURCE_DEPTH: usize = 8;
const PRIMARY_FILE: &str = "SKILL.md";

/// Hard ceiling on direct entries enumerated from one skills root directory.
pub const MAX_ROOT_ENTRIES_SCANNED: usize = 512;

/// Hard ceiling on total directory entries traversed across one directory load,
/// including rejected, malformed, non-skill, and symlinked entries.
pub const MAX_TOTAL_TRAVERSED_ENTRIES: usize = 2048;

/// Hard ceiling on retained diagnostics from one directory load.
pub const MAX_DIAGNOSTICS: usize = 64;

/// Why loading an explicit host skill directory could not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillDirectoryError {
    /// The supplied root path was not absolute.
    RootNotAbsolute(PathBuf),
    /// The supplied root directory does not exist.
    RootMissing(PathBuf),
    /// The supplied root path is a symlink, which is refused.
    RootSymlink(PathBuf),
    /// The supplied root path exists but is not a directory.
    RootNotDirectory(PathBuf),
    /// The supplied root directory could not be opened or listed.
    RootUnreadable {
        /// The refused directory path.
        path: PathBuf,
        /// Underlying OS error text.
        message: String,
    },
    /// The loaded skills violated explicit catalog validation or bounds.
    Catalog(SkillError),
    /// Strict loading refused a directory that produced one or more diagnostics.
    Diagnostics(Vec<SkillDirectoryDiagnostic>),
}

impl fmt::Display for SkillDirectoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootNotAbsolute(path) => write!(formatter, "skills root must be absolute: {}", path.display()),
            Self::RootMissing(path) => write!(formatter, "skills root does not exist: {}", path.display()),
            Self::RootSymlink(path) => write!(formatter, "skills root cannot be a symlink: {}", path.display()),
            Self::RootNotDirectory(path) => write!(formatter, "skills root is not a directory: {}", path.display()),
            Self::RootUnreadable { path, message } => {
                write!(formatter, "skills root {} could not be read: {message}", path.display())
            }
            Self::Catalog(error) => write!(formatter, "{error}"),
            Self::Diagnostics(diagnostics) => write!(
                formatter,
                "skills directory contained {} refused or malformed entries",
                diagnostics.len()
            ),
        }
    }
}

impl std::error::Error for SkillDirectoryError {}

impl From<SkillError> for SkillDirectoryError {
    fn from(error: SkillError) -> Self {
        Self::Catalog(error)
    }
}

/// Why one candidate directory or resource inside an explicit root was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillDirectoryDiagnosticCause {
    /// A symlink was encountered where only a real directory or regular file is admitted.
    SymlinkRefused,
    /// The entry could not be opened or was not a regular file.
    Unreadable,
    /// The file was not valid UTF-8 text.
    InvalidUtf8,
    /// `SKILL.md` frontmatter was malformed or violated name/description rules.
    InvalidMetadata(&'static str),
    /// The file or frontmatter exceeded the configured byte bound.
    Oversized,
    /// Adding or traversing this candidate or resource exceeded a configured bound.
    LimitExceeded,
    /// Two candidates declared the same skill name.
    DuplicateSkill,
}

/// One candidate or resource refused while loading an explicit host skill directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDirectoryDiagnostic {
    /// Path inside the explicit skill root that was refused.
    pub path: PathBuf,
    /// Why it was refused.
    pub cause: SkillDirectoryDiagnosticCause,
}

/// Result of reading an explicit bounded host skill directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSkillDirectory {
    catalog: SkillCatalog,
    diagnostics: Vec<SkillDirectoryDiagnostic>,
    diagnostics_truncated: bool,
}

impl LoadedSkillDirectory {
    /// The admitted host-supplied skill catalog.
    #[must_use]
    pub fn catalog(&self) -> &SkillCatalog {
        &self.catalog
    }

    /// Diagnostics for any malformed, symlinked, oversized, or duplicate entries,
    /// bounded by [`MAX_DIAGNOSTICS`].
    #[must_use]
    pub fn diagnostics(&self) -> &[SkillDirectoryDiagnostic] {
        &self.diagnostics
    }

    /// Whether additional diagnostics were dropped after hitting [`MAX_DIAGNOSTICS`].
    #[must_use]
    pub fn diagnostics_truncated(&self) -> bool {
        self.diagnostics_truncated
    }

    /// Consumes this load result and returns its catalog, keeping valid skills.
    #[must_use]
    pub fn into_catalog(self) -> SkillCatalog {
        self.catalog
    }

    /// Returns the catalog only when every candidate and resource in the root was valid.
    ///
    /// # Errors
    ///
    /// Returns [`SkillDirectoryError::Diagnostics`] when any entry was refused.
    pub fn into_strict_catalog(self) -> Result<SkillCatalog, SkillDirectoryError> {
        if !self.diagnostics.is_empty() || self.diagnostics_truncated {
            return Err(SkillDirectoryError::Diagnostics(self.diagnostics));
        }
        Ok(self.catalog)
    }
}

struct DiagnosticCollector {
    entries: Vec<SkillDirectoryDiagnostic>,
    truncated: bool,
}

impl DiagnosticCollector {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            truncated: false,
        }
    }

    fn push(&mut self, path: PathBuf, cause: SkillDirectoryDiagnosticCause) {
        if self.entries.len() >= MAX_DIAGNOSTICS {
            self.truncated = true;
            return;
        }
        self.entries.push(SkillDirectoryDiagnostic { path, cause });
    }
}

struct EnumeratedDir {
    names: Vec<String>,
    truncated: bool,
}

/// Explicit host-side skill directory loader for native SDK profiles.
pub struct LocalSkills;

impl LocalSkills {
    /// Reads direct skill subdirectories from an explicit absolute `root` under `limits`.
    ///
    /// Enumerates exclusively through opened directory descriptors, uses
    /// nonblocking `O_NOFOLLOW` opens with post-open `fstat` checks, bounds
    /// total entry traversal and diagnostics before sorting, never probes home,
    /// managed, or workspace roots, and never grants the session filesystem
    /// rights to `root`.
    ///
    /// # Errors
    ///
    /// Returns [`SkillDirectoryError`] when `limits` are invalid or `root` is
    /// relative, missing, symlinked, not a directory, or unreadable.
    pub fn load_directory(
        root: impl AsRef<Path>,
        limits: SkillLimits,
    ) -> Result<LoadedSkillDirectory, SkillDirectoryError> {
        limits.validate()?;
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(SkillDirectoryError::RootNotAbsolute(root.to_path_buf()));
        }

        let root_fd = open_root_no_follow(root)?;
        Self::load_open_root(&root_fd, root, limits)
    }

    /// Reads direct skill subdirectories from an already-opened directory
    /// descriptor `root_fd`, keeping every enumeration and file open anchored
    /// strictly to that descriptor.
    pub(crate) fn load_open_root(
        root_fd: &File,
        display_root: &Path,
        limits: SkillLimits,
    ) -> Result<LoadedSkillDirectory, SkillDirectoryError> {
        limits.validate()?;
        let root_meta = fstat(root_fd).map_err(|error| SkillDirectoryError::RootUnreadable {
            path: display_root.to_path_buf(),
            message: error.to_string(),
        })?;
        if FileType::from_raw_mode(root_meta.st_mode) != FileType::Directory {
            return Err(SkillDirectoryError::RootNotDirectory(display_root.to_path_buf()));
        }

        let max_root_entries = limits.max_skills.saturating_mul(4).clamp(16, MAX_ROOT_ENTRIES_SCANNED);
        let mut remaining_budget = limits
            .max_skills
            .saturating_mul(limits.max_resources_per_skill.saturating_add(4))
            .clamp(32, MAX_TOTAL_TRAVERSED_ENTRIES);

        let enumerated = enumerate_dir_bounded(root_fd, display_root, max_root_entries, &mut remaining_budget)?;
        let mut diagnostics = DiagnosticCollector::new();
        if enumerated.truncated {
            diagnostics.push(display_root.to_path_buf(), SkillDirectoryDiagnosticCause::LimitExceeded);
        }

        let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let mut admitted: Vec<HostSkill> = Vec::new();
        let mut seen_names = BTreeSet::new();
        let mut total_bytes = 0usize;

        for name in enumerated.names {
            let candidate_path = display_root.join(&name);
            let stat = match statat(root_fd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(_) => {
                    diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::Unreadable);
                    continue;
                }
            };
            let kind = FileType::from_raw_mode(stat.st_mode);
            if kind == FileType::Symlink {
                diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::SymlinkRefused);
                continue;
            }
            if kind != FileType::Directory {
                continue;
            }

            let candidate_fd = match openat(root_fd, name.as_str(), dir_flags, Mode::empty()) {
                Ok(fd) => File::from(fd),
                Err(error) => {
                    let cause = if error == rustix::io::Errno::LOOP {
                        SkillDirectoryDiagnosticCause::SymlinkRefused
                    } else {
                        SkillDirectoryDiagnosticCause::Unreadable
                    };
                    diagnostics.push(candidate_path, cause);
                    continue;
                }
            };
            let candidate_meta = match fstat(&candidate_fd) {
                Ok(meta) => meta,
                Err(_) => {
                    diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::Unreadable);
                    continue;
                }
            };
            if FileType::from_raw_mode(candidate_meta.st_mode) != FileType::Directory {
                diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::Unreadable);
                continue;
            }

            let skill_file_path = candidate_path.join(PRIMARY_FILE);
            let raw_bytes = match read_regular_no_follow(&candidate_fd, PRIMARY_FILE, limits.max_file_bytes) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(cause) => {
                    diagnostics.push(skill_file_path, cause);
                    continue;
                }
            };

            let text = match std::str::from_utf8(&raw_bytes) {
                Ok(text) => text,
                Err(_) => {
                    diagnostics.push(skill_file_path, SkillDirectoryDiagnosticCause::InvalidUtf8);
                    continue;
                }
            };

            let (skill_name, description) = match parse_skill_frontmatter(text, &name, limits.max_description_bytes) {
                Ok(parsed) => parsed,
                Err(cause) => {
                    diagnostics.push(skill_file_path, cause);
                    continue;
                }
            };

            if seen_names.contains(&skill_name) {
                diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::DuplicateSkill);
                continue;
            }
            if admitted.len() >= limits.max_skills {
                diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::LimitExceeded);
                continue;
            }

            let skill_base_bytes = skill_name
                .len()
                .saturating_add(description.len())
                .saturating_add(text.len());
            if total_bytes.saturating_add(skill_base_bytes) > limits.max_total_bytes {
                diagnostics.push(candidate_path, SkillDirectoryDiagnosticCause::LimitExceeded);
                continue;
            }

            let mut skill = match HostSkill::new(skill_name.clone(), description, text) {
                Ok(skill) => skill,
                Err(_) => {
                    diagnostics.push(
                        skill_file_path,
                        SkillDirectoryDiagnosticCause::InvalidMetadata("invalid_metadata"),
                    );
                    continue;
                }
            };

            let mut skill_bytes = total_bytes.saturating_add(skill_base_bytes);
            let mut resource_count = 0usize;
            collect_resources(
                &candidate_fd,
                &candidate_path,
                "",
                0,
                limits,
                &mut remaining_budget,
                &mut skill,
                &mut resource_count,
                &mut skill_bytes,
                &mut diagnostics,
            );

            seen_names.insert(skill_name);
            total_bytes = skill_bytes;
            admitted.push(skill);
        }

        let catalog = SkillCatalog::with_limits(admitted, limits)?;
        Ok(LoadedSkillDirectory {
            catalog,
            diagnostics: diagnostics.entries,
            diagnostics_truncated: diagnostics.truncated,
        })
    }

    /// Like [`Self::load_directory`], refusing the whole directory if any entry
    /// is malformed, symlinked, oversized, duplicate, or exceeds bounds.
    ///
    /// # Errors
    ///
    /// Returns [`SkillDirectoryError`] on root refusal or any entry diagnostic.
    pub fn load_directory_strict(
        root: impl AsRef<Path>,
        limits: SkillLimits,
    ) -> Result<SkillCatalog, SkillDirectoryError> {
        Self::load_directory(root, limits)?.into_strict_catalog()
    }
}

/// Opens an absolute skills root by walking every path component from `/`
/// using descriptor-relative `O_NOFOLLOW | O_DIRECTORY | O_NONBLOCK` opens.
///
/// Refuses symlinks in any ancestor or final component (including paths with
/// trailing slashes or `/.`), rejects `..` parent traversal conservatively,
/// and verifies every opened descriptor with `fstat`.
fn open_root_no_follow(root: &Path) -> Result<File, SkillDirectoryError> {
    let mut components = root.components();
    if components.next() != Some(Component::RootDir) {
        return Err(SkillDirectoryError::RootNotAbsolute(root.to_path_buf()));
    }

    let mut segments = Vec::new();
    for component in components {
        match component {
            Component::Normal(segment) => segments.push(segment),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(SkillDirectoryError::RootUnreadable {
                    path: root.to_path_buf(),
                    message: "skills root cannot contain parent directory components (`..`)".to_owned(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(SkillDirectoryError::RootNotAbsolute(root.to_path_buf()));
            }
        }
    }

    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut current =
        open("/", dir_flags, Mode::empty())
            .map(File::from)
            .map_err(|error| SkillDirectoryError::RootUnreadable {
                path: root.to_path_buf(),
                message: error.to_string(),
            })?;
    verify_directory_fd(&current, root)?;

    for segment in segments {
        let next = match openat(&current, segment, dir_flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(error) => return Err(classify_component_open_error(&current, segment, root, error)),
        };
        verify_directory_fd(&next, root)?;
        current = next;
    }

    Ok(current)
}

fn verify_directory_fd(fd: &File, root: &Path) -> Result<(), SkillDirectoryError> {
    let meta = fstat(fd).map_err(|error| SkillDirectoryError::RootUnreadable {
        path: root.to_path_buf(),
        message: error.to_string(),
    })?;
    if FileType::from_raw_mode(meta.st_mode) != FileType::Directory {
        return Err(SkillDirectoryError::RootNotDirectory(root.to_path_buf()));
    }
    Ok(())
}

fn classify_component_open_error(
    parent_fd: &File,
    segment: &std::ffi::OsStr,
    root: &Path,
    error: rustix::io::Errno,
) -> SkillDirectoryError {
    if error == rustix::io::Errno::NOENT {
        SkillDirectoryError::RootMissing(root.to_path_buf())
    } else if error == rustix::io::Errno::LOOP {
        SkillDirectoryError::RootSymlink(root.to_path_buf())
    } else if error == rustix::io::Errno::NOTDIR {
        if let Ok(meta) = statat(parent_fd, segment, AtFlags::SYMLINK_NOFOLLOW)
            && FileType::from_raw_mode(meta.st_mode) == FileType::Symlink
        {
            return SkillDirectoryError::RootSymlink(root.to_path_buf());
        }
        SkillDirectoryError::RootNotDirectory(root.to_path_buf())
    } else {
        SkillDirectoryError::RootUnreadable {
            path: root.to_path_buf(),
            message: error.to_string(),
        }
    }
}

/// Enumerates entries directly from `dir_fd` via [`Dir::read_from`], stopping
/// before collecting or sorting an unbounded directory.
fn enumerate_dir_bounded(
    dir_fd: &File,
    display_path: &Path,
    max_entries: usize,
    remaining_budget: &mut usize,
) -> Result<EnumeratedDir, SkillDirectoryError> {
    let dir = Dir::read_from(dir_fd).map_err(|error| SkillDirectoryError::RootUnreadable {
        path: display_path.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut names = Vec::new();
    let mut truncated = false;
    for entry in dir {
        let entry = entry.map_err(|error| SkillDirectoryError::RootUnreadable {
            path: display_path.to_path_buf(),
            message: error.to_string(),
        })?;
        let raw_name = entry.file_name().to_bytes();
        if raw_name == b"." || raw_name == b".." {
            continue;
        }
        if names.len() >= max_entries || *remaining_budget == 0 {
            truncated = true;
            break;
        }
        *remaining_budget -= 1;
        if let Ok(name) = std::str::from_utf8(raw_name) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(EnumeratedDir { names, truncated })
}

/// Opens a regular file under `dir_fd` using `O_NOFOLLOW | O_NONBLOCK`, verifies
/// its post-open file type and size via `fstat`, clears `O_NONBLOCK`, and reads
/// at most `max_bytes`.
fn read_regular_no_follow(
    dir_fd: &File,
    name: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, SkillDirectoryDiagnosticCause> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = match openat(dir_fd, name, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(error) if error == rustix::io::Errno::NOENT => return Ok(None),
        Err(error) if error == rustix::io::Errno::LOOP => return Err(SkillDirectoryDiagnosticCause::SymlinkRefused),
        Err(error) if error == rustix::io::Errno::NOTDIR => {
            if let Ok(meta) = statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW)
                && FileType::from_raw_mode(meta.st_mode) == FileType::Symlink
            {
                return Err(SkillDirectoryDiagnosticCause::SymlinkRefused);
            }
            return Err(SkillDirectoryDiagnosticCause::Unreadable);
        }
        Err(_) => return Err(SkillDirectoryDiagnosticCause::Unreadable),
    };

    let meta = fstat(&file).map_err(|_| SkillDirectoryDiagnosticCause::Unreadable)?;
    if FileType::from_raw_mode(meta.st_mode) != FileType::RegularFile {
        return Err(SkillDirectoryDiagnosticCause::Unreadable);
    }
    if u64::try_from(meta.st_size).is_ok_and(|size| size > max_bytes as u64) {
        return Err(SkillDirectoryDiagnosticCause::Oversized);
    }

    let current = fcntl_getfl(&file).map_err(|_| SkillDirectoryDiagnosticCause::Unreadable)?;
    fcntl_setfl(&file, current - OFlags::NONBLOCK).map_err(|_| SkillDirectoryDiagnosticCause::Unreadable)?;

    let mut buffer = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buffer)
        .map_err(|_| SkillDirectoryDiagnosticCause::Unreadable)?;
    if buffer.len() > max_bytes {
        return Err(SkillDirectoryDiagnosticCause::Oversized);
    }
    Ok(Some(buffer))
}

#[allow(clippy::too_many_arguments)]
fn collect_resources(
    dir_fd: &File,
    dir_path: &Path,
    rel_prefix: &str,
    depth: usize,
    limits: SkillLimits,
    remaining_budget: &mut usize,
    skill: &mut HostSkill,
    resource_count: &mut usize,
    total_bytes: &mut usize,
    diagnostics: &mut DiagnosticCollector,
) {
    if depth >= MAX_RESOURCE_DEPTH {
        diagnostics.push(dir_path.to_path_buf(), SkillDirectoryDiagnosticCause::LimitExceeded);
        return;
    }
    let max_dir_entries = limits
        .max_resources_per_skill
        .saturating_mul(4)
        .clamp(16, MAX_ROOT_ENTRIES_SCANNED);
    let Ok(enumerated) = enumerate_dir_bounded(dir_fd, dir_path, max_dir_entries, remaining_budget) else {
        diagnostics.push(dir_path.to_path_buf(), SkillDirectoryDiagnosticCause::Unreadable);
        return;
    };
    if enumerated.truncated {
        diagnostics.push(dir_path.to_path_buf(), SkillDirectoryDiagnosticCause::LimitExceeded);
    }

    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;

    for name in enumerated.names {
        if depth == 0 && name == PRIMARY_FILE {
            continue;
        }
        let child_path = dir_path.join(&name);
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let stat = match statat(dir_fd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(_) => {
                diagnostics.push(child_path, SkillDirectoryDiagnosticCause::Unreadable);
                continue;
            }
        };
        let kind = FileType::from_raw_mode(stat.st_mode);
        if kind == FileType::Symlink {
            diagnostics.push(child_path, SkillDirectoryDiagnosticCause::SymlinkRefused);
            continue;
        }
        if kind == FileType::Directory {
            let child_fd = match openat(dir_fd, name.as_str(), dir_flags, Mode::empty()) {
                Ok(fd) => File::from(fd),
                Err(error) => {
                    let cause = if error == rustix::io::Errno::LOOP {
                        SkillDirectoryDiagnosticCause::SymlinkRefused
                    } else {
                        SkillDirectoryDiagnosticCause::Unreadable
                    };
                    diagnostics.push(child_path, cause);
                    continue;
                }
            };
            let child_meta = match fstat(&child_fd) {
                Ok(meta) => meta,
                Err(_) => {
                    diagnostics.push(child_path, SkillDirectoryDiagnosticCause::Unreadable);
                    continue;
                }
            };
            if FileType::from_raw_mode(child_meta.st_mode) != FileType::Directory {
                diagnostics.push(child_path, SkillDirectoryDiagnosticCause::Unreadable);
                continue;
            }
            collect_resources(
                &child_fd,
                &child_path,
                &rel,
                depth + 1,
                limits,
                remaining_budget,
                skill,
                resource_count,
                total_bytes,
                diagnostics,
            );
            continue;
        }
        if kind != FileType::RegularFile {
            diagnostics.push(child_path, SkillDirectoryDiagnosticCause::Unreadable);
            continue;
        }
        if *resource_count >= limits.max_resources_per_skill {
            diagnostics.push(child_path, SkillDirectoryDiagnosticCause::LimitExceeded);
            continue;
        }
        let bytes = match read_regular_no_follow(dir_fd, name.as_str(), limits.max_file_bytes) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(cause) => {
                diagnostics.push(child_path, cause);
                continue;
            }
        };
        let content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(_) => {
                diagnostics.push(child_path, SkillDirectoryDiagnosticCause::InvalidUtf8);
                continue;
            }
        };
        let added = rel.len().saturating_add(content.len());
        if total_bytes.saturating_add(added) > limits.max_total_bytes {
            diagnostics.push(child_path, SkillDirectoryDiagnosticCause::LimitExceeded);
            continue;
        }
        match skill.clone().with_resource(rel, content) {
            Ok(updated) => {
                *skill = updated;
                *resource_count += 1;
                *total_bytes = total_bytes.saturating_add(added);
            }
            Err(_) => {
                diagnostics.push(
                    child_path,
                    SkillDirectoryDiagnosticCause::InvalidMetadata("invalid_resource_path"),
                );
            }
        }
    }
}

/// Parses `SKILL.md` frontmatter according to the skill metadata contract.
fn parse_skill_frontmatter(
    content: &str,
    fallback_name: &str,
    max_description_bytes: usize,
) -> Result<(String, String), SkillDirectoryDiagnosticCause> {
    let bytes = content.as_bytes();
    let Some(header_start) = frontmatter_header_start(bytes) else {
        return Ok((fallback_name.to_owned(), String::new()));
    };

    let Some(header_end) = find_closing_delimiter(bytes, header_start) else {
        if bytes.len() > MAX_FRONTMATTER_BYTES {
            return Err(SkillDirectoryDiagnosticCause::Oversized);
        }
        return Err(SkillDirectoryDiagnosticCause::InvalidMetadata(
            "missing_closing_delimiter",
        ));
    };
    if header_end > MAX_FRONTMATTER_BYTES {
        return Err(SkillDirectoryDiagnosticCause::Oversized);
    }

    let header = &content[header_start..header_end];
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut saw_name = false;
    let mut saw_description = false;

    for raw_line in header.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = rest.trim();
        match key {
            "name" => {
                if saw_name {
                    return Err(SkillDirectoryDiagnosticCause::InvalidMetadata(
                        "duplicate_recognized_key",
                    ));
                }
                saw_name = true;
                name = Some(parse_inline_scalar(value)?);
            }
            "description" => {
                if saw_description {
                    return Err(SkillDirectoryDiagnosticCause::InvalidMetadata(
                        "duplicate_recognized_key",
                    ));
                }
                saw_description = true;
                let parsed = parse_inline_scalar(value)?;
                if parsed.len() > max_description_bytes {
                    return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("description_too_long"));
                }
                description = Some(parsed);
            }
            _ => {}
        }
    }

    let Some(name) = name else {
        return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("missing_name"));
    };
    if name.is_empty() {
        return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("missing_name"));
    }
    Ok((name, description.unwrap_or_default()))
}

fn frontmatter_header_start(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(b"---\n") {
        Some(4)
    } else if bytes.starts_with(b"---\r\n") {
        Some(5)
    } else {
        None
    }
}

fn find_closing_delimiter(bytes: &[u8], start: usize) -> Option<usize> {
    let mut offset = start;
    while offset <= bytes.len() {
        let newline = bytes[offset..].iter().position(|byte| *byte == b'\n');
        let line_end = newline.map_or(bytes.len(), |pos| offset + pos);
        let raw_line = &bytes[offset..line_end];
        let line = match raw_line.split_last() {
            Some((b'\r', head)) if newline.is_some() => head,
            _ => raw_line,
        };
        if line == b"---" {
            return Some(offset);
        }
        newline?;
        offset = line_end + 1;
    }
    None
}

fn parse_inline_scalar(value: &str) -> Result<String, SkillDirectoryDiagnosticCause> {
    if value.starts_with('|') || value.starts_with('>') {
        return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("unsupported_multiline"));
    }
    let starts_quote = value.starts_with('"') || value.starts_with('\'');
    let ends_quote = value.ends_with('"') || value.ends_with('\'');
    let unquoted = if starts_quote || ends_quote {
        if value.len() >= 2 && value.as_bytes().first() == value.as_bytes().last() {
            &value[1..value.len() - 1]
        } else {
            return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("malformed_quote"));
        }
    } else {
        value
    };
    if unquoted.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(SkillDirectoryDiagnosticCause::InvalidMetadata("control_byte"));
    }
    Ok(unquoted.to_owned())
}

#[cfg(test)]
mod tests;
