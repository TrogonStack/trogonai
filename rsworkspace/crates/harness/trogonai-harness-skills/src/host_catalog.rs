//! Explicit, immutable, bounded host-supplied skill catalogs.
//!
//! Shared across direct SDK profiles and the Wasmtime host embed adapter so
//! validation, size bounds, `<available_skills>` rendering, and multibyte-safe
//! chunked reads have a single source of truth without ambient filesystem,
//! home, workspace, or credential access.

mod constants;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use trogonai_harness_types::skill_use::SkillUse;

pub use constants::SKILL_TOOL_DESCRIPTION;
use constants::{
    CATALOG_FOOTER, CATALOG_HEADER, CEILING_MAX_CATALOG_BYTES, CEILING_MAX_CHUNK_BYTES, CEILING_MAX_FILE_BYTES,
    CEILING_MAX_RESOURCES_PER_SKILL, CEILING_MAX_SKILLS, CEILING_MAX_TOTAL_BYTES, DEFAULT_MAX_CATALOG_BYTES,
    DEFAULT_MAX_CHUNK_BYTES, DEFAULT_MAX_DESCRIPTION_BYTES, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_RESOURCES_PER_SKILL,
    DEFAULT_MAX_SKILLS, DEFAULT_MAX_TOTAL_BYTES, LOCATION_PREFIX, MAX_NAME_BYTES, MAX_RESOURCE_PATH_BYTES,
    PRIMARY_RESOURCE,
};

/// Why a host-supplied skill or catalog was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillError {
    /// A skill name is empty, oversized, carries control bytes, or names a path.
    #[error("invalid host skill name")]
    InvalidName,
    /// A skill description carries control bytes or exceeds the description bound.
    #[error("invalid host skill description")]
    InvalidDescription,
    /// A skill resource path is empty, absolute, traverses parents, or is malformed.
    #[error("invalid host skill resource path")]
    InvalidResourcePath,
    /// Two skills in one catalog share the same name.
    #[error("duplicate host skill name: {0}")]
    DuplicateSkill(String),
    /// Two resources in one skill normalize to the same relative path.
    #[error("duplicate host skill resource path: {0}")]
    DuplicateResource(String),
    /// One of the explicit catalog bounds is zero or exceeds its safety ceiling.
    #[error("invalid host skill limit: {0}")]
    InvalidLimits(&'static str),
    /// The catalog contains more skills than its limit allows.
    #[error("host skill count {count} exceeds limit {max}")]
    SkillLimitExceeded {
        /// Number of supplied skills.
        count: usize,
        /// Configured maximum skills.
        max: usize,
    },
    /// One skill carries more resources than its limit allows.
    #[error("host skill \"{skill}\" resource count {count} exceeds limit {max}")]
    ResourceLimitExceeded {
        /// Skill name.
        skill: String,
        /// Number of supplied resources.
        count: usize,
        /// Configured maximum resources per skill.
        max: usize,
    },
    /// A skill body or resource exceeds the per-file byte limit.
    #[error("host skill \"{skill}\" resource \"{resource}\" size {bytes} exceeds limit {max}")]
    FileTooLarge {
        /// Skill name.
        skill: String,
        /// Resource name (`SKILL.md` or relative path).
        resource: String,
        /// Observed byte length.
        bytes: usize,
        /// Configured per-file byte limit.
        max: usize,
    },
    /// Total retained skill bytes exceed the catalog memory limit.
    #[error("host skill catalog total size {bytes} exceeds limit {max}")]
    TotalSizeExceeded {
        /// Observed total byte length.
        bytes: usize,
        /// Configured total byte limit.
        max: usize,
    },
}

