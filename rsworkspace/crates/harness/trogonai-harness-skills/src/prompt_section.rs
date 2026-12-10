//! The skill catalog as the model sees it, cut to fit the context window.
//!
//! Two limits apply, and both report themselves twice. In the section, so the
//! model knows the catalog it is reading is not the whole catalog; and in a
//! notice for the person, so they know which skill went missing and which flag
//! brings it back. A limit that silently drops a skill is indistinguishable from
//! a skill that was never installed.

use std::borrow::Cow;
use std::fmt::Write as _;

use trogonai_harness_config::context_limits::{Limits, Name, Resolved};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::{ModelScalar, decode_model_text};

use crate::contract::MAX_NAME_BYTES;
use crate::skill::Skill;

mod constants;
pub(crate) use constants::CATALOG_NOTICE_NAME_COUNT;
use constants::{
    DESCRIPTION_CLOSE, ENTRY_CLOSE, ENTRY_OPEN, FOOTER, HEADER, LIMIT_MARKER_OPEN, NAME_CLOSE, OMISSION_MARKER_OPEN,
};

/// The section, plus whatever the person has to be told about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptSection {
    /// The markup to splice into the system prompt. Empty when no skills exist.
    pub text: String,
    /// What a limit did to the catalog, addressed to the person, not the model.
    pub notice: Option<String>,
    /// How many skills the catalog budget left out of [`Self::text`]. They are
    /// installed but only reachable by searching for them.
    pub omitted_count: usize,
    /// What discovery could not read, addressed to the person.
    ///
    /// Filled by the discovery layer, which is the only layer that knows a
    /// candidate was skipped: a section built from an already-loaded catalog
    /// cannot tell whether anything failed to load.
    pub diagnostic_notice: Option<String>,
}

impl PromptSection {
    /// The same section, carrying what discovery could not read.
    #[must_use]
    pub fn with_diagnostic_notice(mut self, notice: String) -> Self {
        self.diagnostic_notice = Some(notice);
        self
    }
}

/// Builds the catalog section under `limits`.
///
/// Skills are kept in catalog order and dropped from the end, because the order
/// a person reads their own catalog in is the order they installed it, and a
/// limit that reordered the survivors would make the omission harder to spot
/// than the omission itself.
#[must_use]
pub fn build_prompt_section(skills: &[Skill], limits: &Limits) -> PromptSection {
    if skills.is_empty() {
        return PromptSection::default();
    }

    let description_limit = limits.get(Name::SkillDescriptionBytes);
    let entries: Vec<Entry> = skills
        .iter()
        .map(|skill| Entry::render(skill, description_limit))
        .collect();

    let catalog_limit = limits.get(Name::SkillCatalogBytes);
    let effective_limit = catalog_limit.effective_bytes();
    let observed_catalog_bytes =
        HEADER.len() + FOOTER.len() + entries.iter().map(|entry| entry.text.len()).sum::<usize>();

    let mut retained_count = skills.len();
    let mut marker: Option<String> = None;
    if observed_catalog_bytes > effective_limit {
        retained_count = 0;
        let mut retained_entry_bytes = 0usize;
        for candidate_count in 0..=entries.len() {
            let candidate_marker =
                omission_marker(entries.len() - candidate_count, observed_catalog_bytes, catalog_limit);
            if container_bytes(retained_entry_bytes, candidate_marker.len()) > effective_limit {
                break;
            }
            retained_count = candidate_count;
            if let Some(entry) = entries.get(candidate_count) {
                retained_entry_bytes += entry.text.len();
            }
        }
        marker = Some(omission_marker(
            entries.len() - retained_count,
            observed_catalog_bytes,
            catalog_limit,
        ));
    }

    let retained_entry_bytes: usize = entries[..retained_count].iter().map(|entry| entry.text.len()).sum();
    let mut text = String::new();
    match &marker {
        Some(marker) if container_bytes(retained_entry_bytes, marker.len()) > effective_limit => {
            // Not even the empty container fits, so the notice replaces it: the
            // model reading an unclosed `<available_skills>` is worse than the
            // model reading only why the catalog is absent.
            text.push_str(marker);
        }
        _ => {
            text.push_str(HEADER);
            for entry in &entries[..retained_count] {
                text.push_str(&entry.text);
            }
            if let Some(marker) = &marker {
                text.push_str(marker);
            }
            text.push_str(FOOTER);
        }
    }

    let notice = build_notice(
        skills,
        &entries,
        retained_count,
        description_limit,
        catalog_limit,
        observed_catalog_bytes,
    );

    PromptSection {
        text,
        notice,
        omitted_count: skills.len() - retained_count,
        diagnostic_notice: None,
    }
}

/// Whether a rendered section left skills out for size, so the model can only find them by
/// searching.
#[must_use]
pub fn omits_skills(section: &str) -> bool {
    section.contains(OMISSION_MARKER_OPEN)
}

/// A skill as a rendered section shows it, decoded back to plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownSkill<'a> {
    pub(crate) name: Cow<'a, str>,
    /// The description the model reads, without any cut marker.
    pub(crate) description: Cow<'a, str>,
}

/// The skills a section built by [`build_prompt_section`] shows, in order.
///
/// Read back from the text rather than carried beside it, so a caller holding
/// only the section can offer exactly the skills the model was shown.
pub(crate) fn shown_skills(section: &str) -> impl Iterator<Item = ShownSkill<'_>> {
    section.split(ENTRY_OPEN).skip(1).filter_map(|entry| {
        let (name, rest) = entry.split_once(NAME_CLOSE)?;
        let (description, _) = rest.split_once(DESCRIPTION_CLOSE)?;
        let description = description
            .split_once(LIMIT_MARKER_OPEN)
            .map_or(description, |(kept, _)| kept);
        Some(ShownSkill {
            name: decode_model_text(name),
            description: decode_model_text(description),
        })
    })
}

