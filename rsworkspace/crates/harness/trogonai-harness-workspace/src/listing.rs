//! The shape of a directory listing the model reads.

use std::path::Path;

use crate::ignored::IGNORED_DIRECTORY_NAMES;
use crate::root::WorkspaceRoot;

mod constants;
pub use constants::{DEFAULT_MAX_LIST_ENTRIES, SCAN_LIMITED_NOTICE};
use constants::{EMPTY_MARKER, SCANNED_EMPTY_MARKER};

/// What a directory entry is, as far as a listing cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A directory, marked with a trailing `/`.
    Directory,
    /// A symbolic link, marked with a trailing `@`.
    SymLink,
    /// Anything else, marked with nothing.
    Other,
}

impl EntryKind {
    /// The mark that follows the name.
    #[must_use]
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Directory => "/",
            Self::SymLink => "@",
            Self::Other => "",
        }
    }
}

/// One entry as the host reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    /// The entry's own name, without any directory part.
    pub name: String,
    /// What kind of thing it is.
    pub kind: EntryKind,
}

impl ListedEntry {
    /// Builds an entry.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: EntryKind) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }
}

/// What a listing hides and how much of it it shows.
#[derive(Debug, Clone)]
pub struct ListingOptions {
    ignored: Vec<String>,
    max_entries: usize,
}

impl Default for ListingOptions {
    fn default() -> Self {
        Self {
            ignored: IGNORED_DIRECTORY_NAMES.iter().map(|name| (*name).to_owned()).collect(),
            max_entries: DEFAULT_MAX_LIST_ENTRIES,
        }
    }
}

impl ListingOptions {
    /// Whether an entry is one the listing hides.
    #[must_use]
    pub fn hides(&self, name: &str) -> bool {
        self.ignored.iter().any(|ignored| ignored == name)
    }

    /// How many entries the listing shows.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }
}

/// A directory the host could not finish reading.
///
/// The listing is discarded rather than returned short, because a partial
/// listing is indistinguishable from a complete one and the model would treat
/// the missing entries as absent files.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Unable to read list directory: {path} ({reason})")]
pub struct ListingFailedError {
    /// The directory being read.
    pub path: String,
    /// What the host called the failure.
    pub reason: String,
}

/// Renders a directory listing.
///
/// Entries arrive in the host's order and are shown in it. Hidden names are
/// dropped before the cap is counted, so a directory of a hundred visible files
/// next to a `.git` is not reported as truncated.
///
/// # Errors
///
/// Returns [`ListingFailedError`] as soon as the host does, discarding what was read
/// so far.
pub fn render_listing<E>(
    root: &WorkspaceRoot,
    resolved: &Path,
    entries: impl IntoIterator<Item = Result<ListedEntry, E>>,
    options: &ListingOptions,
) -> Result<String, ListingFailedError>
where
    E: std::fmt::Display,
{
    let (shown, truncated) = visible_entries(entries, options).map_err(|error| ListingFailedError {
        path: resolved.display().to_string(),
        reason: error.to_string(),
    })?;
    Ok(format_listing(root, resolved, &shown, truncated, options, EMPTY_MARKER))
}

/// Renders one directory level whose scan may have stopped short.
///
/// `scan_limited` says the host stopped reading before the directory's end.
/// The listing then says so first, because the entries after the cap are not
/// known to be absent. A limited scan that saw only hidden names says it found
/// nothing visible in what it read, rather than calling the directory empty.
#[must_use]
pub fn render_scanned_listing(
    root: &WorkspaceRoot,
    resolved: &Path,
    entries: Vec<ListedEntry>,
    scan_limited: bool,
    options: &ListingOptions,
) -> String {
    let visible = entries.iter().any(|entry| !options.hides(&entry.name));
    let Ok((shown, truncated)) = visible_entries(entries.into_iter().map(Ok::<_, std::convert::Infallible>), options);
    let empty_marker = if scan_limited && !visible {
        SCANNED_EMPTY_MARKER
    } else {
        EMPTY_MARKER
    };
    let body = format_listing(root, resolved, &shown, truncated, options, empty_marker);
    if !scan_limited {
        return body;
    }
    format!("{SCAN_LIMITED_NOTICE}\n{body}")
}

/// The entries a listing shows, and whether visible ones were left out by the cap.
fn visible_entries<E>(
    entries: impl IntoIterator<Item = Result<ListedEntry, E>>,
    options: &ListingOptions,
) -> Result<(Vec<ListedEntry>, bool), E> {
    let mut shown: Vec<ListedEntry> = Vec::new();
    for entry in entries {
        let entry = entry?;
        if options.hides(&entry.name) {
            continue;
        }
        if shown.len() >= options.max_entries {
            return Ok((shown, true));
        }
        shown.push(entry);
    }
    Ok((shown, false))
}

fn format_listing(
    root: &WorkspaceRoot,
    resolved: &Path,
    entries: &[ListedEntry],
    truncated: bool,
    options: &ListingOptions,
    empty_marker: &str,
) -> String {
    let relative = root.relativize(resolved);
    let heading = if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        relative.display().to_string()
    };

    let mut body = format!("{heading}:\n");
    for entry in entries {
        body.push_str("- ");
        body.push_str(&entry.name);
        body.push_str(entry.kind.suffix());
        body.push('\n');
    }
    if entries.is_empty() {
        body.push_str(empty_marker);
    } else if truncated {
        body.push_str(&format!(
            "... and more entries (showing first {})\n",
            options.max_entries
        ));
    }
    body
}

#[cfg(test)]
mod tests;
