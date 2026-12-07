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

use trogonai_harness_host::FileSystem;
use trogonai_harness_text::is_terminal_safe;

use crate::current_branch::{read_small_text, resolve_git_dir};
use crate::git::GIT_METADATA_FILE_BYTES;

mod constants;
use constants::{
    FSMONITOR_OFF, INCLUDE_KEYS, MAX_CONFIG_BYTES, MAX_ENTRIES, PROGRAM_KEYS, SAMPLE_HOOK_SUFFIX,
    SHELL_TRANSPORT_PREFIX, SUBSECTION_PROGRAM_KEYS, URL_KEYS,
};

/// What the repository around `cwd` configures git to run, one line each.
///
/// Empty when `cwd` is not in a repository, or when the repository configures
/// nothing that runs. A config file that cannot be read whole is named rather
/// than skipped, because an unread file is one the reviewer was not shown.
pub async fn repository_git_programs(files: &dyn FileSystem, cwd: &Path) -> Vec<String> {
    if !cwd.is_absolute() {
        return Vec::new();
    }
    let Some(git_dir) = resolve_git_dir(files, cwd).await else {
        return Vec::new();
    };
    let common = common_dir(files, &git_dir).await;
    let mut found = Vec::new();
    let mut hooks_path_set = false;
    let mut configs = vec![common.join("config")];
    if git_dir != common {
        configs.push(git_dir.join("config.worktree"));
    }
    for config in configs {
        match files.metadata(&config).await {
            Ok(metadata) if metadata.is_file => {}
            _ => continue,
        }
        let Some(text) = read_small_text(files, &config, MAX_CONFIG_BYTES).await else {
            found.push(format!(
                "{}: unread, larger than {MAX_CONFIG_BYTES} bytes or not text",
                config.display()
            ));
            continue;
        };
        for setting in program_settings(&text) {
            hooks_path_set |= setting.starts_with("core.hookspath");
            found.push(setting);
        }
    }
    if !hooks_path_set {
        found.extend(installed_hooks(files, &common.join("hooks")).await);
    }
    bounded(found)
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

async fn installed_hooks(files: &dyn FileSystem, hooks: &Path) -> Vec<String> {
    let Ok(entries) = files.read_dir(hooks).await else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.file_name()?.to_str().map(str::to_owned))
        .filter(|name| !name.ends_with(SAMPLE_HOOK_SUFFIX))
        .collect();
    names.sort();
    names.into_iter().map(|name| format!("hook {name}")).collect()
}

fn bounded(mut found: Vec<String>) -> Vec<String> {
    if found.len() > MAX_ENTRIES {
        let rest = found.len() - MAX_ENTRIES;
        found.truncate(MAX_ENTRIES);
        found.push(format!("{rest} more not listed"));
    }
    found
}

/// The settings in one config file that make git run something.
///
/// Section and key names are compared without case, as git does; a
/// subsection keeps its case. A line this does not understand is skipped: it
/// is listed only if it plainly names a program.
fn program_settings(text: &str) -> Vec<String> {
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let rest = if line.starts_with('[') {
            let Some(end) = line.find(']') else { continue };
            let header = &line[1..end];
            let (name, sub) = match header.split_once(char::is_whitespace) {
                Some((name, sub)) => (name, Some(sub.trim().trim_matches('"').to_owned())),
                None => match header.split_once('.') {
                    Some((name, sub)) => (name, Some(sub.to_owned())),
                    None => (header, None),
                },
            };
            section = name.to_ascii_lowercase();
            subsection = sub;
            line[end + 1..].trim()
        } else {
            line
        };
        let Some((key, value)) = rest.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"');
        if let Some(setting) = program_setting(&section, subsection.as_deref(), &key, value) {
            if is_terminal_safe(setting.as_bytes()) {
                found.push(setting);
            }
        }
    }
    found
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
                || (URL_KEYS.contains(&short.as_str()) && value.starts_with(SHELL_TRANSPORT_PREFIX))
                || (section == "url" && sub.starts_with(SHELL_TRANSPORT_PREFIX))
                || (section == "gpg" && key == "program")
        }
    };
    runs.then_some(setting)
}

#[cfg(test)]
mod tests;
