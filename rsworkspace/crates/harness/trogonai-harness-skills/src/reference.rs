//! Which skills a prompt names on purpose.
//!
//! Two forms count. A sigil at the very start of the prompt, `$review` or
//! `/review`, and a verb followed by a name and the word `skill`, as in "please
//! use the release-notes skill". Mid-prompt `$` references count too, except
//! inside quotes, code spans, fenced blocks, `@` paths and negated phrases.

use trogonai_harness_text::picker_path::parse_at;

use crate::skill::Skill;

mod constants;
use constants::{REFERENCE_VERBS, SKILL_MARKER, TRIMMED_SPACE};

/// One skill a prompt names, or a name it named ambiguously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplicitSelection<'a> {
    /// Exactly one catalog entry answers.
    Skill(usize),
    /// Two roots define the name, so the prompt did not say which it meant.
    Ambiguous(&'a str),
}

/// Every explicit reference in a prompt, including ambiguous ones.
///
/// [`match_explicit_skill_indices`] drops ambiguous names; this keeps them so
/// an explicit load can report the refusal instead of guessing.
#[must_use]
pub fn collect_explicit_skill_selections<'a>(prompt: &str, skills: &'a [Skill]) -> Vec<ExplicitSelection<'a>> {
    let mut selections = Vec::new();
    let trimmed = prompt.trim_start_matches(TRIMMED_SPACE);
    let natural_end = natural_reference_end(prompt);
    let natural_reference = NaturalLanguageReference::parse(&prompt[..natural_end]);

    for (index, skill) in skills.iter().enumerate() {
        let name = skill.name().as_str();
        let matches = matches_sigil_skill_at(trimmed, 0, name, '/')
            || natural_reference
                .as_ref()
                .is_some_and(|reference| reference.matches_skill_name(name));
        if !matches {
            continue;
        }
        push_explicit_selection(&mut selections, duplicate_name_count(skills, name), index, name);
    }

    scan_mid_prompt_dollar_references(prompt, skills, &mut selections);
    selections
}

/// The catalog positions a prompt names, in the order they appear.
///
/// A name two roots both define is never matched: which of them was meant is
/// exactly what the prompt did not say.
#[must_use]
pub fn match_explicit_skill_indices(prompt: &str, skills: &[Skill]) -> Vec<usize> {
    collect_explicit_skill_selections(prompt, skills)
        .into_iter()
        .filter_map(|selection| match selection {
            ExplicitSelection::Skill(index) => Some(index),
            ExplicitSelection::Ambiguous(_) => None,
        })
        .collect()
}

fn natural_reference_end(prompt: &str) -> usize {
    let mut end = 0usize;
    while end < prompt.len() {
        if parse_at(prompt, end).is_some() || prompt.as_bytes()[end] == b'$' {
            break;
        }
        end += 1;
    }
    end
}

fn duplicate_name_count(skills: &[Skill], name: &str) -> usize {
    skills
        .iter()
        .filter(|skill| skill.name().as_str().eq_ignore_ascii_case(name))
        .count()
}

fn push_explicit_selection<'a>(
    selections: &mut Vec<ExplicitSelection<'a>>,
    duplicates: usize,
    index: usize,
    name: &'a str,
) {
    let selection = if duplicates == 1 {
        ExplicitSelection::Skill(index)
    } else {
        ExplicitSelection::Ambiguous(name)
    };
    if selections
        .iter()
        .any(|existing| explicit_selection_eq(existing, &selection))
    {
        return;
    }
    selections.push(selection);
}

