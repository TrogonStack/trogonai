"""Inspect the tools for selected repository checks without launching a producer."""

import json
import os
import re
import shutil
from pathlib import Path

import diagnostics
import evidence as ev
import release
from repository_inputs import HYDRO, TLC

PROVIDER_IMAGES = json.loads(
    (ev.ROOT / "projects/verification-platform/integrations/provider-images.json").read_text()
)


def _query(*command):
    # Match the producer's environment. Keep signing agents, provider access
    # and user overrides of the selected toolchain out of version probes.
    env = {
        key: os.environ[key]
        for key in ("HOME", "PATH", "TMPDIR", "CARGO_HOME", "RUSTUP_HOME", "XDG_CACHE_HOME")
        if key in os.environ
    }
    env.update(MISE_OFFLINE="1", MISE_AUTO_INSTALL="0", MISE_EXEC_AUTO_INSTALL="0", RUSTUP_AUTO_INSTALL="0")
    try:
        return ev.run_bounded(command, 3, env).decode().strip()
    except (ValueError, OSError):
        return ""


def _row(name, required, actual, ready, advice):
    return {
        "name": name,
        "required": required,
        "actual": actual,
        "ready": ready,
        "advice": "" if ready else advice,
    }


def _version(tool, pin, advice, *prefix):
    actual = diagnostics.version(tool, _query(*prefix, tool, "--version"))
    ready = actual is not None and (pin is None or actual == pin)
    return _row(tool, pin or "installed", actual or "unavailable", ready, advice)


def _cached_image(cli, image):
    return bool(re.fullmatch(
        r"sha256:[0-9a-f]{64}", _query(*cli, "image", "inspect", "--format", "{{.Id}}", image)
    ))


