//! What `list_files` is asked and what it answers, apart from how the
//! directory is read.
//!
//! Kept free of the generated bindings so it is tested without a host.

use std::path::PathBuf;

use serde_json::Value;
use trogonai_harness_workspace::{ListedEntry, ListingOptions, WorkspaceRoot, render_scanned_listing};

use crate::constants;

/// One call, decoded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    requested: Option<String>,
}

impl Request {
    /// Decodes the arguments.
    ///
    /// Whether `path` was there is kept, not just what it held, because the
    /// two are different calls: an omitted path lists the workspace root,
    /// while a path the model sent is resolved even when it is blank and
    /// fails as the unusable path it is. A `path` that is not a string is a
    /// field the tool has a default for, as natively.
    pub(crate) fn decode(input_json: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(input_json).map_err(|error| error.to_string())?;
        let object = value
            .as_object()
            .ok_or_else(|| "list_files arguments must be an object".to_owned())?;
        Ok(Self {
            requested: object.get("path").and_then(Value::as_str).map(str::to_owned),
        })
    }

    /// The path as the model sent it, or `.` when it sent none.
    pub(crate) fn requested(&self) -> &str {
        self.requested.as_deref().unwrap_or(".")
    }

    /// The path to ask the host for, or the answer when there is none.
    ///
    /// Trims exactly the four ASCII space characters, as the native resolver
    /// does, and names the untrimmed request in the refusal because that is
    /// the text the model has to correct.
    pub(crate) fn target(&self) -> Result<String, String> {
        let requested = self.requested();
        let trimmed = requested.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
        if trimmed.is_empty() {
            return Err(unresolved(requested, "InvalidPath"));
        }
        Ok(trimmed.to_owned())
    }
}

/// The answer when the requested path names nothing that can be listed.
pub(crate) fn unresolved(requested: &str, error: &str) -> String {
    format!("Unable to resolve list root: {requested} ({error})")
}

/// The answer when the path was found but could not be read as a directory.
pub(crate) fn unopened(target: &str, error: &str) -> String {
    format!(
        "Unable to open list directory: {} ({error})",
        crate::shown::shown(target)
    )
}

/// The listing of `target`, rendered by the native tool's code.
#[expect(clippy::expect_used, reason = "LIST_SHOWN_ROOT is a non-empty absolute path")]
pub(crate) fn render(target: &str, entries: Vec<ListedEntry>, scan_limited: bool) -> String {
    let root = WorkspaceRoot::new(constants::LIST_SHOWN_ROOT).expect("the stand-in root is absolute");
    let shown = crate::shown::shown(target);
    // An absolute target is the canonical path of an approved directory
    // outside the workspace, headed as itself.
    let mut resolved = PathBuf::from(constants::LIST_SHOWN_ROOT);
    if shown.starts_with('/') {
        resolved = PathBuf::from(&shown);
    } else if shown != "." {
        resolved.push(&shown);
    }
    render_scanned_listing(&root, &resolved, entries, scan_limited, &ListingOptions::default())
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
