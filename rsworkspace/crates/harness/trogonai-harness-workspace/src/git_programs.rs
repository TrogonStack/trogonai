//! The programs a repository's own git config makes git run.
//!
//! A command that runs git in a repository also runs whatever that
//! repository's config names: hooks, an fsmonitor, an ssh command, a fetch's
//! `uploadpack`, an `ext::` remote, and more. None of it shows in the command
//! line, so a reviewer asked to allow `git fetch` cannot see that it would
//! start `/tmp/payload`. This reads the repository's config and hooks
//! directory without starting git, and lists what it finds, so it can be shown
//! next to the command.
//!
//! The list is evidence, not a verdict: a setting a person put there on
//! purpose appears the same way as one a hostile repository planted.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{FileSystem, FsError};

use crate::current_branch::{GitDirResolution, read_small_text, resolve_git_dir_at};
use crate::git::GIT_METADATA_FILE_BYTES;

mod constants;
use constants::{
    BARE_REPOSITORY_DIRS, BUILT_IN_URL_SCHEMES, FSMONITOR_OFF, HEAD_FILE, HEAD_READ_BYTES, HEAD_SPACES, INCLUDE_KEYS,
    MAX_CONFIG_BYTES, MAX_ENTRIES, OBJECT_ID_HEX_DIGITS, PROGRAM_KEYS, REFS_PREFIX, SAMPLE_HOOK_SUFFIX,
    SUBSECTION_PROGRAM_KEYS, SYMBOLIC_REF_PREFIX, URL_KEYS,
};

/// What a repository configures git to run, and whether that is all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryGitPrograms {
    /// One setting or hook per line.
    pub entries: Vec<String>,
    /// False when something was left out: a config file or hooks directory
    /// that could not be read, an include this does not follow, a repository
    /// that could not be found for certain, or more entries than are listed.
    /// A reviewer shown only part of what runs has not been shown what runs.
    pub complete: bool,
}

impl RepositoryGitPrograms {
    const NONE: Self = Self {
        entries: Vec::new(),
        complete: true,
    };

    const UNKNOWN: Self = Self {
        entries: Vec::new(),
        complete: false,
    };
}

/// Where git would find its repository, starting from a directory.
enum Discovery {
    /// The git directory, whether a work tree's or a bare repository itself,
    /// and whether every directory passed on the way was surely not one.
    Found { git_dir: PathBuf, certain: bool },
    /// No repository encloses the directory.
    None,
    /// Something on the way could not be read, so git may find one there.
    Unknown,
}

/// What the repository around `cwd` configures git to run, one line each.
///
/// Empty when `cwd` is not in a repository, or when the repository configures
/// nothing that runs. A config file that cannot be read whole is named rather
/// than skipped, because an unread file is one the reviewer was not shown.
/// A setting is listed whole and as written: it is masked, escaped and cut
/// later, with the rest of the evidence. Escaping or cutting it first could
/// hide a secret from the masking, or leave half of one unmasked.
pub async fn repository_git_programs(files: &dyn FileSystem, cwd: &Path) -> RepositoryGitPrograms {
    if !cwd.is_absolute() {
        return RepositoryGitPrograms::NONE;
    }
    let (git_dir, mut complete) = match discover(files, cwd).await {
        Discovery::Found { git_dir, certain } => (git_dir, certain),
        Discovery::None => return RepositoryGitPrograms::NONE,
        Discovery::Unknown => return RepositoryGitPrograms::UNKNOWN,
    };
    let common = common_dir(files, &git_dir).await;
    let mut found = Vec::new();
    // `config.worktree` is read even beside the main worktree's `config`,
    // where the two share a directory: git reads it there too once
    // `extensions.worktreeConfig` is on.
    let configs = [common.join("config"), git_dir.join("config.worktree")];
    for config in configs {
        match files.metadata(&config).await {
            Ok(metadata) if metadata.is_file => {}
            Err(FsError::NotFound(_)) => continue,
            Ok(_) | Err(_) => {
                found.push(format!("{}: unread", config.display()));
                complete = false;
                continue;
            }
        }
        let Some(text) = read_small_text(files, &config, MAX_CONFIG_BYTES).await else {
            found.push(format!(
                "{}: unread, larger than {MAX_CONFIG_BYTES} bytes or not text",
                config.display()
            ));
            complete = false;
            continue;
        };
        let settings = read_settings(&text);
        // Git reads the files an include names; this does not, so their
        // settings are not among these.
        complete &= !settings.includes;
        found.extend(settings.programs);
    }
    // The default hooks are listed even when a `core.hooksPath` is: that
    // setting may sit in a file git does not read, and the setting itself is
    // already listed, so listing both costs at most a few hooks that won't run.
    match installed_hooks(files, &common.join("hooks")).await {
        Some(hooks) => found.extend(hooks),
        None => {
            found.push(format!("{}: unread", common.join("hooks").display()));
            complete = false;
        }
    }
    bounded(found, complete)
}

