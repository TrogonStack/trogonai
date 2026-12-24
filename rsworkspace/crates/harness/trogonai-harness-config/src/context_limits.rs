//! How much of anything a session will read into a turn.
//!
//! Every limit here guards the same thing: the context window. A skill file, an
//! MCP tool description, a project instruction file and an image adapter's
//! output are all text somebody else wrote, and any of them can be arbitrarily
//! long. A limit says how much of it the session will carry, and a
//! [`LimitSource`] says who decided that, so a person asking why their skill was
//! cut gets an answer that names the file to edit.
//!
//! No limit escapes [`EMERGENCY_CEILING_BYTES`], including a limit switched
//! [`Limit::Off`]. Off means "as much as this build will ever carry", not "as
//! much as the file happens to hold".

use serde_json::Value;

mod constants;
pub use constants::EMERGENCY_CEILING_BYTES;

/// A thing a session reads that has to be bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Name {
    /// One skill's description, as shown in the catalog.
    SkillDescriptionBytes,
    /// The whole skill catalog.
    SkillCatalogBytes,
    /// One chunk of a skill's body.
    SkillChunkBytes,
    /// One skill file.
    SkillFileBytes,
    /// One MCP tool's description.
    McpDescriptionBytes,
    /// One MCP tool search result.
    McpSearchResultBytes,
    /// One MCP server's instructions.
    McpServerInstructionsBytes,
    /// The schema of an MCP tool the model selected.
    McpSelectedSchemaBytes,
    /// Every MCP tool offered from a turn's first request, before any search.
    McpUpfrontSchemaBytes,
    /// One project instruction file.
    ProjectInstructionFileBytes,
    /// Every project instruction file together.
    ProjectInstructionsTotalBytes,
    /// What an image adapter hands back.
    ImageAdapterOutputBytes,
}

impl Name {
    /// How many limits there are.
    pub const COUNT: usize = 12;

    /// Every limit, in the order they are stored.
    pub const ALL: [Self; Self::COUNT] = [
        Self::SkillDescriptionBytes,
        Self::SkillCatalogBytes,
        Self::SkillChunkBytes,
        Self::SkillFileBytes,
        Self::McpDescriptionBytes,
        Self::McpSearchResultBytes,
        Self::McpServerInstructionsBytes,
        Self::McpSelectedSchemaBytes,
        Self::McpUpfrontSchemaBytes,
        Self::ProjectInstructionFileBytes,
        Self::ProjectInstructionsTotalBytes,
        Self::ImageAdapterOutputBytes,
    ];

    /// The key this limit is written under, in settings and on the command line.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::SkillDescriptionBytes => "skill_description_bytes",
            Self::SkillCatalogBytes => "skill_catalog_bytes",
            Self::SkillChunkBytes => "skill_chunk_bytes",
            Self::SkillFileBytes => "skill_file_bytes",
            Self::McpDescriptionBytes => "mcp_description_bytes",
            Self::McpSearchResultBytes => "mcp_search_result_bytes",
            Self::McpServerInstructionsBytes => "mcp_server_instructions_bytes",
            Self::McpSelectedSchemaBytes => "mcp_selected_schema_bytes",
            Self::McpUpfrontSchemaBytes => "mcp_upfront_schema_bytes",
            Self::ProjectInstructionFileBytes => "project_instruction_file_bytes",
            Self::ProjectInstructionsTotalBytes => "project_instructions_total_bytes",
            Self::ImageAdapterOutputBytes => "image_adapter_output_bytes",
        }
    }

    /// What this build allows when nobody has said otherwise.
    #[must_use]
    pub const fn default_bytes(self) -> usize {
        match self {
            Self::SkillDescriptionBytes | Self::McpDescriptionBytes => 1024,
            Self::SkillCatalogBytes | Self::McpSearchResultBytes => 16 * 1024,
            Self::SkillChunkBytes | Self::ImageAdapterOutputBytes => 20 * 1024,
            Self::SkillFileBytes => 1024 * 1024,
            Self::McpServerInstructionsBytes => 2 * 1024,
            Self::McpUpfrontSchemaBytes => 32 * 1024,
            Self::McpSelectedSchemaBytes | Self::ProjectInstructionFileBytes => 64 * 1024,
            Self::ProjectInstructionsTotalBytes => 128 * 1024,
        }
    }

    /// The limit a key names, which has to match exactly.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|name| name.key() == raw)
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Who set a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LimitSource {
    /// Nobody: this is what the build ships with.
    CompiledDefault,
    /// The person's settings, for every workspace.
    UserGlobal,
    /// The person's settings, for this workspace.
    UserWorkspace,
    /// A flag on this run.
    CommandLine,
}

