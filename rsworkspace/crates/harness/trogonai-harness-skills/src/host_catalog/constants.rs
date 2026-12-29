//! Bounds and markup constants for explicit host-supplied skill catalogs.

/// Logical location prefix for host-supplied skills.
pub(super) const LOCATION_PREFIX: &str = "host-skill:";

/// Primary skill document name.
pub(super) const PRIMARY_RESOURCE: &str = "SKILL.md";

/// Maximum UTF-8 byte length of a skill name, matching `trogonai-harness-skills`.
pub(super) const MAX_NAME_BYTES: usize = 64;

/// Default maximum skills in one host-supplied catalog.
pub(super) const DEFAULT_MAX_SKILLS: usize = 64;

/// Hard ceiling on skills in one host-supplied catalog.
pub(super) const CEILING_MAX_SKILLS: usize = 256;

/// Default maximum bytes in the rendered `<available_skills>` catalog section.
pub(super) const DEFAULT_MAX_CATALOG_BYTES: usize = 16 * 1024;

/// Hard ceiling on the rendered catalog section.
pub(super) const CEILING_MAX_CATALOG_BYTES: usize = 256 * 1024;

/// Default and hard ceiling on a skill description, matching `trogonai-harness-skills`.
pub(super) const DEFAULT_MAX_DESCRIPTION_BYTES: usize = 1024;

/// Default maximum bytes of a skill body or single resource file.
pub(super) const DEFAULT_MAX_FILE_BYTES: usize = 64 * 1024;

/// Hard ceiling on a single skill body or resource file.
pub(super) const CEILING_MAX_FILE_BYTES: usize = 512 * 1024;

/// Default maximum bytes returned per `skill` tool call chunk.
pub(super) const DEFAULT_MAX_CHUNK_BYTES: usize = 16 * 1024;

/// Hard ceiling on a single `skill` tool call chunk.
pub(super) const CEILING_MAX_CHUNK_BYTES: usize = 256 * 1024;

/// Default maximum relative resource files attached to one skill.
pub(super) const DEFAULT_MAX_RESOURCES_PER_SKILL: usize = 32;

/// Hard ceiling on relative resource files per skill.
pub(super) const CEILING_MAX_RESOURCES_PER_SKILL: usize = 128;

/// Default maximum total retained bytes across all host-supplied skills.
pub(super) const DEFAULT_MAX_TOTAL_BYTES: usize = 512 * 1024;

/// Hard ceiling on total retained bytes across all host-supplied skills.
pub(super) const CEILING_MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

/// Maximum UTF-8 byte length of a relative resource path.
pub(super) const MAX_RESOURCE_PATH_BYTES: usize = 256;

/// Tool description advertised to the model when host skills are explicitly enabled.
pub const SKILL_TOOL_DESCRIPTION: &str = "Read a listed host-supplied skill's SKILL.md or one of its text resources when the user invokes the skill or the task clearly matches it. Pass the advertised name and location, and continue with next_offset when truncated.";

pub(super) const CATALOG_HEADER: &str = concat!(
    "Skills provide specialized instructions and workflows for specific tasks.\n",
    "Use the skill tool to load a skill when a task matches its description.\n",
    "Do not assume a skill is loaded just because it is available. Load it first when it seems relevant.\n",
    "<available_skills>\n",
);

pub(super) const CATALOG_FOOTER: &str = "</available_skills>\n";
