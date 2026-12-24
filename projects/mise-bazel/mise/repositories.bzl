"""Repository rules that link tools installed by mise."""

# Bazel must never trigger installs; mise owns installation.
_NO_INSTALL = {
    "MISE_AUTO_INSTALL": "false",
    "MISE_EXEC_AUTO_INSTALL": "false",
    "MISE_NOT_FOUND_SYSTEM_FALLBACK": "false",
}

_ENVIRON = ["HOME", "PATH", "MISE_DATA_DIR", "MISE_CONFIG_DIR", "RUSTUP_HOME", "MISE_RUSTUP_HOME", "CARGO_HOME", "MISE_CARGO_HOME"]

_RUST_HOSTS = {
    ("mac os x", "aarch64"): struct(
        triple = "aarch64-apple-darwin",
        constraints = ["@platforms//os:osx", "@platforms//cpu:aarch64"],
        dylib_ext = ".dylib",
        stdlib_linkflags = ["-lSystem"],
        # Stripping proc-macro dylibs corrupts LINKEDIT on macOS.
        strip_level = {"dbg": "none", "fastbuild": "none", "opt": "none"},
    ),
    ("linux", "aarch64"): struct(
        triple = "aarch64-unknown-linux-gnu",
        constraints = ["@platforms//os:linux", "@platforms//cpu:aarch64"],
        dylib_ext = ".so",
        stdlib_linkflags = ["-ldl", "-lpthread"],
        strip_level = None,
    ),
    ("linux", "x86_64"): struct(
        triple = "x86_64-unknown-linux-gnu",
        constraints = ["@platforms//os:linux", "@platforms//cpu:x86_64"],
        dylib_ext = ".so",
        stdlib_linkflags = ["-ldl", "-lpthread"],
        strip_level = None,
    ),
}

# Cross-compilation targets the mise `targets` option can add to the Rust pin.
# Each one gets its own toolchain that runs on the host.
_RUST_TARGETS = {
    "wasm32-unknown-unknown": struct(
        constraints = ["@platforms//cpu:wasm32", "@platforms//os:none"],
        binary_ext = ".wasm",
        dylib_ext = ".wasm",
        staticlib_ext = ".a",
        stdlib_linkflags = [],
    ),
    "wasm32-wasip2": struct(
        constraints = ["@platforms//cpu:wasm32", "@platforms//os:wasi"],
        binary_ext = ".wasm",
        dylib_ext = ".wasm",
        staticlib_ext = ".a",
        stdlib_linkflags = [],
    ),
}

_RUST_TARGET_TEMPLATE = """
rust_stdlib_filegroup(
    name = "rust_std_{triple}",
    srcs = glob(["lib/rustlib/{triple}/lib/**"]),
)

rust_toolchain(
    name = "rust_impl_{triple}",
    binary_ext = "{binary_ext}",
    cargo = "bin/cargo",
    cargo_clippy = "bin/cargo-clippy",
    channel = "{channel}",
    clippy_driver = "bin/clippy-driver",
    default_edition = "2024",
    dylib_ext = "{dylib_ext}",
    exec_triple = "{host_triple}",
    linker = ":rust_lld",
    linker_type = "direct",
    llvm_cov = "lib/rustlib/{host_triple}/bin/llvm-cov",
    llvm_lib = ":llvm_lib",
    llvm_profdata = "lib/rustlib/{host_triple}/bin/llvm-profdata",
    rust_doc = "bin/rustdoc",
    rust_objcopy = "lib/rustlib/{host_triple}/bin/rust-objcopy",
    rust_std = ":rust_std_{triple}",
    rustc = "bin/rustc",
    rustc_lib = ":rustc_lib",
    rustfmt = "bin/rustfmt",
    staticlib_ext = "{staticlib_ext}",
    stdlib_linkflags = {stdlib_linkflags},
    target_triple = "{triple}",
    version = "{version}",
)
"""

