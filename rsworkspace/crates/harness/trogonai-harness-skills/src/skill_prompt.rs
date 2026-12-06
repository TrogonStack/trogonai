//! The skill catalog in the compact form the model reads during a turn.

use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use trogonai_harness_config::context_limits::{EMERGENCY_CEILING_BYTES, LimitSource, Limits, Name, Resolved};
use trogonai_harness_text::ModelScalar;
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_tooling::model_output::{model_projection_preserves_text, prepare_sanitized_output};

use crate::WRITE_CANNOT_FAIL;
use crate::contract::{MAX_NAME_BYTES, SkillLocations};
use crate::diagnostic::{SkillDiagnostic, SkillDiagnosticScope, diagnostic_summary};
use crate::prompt_section::CATALOG_NOTICE_NAME_COUNT;
use crate::skill::Skill;

mod constants;
use constants::{FOOTER, HEADER};

/// The compact catalog section, plus stable location handles for this snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPromptSection {
    /// The text spliced into the turn prompt.
    pub text: String,
    /// What a limit did to the catalog, for the person.
    pub notice: Option<String>,
    /// What discovery could not read, for the person.
    pub diagnostic_notice: Option<String>,
    /// Roots and namespace for `skill:` locations in this section.
    pub locations: SkillPromptLocations,
}

/// Everything [`SkillLocations::resolve`] needs from one rendered catalog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillPromptLocations {
    /// Changes whenever the catalog identity changes.
    pub namespace: u64,
    /// Root directories indexed in location strings.
    pub roots: Vec<PathBuf>,
}

impl SkillPromptLocations {
    /// Turns a `skill:` location from this section into a filesystem path.
    pub fn resolve(&self, location: &str) -> Result<PathBuf, crate::contract::SkillLocationError> {
        let root_refs: Vec<&Path> = self.roots.iter().map(PathBuf::as_path).collect();
        SkillLocations {
            namespace: self.namespace,
            roots: &root_refs,
        }
        .resolve(location)
    }
}

/// Builds the compact catalog section under `limits`.
///
/// Skills whose name or path cannot be represented safely to the model are
/// withheld and counted in the notice rather than partially shown.
#[must_use]
pub fn build_skill_prompt(
    skills: &[Skill],
    diagnostics: &[SkillDiagnostic],
    limits: &Limits,
    context_window: Option<u32>,
) -> SkillPromptSection {
    let visible: Vec<&Skill> = skills
        .iter()
        .filter(|skill| {
            model_projection_preserves_text(skill.name().as_str().as_bytes())
                && model_projection_preserves_text(skill.path().to_string_lossy().as_bytes())
        })
        .collect();

    let description_limit = limits.get(Name::SkillDescriptionBytes);
    let catalog_limit = limits.get(Name::SkillCatalogBytes);
    let namespace = catalog_namespace(&visible);
    let mut section = render_skill_prompt(&visible, description_limit, catalog_limit, context_window, namespace);

    if visible.len() < skills.len() {
        let withheld = skills.len() - visible.len();
        let prefix = section.notice.as_deref().unwrap_or("");
        section.notice = Some(format!(
            "{prefix}[context] {withheld} skill identities withheld because they cannot be safely represented to the model.\n"
        ));
    }

    attach_catalog_diagnostics(section, diagnostics)
}

/// Same as [`build_skill_prompt`] with no diagnostics and no context window.
#[must_use]
pub fn build_skills_system_prompt_section_with_limits(skills: &[Skill], limits: &Limits) -> SkillPromptSection {
    build_skill_prompt(skills, &[], limits, None)
}