/// Finite bounds enforced when admitting and serving host-supplied skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillLimits {
    /// Maximum number of skills admitted into one catalog.
    pub max_skills: usize,
    /// Maximum bytes in the rendered `<available_skills>` prompt section.
    pub max_catalog_bytes: usize,
    /// Maximum UTF-8 bytes in one skill description.
    pub max_description_bytes: usize,
    /// Maximum UTF-8 bytes in one skill body or resource file.
    pub max_file_bytes: usize,
    /// Maximum UTF-8 bytes returned in one `skill` tool chunk.
    pub max_chunk_bytes: usize,
    /// Maximum number of attached relative resources per skill.
    pub max_resources_per_skill: usize,
    /// Maximum total retained bytes across all skills and resources in a catalog.
    pub max_total_bytes: usize,
}

impl Default for SkillLimits {
    fn default() -> Self {
        Self {
            max_skills: DEFAULT_MAX_SKILLS,
            max_catalog_bytes: DEFAULT_MAX_CATALOG_BYTES,
            max_description_bytes: DEFAULT_MAX_DESCRIPTION_BYTES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            max_resources_per_skill: DEFAULT_MAX_RESOURCES_PER_SKILL,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
        }
    }
}

impl SkillLimits {
    /// Checks that every bound is non-zero and within its hard safety ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`SkillError::InvalidLimits`] naming the invalid field.
    pub fn validate(&self) -> Result<(), SkillError> {
        if self.max_skills == 0 || self.max_skills > CEILING_MAX_SKILLS {
            return Err(SkillError::InvalidLimits("max_skills"));
        }
        if self.max_catalog_bytes == 0 || self.max_catalog_bytes > CEILING_MAX_CATALOG_BYTES {
            return Err(SkillError::InvalidLimits("max_catalog_bytes"));
        }
        if self.max_description_bytes == 0 || self.max_description_bytes > DEFAULT_MAX_DESCRIPTION_BYTES {
            return Err(SkillError::InvalidLimits("max_description_bytes"));
        }
        if self.max_file_bytes == 0 || self.max_file_bytes > CEILING_MAX_FILE_BYTES {
            return Err(SkillError::InvalidLimits("max_file_bytes"));
        }
        if self.max_chunk_bytes == 0 || self.max_chunk_bytes > CEILING_MAX_CHUNK_BYTES {
            return Err(SkillError::InvalidLimits("max_chunk_bytes"));
        }
        if self.max_resources_per_skill > CEILING_MAX_RESOURCES_PER_SKILL {
            return Err(SkillError::InvalidLimits("max_resources_per_skill"));
        }
        if self.max_total_bytes == 0 || self.max_total_bytes > CEILING_MAX_TOTAL_BYTES {
            return Err(SkillError::InvalidLimits("max_total_bytes"));
        }
        Ok(())
    }
}

/// One validated host-supplied skill and its bounded relative text resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSkill {
    name: String,
    description: String,
    body: String,
    resources: BTreeMap<String, String>,
}

impl HostSkill {
    /// Validates a host-supplied skill without touching any filesystem.
    ///
    /// # Errors
    ///
    /// Returns [`SkillError::InvalidName`] or [`SkillError::InvalidDescription`]
    /// when metadata violates the skill contract.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<Self, SkillError> {
        let name = name.into();
        validate_skill_name(&name)?;
        let description = description.into();
        validate_description(&description, DEFAULT_MAX_DESCRIPTION_BYTES)?;
        Ok(Self {
            name,
            description,
            body: body.into(),
            resources: BTreeMap::new(),
        })
    }

    /// Attaches one validated relative UTF-8 resource file to this skill.
    ///
    /// # Errors
    ///
    /// Returns [`SkillError::InvalidResourcePath`] for malformed or traversal
    /// paths, or [`SkillError::DuplicateResource`] when the path already exists.
    pub fn with_resource(mut self, path: impl Into<String>, content: impl Into<String>) -> Result<Self, SkillError> {
        let normalized = normalize_resource_path(&path.into())?;
        if normalized == PRIMARY_RESOURCE {
            return Err(SkillError::InvalidResourcePath);
        }
        if self.resources.contains_key(&normalized) {
            return Err(SkillError::DuplicateResource(normalized));
        }
        self.resources.insert(normalized, content.into());
        Ok(self)
    }

    /// The advertised skill name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The advertised skill description.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The logical host location advertised for this skill.
    #[must_use]
    pub fn location(&self) -> String {
        format!("{LOCATION_PREFIX}{}", self.name)
    }

    /// The skill's `SKILL.md` body text.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }

    /// The skill's attached relative text resources, keyed by normalized path.
    #[must_use]
    pub fn resources(&self) -> &BTreeMap<String, String> {
        &self.resources
    }
}