_RUST_TARGET_TOOLCHAIN_TEMPLATE = """
toolchain(
    name = "rust_toolchain_{triple}",
    exec_compatible_with = {exec_constraints},
    target_compatible_with = {target_constraints},
    target_settings = {target_settings},
    toolchain = "{implementation}",
    toolchain_type = "@rules_rust//rust:toolchain_type",
)
"""

_NODE_HOSTS = {
    ("mac os x", "aarch64"): ["@platforms//os:osx", "@platforms//cpu:aarch64"],
    ("mac os x", "x86_64"): ["@platforms//os:osx", "@platforms//cpu:x86_64"],
    ("linux", "aarch64"): ["@platforms//os:linux", "@platforms//cpu:aarch64"],
    ("linux", "x86_64"): ["@platforms//os:linux", "@platforms//cpu:x86_64"],
}

_ARCH_ALIASES = {"arm64": "aarch64", "amd64": "x86_64"}

_SKIPPED = ["BUILD", "BUILD.bazel", "MODULE.bazel", "REPO.bazel", "ROOT", "WORKSPACE", "WORKSPACE.bazel"]

def _mise(rctx, arguments):
    mise = rctx.which("mise")
    if mise == None:
        fail("mise must be on PATH to locate installed tools")
    rctx.watch(mise.realpath)
    result = rctx.execute(
        [str(mise), "--no-config", "--no-env", "--no-hooks"] + arguments,
        environment = _NO_INSTALL,
        quiet = True,
    )
    if result.return_code:
        fail("mise {} failed; install the configured tools with `mise install`.\n{}".format(" ".join(arguments), result.stderr))
    return result.stdout.strip()

def _link_installed(rctx):
    """Links the installed tool into the repository root and returns its real path."""
    source = rctx.path(_mise(rctx, ["where", rctx.attr.tool + "@" + rctx.attr.version])).realpath
    if not source.exists:
        fail("{}@{} is not installed; run `mise install`".format(rctx.attr.tool, rctx.attr.version))
    rctx.watch_tree(source)
    for entry in source.readdir():
        if entry.basename not in _SKIPPED:
            rctx.symlink(entry, entry.basename)
    return source

def _mise_tool_impl(rctx):
    source = _link_installed(rctx)
    executable = None
    for directory in _mise(rctx, ["bin-paths", rctx.attr.tool + "@" + rctx.attr.version]).splitlines():
        candidate = rctx.path(directory).get_child(rctx.attr.executable)
        if candidate.exists:
            executable = str(candidate.realpath).removeprefix(str(source) + "/")
            break
    if executable == None:
        fail("{}@{} provides no `{}` executable".format(rctx.attr.tool, rctx.attr.version, rctx.attr.executable))
    if executable == rctx.attr.executable:
        # The executable sits at the install root, so its file target already
        # has the public name and an alias of the same name would point at itself.
        rctx.file("BUILD.bazel", 'exports_files(["{}"])\n'.format(executable))
        return
    rctx.file("BUILD.bazel", """\
alias(
    name = "{name}",
    actual = "{executable}",
    visibility = ["//visibility:public"],
)
""".format(name = rctx.attr.executable, executable = executable))

def _mise_go_impl(rctx):
    source = _link_installed(rctx)
    lines = rctx.read(source.get_child("VERSION")).splitlines()
    if not lines or lines[0] != "go" + rctx.attr.version:
        fail("The Go SDK at {} is not go{}".format(source, rctx.attr.version))
    rctx.file("ROOT", "go{}\n".format(rctx.attr.version))
    rctx.file("BUILD.bazel", 'exports_files(["ROOT"])\n')

def _mise_node_impl(rctx):
    host = _NODE_HOSTS.get((rctx.os.name, _ARCH_ALIASES.get(rctx.os.arch, rctx.os.arch)))
    if host == None:
        fail("The mise Node.js toolchain supports macOS and Linux on ARM64 and x86-64 only")
    source = _link_installed(rctx)
    if not source.get_child("bin/node").exists:
        fail("The Node.js install at {} lacks bin/node".format(source))
    rctx.file("ROOT", "node{}\n".format(rctx.attr.version))
    rctx.template("BUILD.bazel", rctx.attr._build, substitutions = {
        "%{constraints}": repr(host),
    })

