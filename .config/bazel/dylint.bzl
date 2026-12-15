"""Runs the Trogon policy lints over Rust targets, one cached action per crate.

Dylint loads a lint library into its own driver, outside Bazel's dependency
graph, so the `CI Dylint` workflow lints through Cargo and caches nothing per
crate. This aspect compiles each crate with a `rustc` that links the lint
library instead (//rsworkspace/dylints/driver), reusing the Rust rules'
dependency and flag handling, so a crate whose sources and dependencies did not
change is not linted again.

The driver links `rustc_private` crates, so the whole graph is compiled by the
nightly toolchain with rustc-dev. `--config=dylint` selects it.
"""

load("@rules_rust//rust:defs.bzl", "rust_common")
load("@rules_rust//rust/private:rust.bzl", "RUSTC_ATTRS")
load(
    "@rules_rust//rust/private:rustc.bzl",
    "collect_deps",
    "collect_inputs",
    "construct_arguments",
)
load(
    "@rules_rust//rust/private:utils.bzl",
    "determine_output_hash",
    "find_cc_toolchain",
    "find_toolchain",
)

_IGNORE_TAGS = ["no_dylint", "no-dylint", "nolint", "no_lint", "no-lint"]

def _rustc_driver_library(toolchain):
    for file in toolchain.rustc_lib.to_list():
        if file.basename.startswith("librustc_driver-") or file.basename.startswith("rustc_driver-"):
            return file
    return None

def _prepend(env, key, value):
    previous = env.get(key)
    env[key] = "{}:{}".format(value, previous) if previous else value

def _crate_info(target, ctx):
    if target.label.workspace_root.startswith("external"):
        return None
    for tag in ctx.rule.attr.tags:
        if tag.replace("-", "_").lower() in _IGNORE_TAGS:
            return None
    if rust_common.crate_info in target:
        return target[rust_common.crate_info]
    if rust_common.test_crate_info in target:
        return target[rust_common.test_crate_info].crate
    return None

def _dylint_aspect_impl(target, ctx):
    if OutputGroupInfo in target and hasattr(target[OutputGroupInfo], "dylint_checks"):
        return []

    crate_info = _crate_info(target, ctx)
    if not crate_info:
        return []

    toolchain = find_toolchain(ctx)
    cc_toolchain, feature_configuration = find_cc_toolchain(ctx)

    dep_info, build_info, _ = collect_deps(
        deps = crate_info.deps.to_list(),
        proc_macro_deps = crate_info.proc_macro_deps.to_list(),
        aliases = crate_info.aliases,
        extra_named_deps = crate_info.extra_named_deps,
    )

    compile_inputs, out_dir, build_env_files, build_flags_files, linkstamp_outs, ambiguous_libs = collect_inputs(
        ctx,
        ctx.rule.file,
        ctx.rule.files,
        depset([]),
        toolchain,
        cc_toolchain,
        feature_configuration,
        crate_info,
        dep_info,
        build_info,
        [],
    )

    marker = ctx.actions.declare_file(ctx.label.name + ".dylint.ok", sibling = crate_info.output)

    args, env = construct_arguments(
        ctx = ctx,
        attr = ctx.rule.attr,
        file = ctx.file,
        toolchain = toolchain,
        tool_file = ctx.executable._driver,
        cc_toolchain = cc_toolchain,
        feature_configuration = feature_configuration,
        crate_info = crate_info,
        dep_info = dep_info,
        linkstamp_outs = linkstamp_outs,
        ambiguous_libs = ambiguous_libs,
        output_hash = determine_output_hash(crate_info.root, ctx.label),
        rust_flags = [],
        out_dir = out_dir,
        build_env_files = build_env_files,
        build_flags_files = build_flags_files,
        emit = ["dep-info", "metadata"],
        skip_expanding_rustc_env = True,
    )

    if crate_info.is_test:
        args.rustc_flags.add("--test")
    args.process_wrapper_flags.add("--touch-file", marker)

    # Cargo Dylint passes one cfg per loaded library, which is what the
    # `cfg_attr(dylint_lib = "...", expect(<lint>, reason = ...))` opt-outs in
    # the crates test. Keep the names in step with [workspace.metadata.dylint]
    # in rsworkspace/Cargo.toml.
    args.rustc_flags.add_all([
        "--cfg=dylint_lib=\"trogon_dylint_lints\"",
        "--cfg=dylint_lib=\"trogonai_dylint\"",
    ])

    # dylint_linting otherwise runs `cargo metadata` next to the crate to find a
    # dylint.toml, which reads outside the declared inputs. The repository has
    # none, so an empty configuration is the same one Cargo Dylint sees.
    env["DYLINT_TOML"] = ""

    # The driver loads librustc_driver at run time. Both loader variables are
    # set so an exec platform that differs from the target still finds it.
    driver_library = _rustc_driver_library(toolchain)
    if driver_library:
        _prepend(env, "LD_LIBRARY_PATH", driver_library.dirname)
        _prepend(env, "DYLD_LIBRARY_PATH", driver_library.dirname)

    ctx.actions.run(
        executable = ctx.executable._process_wrapper,
        inputs = depset(transitive = [
            compile_inputs,
            ctx.attr._driver[DefaultInfo].default_runfiles.files,
            toolchain.rustc_lib,
        ]),
        outputs = [marker],
        env = env,
        tools = [ctx.executable._driver],
        # The driver resolves librustc_driver through the loader path above,
        # which a sandbox would not carry.
        execution_requirements = {"no-sandbox": "1"},
        arguments = args.all,
        mnemonic = "Dylint",
        progress_message = "Dylint %{label}",
        toolchain = "@rules_rust//rust:toolchain_type",
    )

    return [OutputGroupInfo(dylint_checks = depset([marker]))]

dylint_aspect = aspect(
    implementation = _dylint_aspect_impl,
    fragments = ["cpp"],
    attrs = {
        "_driver": attr.label(
            default = Label("//rsworkspace/dylints/driver"),
            executable = True,
            cfg = "exec",
        ),
    } | RUSTC_ATTRS,
    toolchains = [
        str(Label("@rules_rust//rust:toolchain_type")),
        config_common.toolchain_type("@bazel_tools//tools/cpp:toolchain_type", mandatory = False),
    ],
    required_providers = [
        [rust_common.crate_info],
        [rust_common.test_crate_info],
    ],
    doc = "Fails when a first-party Rust target violates the Trogon policy lints.",
)
