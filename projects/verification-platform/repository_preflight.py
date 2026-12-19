"""Inspect the tools for selected repository checks without launching a producer."""

import os
import re

import diagnostics
import evidence as ev
from repository_inputs import HYDRO, TLC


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
    found = ready and re.fullmatch(
        r"sha256:[0-9a-f]{64}", _query(*cli, "image", "inspect", "--format", "{{.Id}}", image)
    )
    yield _row(
        "java-image",
        image,
        image if found else ("uncached" if ready else "skipped"),
        bool(found),
        "Pull the pinned Java image on the local Docker engine." if ready else "Restore local Docker first.",
    )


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


def inspect(repo, only: str | None = None) -> dict:
    """Report readiness once per tool, scoped to a check ID or the full project."""
    if repo.profile != "checks":
        raise ValueError("Preflight requires the checks profile")
    methods = {check["method"] for check in repo.checks if only is None or only == check["id"]}
    if not methods or not methods <= {"lean", "tlc", "hydro"}:
        raise ValueError("Select an existing repository check ID")
    try:
        pins = diagnostics.pins()
        for key in ("lean", "hydro-rust", "tlc"):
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
    return {"stage": "preflight", "ready": all(tool["ready"] for tool in tools), "tools": tools}