def _mise_rust_impl(rctx):
    version = rctx.attr.version
    host = _RUST_HOSTS.get((rctx.os.name, _ARCH_ALIASES.get(rctx.os.arch, rctx.os.arch)))
    if host == None:
        fail("The mise Rust toolchain supports macOS ARM64, Linux ARM64, and Linux x86-64 only")

    # mise installs Rust through rustup; the real sysroot lives under RUSTUP_HOME.
    # Resolve it the way mise does instead of asking `mise env`, which installs
    # missing tools passed as arguments.
    rustup_home = rctx.getenv("MISE_RUSTUP_HOME") or rctx.getenv("RUSTUP_HOME") or "~/.rustup"
    if rustup_home == "~" or rustup_home.startswith("~/"):
        home = rctx.getenv("HOME")
        if not home:
            fail("Set HOME, RUSTUP_HOME, or MISE_RUSTUP_HOME to locate rust@{}".format(version))
        rustup_home = home + rustup_home.removeprefix("~")
    source = rctx.path("{}/toolchains/{}-{}".format(rustup_home, version, host.triple))
    if not source.exists:
        fail("rust@{} for {} is not installed; run `mise install rust`".format(version, host.triple))
    source = source.realpath
    rctx.watch_tree(source)
    for relative in ["bin/rustc", "bin/cargo", "bin/rustfmt", "lib/rustlib/{}/bin/llvm-cov".format(host.triple)]:
        if not source.get_child(relative).exists:
            fail("The Rust toolchain at {} lacks {}; check the configured components".format(source, relative))
    targets = []
    for triple in rctx.attr.targets:
        target = _RUST_TARGETS.get(triple)
        if target == None:
            fail("The mise Rust toolchain does not support the {} target".format(triple))
        if not source.get_child("lib/rustlib/{}/lib".format(triple)).exists:
            fail("rust@{} lacks the {} target; run `rustup target add {} --toolchain {}`".format(version, triple, triple, version))
        targets.append(_RUST_TARGET_TEMPLATE.format(
            triple = triple,
            host_triple = host.triple,
            version = version,
            channel = rctx.attr.channel,
            binary_ext = target.binary_ext,
            dylib_ext = target.dylib_ext,
            staticlib_ext = target.staticlib_ext,
            stdlib_linkflags = repr(target.stdlib_linkflags),
        ) + _RUST_TARGET_TOOLCHAIN_TEMPLATE.format(
            triple = triple,
            exec_constraints = repr(host.constraints),
            target_constraints = repr(target.constraints),
            target_settings = repr(["@rules_rust//rust/toolchain/channel:" + rctx.attr.channel]),
            implementation = ":rust_impl_" + triple,
        ))
    for entry in source.readdir():
        if entry.basename not in _SKIPPED:
            rctx.symlink(entry, entry.basename)
    rctx.file("ROOT", "rust{}\n".format(version))
    rctx.template("BUILD.bazel", rctx.attr._build, substitutions = {
        "%{rust_version}": version,
        "%{channel}": rctx.attr.channel,
        "%{target_settings}": repr([] if rctx.attr.channel == "stable" else ["@rules_rust//rust/toolchain/channel:" + rctx.attr.channel]),
        "%{rust_triple}": host.triple,
        "%{constraints}": repr(host.constraints),
        "%{dylib_ext}": host.dylib_ext,
        "%{stdlib_linkflags}": repr(host.stdlib_linkflags),
        "%{strip_level}": repr(host.strip_level),
        "%{targets}": "".join(targets),
    })

