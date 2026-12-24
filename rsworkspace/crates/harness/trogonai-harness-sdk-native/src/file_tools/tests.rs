use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::ToolName;

use super::*;

use crate::constants::FILE_TOOL_COMPONENTS;
#[cfg(trogonai_sdk_embedded_file_tools)]
use trogonai_harness_tool_roles::EmbeddedComponent;

#[test]
fn file_tool_components_are_in_the_shared_list() {
    for name in FILE_TOOL_COMPONENTS {
        assert!(
            constants::shared::TOOL_COMPONENTS.contains(&name),
            "{name} is not one of the shared file-tool components"
        );
    }
}

#[test]
fn a_build_without_the_components_opens_no_session() {
    let Error::Runtime(reason) = missing() else {
        panic!("a build without the components refuses with a runtime error");
    };
    assert!(reason.contains("mise run components"), "{reason}");
}

#[test]
#[cfg_attr(
    not(trogonai_sdk_embedded_file_tools),
    ignore = "needs the tool components; run mise run harness:components and rebuild"
)]
fn the_components_serve_the_read_only_file_tools_in_the_workspace() {
    let carried = EMBEDDED.expect("a build with the components carries them");
    let compiled = compile_embedded_tool_components(carried, None).expect("compiled");
    let workspace = std::env::temp_dir().canonicalize().expect("a canonical temp directory");
    let mut tools = Registry::new();

    admit(
        compiled,
        &mut tools,
        &workspace,
        None,
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new()),
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("admitted");

    for name in ["read_file", "list_files", "grep_files", "glob_files"] {
        let tool = tools
            .get(&ToolName::new(name).expect("name"))
            .unwrap_or_else(|| panic!("{name} is served"));
        assert!(tool.host_execution_policy().is_some(), "{name} runs as a component");
        assert!(!tool.requires_approval(), "{name} reads only");
    }
    assert_eq!(tools.names().count(), 4);
}

/// The build carries exactly the listed components.
#[cfg(trogonai_sdk_embedded_file_tools)]
#[test]
fn the_carried_components_are_the_listed_components() {
    let carried: Vec<&str> = EMBEDDED.expect("carried").iter().map(EmbeddedComponent::name).collect();
    assert_eq!(carried, FILE_TOOL_COMPONENTS);
}
