"""Module extension that exposes every tool pinned in a mise configuration."""

load("@toml.bzl", "toml")
load(":repositories.bzl", "mise_go", "mise_hub", "mise_node", "mise_rust", "mise_rust_toolchains", "mise_tool")

def _pin(tool, pin):
    if type(pin) == "list":
        pin = pin[0] if pin else None
    if type(pin) == "string":
        pin = {"version": pin}
    if type(pin) != "dict" or type(pin.get("version")) != "string":
        fail("{} has no pinned version".format(tool))

    # Backend tools such as `github:owner/name` install an executable named
    # after the project. One that puts only some of its executables on PATH
    # through `filter_bins` is known by the first of them.
    executable = pin.get("exe")
    if executable == None:
        bins = pin.get("filter_bins", "")
        if type(bins) == "string":
            bins = bins.split(",")
        bins = [b.strip() for b in bins if b.strip()]
        executable = bins[0] if bins else tool.split(":")[-1].split("/")[-1]
    return pin["version"], executable

def _targets(tool, pin):
    pin = pin[0] if type(pin) == "list" and pin else pin
    targets = pin.get("targets", "") if type(pin) == "dict" else ""
    if type(targets) == "string":
        targets = [t.strip() for t in targets.split(",")]
    if type(targets) != "list":
        fail("{} has a malformed targets option".format(tool))
    return [t for t in targets if t]

def _repository(tool):
    return "mise_" + "".join([c if c.isalnum() else "_" for c in tool.elems()])

def _mise_impl(mctx):
    configs = [tag.file for module in mctx.modules if module.is_root for tag in module.tags.config]
    if len(configs) != 1:
        fail("The root module must call mise.config exactly once")
    executables = {}
    for tool, pin in toml.decode(mctx.read(configs[0])).get("tools", {}).items():
        version, executable = _pin(tool, pin)
        name = _repository(tool)
        if tool == "go":
            mise_go(name = name, tool = tool, version = version)
        elif tool == "node":
            mise_node(name = name, tool = tool, version = version)
        elif tool == "rust":
            mise_rust(name = name, tool = tool, version = version, targets = _targets(tool, pin))
        else:
            mise_tool(name = name, tool = tool, version = version, executable = executable)
            executables[executable] = name
    mise_hub(name = "mise", tools = executables)

    # Extra Rust installs that are not the pinned default, such as a nightly with
    # rustc-dev. Each one is selected only when --@rules_rust//rust/toolchain/channel
    # names its channel, so it never replaces the default toolchain.
    for module in mctx.modules:
        if not module.is_root:
            continue
        for tag in module.tags.rust_channel:
            mise_rust(
                name = tag.name,
                tool = "rust",
                version = tag.version,
                targets = tag.targets,
                channel = tag.channel,
            )
            mise_rust_toolchains(
                name = tag.name + "_toolchains",
                rust = tag.name,
                channel = tag.channel,
                targets = tag.targets,
            )

mise = module_extension(
    implementation = _mise_impl,
    doc = "Creates one lazily fetched repository per tool pinned in the mise configuration.",
    tag_classes = {
        "config": tag_class(attrs = {"file": attr.label(mandatory = True, allow_single_file = True)}),
        "rust_channel": tag_class(attrs = {
            "name": attr.string(mandatory = True),
            "version": attr.string(mandatory = True, doc = "The rustup toolchain name, such as nightly-2026-04-16."),
            "channel": attr.string(mandatory = True, values = ["beta", "nightly"]),
            "targets": attr.string_list(doc = "Installed cross-compilation targets for this Rust channel."),
        }),
    },
)