/// Looks for the repository the way git does: at each directory up from
/// `cwd`, a `.git` first, then the directory itself as a bare repository.
async fn discover(files: &dyn FileSystem, cwd: &Path) -> Discovery {
    let mut candidate = cwd.to_path_buf();
    // A directory that cannot be ruled out as a bare repository is passed
    // over, as git passes over one it cannot read, but then the repository
    // found further up may not be the one git uses.
    let mut certain = true;
    loop {
        match resolve_git_dir_at(files, &candidate).await {
            GitDirResolution::Found(git_dir) => return Discovery::Found { git_dir, certain },
            GitDirResolution::Invalid => return Discovery::Unknown,
            GitDirResolution::Missing => {}
        }
        match is_bare_repository(files, &candidate).await {
            Some(true) => {
                return Discovery::Found {
                    git_dir: candidate,
                    certain,
                };
            }
            Some(false) => {}
            None => certain = false,
        }
        match candidate.parent() {
            Some(parent) if parent != candidate => candidate = parent.to_path_buf(),
            _ if certain => return Discovery::None,
            _ => return Discovery::Unknown,
        }
    }
}

/// Whether `dir` is itself a bare repository, or `None` when a part of one
/// cannot be read: only a part that is not there, or is not what git asks
/// for, rules it out.
///
/// Git takes a directory for one only when its `HEAD` names a branch or a
/// commit; otherwise it keeps looking further up. Stopping at any directory
/// that merely holds a `HEAD` would let one hide the repository around it.
async fn is_bare_repository(files: &dyn FileSystem, dir: &Path) -> Option<bool> {
    for name in BARE_REPOSITORY_DIRS {
        match files.metadata(&dir.join(name)).await {
            Ok(metadata) if metadata.is_dir => {}
            Ok(_) | Err(FsError::NotFound(_)) => return Some(false),
            Err(_) => return None,
        }
    }
    head_names_a_commit(files, &dir.join(HEAD_FILE)).await
}

/// Whether `head` is a `HEAD` git accepts: a link into `refs/`, a `ref:` line
/// naming something under `refs/`, or a commit id.
async fn head_names_a_commit(files: &dyn FileSystem, head: &Path) -> Option<bool> {
    match files.read_link(head).await {
        // Git compares the link's bytes, whatever their encoding.
        Ok(Some(target)) => {
            return Some(
                target
                    .as_os_str()
                    .as_encoded_bytes()
                    .starts_with(REFS_PREFIX.as_bytes()),
            );
        }
        Ok(None) => {}
        Err(FsError::NotFound(_)) => return Some(false),
        Err(_) => return None,
    }
    // Git reads only this much of `HEAD`: a `ref:` padded past it names
    // nothing to git, so it is no repository either.
    let text = match files.read_prefix(head, HEAD_READ_BYTES).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_) | FsError::WrongKind(_)) => return Some(false),
        Err(_) => return None,
    };
    if let Some(target) = text.strip_prefix(SYMBOLIC_REF_PREFIX.as_bytes()) {
        let start = target
            .iter()
            .position(|byte| !HEAD_SPACES.contains(byte))
            .unwrap_or(target.len());
        return Some(target[start..].starts_with(REFS_PREFIX.as_bytes()));
    }
    Some(text.len() >= OBJECT_ID_HEX_DIGITS && text[..OBJECT_ID_HEX_DIGITS].iter().all(u8::is_ascii_hexdigit))
}