fn container_bytes(retained_entry_bytes: usize, marker_bytes: usize) -> usize {
    HEADER.len() + retained_entry_bytes + marker_bytes + FOOTER.len()
}

/// One skill's markup, and how long its description was before any cut.
struct Entry {
    text: String,
    description_observed_bytes: usize,
}

impl Entry {
    fn render(skill: &Skill, description_limit: Resolved) -> Self {
        let effective = description_limit.effective_bytes();
        let description = BoundedScalar::encode(skill.description(), effective);

        let mut text = String::new();
        text.push_str(ENTRY_OPEN);
        let _ = write!(text, "{}", ModelScalar::encode(skill.name().as_str()));
        text.push_str(NAME_CLOSE);
        text.push_str(&description.text);
        if description.was_cut() {
            let _ = write!(
                text,
                "{LIMIT_MARKER_OPEN} name=\"skill_description_bytes\" action=\"truncated\" observed_bytes=\"{}\" effective_bytes=\"{effective}\" source=\"{}\" override=\"--context-limit skill_description_bytes=BYTES|off\" />",
                description.observed_bytes,
                description_limit.source.label(),
            );
        }
        text.push_str(DESCRIPTION_CLOSE);
        let _ = write!(text, "{}", ModelScalar::encode(&skill.path().to_string_lossy()));
        text.push_str(ENTRY_CLOSE);

        Self {
            text,
            description_observed_bytes: description.observed_bytes,
        }
    }
}

fn omission_marker(omitted_count: usize, observed_bytes: usize, limit: Resolved) -> String {
    format!(
        "  {OMISSION_MARKER_OPEN} omitted_count=\"{omitted_count}\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{}\" source=\"{}\" override=\"--context-limit skill_catalog_bytes=BYTES|off\" />\n",
        limit.effective_bytes(),
        limit.source.label(),
    )
}

fn build_notice(
    skills: &[Skill],
    entries: &[Entry],
    retained_count: usize,
    description_limit: Resolved,
    catalog_limit: Resolved,
    observed_catalog_bytes: usize,
) -> Option<String> {
    let mut notice = String::new();
    let description_effective = description_limit.effective_bytes();
    for (skill, entry) in skills.iter().zip(entries).take(retained_count) {
        if entry.description_observed_bytes <= description_effective {
            continue;
        }
        notice.push_str("[context] skill description \"");
        notice.push_str(&bounded_skill_name(skill));
        let _ = writeln!(
            notice,
            "\" truncated: observed={} bytes effective={description_effective} bytes source={}; override with --context-limit skill_description_bytes=BYTES|off",
            entry.description_observed_bytes,
            description_limit.source.label(),
        );
    }

    let omitted = &skills[retained_count..];
    if !omitted.is_empty() {
        let shown_count = omitted.len().min(CATALOG_NOTICE_NAME_COUNT);
        let _ = write!(notice, "[context] skill catalog omitted {} entries (", omitted.len());
        for (relative_index, skill) in omitted[..shown_count].iter().enumerate() {
            if relative_index > 0 {
                notice.push_str(", ");
            }
            notice.push_str(&bounded_skill_name(skill));
        }
        if shown_count < omitted.len() {
            if shown_count > 0 {
                notice.push_str(", ");
            }
            let _ = write!(notice, "+{} more", omitted.len() - shown_count);
        }
        let _ = writeln!(
            notice,
            "): observed={observed_catalog_bytes} bytes effective={} bytes source={}; override with --context-limit skill_catalog_bytes=BYTES|off",
            catalog_limit.effective_bytes(),
            catalog_limit.source.label(),
        );
    }

    (!notice.is_empty()).then_some(notice)
}

/// A name is bounded even in a message meant for a person, because a name is
/// still workspace-controlled text and a notice is still a line in a terminal.
fn bounded_skill_name(skill: &Skill) -> String {
    let bounded = BoundedScalar::encode(skill.name().as_str(), MAX_NAME_BYTES);
    if bounded.was_cut() {
        return bounded.text + "...";
    }
    bounded.text
}

/// An encoded value cut to a byte budget, remembering how long it really was.
///
/// The budget applies to the encoded form, because that is what the model reads
/// and what a hostile description inflates. The cut lands on a character
/// boundary and never inside an entity: `&am` is text the value never contained,
/// and a lone `&` is the start of one the reader will wait for.
pub(crate) struct BoundedScalar {
    pub(crate) text: String,
    observed_bytes: usize,
    max_bytes: usize,
}

impl BoundedScalar {
    pub(crate) fn encode(value: &str, max_bytes: usize) -> Self {
        let encoded = ModelScalar::encode(value).into_string();
        let observed_bytes = encoded.len();
        let mut prefix = prefix_by_bytes(&encoded, max_bytes);
        if let Some(ampersand) = prefix.rfind('&')
            && !prefix[ampersand..].contains(';')
        {
            prefix = &prefix[..ampersand];
        }
        Self {
            text: prefix.to_owned(),
            observed_bytes,
            max_bytes,
        }
    }

    pub(crate) fn was_cut(&self) -> bool {
        self.observed_bytes > self.max_bytes
    }
}

#[cfg(test)]
mod tests;