fn explicit_selection_eq(left: &ExplicitSelection<'_>, right: &ExplicitSelection<'_>) -> bool {
    match (left, right) {
        (ExplicitSelection::Skill(a), ExplicitSelection::Skill(b)) => a == b,
        (ExplicitSelection::Ambiguous(a), ExplicitSelection::Ambiguous(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

struct CodeSpan {
    byte: u8,
    len: usize,
    fenced: bool,
}

fn scan_mid_prompt_dollar_references<'a>(
    prompt: &str,
    skills: &'a [Skill],
    selections: &mut Vec<ExplicitSelection<'a>>,
) {
    let bytes = prompt.as_bytes();
    let mut quote: Option<u8> = None;
    let mut code: Option<CodeSpan> = None;
    let mut index = 0usize;
    while index < prompt.len() {
        if !prompt.is_char_boundary(index) {
            index += 1;
            continue;
        }
        let byte = bytes[index];
        if let Some(active) = &code {
            if byte == active.byte {
                let end = skill_code_run_end(prompt, index);
                let closes = if active.fenced {
                    if end - index < active.len || !skill_fence_line_start(prompt, index) {
                        false
                    } else {
                        let rest = &prompt[end..];
                        let line_end = rest.find('\n').unwrap_or(rest.len());
                        rest[..line_end].trim_matches([' ', '\t', '\r']).is_empty()
                    }
                } else {
                    end - index == active.len
                };
                if closes {
                    code = None;
                }
                index = end.saturating_sub(1);
            }
            index += 1;
            continue;
        }
        if byte == b'\\' {
            if index + 1 < prompt.len() {
                index += 1;
            }
            index += 1;
            continue;
        }
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if let Some(path) = parse_at(prompt, index) {
            index = path.end.saturating_sub(1);
            index += 1;
            continue;
        }
        if byte == b'`' || byte == b'~' {
            let end = skill_code_run_end(prompt, index);
            let fenced = if end - index >= 3 && skill_fence_line_start(prompt, index) {
                let rest = &prompt[end..];
                let line_end = rest.find('\n').unwrap_or(rest.len());
                byte == b'~' || !rest[..line_end].contains('`')
            } else {
                false
            };
            if fenced || byte == b'`' {
                code = Some(CodeSpan {
                    byte,
                    len: end - index,
                    fenced,
                });
            }
            index = end.saturating_sub(1);
            index += 1;
            continue;
        }
        if byte == b'"' || (byte == b'\'' && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())) {
            quote = Some(byte);
            index += 1;
            continue;
        }
        if prompt[index..].starts_with('\u{201c}') || prompt[index..].starts_with('\u{2018}') {
            let close = if prompt[index..].starts_with('\u{201c}') {
                "\u{201d}"
            } else {
                "\u{2019}"
            };
            if let Some(next) = prompt[index + 3..].find(close) {
                index += 3 + next + close.len().saturating_sub(1);
            } else {
                break;
            }
            index += 1;
            continue;
        }
        if byte != b'$' || explicit_reference_negated(&prompt[..index]) {
            index += 1;
            continue;
        }

        let mut found: Option<usize> = None;
        let mut longest = 0usize;
        let mut ambiguous = false;
        for (skill_index, skill) in skills.iter().enumerate() {
            let name = skill.name().as_str();
            if !matches_sigil_skill_at(prompt, index, name, '$') || name.len() < longest {
                continue;
            }
            if name.len() > longest {
                found = Some(skill_index);
                longest = name.len();
                ambiguous = false;
            } else {
                ambiguous = true;
            }
        }
        if let Some(skill_index) = found {
            let name = skills[skill_index].name().as_str();
            let selection = if ambiguous {
                ExplicitSelection::Ambiguous(name)
            } else {
                ExplicitSelection::Skill(skill_index)
            };
            if !selections
                .iter()
                .any(|existing| explicit_selection_eq(existing, &selection))
            {
                selections.push(selection);
            }
            index += longest;
            continue;
        }
        index += 1;
    }
}

fn skill_code_run_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let marker = bytes[start];
    let mut end = start + 1;
    while end < bytes.len() && bytes[end] == marker {
        end += 1;
    }
    end
}

fn skill_fence_line_start(text: &str, index: usize) -> bool {
    let mut start = index;
    while start > 0 && index - start < 3 && text.as_bytes()[start - 1] == b' ' {
        start -= 1;
    }
    start == 0 || text.as_bytes()[start - 1] == b'\n'
}

fn explicit_reference_negated(before: &str) -> bool {
    const ENDINGS: &[&str] = &[
        "not",
        "don't",
        "without",
        "not use",
        "don't use",
        "not apply",
        "don't apply",
        "not invoke",
        "don't invoke",
        "not run",
        "don't run",
        "not activate",
        "don't activate",
        "not use the",
        "don't use the",
        "never",
        "never use",
        "never apply",
        "never invoke",
        "never run",
        "never activate",
        "never use the",
    ];
    let trimmed = before.trim_end_matches([' ', '\t', '\r', '\n', ',', ':']);
    for ending in ENDINGS {
        if trimmed.len() < ending.len() {
            continue;
        }
        let start = trimmed.len() - ending.len();
        if start > 0 && trimmed.as_bytes()[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        if trimmed
            .get(start..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(ending))
        {
            return true;
        }
    }
    false
}

/// Whether `text` at `index` begins with `sigil` followed by this exact name.
fn matches_sigil_skill_at(text: &str, index: usize, skill_name: &str, sigil: char) -> bool {
    let Some(rest) = text.get(index..) else {
        return false;
    };
    let Some(after_sigil) = rest.strip_prefix(sigil) else {
        return false;
    };
    let Some((head, tail)) = after_sigil.split_at_checked(skill_name.len()) else {
        return false;
    };
    if !head.eq_ignore_ascii_case(skill_name) {
        return false;
    }
    match tail.as_bytes().first() {
        None => true,
        Some(byte) => !is_skill_name_continuation(*byte),
    }
}

fn is_skill_name_continuation(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// A prompt that opens with a verb, normalized once for every skill to be
/// checked against.
struct NaturalLanguageReference {
    normalized_prompt: String,
    name_start: usize,
    article_name_start: Option<usize>,
}

impl NaturalLanguageReference {
    fn parse(prompt: &str) -> Option<Self> {
        let reference_start = reference_start(prompt)?;
        let normalized_prompt = normalize_reference_text(reference_start);
        let name_start = skill_name_start(&normalized_prompt)?;
        let article_name_start = normalized_prompt
            .get(name_start..)
            .filter(|rest| rest.starts_with("the "))
            .map(|_| name_start + "the ".len());
        Some(Self {
            normalized_prompt,
            name_start,
            article_name_start,
        })
    }

    fn name_starts(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(self.name_start).chain(self.article_name_start)
    }

    fn matches_skill_name(&self, skill_name: &str) -> bool {
        self.name_starts().any(|name_start| {
            let mut search_start = name_start;
            while let Some(relative) = self.normalized_prompt[search_start..].find(SKILL_MARKER) {
                let marker_start = search_start + relative;
                let reference_end = marker_start + SKILL_MARKER.len();
                let has_boundary = reference_end == self.normalized_prompt.len()
                    || self.normalized_prompt.as_bytes()[reference_end] == b' ';
                if has_boundary
                    && marker_start > name_start
                    && normalized_text_eq(skill_name, &self.normalized_prompt[name_start..marker_start])
                {
                    return true;
                }
                search_start = marker_start + 1;
            }
            false
        })
    }
}

fn skill_name_start(normalized_prompt: &str) -> Option<usize> {
    REFERENCE_VERBS.iter().find_map(|verb| {
        let rest = normalized_prompt.strip_prefix(verb)?;
        if !rest.starts_with(' ') {
            return None;
        }
        Some(verb.len() + 1)
    })
}

fn reference_start(prompt: &str) -> Option<&str> {
    let mut text = prompt.trim_start_matches(TRIMMED_SPACE);
    if let Some(rest) = strip_courtesy(text) {
        text = rest.trim_start_matches([' ', '\t', '\r', '\n', ',', ':']);
    }
    if text.is_empty() {
        return None;
    }
    if text.starts_with(['"', '\'', '`', '\u{201c}', '\u{2018}']) {
        return None;
    }
    Some(text)
}

fn strip_courtesy(text: &str) -> Option<&str> {
    const COURTESY: &str = "please";
    let (head, rest) = text.split_at_checked(COURTESY.len())?;
    if !head.eq_ignore_ascii_case(COURTESY) {
        return None;
    }
    match rest.as_bytes().first() {
        None => Some(rest),
        Some(byte) if !byte.is_ascii_alphanumeric() => Some(rest),
        Some(_) => None,
    }
}

fn normalized_text_eq(text: &str, normalized: &str) -> bool {
    let normalized = normalized.as_bytes();
    let mut normalized_index = 0usize;
    let mut pending_space = false;
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() {
            if pending_space && normalized_index > 0 {
                if normalized.get(normalized_index) != Some(&b' ') {
                    return false;
                }
                normalized_index += 1;
            }
            if normalized.get(normalized_index) != Some(&byte.to_ascii_lowercase()) {
                return false;
            }
            normalized_index += 1;
            pending_space = false;
        } else if normalized_index > 0 {
            pending_space = true;
        }
    }
    normalized_index == normalized.len()
}

fn normalize_reference_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_was_space = true;
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() {
            out.push(char::from(byte.to_ascii_lowercase()));
            previous_was_space = false;
        } else if !previous_was_space {
            out.push(' ');
            previous_was_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests;
