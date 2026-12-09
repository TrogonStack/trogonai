//! The tools this product ships.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_contracts::Tool;
use trogonai_harness_skills::{ROOT_POLICY, SharedSymlinkAuthorities, SkillLoadLog};
use trogonai_harness_tooling::{ReadOnlyTools, Registry};
use trogonai_harness_types::ToolName;

use crate::entries::FileInfoTool;
use crate::memory::MemoryTool;
use crate::open::OpenFileTool;
use crate::read_tool_result::ReadToolResultTool;
use crate::search::SemanticSearchTool;
use crate::skill::SkillTool;
use crate::tool_schema::shipped_name;

mod constants;
pub use constants::READ_ONLY_TOOL_NAMES;

/// [`READ_ONLY_TOOL_NAMES`] as tool names, built when the crate is.
///
/// Destructured by length, so a name added to the list fails the build here
/// until it is added below.
const READ_ONLY_TOOLS: [ToolName; READ_ONLY_TOOL_NAMES.len()] = {
    let [read, glob, grep, list] = READ_ONLY_TOOL_NAMES;
    [
        shipped_name(read),
        shipped_name(glob),
        shipped_name(grep),
        shipped_name(list),
    ]
};

/// [`READ_ONLY_TOOL_NAMES`] as the set the modes ask.
#[must_use]
pub fn read_only_tools() -> ReadOnlyTools {
    ReadOnlyTools::only(READ_ONLY_TOOLS)
}

/// Every tool the runtime can run, in the order the product declares them.
///
/// The file tools are not among them: each is a Wasm component the host serves
/// (see `trogonai-harness-tool-roles`), so a workspace is reached only through
/// what the host grants.
///
/// `managed_skills_dir` is where a managed install writes skills, which the
/// profile knows and this table does not. It is a parameter rather than a second
/// constant so the directory a skill is read from and the directory one is
/// installed into cannot drift apart.
///
/// # Panics
///
/// Never: the shipped names are names a tool may be called.
#[must_use]
pub fn builtin_tools(managed_skills_dir: impl Into<PathBuf>) -> Vec<Arc<dyn Tool>> {
    builtin_tools_sharing(
        managed_skills_dir,
        SharedSymlinkAuthorities::default(),
        SkillLoadLog::default(),
    )
}

/// [`builtin_tools`], judging linked skills against the run's shared
/// directories and recording the skill files it loads in the run's log.
#[must_use]
pub fn builtin_tools_sharing(
    managed_skills_dir: impl Into<PathBuf>,
    skill_authorities: SharedSymlinkAuthorities,
    skill_load_log: SkillLoadLog,
) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(FileInfoTool::new()),
        Arc::new(MemoryTool::new()),
        Arc::new(SemanticSearchTool::new()),
        Arc::new(OpenFileTool::new()),
        Arc::new(
            SkillTool::new(managed_skills_dir, ROOT_POLICY)
                .with_symlink_authorities(skill_authorities)
                .with_load_log(skill_load_log),
        ),
        Arc::new(ReadToolResultTool::new()),
    ]
}

/// [`builtin_tools`] as the registry a turn dispatches through.
///
/// # Panics
///
/// Never: no two shipped tools answer to the same name, which the tests here
/// hold to.
#[must_use]
pub fn builtin_registry(managed_skills_dir: impl Into<PathBuf>) -> Registry {
    builtin_registry_sharing(
        managed_skills_dir,
        SharedSymlinkAuthorities::default(),
        SkillLoadLog::default(),
    )
}

/// [`builtin_registry`], judging linked skills against the run's shared
/// directories and recording the skill files it loads in the run's log.
///
/// # Panics
///
/// Never, for the same reason as [`builtin_registry`].
#[must_use]
pub fn builtin_registry_sharing(
    managed_skills_dir: impl Into<PathBuf>,
    skill_authorities: SharedSymlinkAuthorities,
    skill_load_log: SkillLoadLog,
) -> Registry {
    let mut registry = Registry::new();
    for tool in builtin_tools_sharing(managed_skills_dir, skill_authorities, skill_load_log) {
        #[expect(
            clippy::expect_used,
            reason = "the shipped tools have distinct names, which `no_shipped_tool_shadows_another` holds to"
        )]
        registry
            .register(tool)
            .expect("no two shipped tools answer to the same name");
    }
    registry
}

#[cfg(test)]
mod tests;
