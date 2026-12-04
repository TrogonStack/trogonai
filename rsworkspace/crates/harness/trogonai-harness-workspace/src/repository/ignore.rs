//! Gitignore pattern lists and the exclusion decision they make together.

use super::wildmatch::{MatchFlags, wildmatch};

mod constants;
pub(crate) use constants::MAX_PATTERN_FILE_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pattern {
    /// Pattern bytes without a leading `!` or a trailing `/`; escapes kept.
    text: Vec<u8>,
    /// Length of the leading part free of glob characters, git's
    /// `nowildcardlen`.
    literal_len: usize,
    negative: bool,
    must_be_dir: bool,
    /// No slash in `text`: the pattern matches a basename at any depth.
    basename_only: bool,
}

/// The directory a pattern list belongs to, relative to the worktree root.
///
/// Empty for a root-level source such as `info/exclude`, otherwise the
/// directory followed by `/`, which is the form [`decide`] compares against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ListBase(String);

impl ListBase {
    pub(crate) fn root() -> Self {
        Self(String::new())
    }

    pub(crate) fn directory(rule_dir: &str) -> Self {
        if rule_dir.is_empty() {
            Self::root()
        } else {
            Self(format!("{rule_dir}/"))
        }
    }

    fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// The patterns one ignore file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PatternList {
    base: ListBase,
    patterns: Vec<Pattern>,
}

impl PatternList {
    pub(crate) fn parse_bounded(
        base: ListBase,
        contents: &[u8],
        budget: &mut crate::discovery_budget::RepositoryBudget,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Self, crate::discovery_error::DiscoveryError> {
        let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
        let mut patterns = Vec::new();
        for raw in contents.split(|&byte| byte == b'\n') {
            if cancel.is_cancelled() {
                return Err(crate::discovery_error::DiscoveryError::Cancelled);
            }
            let line = raw.strip_suffix(b"\r").unwrap_or(raw);
            let line = line.iter().position(|&byte| byte == 0).map_or(line, |nul| &line[..nul]);
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            budget.records(1)?;
            let line = trim_trailing_spaces(line);
            budget.names(line.len())?;
            if let Some(pattern) = parse_pattern(line) {
                patterns.push(pattern);
            }
        }
        Ok(Self { base, patterns })
    }

    #[cfg(test)]
    pub(crate) fn parse(base: ListBase, contents: &[u8]) -> Self {
        let mut budget =
            crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
        Self::parse_bounded(
            base,
            contents,
            &mut budget.repository,
            &trogonai_harness_host::CancelToken::new(),
        )
        .unwrap()
    }

    #[cfg(test)]
    fn texts(&self) -> Vec<&[u8]> {
        self.patterns.iter().map(|pattern| pattern.text.as_slice()).collect()
    }
}

fn trim_trailing_spaces(line: &[u8]) -> &[u8] {
    let mut last_space = None;
    let mut index = 0;
    while index < line.len() {
        match line[index] {
            b' ' => {
                if last_space.is_none() {
                    last_space = Some(index);
                }
            }
            b'\\' => {
                index += 1;
                if index >= line.len() {
                    return line;
                }
                last_space = None;
            }
            _ => last_space = None,
        }
        index += 1;
    }
    last_space.map_or(line, |cut| &line[..cut])
}

fn parse_pattern(line: &[u8]) -> Option<Pattern> {
    let (negative, text) = match line.strip_prefix(b"!") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (must_be_dir, text) = match text.strip_suffix(b"/") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if text.is_empty() {
        return None;
    }
    Some(Pattern {
        literal_len: text
            .iter()
            .position(|&byte| matches!(byte, b'*' | b'?' | b'[' | b'\\'))
            .unwrap_or(text.len()),
        negative,
        must_be_dir,
        basename_only: !text.contains(&b'/'),
        text: text.to_vec(),
    })
}

/// What the last matching pattern said about a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    None,
    Excluded,
    /// The last matching pattern was a negation.
    Included,
}

/// Whether letter case is ignored, git's `core.ignoreCase`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CaseFolding(pub(crate) bool);

/// The decision of the last pattern that matches `path`.
///
/// `path` is relative to the worktree root, with no leading or trailing slash.
/// `lists` run from lowest to highest precedence: the user's excludes file,
/// then `info/exclude`, then `.gitignore` files from the root down. A list
/// whose base does not contain `path` is skipped. This decides `path` alone; a
/// walk stops at excluded directories, as git does.
pub(crate) fn decide<'a>(
    lists: impl IntoIterator<Item = &'a PatternList>,
    path: &str,
    is_dir: bool,
    fold: CaseFolding,
) -> Decision {
    let path = path.as_bytes();
    let basename = path
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(path, |slash| &path[slash + 1..]);
    let mut result = Decision::None;
    for list in lists {
        let base = list.base.as_bytes();
        if !base.is_empty() && (path.len() <= base.len() || !eq_fold(&path[..base.len()], base, fold)) {
            continue;
        }
        for pattern in &list.patterns {
            if pattern.must_be_dir && !is_dir {
                continue;
            }
            let matched = if pattern.basename_only {
                match_basename(pattern, basename, fold)
            } else {
                match_pathname(pattern, path, base.len(), fold)
            };
            if matched {
                result = if pattern.negative {
                    Decision::Included
                } else {
                    Decision::Excluded
                };
            }
        }
    }
    result
}

/// Whether `path` is excluded, including through an excluded ancestor
/// directory, which git never looks inside.
pub(crate) fn is_path_excluded<'a, I>(lists: I, path: &str, is_dir: bool, fold: CaseFolding) -> bool
where
    I: IntoIterator<Item = &'a PatternList> + Clone,
{
    path.match_indices('/')
        .any(|(slash, _)| decide(lists.clone(), &path[..slash], true, fold) == Decision::Excluded)
        || decide(lists, path, is_dir, fold) == Decision::Excluded
}

fn match_basename(pattern: &Pattern, basename: &[u8], fold: CaseFolding) -> bool {
    if pattern.literal_len == pattern.text.len() {
        return eq_fold(&pattern.text, basename, fold);
    }
    wildmatch(&pattern.text, basename, MatchFlags::basename(fold.0))
}

/// Git's `match_pathname`, keeping its literal-prefix split: the literal head
/// is compared directly and only the remainder goes through wildmatch, so a
/// remainder that starts with `**` is treated as a leading `**`.
fn match_pathname(pattern: &Pattern, path: &[u8], base_len: usize, fold: CaseFolding) -> bool {
    let mut text = pattern.text.as_slice();
    let mut literal_len = pattern.literal_len;
    if text.first() == Some(&b'/') {
        text = &text[1..];
        literal_len = literal_len.saturating_sub(1);
    }
    let mut name = &path[base_len..];
    if literal_len > 0 {
        if literal_len > name.len() || !eq_fold(&text[..literal_len], &name[..literal_len], fold) {
            return false;
        }
        text = &text[literal_len..];
        name = &name[literal_len..];
        if text.is_empty() && name.is_empty() {
            return true;
        }
    }
    wildmatch(text, name, MatchFlags::pathname(fold.0))
}

fn eq_fold(left: &[u8], right: &[u8], fold: CaseFolding) -> bool {
    if fold.0 {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

#[cfg(test)]
mod tests;
