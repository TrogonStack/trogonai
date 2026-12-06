//! What each file tool declares about running a call a second time.
//!
//! An explicit rerun of a possibly executed call goes ahead only for a tool
//! that declares its calls idempotent. A file change is not, in general: an
//! `edit_file` whose new text contains its old text applies again when it runs
//! twice, and a rename or delete run twice acts on whatever is there by then.

use trogonai_harness_contracts::{HostToolReplayPolicy, ToolRisk};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_tool_roles::test_components::FILE_TOOLS;
use trogonai_harness_types::ToolName;

use crate::support::Fixture;

#[test]
fn no_file_tool_that_changes_a_file_declares_a_rerun_safe() {
    let Some(registry) = Fixture::new(MemoryFileSystem::new()).registry_of(&FILE_TOOLS) else {
        return;
    };
    let mut changing = Vec::new();
    for name in FILE_TOOLS {
        let tool = registry
            .get(&ToolName::new(name).expect("a tool name"))
            .unwrap_or_else(|| panic!("{name} is served"));
        if tool.spec().risk == ToolRisk::ReadOnly {
            continue;
        }
        let policy = tool
            .host_execution_policy()
            .unwrap_or_else(|| panic!("{name} declares how it runs"));
        assert_eq!(policy.replay(), HostToolReplayPolicy::Never, "{name}");
        changing.push(name);
    }
    assert!(changing.contains(&"edit_file"), "checked {changing:?}");
}
