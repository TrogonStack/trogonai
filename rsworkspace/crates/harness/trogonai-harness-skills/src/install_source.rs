//! Working out what a `/skills install` argument actually names.
//!
//! Nothing here touches the disk or the network. Whether the source resolves to
//! a directory that exists is a separate question, asked later by whoever can
//! answer it.

use std::path::Path;

/// Why an install argument could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InstallSourceError {
    /// Nothing was named to install from.
    #[error("no install source was given")]
    NoSource,
    /// A remote source uses an unencrypted HTTP URL.
    #[error("HTTP skill install URLs are not supported; use HTTPS")]
    InsecureUrl,
    /// The source names one skill and the command names another.
    ///
    /// Guessing which was meant would install the wrong thing quietly, so
    /// neither is taken.
    #[error("the install source and the command name different skills")]
    ConflictingFilter,
}

/// Where an install reads from, and which skill it wants out of there.
///
/// Both halves borrow from the argument they were read out of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct InstallSource<'input> {
    /// The repository, URL or directory to install from.
    pub source: &'input str,
    /// One skill out of that source, when one was named.
    pub filter: Option<&'input str>,
}

impl<'input> InstallSource<'input> {
    /// Reads an install argument, together with a skill named separately.
    ///
    /// A `--skill` given on the `/skills` line, one carried inside a pasted
    /// `npx` command, and one written into the source itself all mean the same
    /// thing when they agree, and are a mistake worth reporting when they do
    /// not.
    ///
    /// # Errors
    ///
    /// [`InstallSourceError::NoSource`] when the argument is blank,
    /// [`InstallSourceError::InsecureUrl`] for a plain HTTP URL, and
    /// [`InstallSourceError::ConflictingFilter`] when two of the three name
    /// different skills.
    pub fn parse(raw_source: &'input str, explicit_filter: Option<&'input str>) -> Result<Self, InstallSourceError> {
        let trimmed = raw_source.trim_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            return Err(InstallSourceError::NoSource);
        }

        let command = parse_npx_command(trimmed).unwrap_or(Self {
            source: trimmed,
            filter: None,
        });
        if command
            .source
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
        {
            return Err(InstallSourceError::InsecureUrl);
        }
        let inline = parse_inline(command.source);

        Ok(Self {
            source: inline.source,
            filter: merge_filters([command.filter, inline.filter, explicit_filter])?,
        })
    }

    /// The URL `git clone` should be handed for this source.
    ///
    /// Anything that already looks like a URL is passed through untouched; a
    /// bare `owner/repo` is taken to mean GitHub, which is where the shorthand
    /// comes from.
    #[must_use]
    pub fn clone_url(&self) -> String {
        if self.source.starts_with("http") || self.source.starts_with("git@") {
            return self.source.to_owned();
        }
        format!("https://github.com/{}.git", self.source)
    }

    /// The name to give the directory this source installs into.
    ///
    /// Used only when the installed `SKILL.md` does not name itself.
    #[must_use]
    pub fn repo_name(&self) -> &'input str {
        let name = match self.source.rfind('/') {
            Some(index) => &self.source[index + 1..],
            None => self.source,
        };
        name.strip_suffix(".git").unwrap_or(name)
    }
}

/// Whether a line is a pasted `npx skills add` invocation rather than a source.
///
/// Asked before the line is treated as one, so that pasting a README command
/// installs what the README meant instead of failing on `npx` as a repository
/// name.
#[must_use]
pub fn looks_like_install_command(input: &str) -> bool {
    is_npx_install_command(input.trim_matches([' ', '\t', '\r', '\n']))
}

fn is_npx_install_command(input: &str) -> bool {
    (input.starts_with("npx ") || input.starts_with("bunx ")) && input.contains("skills add")
}

/// The source and skill carried by a pasted `npx skills add ...` line.
///
/// Everything the wrapper needs and the install does not, the runner name, the
/// `skills add` words and any flag, is dropped; the first word left over is the
/// source.
fn parse_npx_command(input: &str) -> Option<InstallSource<'_>> {
    if !is_npx_install_command(input) {
        return None;
    }

    let mut source: Option<&str> = None;
    let mut filter: Option<&str> = None;

    let mut tokens = input.split([' ', '\t', '\r', '\n']).filter(|token| !token.is_empty());
    while let Some(token) = tokens.next() {
        if matches!(token, "npx" | "bunx" | "skills" | "add" | "-g" | "-y" | "--yes") {
            continue;
        }
        if token == "--skill" {
            filter = Some(tokens.next()?);
            continue;
        }
        if let Some(named) = token.strip_prefix("--skill=") {
            filter = Some(named);
            continue;
        }
        if token.starts_with('-') {
            continue;
        }
        source.get_or_insert(token);
    }

    source.map(|source| InstallSource { source, filter })
}

/// A skill named inside the source itself, rather than beside it.
fn parse_inline(input: &str) -> InstallSource<'_> {
    parse_skills_sh_link(input)
        .or_else(|| parse_repo_at_skill(input))
        .unwrap_or(InstallSource {
            source: input,
            filter: None,
        })
}

/// A `skills.sh/owner/repo/skill` link, which names the skill in its path.
fn parse_skills_sh_link(input: &str) -> Option<InstallSource<'_>> {
    const MARKER: &str = "skills.sh/";

    let rest = &input[input.find(MARKER)? + MARKER.len()..];
    let mut segments = path_segments(rest);
    let (owner_start, _) = segments.next()?;
    let (repo_start, repo) = segments.next()?;

    Some(InstallSource {
        source: &rest[owner_start..repo_start + repo.len()],
        filter: segments.next().map(|(_, skill)| skill),
    })
}

/// Every non-empty `/`-separated segment, with where each one starts.
fn path_segments(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    text.split('/').filter_map(move |segment| {
        let start = offset;
        offset += segment.len() + 1;
        (!segment.is_empty()).then_some((start, segment))
    })
}

/// An `owner/repo@skill` source, which names the skill after an `@`.
///
/// Only shorthand sources are read this way. A URL or a path may hold an `@`
/// of its own, and splitting one would name a skill nobody asked for.
fn parse_repo_at_skill(input: &str) -> Option<InstallSource<'_>> {
    if !is_repo_shorthand(input) {
        return None;
    }
    let at = input.rfind('@')?;
    Some(InstallSource {
        source: &input[..at],
        filter: Some(&input[at + 1..]),
    })
}

fn is_repo_shorthand(input: &str) -> bool {
    if input.starts_with("http://") || input.starts_with("https://") || input.starts_with("git@") {
        return false;
    }
    if Path::new(input).is_absolute() {
        return false;
    }
    if input.starts_with("./") || input.starts_with("../") || input.starts_with("~/") {
        return false;
    }

    let Some(at) = input.rfind('@') else {
        return false;
    };
    let Some(slash) = input[..at].rfind('/') else {
        return false;
    };
    slash > 0 && at + 1 < input.len()
}

/// The one skill every place that named one agreed on.
fn merge_filters(filters: [Option<&str>; 3]) -> Result<Option<&str>, InstallSourceError> {
    let mut merged: Option<&str> = None;
    for filter in filters.into_iter().flatten() {
        if filter.is_empty() {
            continue;
        }
        match merged {
            None => merged = Some(filter),
            Some(agreed) if agreed == filter => {}
            Some(_) => return Err(InstallSourceError::ConflictingFilter),
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests;