/// One typed read request against a [`SkillCatalog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostSkillReadRequest<'a> {
    /// Advertised skill name, when supplied.
    pub name: Option<&'a str>,
    /// Logical advertised location (`host-skill:<name>`), when supplied.
    pub location: Option<&'a str>,
    /// Relative resource path inside the skill, defaulting to `SKILL.md`.
    pub resource: Option<&'a str>,
    /// UTF-8 byte offset within the resource to read from.
    pub offset: usize,
}

/// One bounded chunk returned by [`SkillCatalog::read`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSkillRead {
    /// Matched skill name.
    pub skill_name: String,
    /// Normalized resource name (`SKILL.md` or relative path).
    pub resource: String,
    /// Rendered `<skill_content ...>` payload for the model.
    pub content: String,
    /// Next UTF-8 byte offset after this chunk.
    pub next_offset: usize,
    /// Whether this chunk returned the entire resource from offset 0.
    pub complete: bool,
    /// Telemetry skill-use identity for this read.
    pub skill_use: SkillUse,
}

/// Why [`SkillCatalog::read`] refused a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostSkillReadError {
    /// The requested skill, location, or resource was not found or mismatched.
    #[error("{0}")]
    NotFound(String),
    /// The requested resource path was malformed or attempted traversal.
    #[error("skill failed: invalid skill resource path")]
    InvalidResourcePath,
    /// The request omitted both name and location or supplied invalid inputs.
    #[error("{0}")]
    InvalidRequest(String),
    /// The requested offset was out of range or not on a UTF-8 character boundary.
    #[error("skill offset must be at a valid UTF-8 boundary within the selected resource")]
    InvalidOffset,
    /// The configured chunk budget could not fit even one UTF-8 scalar at the requested offset.
    #[error("{0}")]
    LimitExceeded(String),
}

#[derive(Debug, PartialEq, Eq)]
struct CatalogInner {
    skills: Vec<HostSkill>,
    limits: SkillLimits,
}

/// An immutable, bounded catalog of host-supplied skills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCatalog {
    inner: Arc<CatalogInner>,
}

impl SkillCatalog {
    /// Validates and seals `skills` under [`SkillLimits::default`].
    ///
    /// # Errors
    ///
    /// Returns [`SkillError`] when any skill or catalog bound is violated.
    pub fn new(skills: impl IntoIterator<Item = HostSkill>) -> Result<Self, SkillError> {
        Self::with_limits(skills, SkillLimits::default())
    }

