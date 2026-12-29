"""Harness guest components: the wasm32 builds the Wasm host tests load.

`workspace_crate()` calls `harness_guest()` for every crate whose manifest
declares `[package.metadata.wasm-guest.artifacts]`. Each artifact is one
`rust_shared_library` built for wasm32 in release mode with the artifact's
features, turned into a component with `wasm-tools component new` as
`mise run harness:components` does, and checked by `:<crate>_components_test`.

`harness_components()` gathers the artifacts into the tree the host tests read
under Cargo, `rsworkspace/target/components` and its `test-fixtures` directory,
each with the `provenance.json` that `tests/support/artifacts.rs` verifies. A
test lists the gathered target in `data`.
"""

load("@rules_python//python:py_test.bzl", "py_test")
load("@rules_rust//rust:defs.bzl", "rust_common")

_WASM_TOOLS = Label("//.config/bazel:wasm-tools")
_PROVENANCE = Label("//.config/bazel:harness_provenance")
_CHECK = Label("//.config/bazel:harness_component_test.py")
_COMPONENTS_DIR = "rsworkspace/target/components/"
_PRECOMPILE = Label("//rsworkspace/crates/harness/trogonai-harness-tool-roles:trogonai-precompile-components")

HarnessComponentInfo = provider(
    doc = "A built harness component and the directory the host tests find it in.",
    fields = {
        "directory": "The subdirectory of rsworkspace/target/components, empty for a product.",
        "file": "The component file.",
        "name": "The artifact name, without .wasm.",
    },
)

def _wasm32_release_impl(_settings, _attr):
    return {
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:platforms": str(Label("//.config/bazel:wasm32-unknown-unknown")),
    }

_wasm32_release = transition(
    implementation = _wasm32_release_impl,
    inputs = [],
    outputs = [
        "//command_line_option:compilation_mode",
        "//command_line_option:platforms",
    ],
)

def _harness_component_impl(ctx):
    modules = [file for file in ctx.files.module if file.extension == "wasm"]
    if len(modules) != 1:
        fail("{} must build exactly one .wasm file, got {}".format(ctx.attr.module[0].label, modules))
    component = ctx.actions.declare_file(ctx.label.name + "/" + ctx.attr.artifact + ".wasm")
    ctx.actions.run(
        executable = ctx.executable._wasm_tools,
        arguments = ["component", "new", modules[0].path, "-o", component.path],
        inputs = modules,
        outputs = [component],
        mnemonic = "WasmComponentNew",
        progress_message = "Making harness component %{output}",
    )
    return [
        DefaultInfo(files = depset([component])),
        HarnessComponentInfo(directory = ctx.attr.directory, file = component, name = ctx.attr.artifact),
    ]

_harness_component = rule(
    implementation = _harness_component_impl,
    doc = "A harness component made from a wasm32 core module built in release mode.",
    attrs = {
        "artifact": attr.string(mandatory = True, doc = "The artifact name, which names the .wasm file."),
        "directory": attr.string(doc = "The subdirectory of rsworkspace/target/components the tests find it in."),
        "module": attr.label(mandatory = True, cfg = _wasm32_release, doc = "The crate's wasm32 cdylib."),
        "_wasm_tools": attr.label(default = _WASM_TOOLS, allow_single_file = True, cfg = "exec", executable = True),
    },
)

def _harness_components_impl(ctx):
    components = [component[HarnessComponentInfo] for component in ctx.attr.components]
    wit = ctx.files.wit
    directories = {}
    for component in components:
        directories.setdefault(component.directory, []).append(component)

    symlinks = {}
    outputs = []
    for directory, members in sorted(directories.items()):
        prefix = _COMPONENTS_DIR + (directory + "/" if directory else "")
        record = ctx.actions.declare_file("{}/{}/provenance.json".format(ctx.label.name, directory or "products"))
        arguments = ctx.actions.args()
        arguments.add("--output", record)
        arguments.add("--wit-root", ctx.attr.wit_root)
        arguments.add_all(wit, before_each = "--wit")
        for member in members:
            arguments.add("--artifact", "{}.wasm={}".format(member.name, member.file.path))
            symlinks[prefix + member.name + ".wasm"] = member.file
        ctx.actions.run(
            executable = ctx.executable._provenance,
            arguments = [arguments],
            inputs = depset(wit + [member.file for member in members]),
            outputs = [record],
            mnemonic = "HarnessProvenance",
            progress_message = "Recording harness component provenance %{output}",
        )
        symlinks[prefix + "provenance.json"] = record
        outputs.append(record)
    return [DefaultInfo(
        files = depset(outputs + [member.file for member in components]),
        runfiles = ctx.runfiles(symlinks = symlinks),
    )]