fn attach_catalog_diagnostics(mut section: SkillPromptSection, diagnostics: &[SkillDiagnostic]) -> SkillPromptSection {
    if diagnostics.is_empty() {
        return section;
    }

    let mut skipped_candidates = 0usize;
    let mut incomplete_roots = 0usize;
    for diagnostic in diagnostics {
        match diagnostic.scope {
            SkillDiagnosticScope::Candidate => skipped_candidates += 1,
            SkillDiagnosticScope::Root => incomplete_roots += 1,
        }
    }
    let missing = if incomplete_roots > 0 { "unknown" } else { "0" };
    section.text = format!(
        "<skill_discovery_warning skipped_candidate_count=\"{skipped_candidates}\" \
         incomplete_root_count=\"{incomplete_roots}\" \
         missing_from_incomplete_roots=\"{missing}\" />\n{}",
        section.text
    );
    section.diagnostic_notice = diagnostic_summary(diagnostics, None);
    section
}

fn catalog_namespace(skills: &[&Skill]) -> u64 {
    let mut hash = Sha256::new();
    hash.update(b"trogonai-skill-locations");
    for skill in skills {
        for value in [skill.name().as_str(), skill.path().to_string_lossy().as_ref()] {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }
    }
    let digest = hash.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("8 byte digest prefix"))
}

struct SkillPromptBudget {
    limit: usize,
    characters: bool,
}

impl SkillPromptBudget {
    fn resolve(catalog_limit: Resolved, context_window: Option<u32>) -> Self {
        if catalog_limit.source != LimitSource::CompiledDefault {
            return Self {
                limit: catalog_limit.effective_bytes(),
                characters: false,
            };
        }
        if let Some(window) = context_window.filter(|window| *window > 0) {
            let limit = u64::from(window)
                .saturating_mul(2)
                .saturating_div(100)
                .max(1)
                .saturating_mul(4)
                .min(EMERGENCY_CEILING_BYTES as u64) as usize;
            return Self {
                limit,
                characters: false,
            };
        }
        Self {
            limit: 8000,
            characters: true,
        }
    }

    fn cost(&self, bytes: &str) -> usize {
        if self.characters {
            bytes.chars().count()
        } else {
            bytes.len()
        }
    }
}

struct SkillPromptEntry {
    prefix: String,
    description: String,
    suffix: String,
    root_count: usize,
    description_end: usize,
    description_limited: bool,
}