def _docker(image):
    yield _version("docker", None, "Install the Docker CLI.")
    # The producer strips Docker overrides. Inspect only the local endpoint of
    # its default context and pin both read-only queries to that same socket.
    endpoint = os.environ.get("DOCKER_HOST", "")
    if not endpoint or endpoint.startswith("unix:///"):
        endpoint = _query("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    local = endpoint.startswith("unix:///")
    cli = ("docker", "--host", endpoint)
    version = _query(*cli, "version", "--format", "{{.Server.Version}}") if local else ""
    ready = bool(re.fullmatch(diagnostics.VERSION, version))
    unavailable = "remote-skipped" if endpoint and not local else "unavailable"
    yield _row(
        "docker-engine",
        "local",
        version if ready else unavailable,
        ready,
        "Start Docker and select a local Unix socket context.",
    )
    found = ready and _cached_image(cli, image)
    yield _row(
        "java-image",
        image,
        image if found else ("uncached" if ready else "skipped"),
        found,
        "Pull the pinned Java image on the local Docker engine." if ready else "Restore local Docker first.",
    )


def _provider_images():
    # The Scheduler operator retains DOCKER_HOST but strips DOCKER_CONTEXT.
    host = os.environ.get("DOCKER_HOST", "")
    cli = ("docker", "--host", host) if host else ("docker",)
    default = (not host or host.startswith("unix:///")) and _query(*cli, "context", "show") == "default"
    endpoint = _query("docker", "context", "inspect", "default", "--format", "{{.Endpoints.docker.Host}}") if default else ""
    local = endpoint.startswith("unix:///")
    yield _row(
        "docker-context", "default", "default" if local else "unavailable", local,
        "Select the default Docker context with a local Unix socket.",
    )
    if not local:
        return
    for name, image in (
        ("registry-image", PROVIDER_IMAGES["registry"]),
        ("kind-image", PROVIDER_IMAGES["kind_node"]),
        ("alpine-image", PROVIDER_IMAGES["alpine"]),
    ):
        found = _cached_image(("docker", "--host", host or endpoint), image)
        yield _row(name, image, image if found else "uncached", found, f"Check the local Docker engine and cache {image}.")


def _hydro(pin):
    blocked = any(os.environ.get(k) for k in ("GITHUB_ACTIONS", "CI"))
    advice = "Run Hydro in a trusted local checkout outside CI."
    yield _row("hydro", "local", "CI" if blocked else "local", not blocked, advice)
    for tool in ("rustc", "cargo"):
        if blocked:
            yield _row(tool, pin, "skipped", False, advice)
        else:
            yield _version(
                tool,
                pin,
                "Install the pinned Rust toolchain in the Hydro project.",
                "mise",
                "-C",
                str(HYDRO),
                "exec",
                "--",
            )


def _executable(path):
    return path.is_absolute() and path.is_file() and os.access(path, os.X_OK)


def _header(path, magic, size):
    try:
        if path.is_absolute() and path.is_file():
            with path.open("rb") as stream:
                data = stream.read(size)
                return len(data) == size and data.startswith(magic)
    except OSError:
        pass
    return False


def scheduler_tools(root, session, project):
    """Inspect the operator's inputs without launching a provider or loading the model."""

    def check(name, required, ready, advice):
        return _row(name, required, "present" if ready else "unavailable", ready, advice)

    providers = os.environ.get("VERIFY_DASHBOARD_PROVIDERS") == "1"
    if providers and os.environ.get("VERIFY_SHARED_INCARNATION"):
        yield check("providers", "isolated", False, "Provider exercises require an isolated release")
    atlas = Path(os.environ.get("ATLAS_CHECKOUT", ""))
    proof = Path(os.environ.get("AENEAS_DIR", ""))
    model = Path(os.environ.get("VERIFY_MODEL_FILE", ""))
    prepare = 'Run mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --signed'
    if providers:
        prepare += " --providers"
    yield check(
        "ATLAS_CHECKOUT",
        "trogon-atlas",
        _executable(atlas / "rsworkspace/target/debug/trogon-atlas"),
        "Set ATLAS_CHECKOUT to the absolute Atlas checkout path. " + prepare,
    )
    yield check(
        "AENEAS_DIR",
        "charon and charon-driver",
        all(_executable(proof / name) for name in ("charon", "charon-driver")),
        "Set AENEAS_DIR to the absolute path of the prepared Scheduler proof tools.",
    )
    yield check(
        "VERIFY_MODEL_FILE",
        "GGUF header",
        _header(model, b"GGUF", 24),
        "Set VERIFY_MODEL_FILE to the absolute path of a readable local GGUF model.",
    )
    commands = [
        "git",
        "mise",
        "openssl",
        "ssh-keygen",
        "nats-server",
        "llama-server",
        "cargo",
        "rustfmt",
        "rustup",
    ]
    binaries = ["trogon-verification", "board-dev", "trogonai-agent"]
    # Harness validates the whole directory before applying the assignment's --tools filter.
    components = [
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
    ]
    if providers:
        commands.extend(["docker", "jq", "node", "python3", "curl", "wash", "kind", "kubectl"])
        binaries.extend(
            [
                "t3code-scheduler",
                "trogon-sandbox-broker",
                "trogon-sandbox-wasmcloud-worker",
                "trogon-sandbox-k8s-worker",
            ]
        )
        components.extend(
            f"sandbox-wasmcloud/trogon-sandbox-wasmcloud-{part}.wasm"
            for part in ("guest-hello", "runner", "stdio")
        )
    for name in commands:
        yield check(name, "executable", bool(shutil.which(name)), f"Install {name} on the operator PATH.")
    if providers and shutil.which("docker"):
        yield from _provider_images()
    target = root / "rsworkspace/target"
    for name in binaries:
        yield check(name, "executable", _executable(target / "debug" / name), prepare)
    for name in components:
        yield check(name, "WebAssembly", _header(target / "components" / name, b"\0asm", 8), prepare)
    try:
        release.journal_config(session, project, root / ".trogonai/verification/evidence")
    except release.DesignUnavailable as error:
        yield check("scheduler-journal", "current receipt", False, str(error))
    else:
        yield check("scheduler-journal", "current receipt", True, "")


def _report(tools):
    return {"stage": "preflight", "ready": all(tool["ready"] for tool in tools), "tools": tools}


def inspect(repo, only: str | None = None) -> dict:
    """Report readiness once per tool, scoped to a check ID or the full project."""
    if repo.profile == "scheduler":
        if only is not None:
            raise ValueError("Selecting a check ID requires the checks profile")
        return _report(list(scheduler_tools(repo.root, repo.session, repo.project)))
    methods = {check["method"] for check in repo.checks if only is None or only == check["id"]}
    if not methods or not methods <= {"lean", "tlc", "hydro"}:
        raise ValueError("Select an existing repository check ID")
    try:
        pins = diagnostics.pins(methods=methods)
        for method in methods:
            key = "hydro-rust" if method == "hydro" else method
            if not re.fullmatch(diagnostics.VERSION, pins[key]):
                raise ValueError
        if "tlc" in methods:
            image = ev.single(r"^readonly JAVA_IMAGE=(eclipse-temurin@sha256:[0-9a-f]{64})$", TLC.read_text())
    except (ValueError, OSError, TypeError, KeyError):
        raise ValueError("Restore the verification tool pins in the trusted installation") from None

    tools = [_version("mise", None, "Install mise and trust the verification tools checkout.")]
    if "lean" in methods:
        tools.append(
            _version(
                "lean",
                pins["lean"],
                "Install the pinned Lean toolchain with mise.",
                "mise",
                "exec",
                ev.TOOLCHAIN,
                "--",
            )
        )
    if "tlc" in methods:
        jar = diagnostics.probe("tlc", pins["tlc"])
        tools.append(
            _row(
                "tlc",
                pins["tlc"],
                jar["version"] or jar["status"],
                jar["status"] == "matched",
                "Cache the pinned TLC jar and verify its SHA-256 digest.",
            )
        )
        tools.extend(_docker(image))
    if "hydro" in methods:
        tools.extend(_hydro(pins["hydro-rust"]))
    return _report(tools)