harness_components = rule(
    implementation = _harness_components_impl,
    doc = "The harness components laid out where the host tests look for them, with their provenance.",
    attrs = {
        "components": attr.label_list(mandatory = True, providers = [HarnessComponentInfo]),
        "wit": attr.label(mandatory = True, doc = "The WIT tree the components and the tests' bindings come from."),
        "wit_root": attr.string(mandatory = True, doc = "The directory the WIT file paths are relative to, as a path from the execution root."),
        "_provenance": attr.label(default = _PROVENANCE, cfg = "exec", executable = True),
    },
)

def _harness_component_directory_impl(ctx):
    components = [component[HarnessComponentInfo] for component in ctx.attr.components]
    directory = ctx.actions.declare_directory(ctx.label.name)
    arguments = ctx.actions.args()
    arguments.add(directory.path)
    arguments.add_all([member.file for member in components])
    ctx.actions.run_shell(
        command = 'out="$1"; shift; for file in "$@"; do cp "$file" "$out/"; done',
        arguments = [arguments],
        inputs = [member.file for member in components],
        outputs = [directory],
        mnemonic = "HarnessComponentDirectory",
        progress_message = "Gathering harness components into %{output}",
    )
    return [DefaultInfo(files = depset([directory]))]

harness_component_directory = rule(
    implementation = _harness_component_directory_impl,
    doc = "One declared directory holding exactly the listed components as <artifact>.wasm, for a release to embed.",
    attrs = {
        "components": attr.label_list(mandatory = True, providers = [HarnessComponentInfo]),
    },
)

def _harness_precompiled_components_impl(ctx):
    triple = ctx.toolchains[rust_common.toolchain_type].target_triple.str
    directory = ctx.actions.declare_directory(ctx.label.name)
    arguments = ctx.actions.args()
    arguments.add(triple)
    arguments.add(directory.path)
    arguments.add_all(ctx.files.components)
    ctx.actions.run(
        executable = ctx.executable._precompile,
        arguments = [arguments],
        inputs = ctx.files.components,
        outputs = [directory],
        mnemonic = "HarnessPrecompileComponents",
        progress_message = "Precompiling harness components for {} into %{{output}}".format(triple),
    )
    return [DefaultInfo(files = depset([directory]))]

harness_precompiled_components = rule(
    implementation = _harness_precompiled_components_impl,
    doc = """One declared directory holding `<artifact>.cwasm` for each component in `components`,
precompiled for the target platform's Rust triple by `trogonai-precompile-components`, as
`mise run harness:release` does, for a release to embed beside the components.""",
    attrs = {
        "components": attr.label_list(mandatory = True, allow_files = True, doc = "Component files or directories to precompile."),
        "_precompile": attr.label(default = _PRECOMPILE, cfg = "exec", executable = True),
    },
    toolchains = [rust_common.toolchain_type],
)

# The package path names the crate, so the macro takes no name.
# buildifier: disable=unnamed-macro
def harness_guest(crate_name, artifacts, checks):
    """Declares a component for each artifact of the guest crate and their checks.

    Args:
        crate_name: The crate name, whose `<name>_<artifact>_wasm` targets are the core modules.
        artifacts: Maps an artifact name to its `directory` under rsworkspace/target/components.
        checks: Maps an artifact name to the extra rules `harness_component_test.py` applies.
    """
    components = []
    for artifact, settings in artifacts.items():
        _harness_component(
            name = artifact + "_component",
            artifact = artifact,
            directory = settings.get("directory", ""),
            module = ":{}_{}_wasm".format(crate_name, artifact),
            visibility = ["//visibility:public"],
        )
        components.append(":" + artifact + "_component")
    py_test(
        name = crate_name + "_components_test",
        srcs = [_CHECK],
        main = _CHECK,
        args = ["$(rootpath {})".format(_WASM_TOOLS)] + ["$(rootpaths {})".format(component) for component in components],
        data = [_WASM_TOOLS] + components,
        env = {"HARNESS_CHECKS": json.encode(checks).replace("$", "$$")},
    )
