//! What change to a file a tool declares every one of its calls to be.

/// The one file change a tool's calls make.
///
/// Declared by the tool, never read off its name. It is what lets a caller say
/// what a call changed without knowing the tool: which arguments name the
/// files, and what happened to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeKind {
    /// Replaces a file's content, taking `path` and `content`.
    Write,
    /// Replaces text within a file, taking `path` and the replacements.
    Edit,
    /// Brings the directory named by `path` into existence, with its missing
    /// parents, and changes nothing else.
    CreateDirectory,
    /// Removes the one file or empty directory named by `path`, and changes
    /// nothing else.
    Remove,
    /// Moves the entry named by `old_path` to `new_path`, creating the
    /// destination's missing parents, and changes nothing else.
    Rename,
    /// Copies the file named by `source` to `destination`, creating the
    /// destination's missing parents, and changes nothing else.
    Copy,
}

/// The paths a call to a file-changing tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedPaths<'a> {
    /// The one entry the call changes.
    One(&'a str),
    /// What the call reads from and where it puts it.
    Between {
        /// The entry moved or copied.
        from: &'a str,
        /// Where it lands.
        to: &'a str,
    },
}

impl FileChangeKind {
    /// Whether a call is staged as a content change and previewed before it is
    /// approved.
    ///
    /// A new directory has no content to preview, so its call is approved as a
    /// path and run directly.
    #[must_use]
    pub const fn stages_content(self) -> bool {
        match self {
            Self::Write | Self::Edit => true,
            Self::CreateDirectory | Self::Remove | Self::Rename | Self::Copy => false,
        }
    }

    /// The paths `arguments` name, in the tool's own argument names, or `None`
    /// when one is missing.
    #[must_use]
    pub fn paths(self, arguments: &serde_json::Value) -> Option<ChangedPaths<'_>> {
        let text = |field: &str| arguments.get(field).and_then(serde_json::Value::as_str);
        match self {
            Self::Write | Self::Edit | Self::CreateDirectory | Self::Remove => text("path").map(ChangedPaths::One),
            Self::Rename => Some(ChangedPaths::Between {
                from: text("old_path")?,
                to: text("new_path")?,
            }),
            Self::Copy => Some(ChangedPaths::Between {
                from: text("source")?,
                to: text("destination")?,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