impl LimitSource {
    /// How this source is named to a person.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CompiledDefault => "compiled default",
            Self::UserGlobal => "global settings",
            Self::UserWorkspace => "workspace settings",
            Self::CommandLine => "command line",
        }
    }
}

/// How much of one thing a session will read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limit {
    /// This many bytes, and no more.
    Bytes(usize),
    /// As much as this build will carry at all.
    Off,
}

impl Limit {
    /// The byte count somebody set, if they set one.
    #[must_use]
    pub const fn normal_bytes(self) -> Option<usize> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Off => None,
        }
    }

    /// The byte count actually enforced, which never exceeds the ceiling.
    #[must_use]
    pub const fn effective_bytes(self) -> usize {
        match self {
            Self::Bytes(bytes) if bytes < EMERGENCY_CEILING_BYTES => bytes,
            _ => EMERGENCY_CEILING_BYTES,
        }
    }
}

/// A limit and who set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Resolved {
    /// How much this allows.
    pub limit: Limit,
    /// Who decided that.
    pub source: LimitSource,
}

impl Resolved {
    /// What this build ships for `name`.
    #[must_use]
    pub const fn compiled_default(name: Name) -> Self {
        Self {
            limit: Limit::Bytes(name.default_bytes()),
            source: LimitSource::CompiledDefault,
        }
    }

    /// The byte count actually enforced.
    #[must_use]
    pub const fn effective_bytes(self) -> usize {
        self.limit.effective_bytes()
    }
}

/// One limit somebody asked to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LimitOverride {
    /// Which limit.
    pub name: Name,
    /// What to change it to.
    pub limit: Limit,
}

/// Every limit in force, each with the source that set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits([Resolved; Name::COUNT]);

impl Default for Limits {
    fn default() -> Self {
        Self(Name::ALL.map(Resolved::compiled_default))
    }
}

impl Limits {
    /// The limit in force for `name`.
    #[must_use]
    pub const fn get(&self, name: Name) -> Resolved {
        self.0[name.index()]
    }

    /// Puts `resolved` in force for `name`.
    pub const fn set(&mut self, name: Name, resolved: Resolved) {
        self.0[name.index()] = resolved;
    }

    /// Puts every limit `overrides` names in force, leaving the rest alone.
    pub fn apply(&mut self, overrides: &Overrides) {
        for name in Name::ALL {
            if let Some(resolved) = overrides.get(name) {
                self.set(name, resolved);
            }
        }
    }

    /// Puts flags from this run in force, which outrank every settings file.
    pub fn apply_command_line(&mut self, overrides: &[LimitOverride]) {
        for override_ in overrides {
            self.set(
                override_.name,
                Resolved {
                    limit: override_.limit,
                    source: LimitSource::CommandLine,
                },
            );
        }
    }
}

/// The limits one source had something to say about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Overrides([Option<Resolved>; Name::COUNT]);

impl Overrides {
    /// What this source said about `name`, if it said anything.
    #[must_use]
    pub const fn get(&self, name: Name) -> Option<Resolved> {
        self.0[name.index()]
    }

    /// Records what this source says about `name`.
    pub const fn set(&mut self, name: Name, resolved: Resolved) {
        self.0[name.index()] = Some(resolved);
    }

