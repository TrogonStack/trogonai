//! What each file tool declares about running a call a second time.
//!
//! An explicit rerun of a possibly executed call goes ahead only for a tool
//! that declares its calls idempotent. A file change is not, in general: an
//! `edit_file` whose new text contains its old text applies again when it runs
//! twice, and a rename or delete run twice acts on whatever is there by then.

use trogonai_harness_contracts::HostToolReplayPolicy;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::ToolName;

use crate::support::Fixture;

const CHANGES_FILES: [&str; 6] = [
    "write_file",
    "edit_file",
    "create_folder",
    "delete_file",
    "rename_file",
    "copy_file",
];

#[test]
fn no_file_tool_that_changes_a_file_declares_a_rerun_safe() {
    for tool in CHANGES_FILES {
        let Some(registry) = Fixture::new(MemoryFileSystem::new()).registry(tool) else {
            return;
        };
        let policy = registry
            .get(&ToolName::new(tool).expect("a tool name"))
            .expect("the tool is registered")
            .host_execution_policy()
            .expect("a component tool declares an execution policy");
        assert_eq!(policy.replay(), HostToolReplayPolicy::Never, "{tool}");
    }
}
