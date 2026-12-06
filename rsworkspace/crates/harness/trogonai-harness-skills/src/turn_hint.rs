//! A per-turn reminder naming the installed skills a request seems to be about.
//!
//! The catalog sits in the system prompt, and a model that believes it already
//! knows a familiar term ("Q1", "Net 30") answers from that belief instead of
//! loading the skill that defines the term differently. The same pointer placed
//! beside the request, inside the user turn, gets read. The hint names only the
//! skills whose name or description shares a word with the request, so a large
//! catalog does not ride along on every turn.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::WRITE_CANNOT_FAIL;
use crate::prompt_section::{ShownSkill, shown_skills};

mod constants;
use constants::{CLOSING, LEAD, MAX_HINTED_SKILLS, MIN_WORD_BYTES, STOP_WORDS};

/// The note to attach to a turn asking `request`, given the catalog section the
/// model was shown, or an empty string when no shown skill shares a word with
/// the request.
#[must_use]
pub fn turn_hint(catalog_section: &str, request: &str) -> String {
    let shown: Vec<ShownSkill<'_>> = shown_skills(catalog_section).collect();
    if shown.is_empty() {
        return String::new();
    }
    let asked = words(request);
    let mut matches: Vec<(usize, ShownSkill<'_>)> = shown
        .into_iter()
        .filter_map(|skill| {
            let mut offered = words(&skill.name);
            offered.extend(words(&skill.description));
            let overlap = offered.intersection(&asked).count();
            (overlap > 0).then_some((overlap, skill))
        })
        .collect();
    if matches.is_empty() {
        return String::new();
    }
    // Stable, so equally good matches keep the catalog's order.
    matches.sort_by_key(|(overlap, _)| std::cmp::Reverse(*overlap));
    matches.truncate(MAX_HINTED_SKILLS);

    let mut hint = String::from(LEAD);
    for (_, skill) in &matches {
        write!(hint, "\n- {}:", skill.name).expect(WRITE_CANNOT_FAIL);
        // A decoded description can hold line breaks, which would split the bullet.
        for word in skill.description.split_whitespace() {
            write!(hint, " {word}").expect(WRITE_CANNOT_FAIL);
        }
    }
    hint.push('\n');
    hint.push_str(CLOSING);
    hint
}

/// Lowercased words worth matching on, with a plural `s` dropped so
/// "invoices" meets "invoice".
fn words(text: &str) -> BTreeSet<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.len() >= MIN_WORD_BYTES)
        .map(str::to_lowercase)
        .filter_map(|word| {
            let stem = match word.strip_suffix('s') {
                Some(stem) if stem.len() >= MIN_WORD_BYTES => stem,
                _ => word.as_str(),
            };
            // Checked before and after the plural goes, so "uses" is as common as "use".
            if STOP_WORDS.contains(&word.as_str()) || STOP_WORDS.contains(&stem) {
                return None;
            }
            Some(stem.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests;