fn render_skill_prompt(
    skills: &[&Skill],
    description_limit: Resolved,
    catalog_limit: Resolved,
    context_window: Option<u32>,
    namespace: u64,
) -> SkillPromptSection {
    if skills.is_empty() {
        return SkillPromptSection {
            text: String::new(),
            notice: None,
            diagnostic_notice: None,
            locations: SkillPromptLocations {
                namespace,
                roots: Vec::new(),
            },
        };
    }

    let budget = SkillPromptBudget::resolve(catalog_limit, context_window);
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut root_lines: Vec<String> = Vec::new();
    let mut entries: Vec<SkillPromptEntry> = Vec::new();

    for skill in skills {
        let root = skill
            .path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| skill.path().to_path_buf());
        let root_index = if let Some(index) = roots.iter().position(|existing| existing == &root) {
            index
        } else {
            let index = roots.len();
            let mut line = format!("Root {index}: ");
            line.push_str(&ModelScalar::encode(&root.to_string_lossy()).into_string());
            line.push('\n');
            roots.push(root);
            root_lines.push(line);
            index
        };

        let mut prefix = String::from("- ");
        prefix.push_str(&ModelScalar::encode(skill.name().as_str()).into_string());
        prefix.push_str(": ");

        let safe_description = prepare_sanitized_output(skill.description());
        let (description, description_limited) = if description_limit.source == LimitSource::CompiledDefault {
            let end = skill_description_prefix(&safe_description, 1024);
            (
                ModelScalar::encode(&safe_description[..end]).into_string(),
                end < safe_description.len(),
            )
        } else {
            let effective = description_limit.effective_bytes();
            let bounded = bounded_encoded_scalar(&safe_description, effective);
            let limited = bounded.was_cut();
            (bounded.text, limited)
        };

        let leaf = skill
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let suffix = format!(
            " (location: skill:{namespace:016x}:{root_index}/{encoded})\n",
            encoded = uri_component_escape(&leaf)
        );

        entries.push(SkillPromptEntry {
            prefix,
            description,
            suffix,
            root_count: roots.len(),
            description_end: 0,
            description_limited,
        });
        let _ = root_index;
    }

    let base_cost = budget.cost(HEADER) + budget.cost(FOOTER);
    let mut minimum_cost = base_cost;
    for line in &root_lines {
        minimum_cost = minimum_cost.saturating_add(budget.cost(line));
    }
    for entry in &entries {
        minimum_cost = minimum_cost
            .saturating_add(budget.cost(&entry.prefix))
            .saturating_add(budget.cost(&entry.suffix));
    }

    let mut retained = entries.len();
    let mut retained_roots = roots.len();
    let mut marker_text = String::new();
    if minimum_cost > budget.limit {
        retained = 0;
        retained_roots = 0;
        minimum_cost = base_cost;
        let mut candidate_cost = base_cost;
        let mut candidate_roots = 0usize;
        for (index, entry) in entries.iter().enumerate() {
            for line in &root_lines[candidate_roots..entry.root_count] {
                candidate_cost = candidate_cost.saturating_add(budget.cost(line));
            }
            candidate_roots = entry.root_count;
            candidate_cost = candidate_cost
                .saturating_add(budget.cost(&entry.prefix))
                .saturating_add(budget.cost(&entry.suffix));
            marker_text = format!("Omitted skills: {}.\n", entries.len() - index - 1);
            if candidate_cost.saturating_add(budget.cost(&marker_text)) > budget.limit {
                break;
            }
            retained = index + 1;
            retained_roots = candidate_roots;
            minimum_cost = candidate_cost;
        }
        marker_text = format!("Omitted skills: {}.\n", entries.len() - retained);
        minimum_cost = minimum_cost.saturating_add(budget.cost(&marker_text));
    }

    let mut available = budget.limit.saturating_sub(minimum_cost);
    let mut output_bytes = HEADER.len() + FOOTER.len() + marker_text.len();
    for line in &root_lines[..retained_roots] {
        output_bytes = output_bytes.saturating_add(line.len());
    }
    for entry in &entries[..retained] {
        output_bytes = output_bytes
            .saturating_add(entry.prefix.len())
            .saturating_add(entry.suffix.len());
    }

    let mut progress = true;
    while progress && available > 0 {
        progress = false;
        for entry in &mut entries[..retained] {
            let rest = &entry.description[entry.description_end..];
            if rest.is_empty() {
                continue;
            }
            let length = encoded_scalar_length(rest);
            let slice = &rest[..length.min(rest.len())];
            let cost = budget.cost(slice);
            if cost > available || length > EMERGENCY_CEILING_BYTES.saturating_sub(output_bytes) {
                continue;
            }
            entry.description_end += length;
            available -= cost;
            output_bytes += length;
            progress = true;
        }
    }

    let mut text = String::new();
    if minimum_cost <= budget.limit && output_bytes <= EMERGENCY_CEILING_BYTES {
        text.push_str(HEADER);
        for line in &root_lines[..retained_roots] {
            text.push_str(line);
        }
        for entry in &entries[..retained] {
            text.push_str(&entry.prefix);
            text.push_str(&entry.description[..entry.description_end]);
            text.push_str(&entry.suffix);
        }
        text.push_str(&marker_text);
        text.push_str(FOOTER);
    } else {
        retained = 0;
        retained_roots = 0;
    }

    let mut description_shortened = 0usize;
    let mut catalog_shortened = 0usize;
    for entry in &entries[..retained] {
        if entry.description_limited {
            description_shortened += 1;
        }
        if entry.description_end < entry.description.len() {
            catalog_shortened += 1;
        }
    }

    let notice = build_notice(
        skills,
        &entries,
        retained,
        description_limit,
        catalog_limit,
        &budget,
        description_shortened,
        catalog_shortened,
    );

    SkillPromptSection {
        text,
        notice,
        diagnostic_notice: None,
        locations: SkillPromptLocations {
            namespace,
            roots: roots[..retained_roots].to_vec(),
        },
    }
}

