/// What the model is told the tool is for.
pub(super) const SKILL_DESCRIPTION: &str = "Read an installed skill or one of its relative text resources in bounded chunks. Pass the exact advertised location when one is listed, then use next_offset to continue. When to use: the user explicitly invokes a listed skill or the task clearly matches one. When NOT to use: generic exploration, ordinary file edits, guessing from vague words, or installing a missing skill.";

/// Where a managed install sits under a home directory.
///
/// Only ever used backwards, to recover the home directory from a skills
/// directory that follows the convention. A host that cannot say where home is
/// still gets the global roots read when it was pointed at the usual place.
pub(super) const MANAGED_SKILLS_SUFFIX: [&str; 2] = [".trogonai-agent", "skills"];