    /// Validates and seals `skills` under explicit finite `limits`.
    ///
    /// # Errors
    ///
    /// Returns [`SkillError`] when limits are invalid, names collide, or any
    /// size or count ceiling is exceeded.
    pub fn with_limits(skills: impl IntoIterator<Item = HostSkill>, limits: SkillLimits) -> Result<Self, SkillError> {
        limits.validate()?;
        let mut admitted = Vec::new();
        let mut seen = BTreeSet::new();
        let mut total_bytes = 0usize;

        for skill in skills {
            validate_skill_name(&skill.name)?;
            validate_description(&skill.description, limits.max_description_bytes)?;
            if !seen.insert(skill.name.clone()) {
                return Err(SkillError::DuplicateSkill(skill.name));
            }
            if admitted.len() >= limits.max_skills {
                return Err(SkillError::SkillLimitExceeded {
                    count: admitted.len() + 1,
                    max: limits.max_skills,
                });
            }
            if skill.body.len() > limits.max_file_bytes {
                return Err(SkillError::FileTooLarge {
                    skill: skill.name,
                    resource: PRIMARY_RESOURCE.to_owned(),
                    bytes: skill.body.len(),
                    max: limits.max_file_bytes,
                });
            }
            if skill.resources.len() > limits.max_resources_per_skill {
                return Err(SkillError::ResourceLimitExceeded {
                    skill: skill.name,
                    count: skill.resources.len(),
                    max: limits.max_resources_per_skill,
                });
            }
            total_bytes = total_bytes
                .saturating_add(skill.name.len())
                .saturating_add(skill.description.len())
                .saturating_add(skill.body.len());
            if total_bytes > limits.max_total_bytes {
                return Err(SkillError::TotalSizeExceeded {
                    bytes: total_bytes,
                    max: limits.max_total_bytes,
                });
            }
            for (resource, content) in &skill.resources {
                if content.len() > limits.max_file_bytes {
                    return Err(SkillError::FileTooLarge {
                        skill: skill.name,
                        resource: resource.clone(),
                        bytes: content.len(),
                        max: limits.max_file_bytes,
                    });
                }
                total_bytes = total_bytes.saturating_add(resource.len()).saturating_add(content.len());
                if total_bytes > limits.max_total_bytes {
                    return Err(SkillError::TotalSizeExceeded {
                        bytes: total_bytes,
                        max: limits.max_total_bytes,
                    });
                }
            }
            admitted.push(skill);
        }

        Ok(Self {
            inner: Arc::new(CatalogInner {
                skills: admitted,
                limits,
            }),
        })
    }

    /// The finite limits enforced by this catalog.
    #[must_use]
    pub fn limits(&self) -> SkillLimits {
        self.inner.limits
    }