def _mise_rust_toolchains_impl(rctx):
    host = _RUST_HOSTS.get((rctx.os.name, _ARCH_ALIASES.get(rctx.os.arch, rctx.os.arch)))
    if host == None:
        fail("The mise Rust toolchain supports macOS ARM64, Linux ARM64, and Linux x86-64 only")

    targets = []
    for triple in rctx.attr.targets:
        target = _RUST_TARGETS.get(triple)
        if target == None:
            fail("The mise Rust toolchain does not support the {} target".format(triple))
        targets.append(_RUST_TARGET_TOOLCHAIN_TEMPLATE.format(
            triple = triple,
            exec_constraints = repr(host.constraints),
            target_constraints = repr(target.constraints),
            target_settings = repr(["@rules_rust//rust/toolchain/channel:" + rctx.attr.channel]),
            implementation = "@{}//:rust_impl_{}".format(rctx.attr.rust, triple),
        ))

    # Only this repository is loaded to resolve toolchains. The install behind
    # `rust` is fetched when one of these is selected, so a build that never
    # selects the channel never needs it installed.
    rctx.file("BUILD.bazel", """\
package(default_visibility = ["//visibility:public"])

toolchain(
    name = "rust_toolchain",
    exec_compatible_with = {constraints},
    target_compatible_with = {constraints},
    target_settings = ["@rules_rust//rust/toolchain/channel:{channel}"],
    toolchain = "@{rust}//:rust_impl",
    toolchain_type = "@rules_rust//rust:toolchain_type",
)

toolchain(
    name = "cargo_toolchain",
    exec_compatible_with = {constraints},
    target_compatible_with = {constraints},
    target_settings = ["@rules_rust//rust/toolchain/channel:{channel}"],
    toolchain = "@{rust}//:cargo_impl",
    toolchain_type = "@rules_rust//cargo:toolchain_type",
)
""".format(constraints = repr(host.constraints), channel = rctx.attr.channel, rust = rctx.attr.rust) + "".join(targets))

def _mise_hub_impl(rctx):
    rctx.file("BUILD.bazel", "")
    for executable, repository in rctx.attr.tools.items():
        rctx.file("tools/{}/BUILD.bazel".format(executable), """\
alias(
    name = "{executable}",
    actual = "@{repository}//:{executable}",
    visibility = ["//visibility:public"],
)
""".format(executable = executable, repository = repository))

_INSTALLED = {
    "tool": attr.string(mandatory = True),
    "version": attr.string(mandatory = True),
}

mise_tool = repository_rule(
    implementation = _mise_tool_impl,
    attrs = _INSTALLED | {"executable": attr.string(mandatory = True)},
    environ = _ENVIRON,
    local = True,
    configure = True,
)

mise_go = repository_rule(
    implementation = _mise_go_impl,
    attrs = _INSTALLED,
    environ = _ENVIRON,
    local = True,
    configure = True,
)

mise_node = repository_rule(
    implementation = _mise_node_impl,
    attrs = _INSTALLED | {"_build": attr.label(default = Label("//mise/private:node.BUILD.bazel.tpl"))},
    environ = _ENVIRON,
    local = True,
    configure = True,
)

mise_rust_toolchains = repository_rule(
    implementation = _mise_rust_toolchains_impl,
    attrs = {
        "channel": attr.string(mandatory = True, values = ["beta", "nightly"]),
        "rust": attr.string(mandatory = True, doc = "The mise_rust repository that holds the install."),
        "targets": attr.string_list(),
    },
)

mise_rust = repository_rule(
    implementation = _mise_rust_impl,
    attrs = _INSTALLED | {
        "targets": attr.string_list(),
        "channel": attr.string(default = "stable", values = ["stable", "beta", "nightly"]),
        "_build": attr.label(default = Label("//mise/private:rust.BUILD.bazel.tpl")),
    },
    environ = _ENVIRON,
    local = True,
    configure = True,
)

mise_hub = repository_rule(
    implementation = _mise_hub_impl,
    attrs = {"tools": attr.string_dict(mandatory = True)},
)
