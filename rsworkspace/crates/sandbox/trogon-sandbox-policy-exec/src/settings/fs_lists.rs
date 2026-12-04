//! The filesystem lists a settings document writes, resolved to policy entries.
//!
//! In `allowWrite` and `denyWrite` any entry that covers a path decides it, so an entry that another entry of the
//! same list already covers decides nothing: its author thinks it does something it never does. Such an entry is
//! refused, naming both.

use trogon_sandbox_contract::FsPathEntry;
use trogon_sandbox_protocol::CoveredEntry;

use super::host_paths::{ListKind, remove_trailing_glob_suffix};
use super::{FsEntry, HostPaths, SettingsError};

/// The entries of `list`, without repeats.
pub(super) fn resolve_list(
    list: &[FsEntry],
    name: &str,
    kind: ListKind,
    host: Option<&HostPaths>,
    drop_globs: bool,
    enforced: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<FsPathEntry>, SettingsError> {
    let sourced = resolve_sourced(list, name, kind, host, drop_globs, enforced, warnings)?;
    Ok(without_repeats(sourced))
}

/// Like [`resolve_list`], for a list in which any entry covering a path decides it.
///
/// # Errors
///
/// Besides what [`resolve_list`] refuses, an entry every path of which another entry of the list covers, when the
/// filesystem policy is enforced.
pub(super) fn resolve_deciding_list(
    list: &[FsEntry],
    name: &str,
    kind: ListKind,
    host: Option<&HostPaths>,
    drop_globs: bool,
    enforced: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<FsPathEntry>, SettingsError> {
    let sourced = resolve_sourced(list, name, kind, host, drop_globs, enforced, warnings)?;
    if enforced {
        refuse_covered(list, name, kind, host, &sourced)?;
    }
    Ok(without_repeats(sourced))
}

/// Each entry `list` resolves to, with the position in `list` of the setting it came from.
fn resolve_sourced(
    list: &[FsEntry],
    name: &str,
    kind: ListKind,
    host: Option<&HostPaths>,
    drop_globs: bool,
    enforced: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<(usize, FsPathEntry)>, SettingsError> {
    let mut entries = Vec::new();
    for (index, entry) in list.iter().enumerate() {
        let mut resolved = entry
            .resolve(host, kind)
            .map_err(|err| SettingsError::new(format!("filesystem.{name}[{index}]"), err.to_string()))?;
        warnings.append(&mut resolved.warnings);
        if kind == ListKind::Deny {
            let inert = resolved.entries.iter().find_map(|found| match found {
                FsPathEntry::Glob { pattern } if pattern.ends_with_separator() => Some(pattern),
                _ => None,
            });
            if let Some(pattern) = inert {
                if enforced {
                    return Err(SettingsError::new(
                        format!("filesystem.{name}[{index}]"),
                        inert_deny_glob_message(&entry.text, pattern.as_str()),
                    ));
                }
                continue;
            }
        }
        if drop_globs {
            let before = resolved.entries.len();
            resolved
                .entries
                .retain(|found| matches!(found, FsPathEntry::Literal { .. }));
            if resolved.entries.is_empty() && before > 0 {
                warnings.push(format!(
                    "Skipping glob write pattern on Linux: {}",
                    remove_trailing_glob_suffix(&entry.text)
                ));
            }
        }
        entries.extend(resolved.entries.into_iter().map(|found| (index, found)));
    }
    Ok(entries)
}

fn without_repeats(sourced: Vec<(usize, FsPathEntry)>) -> Vec<FsPathEntry> {
    let mut entries = Vec::new();
    for (_, found) in sourced {
        if !entries.contains(&found) {
            entries.push(found);
        }
    }
    entries
}

/// Refuses the first setting of `list` that another setting already covers.
///
/// Settings are compared as spelled, with no symlink followed: a host where `/tmp` leads to `/private/tmp` must not
/// refuse a list that names both, which on another host names two places. A setting that resolved to nothing, such
/// as a pattern dropped on Linux, is left out.
fn refuse_covered(
    list: &[FsEntry],
    name: &str,
    kind: ListKind,
    host: Option<&HostPaths>,
    sourced: &[(usize, FsPathEntry)],
) -> Result<(), SettingsError> {
    let mut contributed = vec![false; list.len()];
    for (source, _) in sourced {
        contributed[*source] = true;
    }
    let (settings, entries): (Vec<usize>, Vec<FsPathEntry>) = list
        .iter()
        .enumerate()
        .filter(|(index, _)| contributed[*index])
        .filter_map(|(index, setting)| Some((index, spelled(setting, kind, host)?)))
        .unzip();
    let Some(CoveredEntry { covered, by }) = CoveredEntry::first_in(&entries) else {
        return Ok(());
    };
    let (covered, by) = (settings[covered], settings[by]);
    Err(SettingsError::new(
        format!("filesystem.{name}[{covered}]"),
        format!(
            "\"{}\" decides nothing: filesystem.{name}.{by} (\"{}\") already covers every path it names. Remove it.",
            list[covered].text, list[by].text,
        ),
    ))
}

/// The one entry `setting` names as spelled, when it names one.
fn spelled(setting: &FsEntry, kind: ListKind, host: Option<&HostPaths>) -> Option<FsPathEntry> {
    let text = host.map_or_else(|| setting.text.clone(), |host| host.spelled(&setting.text));
    let as_spelled = FsEntry {
        text,
        literal: setting.literal,
    };
    let [only]: [FsPathEntry; 1] = as_spelled.resolve(None, kind).ok()?.entries.try_into().ok()?;
    Some(only)
}

pub(super) fn inert_deny_glob_message(spelled: &str, pattern: &str) -> String {
    format!(
        "Deny glob \"{spelled}\" ends in a separator, so as a pattern it can match no path. Write \"{}\", which is also read as the path of that name where it exists, or add a \"**\" segment to match at any depth.",
        pattern.trim_end_matches('/'),
    )
}

#[cfg(test)]
mod tests;