    /// Number of skills in this catalog.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.skills.len()
    }

    /// Whether this catalog holds no skills.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.skills.is_empty()
    }

    /// Advertised skill names, in caller order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.inner.skills.iter().map(HostSkill::name)
    }

    /// Looks up one skill by exact advertised name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&HostSkill> {
        self.inner.skills.iter().find(|skill| skill.name == name)
    }

    /// Looks up one skill by logical advertised location (`host-skill:<name>`).
    #[must_use]
    pub fn get_by_location(&self, location: &str) -> Option<&HostSkill> {
        let name = location.strip_prefix(LOCATION_PREFIX)?;
        self.get(name)
    }

    /// Renders the bounded `<available_skills>` section for the system prompt.
    #[must_use]
    pub fn prompt_section(&self) -> String {
        if self.inner.skills.is_empty() {
            return String::new();
        }
        let max_bytes = self.inner.limits.max_catalog_bytes;
        let entries: Vec<String> = self
            .inner
            .skills
            .iter()
            .map(|skill| render_catalog_entry(skill, self.inner.limits.max_description_bytes))
            .collect();
        let observed_bytes: usize =
            CATALOG_HEADER.len() + CATALOG_FOOTER.len() + entries.iter().map(String::len).sum::<usize>();

        if observed_bytes <= max_bytes {
            let mut text = String::with_capacity(observed_bytes);
            text.push_str(CATALOG_HEADER);
            for entry in &entries {
                text.push_str(entry);
            }
            text.push_str(CATALOG_FOOTER);
            return text;
        }

        let mut retained = 0;
        let mut retained_bytes = 0;
        let mut marker = omission_marker(entries.len(), observed_bytes, max_bytes);
        for entry in &entries {
            let next_marker = omission_marker(entries.len() - retained - 1, observed_bytes, max_bytes);
            let total = CATALOG_HEADER.len() + retained_bytes + entry.len() + next_marker.len() + CATALOG_FOOTER.len();
            if total > max_bytes {
                break;
            }
            retained += 1;
            retained_bytes += entry.len();
            marker = next_marker;
        }
        if marker.len() > max_bytes {
            return String::new();
        }
        if CATALOG_HEADER.len() + retained_bytes + marker.len() + CATALOG_FOOTER.len() > max_bytes {
            return marker;
        }
        let mut text = String::new();
        text.push_str(CATALOG_HEADER);
        for entry in &entries[..retained] {
            text.push_str(entry);
        }
        text.push_str(&marker);
        text.push_str(CATALOG_FOOTER);
        text
    }

    /// Reads one bounded, multibyte-safe chunk from an admitted skill or resource.
    ///
    /// Performs no filesystem, environment, credential, or network access.
    ///
    /// # Errors
    ///
    /// Returns [`HostSkillReadError`] when the skill or resource is missing,
    /// mismatched, malformed, out of bounds, or cannot advance by at least one
    /// UTF-8 scalar within `max_chunk_bytes`.
    pub fn read(&self, request: HostSkillReadRequest<'_>) -> Result<HostSkillRead, HostSkillReadError> {
        let skill = self.resolve_skill(request.name, request.location)?;
        let (resource_name, text, skill_use) = match request.resource {
            None | Some("") | Some(PRIMARY_RESOURCE) => (
                PRIMARY_RESOURCE.to_owned(),
                skill.body(),
                SkillUse::loaded(skill.name()),
            ),
            Some(raw) => {
                let normalized = normalize_resource_path(raw).map_err(|_| HostSkillReadError::InvalidResourcePath)?;
                let Some(content) = skill.resources().get(&normalized) else {
                    return Err(HostSkillReadError::NotFound(format!(
                        "skill resource \"{normalized}\" was not found in skill \"{}\"",
                        skill.name()
                    )));
                };
                (
                    normalized.clone(),
                    content.as_str(),
                    SkillUse::reading(skill.name(), normalized),
                )
            }
        };

        if request.offset > text.len() || !text.is_char_boundary(request.offset) {
            return Err(HostSkillReadError::InvalidOffset);
        }

        let remaining = &text[request.offset..];
        let chunk_limit = self.inner.limits.max_chunk_bytes;
        let chunk = line_safe_prefix(remaining, chunk_limit);
        if !remaining.is_empty() && chunk.is_empty() {
            return Err(HostSkillReadError::LimitExceeded(format!(
                "skill chunk budget ({chunk_limit} bytes) cannot fit the next UTF-8 character of \"{resource_name}\""
            )));
        }
        let next_offset = request.offset + chunk.len();
        let complete = request.offset == 0 && next_offset == text.len();

        let mut output = String::new();
        if complete {
            let _ = write!(
                output,
                "<skill_content name=\"{}\" location=\"{}\" resource=\"{}\" offset=\"0\" next_offset=\"{next_offset}\" complete=\"true\">\n{chunk}",
                xml_escape(skill.name()),
                xml_escape(&skill.location()),
                xml_escape(&resource_name),
            );
        } else {
            let _ = write!(
                output,
                "<skill_content name=\"{}\" location=\"{}\" resource=\"{}\" offset=\"{}\" next_offset=\"{next_offset}\">\n{chunk}",
                xml_escape(skill.name()),
                xml_escape(&skill.location()),
                xml_escape(&resource_name),
                request.offset,
            );
        }
        if resource_name == PRIMARY_RESOURCE && request.offset == 0 && !skill.resources().is_empty() {
            output.push_str("\n<skill_files>");
            for path in skill.resources().keys() {
                let _ = write!(output, "\n  <file>{}</file>", xml_escape(path));
            }
            output.push_str("\n</skill_files>");
        }
        if next_offset < text.len() {
            let _ = write!(
                output,
                "\n<context_limit name=\"skill_chunk_bytes\" action=\"truncated\" observed_bytes=\"{}\" effective_bytes=\"{chunk_limit}\" next_offset=\"{next_offset}\" />",
                remaining.len(),
            );
        }
        output.push_str("\n</skill_content>");

        Ok(HostSkillRead {
            skill_name: skill.name().to_owned(),
            resource: resource_name,
            content: output,
            next_offset,
            complete,
            skill_use,
        })
    }

    fn resolve_skill(&self, name: Option<&str>, location: Option<&str>) -> Result<&HostSkill, HostSkillReadError> {
        match (name, location) {
            (Some(name), Some(location)) => {
                let Some(skill) = self.get_by_location(location) else {
                    return Err(HostSkillReadError::NotFound(format!(
                        "skill \"{name}\" at advertised location \"{location}\" was not found"
                    )));
                };
                if skill.name() != name {
                    return Err(HostSkillReadError::NotFound(format!(
                        "skill location \"{location}\" does not match requested name \"{name}\""
                    )));
                }
                Ok(skill)
            }
            (Some(name), None) => self.get(name).ok_or_else(|| {
                HostSkillReadError::NotFound(format!("skill \"{name}\" was not found in host-supplied skills"))
            }),
            (None, Some(location)) => self.get_by_location(location).ok_or_else(|| {
                HostSkillReadError::NotFound(format!("skill at advertised location \"{location}\" was not found"))
            }),
            (None, None) => Err(HostSkillReadError::InvalidRequest(
                "skill requires an advertised name or location".to_owned(),
            )),
        }
    }
}