struct BoundedEncodedScalar {
    text: String,
    observed_bytes: usize,
    max_bytes: usize,
}

impl BoundedEncodedScalar {
    fn was_cut(&self) -> bool {
        self.observed_bytes > self.max_bytes
    }
}

fn bounded_encoded_scalar(value: &str, max_bytes: usize) -> BoundedEncodedScalar {
    let encoded = ModelScalar::encode(value).into_string();
    let observed_bytes = encoded.len();
    let mut prefix = prefix_by_bytes(&encoded, max_bytes);
    if let Some(ampersand) = prefix.rfind('&')
        && !prefix[ampersand..].contains(';')
    {
        prefix = &prefix[..ampersand];
    }
    BoundedEncodedScalar {
        text: prefix.to_owned(),
        observed_bytes,
        max_bytes,
    }
}

fn skill_description_prefix(text: &str, max_characters: usize) -> usize {
    let mut offset = 0usize;
    let mut characters = 0usize;
    while offset < text.len() && characters < max_characters {
        let length = text[offset..].chars().next().map(char::len_utf8).unwrap_or(1);
        offset += length.min(text.len() - offset);
        characters += 1;
    }
    offset
}

fn encoded_scalar_length(text: &str) -> usize {
    let first = text.as_bytes()[0];
    if first == b'&'
        && let Some(end) = text.find(';')
    {
        return end + 1;
    }
    text.chars().next().map(char::len_utf8).unwrap_or(1).min(text.len())
}

fn uri_component_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            write!(out, "%{byte:02X}").expect(WRITE_CANNOT_FAIL);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_notice(
    skills: &[&Skill],
    _entries: &[SkillPromptEntry],
    retained: usize,
    description_limit: Resolved,
    catalog_limit: Resolved,
    budget: &SkillPromptBudget,
    description_shortened: usize,
    catalog_shortened: usize,
) -> Option<String> {
    let mut notice = String::new();
    if description_shortened > 0 {
        writeln!(
            notice,
            "[context] skill descriptions shortened: {description_shortened}; source={}",
            description_limit.source.label()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    if catalog_shortened > 0 {
        writeln!(
            notice,
            "[context] skill catalog shortened {catalog_shortened} descriptions: effective={} {} source={}",
            budget.limit,
            if budget.characters { "characters" } else { "bytes" },
            catalog_limit.source.label()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    let omitted = &skills[retained..];
    if !omitted.is_empty() {
        let shown = omitted.len().min(CATALOG_NOTICE_NAME_COUNT);
        write!(notice, "[context] skill catalog omitted {} entries (", omitted.len()).expect(WRITE_CANNOT_FAIL);
        for (relative_index, skill) in omitted[..shown].iter().enumerate() {
            if relative_index > 0 {
                notice.push_str(", ");
            }
            notice.push_str(&bounded_skill_name(skill));
        }
        if shown < omitted.len() {
            if shown > 0 {
                notice.push_str(", ");
            }
            write!(notice, "+{} more", omitted.len() - shown).expect(WRITE_CANNOT_FAIL);
        }
        writeln!(
            notice,
            "): effective={} {} source={}",
            budget.limit,
            if budget.characters { "characters" } else { "bytes" },
            catalog_limit.source.label()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    (!notice.is_empty()).then_some(notice)
}

fn bounded_skill_name(skill: &Skill) -> String {
    let bounded = bounded_encoded_scalar(skill.name().as_str(), MAX_NAME_BYTES);
    if bounded.was_cut() {
        return bounded.text + "...";
    }
    bounded.text
}

#[cfg(test)]
mod tests;
