pub(super) const HEADER: &str = concat!(
    "\n\nSkills provide specialized instructions and workflows for specific tasks.\n",
    "Use the skill tool to load a skill when a task matches its description.\n",
    "Do not assume a skill is loaded just because it is available. Load it first when it seems relevant.\n",
    "<available_skills>\n",
);

pub(super) const FOOTER: &str = "</available_skills>\n";

/// How many omitted skills a notice names before it counts the rest.
pub(crate) const CATALOG_NOTICE_NAME_COUNT: usize = 8;