fn validate_skill_name(name: &str) -> Result<(), SkillError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(SkillError::InvalidName);
    }
    if name == "." || name == ".." {
        return Err(SkillError::InvalidName);
    }
    if name
        .bytes()
        .any(|byte| byte < 0x20 || byte == 0x7f || matches!(byte, b'/' | b'\\'))
    {
        return Err(SkillError::InvalidName);
    }
    Ok(())
}

fn validate_description(description: &str, max_bytes: usize) -> Result<(), SkillError> {
    if description.len() > max_bytes {
        return Err(SkillError::InvalidDescription);
    }
    if description.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(SkillError::InvalidDescription);
    }
    Ok(())
}

fn normalize_resource_path(raw: &str) -> Result<String, SkillError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESOURCE_PATH_BYTES {
        return Err(SkillError::InvalidResourcePath);
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.ends_with('/') || trimmed.ends_with('\\') {
        return Err(SkillError::InvalidResourcePath);
    }
    if trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7f || byte == b'\\') {
        return Err(SkillError::InvalidResourcePath);
    }
    let mut normalized = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || matches!(segment, "." | "..") {
            return Err(SkillError::InvalidResourcePath);
        }
        normalized.push(segment);
    }
    if normalized.is_empty() {
        return Err(SkillError::InvalidResourcePath);
    }
    Ok(normalized.join("/"))
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn prefix_by_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn line_safe_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let bounded = prefix_by_bytes(text, max_bytes);
    match bounded.rfind('\n') {
        Some(newline) => &bounded[..=newline],
        None => bounded,
    }
}

fn render_catalog_entry(skill: &HostSkill, max_description_bytes: usize) -> String {
    let encoded_desc = xml_escape(&skill.description);
    let mut desc_prefix = prefix_by_bytes(&encoded_desc, max_description_bytes);
    if let Some(ampersand) = desc_prefix.rfind('&')
        && !desc_prefix[ampersand..].contains(';')
    {
        desc_prefix = &desc_prefix[..ampersand];
    }
    let mut entry = String::new();
    let _ = write!(
        entry,
        "  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>\n",
        xml_escape(&skill.name),
        desc_prefix,
        xml_escape(&skill.location()),
    );
    entry
}

fn omission_marker(omitted_count: usize, observed_bytes: usize, effective_bytes: usize) -> String {
    format!(
        "  <context_limit name=\"skill_catalog_bytes\" action=\"omitted\" omitted_count=\"{omitted_count}\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{effective_bytes}\" />\n"
    )
}

#[cfg(test)]
mod tests;