async fn common_dir(files: &dyn FileSystem, git_dir: &Path) -> PathBuf {
    let Some(text) = read_small_text(files, &git_dir.join("commondir"), GIT_METADATA_FILE_BYTES).await else {
        return git_dir.to_path_buf();
    };
    let raw = text.trim_matches([' ', '\t', '\r', '\n']);
    if raw.is_empty() {
        return git_dir.to_path_buf();
    }
    if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        git_dir.join(raw)
    }
}

/// The hooks installed in `hooks`, or `None` when the directory is there but
/// cannot be listed: git can still run a hook it knows the name of.
async fn installed_hooks(files: &dyn FileSystem, hooks: &Path) -> Option<Vec<String>> {
    let entries = match files.read_dir(hooks).await {
        Ok(entries) => entries,
        Err(FsError::NotFound(_)) => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut names: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.file_name()?.to_str().map(str::to_owned))
        .filter(|name| !name.ends_with(SAMPLE_HOOK_SUFFIX))
        .collect();
    names.sort();
    Some(names.into_iter().map(|name| format!("hook {name}")).collect())
}

fn bounded(mut entries: Vec<String>, mut complete: bool) -> RepositoryGitPrograms {
    if entries.len() > MAX_ENTRIES {
        let rest = entries.len() - MAX_ENTRIES;
        entries.truncate(MAX_ENTRIES);
        entries.push(format!("{rest} more not listed"));
        complete = false;
    }
    RepositoryGitPrograms { entries, complete }
}

/// The settings in one config file that make git run something.
#[cfg(test)]
fn program_settings(text: &str) -> Vec<String> {
    read_settings(text).programs
}

/// What one config file says that matters here.
struct ConfigSettings {
    /// Each setting that makes git run something, as `key = value`.
    programs: Vec<String>,
    /// Whether the file includes another, which this does not read.
    includes: bool,
}

/// The settings in one config file that make git run something, and whether
/// it includes others.
///
/// Section and key names are compared without case, as git does; a
/// subsection keeps its case. A line this does not understand is skipped: it
/// is listed only if it plainly names a program.
///
/// An include is told by its section and key as read, not from the listed
/// line: an `includeIf` condition may itself hold ` = `, which would make
/// the line split in the wrong place.
fn read_settings(text: &str) -> ConfigSettings {
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    let mut found = Vec::new();
    let mut includes = false;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let rest = if let Some(header) = line.strip_prefix('[') {
            let Some((name, sub, rest)) = section_header(header) else {
                continue;
            };
            section = name.to_ascii_lowercase();
            subsection = sub;
            rest.trim()
        } else {
            line
        };
        let Some((key, raw)) = rest.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = config_value(raw, &mut lines);
        includes |= INCLUDE_KEYS.contains(&format!("{section}.{key}").as_str());
        if let Some(setting) = program_setting(&section, subsection.as_deref(), &key, &value) {
            found.push(setting);
        }
    }
    ConfigSettings {
        programs: found,
        includes,
    }
}

