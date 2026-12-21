pub(super) const HEADER: &str = concat!(
    "\n\nSkills provide specialized instructions and workflows for specific tasks.\n",
    "Use the skill tool to load a skill when a task matches its description.\n",
    "Do not assume a skill is loaded just because it is available. Load it first when it seems relevant.\n",
    "<available_skills>\n",
);

pub(super) const FOOTER: &str = "</available_skills>\n";

// One entry's markup, shared by the renderer and by [`super::shown_skills`],
// which reads entries back out of a rendered section.
pub(super) const ENTRY_OPEN: &str = "  <skill>\n    <name>";
pub(super) const NAME_CLOSE: &str = "</name>\n    <description>";
pub(super) const DESCRIPTION_CLOSE: &str = "</description>\n    <location>";
pub(super) const ENTRY_CLOSE: &str = "</location>\n  </skill>\n";
pub(super) const LIMIT_MARKER_OPEN: &str = "<context_limit";
/// How the marker for skills the catalog budget left out begins.
pub(super) const OMISSION_MARKER_OPEN: &str = "<context_limit name=\"skill_catalog_bytes\" action=\"omitted\"";

/// How many omitted skills a notice names before it counts the rest.
pub(crate) const CATALOG_NOTICE_NAME_COUNT: usize = 8;