    /// Names `source` as the one that set every limit recorded here.
    ///
    /// Parsing happens before the reader knows which file it read, so the
    /// source is corrected once, here, rather than threaded through the parse.
    pub fn retag(&mut self, source: LimitSource) {
        for slot in &mut self.0 {
            if let Some(resolved) = slot.as_mut() {
                resolved.source = source;
            }
        }
    }

    /// Takes on everything `incoming` says, keeping what it is silent about.
    pub fn merge(&mut self, incoming: &Self) {
        for name in Name::ALL {
            if let Some(resolved) = incoming.get(name) {
                self.set(name, resolved);
            }
        }
    }
}

/// Why a context limit could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContextLimitError {
    /// The override did not read as `name=value`.
    #[error("a context limit override reads name=value, and `{0}` does not")]
    Malformed(String),
    /// No limit goes by that name.
    #[error("no context limit is named `{0}`")]
    UnknownName(String),
    /// The value was neither a byte count nor `off`.
    #[error("a context limit is a byte count or off, and {0} is neither")]
    NotALimit(String),
    /// Context limits arrived as something other than an object.
    #[error("context limits are a JSON object of limit names")]
    NotAnObject,
}

/// The limit change a `name=value` argument asks for.
pub fn parse_override(raw: &str) -> Result<LimitOverride, ContextLimitError> {
    let malformed = || ContextLimitError::Malformed(raw.to_owned());
    let (raw_name, raw_limit) = raw.split_once('=').ok_or_else(malformed)?;
    let blanks = [' ', '\t', '\r', '\n'];
    let raw_name = raw_name.trim_matches(blanks);
    let raw_limit = raw_limit.trim_matches(blanks);
    if raw_name.is_empty() || raw_limit.is_empty() {
        return Err(malformed());
    }
    Ok(LimitOverride {
        name: Name::parse(raw_name).ok_or_else(|| ContextLimitError::UnknownName(raw_name.to_owned()))?,
        limit: parse_limit(raw_limit)?,
    })
}

/// The limits a settings file's `context_limits` object asks for.
///
/// Every limit comes back tagged [`LimitSource::CompiledDefault`], because a
/// JSON object does not know which file it was read from. The caller names the
/// file with [`Overrides::retag`].
pub fn parse_json_object(value: &Value) -> Result<Overrides, ContextLimitError> {
    let object = value.as_object().ok_or(ContextLimitError::NotAnObject)?;
    let mut overrides = Overrides::default();
    for (key, entry) in object {
        let name = Name::parse(key).ok_or_else(|| ContextLimitError::UnknownName(key.to_owned()))?;
        overrides.set(
            name,
            Resolved {
                limit: parse_json_limit(entry)?,
                source: LimitSource::CompiledDefault,
            },
        );
    }
    Ok(overrides)
}

fn parse_json_limit(value: &Value) -> Result<Limit, ContextLimitError> {
    let not_a_limit = || ContextLimitError::NotALimit(describe(value));
    match value {
        Value::Number(number) => number
            .as_u64()
            .and_then(|bytes| usize::try_from(bytes).ok())
            .map(Limit::Bytes)
            .ok_or_else(not_a_limit),
        Value::String(text) => parse_limit(text),
        _ => Err(not_a_limit()),
    }
}

fn parse_limit(raw: &str) -> Result<Limit, ContextLimitError> {
    if raw.eq_ignore_ascii_case("off") {
        return Ok(Limit::Off);
    }
    raw.parse::<usize>()
        .map(Limit::Bytes)
        .map_err(|_| ContextLimitError::NotALimit(format!("`{raw}`")))
}

fn describe(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(_) => "a true or false".to_owned(),
        Value::Number(number) => format!("`{number}`"),
        Value::String(text) => format!("`{text}`"),
        Value::Array(_) => "a list".to_owned(),
        Value::Object(_) => "an object".to_owned(),
    }
}

#[cfg(test)]
mod tests;