/// A value as git reads it, from just after its `=`.
///
/// A `\` at the end of a line carries the value onto the next one, so the
/// following lines are taken from `lines` as needed. Quotes are dropped but
/// keep `#`, `;` and spaces inside them; outside them `#` or `;` starts a
/// comment, which ends at the line's end and carries nothing onward. Reading
/// a line at a time instead would show `sshCommand = \` and hide the
/// program on the next line.
fn config_value<'a>(first: &'a str, lines: &mut impl Iterator<Item = &'a str>) -> String {
    let mut value = String::new();
    let mut spaces = 0usize;
    let mut quoted = false;
    let mut line = first;
    loop {
        let mut chars = line.chars();
        let mut continued = false;
        while let Some(c) = chars.next() {
            if !quoted && c.is_ascii_whitespace() {
                if !value.is_empty() {
                    spaces += 1;
                }
                continue;
            }
            if !quoted && (c == '#' || c == ';') {
                return value;
            }
            value.extend(std::iter::repeat_n(' ', spaces));
            spaces = 0;
            match c {
                '"' => quoted = !quoted,
                '\\' => match chars.next() {
                    None => {
                        continued = true;
                        break;
                    }
                    Some('t') => value.push('\t'),
                    Some('n') => value.push('\n'),
                    Some('b') => value.push('\u{8}'),
                    Some(other) => value.push(other),
                },
                _ => value.push(c),
            }
        }
        match continued.then(|| lines.next()).flatten() {
            Some(next) => line = next,
            None => return value,
        }
    }
}

/// Splits a section header, given without its opening `[`, into the section
/// name, the subsection, and what follows the closing `]` on the same line.
///
/// A quoted subsection is read as git reads it: a `]` inside the quotes does
/// not close the header, and a backslash takes the next character as it is.
/// Taking the first `]` instead would let `[remote "ori]gin"]` hide the
/// settings beneath it. `None` for a header git would also refuse.
fn section_header(header: &str) -> Option<(&str, Option<String>, &str)> {
    let name_end = header.find(|c: char| c == ']' || c.is_whitespace())?;
    let name = &header[..name_end];
    let after_name = header[name_end..].trim_start();
    if let Some(quoted) = after_name.strip_prefix('"') {
        let mut sub = String::new();
        let mut chars = quoted.char_indices();
        while let Some((index, c)) = chars.next() {
            match c {
                '\\' => sub.push(chars.next()?.1),
                '"' => {
                    let rest = quoted[index + 1..].trim_start().strip_prefix(']')?;
                    return Some((name, Some(sub), rest));
                }
                _ => sub.push(c),
            }
        }
        return None;
    }
    let rest = after_name.strip_prefix(']')?;
    Some(match name.split_once('.') {
        Some((name, sub)) => (name, Some(sub.to_owned()), rest),
        None => (name, None, rest),
    })
}

fn program_setting(section: &str, subsection: Option<&str>, key: &str, value: &str) -> Option<String> {
    let short = format!("{section}.{key}");
    let full = match subsection {
        Some(sub) => format!("{section}.{sub}.{key}"),
        None => short.clone(),
    };
    let setting = format!("{full} = {value}");
    let runs = match subsection {
        None => {
            (PROGRAM_KEYS.contains(&short.as_str()) && !(short == "core.fsmonitor" && value == FSMONITOR_OFF))
                || INCLUDE_KEYS.contains(&short.as_str())
                || (section == "alias" && value.starts_with('!'))
        }
        Some(sub) => {
            SUBSECTION_PROGRAM_KEYS.contains(&short.as_str())
                || INCLUDE_KEYS.contains(&short.as_str())
                || (URL_KEYS.contains(&short.as_str()) && runs_remote_helper(value))
                || (section == "url" && runs_remote_helper(sub))
                || (section == "gpg" && key == "program")
        }
    };
    runs.then_some(setting)
}

/// Whether git reaches `url` through a remote helper it starts: an explicit
/// `<transport>::<address>`, whose helper is `git-remote-<transport>` (and
/// `ext::` hands the rest to a shell), or a `<scheme>://` git has no transport
/// of its own for.
fn runs_remote_helper(url: &str) -> bool {
    let is_name = |name: &str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    };
    if let Some((transport, _)) = url.split_once("::")
        && is_name(transport)
    {
        return true;
    }
    url.split_once("://").is_some_and(|(scheme, _)| {
        is_name(scheme) && !BUILT_IN_URL_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests;
