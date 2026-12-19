// The one list of the file-tool components, read by three build scripts and
// the CLI library, each through an `include!` from its own `constants.rs`:
// `trogonai-harness-cli`, `trogonai-harness-agent` and `trogonai-harness-tui-app`.
// Under Bazel each of their targets carries this file as a source.
//
// `mise run harness:file-tool-components` builds exactly these and fails when
// one is missing from `target/components`, so this list cannot drift from it.
// Adding a component means adding its name here, and nowhere else in Rust.
//
// Three crates keep lists of their own that are not copies of this one, and a
// unit test in each `include!`s this file to check it: `trogonai-harness-tool-roles`
// pairs each file tool with its component (`test_components`), and
// `trogonai-harness-wasmtime-host` (`native_bootstrap`) and
// `trogonai-harness-sdk-native` (`file_tools`) each serve a few of them.
// Bazel cannot read this file, so `release_tool_components` in
// `crates/harness/BUILD.bazel` lists the labels itself; the CLI build script
// fails that build when a name here has no component in that directory, or the
// directory holds one that is neither named here nor the `run_check` component.

/// The components a tool-component directory must hold: the ones the CLI embeds
/// into a release, the agent's tests load, and the terminal tests launch.
pub(crate) const TOOL_COMPONENTS: [&str; 10] = [
    "trogonai-workspace-read-tool.wasm",
    "trogonai-list-files-tool.wasm",
    "trogonai-grep-tool.wasm",
    "trogonai-glob-tool.wasm",
    "trogonai-write-tool.wasm",
    "trogonai-edit-tool.wasm",
    "trogonai-create-folder-tool.wasm",
    "trogonai-delete-tool.wasm",
    "trogonai-rename-tool.wasm",
    "trogonai-copy-tool.wasm",
];

/// The components `directory` lacks.
#[allow(
    dead_code,
    reason = "Only the build scripts check a directory; the CLI library shares this file for the component names."
)]
pub(crate) fn missing_tool_components(directory: &std::path::Path) -> Vec<&'static str> {
    TOOL_COMPONENTS
        .iter()
        .copied()
        .filter(|name| !directory.join(name).is_file())
        .collect()
}

/// Why a build that must not skip the component-backed tests stops: it names
/// the directory and every file `missing` lists.
#[allow(
    dead_code,
    reason = "Only the build scripts report a missing component; the CLI library shares this file for the component names."
)]
pub(crate) fn missing_tool_components_message(directory: &std::path::Path, missing: &[&str]) -> String {
    format!(
        "TROGONAI_REQUIRE_TOOL_COMPONENTS is set but {} is missing {}; build them with `mise run harness:file-tool-components`",
        directory.display(),
        missing.join(", ")
    )
}
