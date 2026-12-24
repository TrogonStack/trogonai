/// What the model is told the tool is for.
pub(super) const SKILL_DESCRIPTION: &str = "Read a listed skill's SKILL.md or one of its text resources, when the user invokes the skill or the task clearly matches it. Pass the advertised location, and continue with next_offset.";

/// Where a managed install sits under a home directory.
///
/// Only ever used backwards, to recover the home directory from a skills
/// directory that follows the convention. A host that cannot say where home is
/// still gets the global roots read when it was pointed at the usual place.
pub(super) const MANAGED_SKILLS_SUFFIX: [&str; 2] = [".trogonai-agent", "skills"];
