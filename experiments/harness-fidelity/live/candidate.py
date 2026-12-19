"""Run a native macOS candidate with no inherited profile or non-recorder network access."""

import re
import sys
from pathlib import Path
from urllib.parse import urlsplit

from observe import config
from pi_shell import install_shell
from variants import RESUMES

SESSION_MARKER = b"TROGONAI_SESSION_ID="
SUMMARY_RESERVE = 16_384
MODEL_OUTPUT_LIMIT = 64_000


def model_output_limit(window):
    """Leave space for input without treating the compaction trigger as an output cap."""
    if window <= SUMMARY_RESERVE:
        raise ValueError("fixture needs input space beyond the summary reserve")
    return min(MODEL_OUTPUT_LIMIT, max(SUMMARY_RESERVE, window - SUMMARY_RESERVE))


def resume_native(cmd, stderr, task):
    markers = [
        line.removeprefix(SESSION_MARKER)
        for line in stderr.splitlines()
        if line.startswith(SESSION_MARKER)
    ]
    if (
        len(markers) != 1
        or markers[0] in (b".", b"..")
        or not re.fullmatch(rb"[A-Za-z0-9._-]{1,255}", markers[0])
    ):
        return None
    return [*cmd[:-3], "--resume", markers[0].decode("ascii"), "--", task]


def bash_files():
    # The system Bash 3 and the reference Bash 5 export variables in different orders.
    prefix = Path("/opt/homebrew")
    cellar = (prefix / "Cellar").resolve(strict=True)
    files = []
    for package, name in (
        ("bash", "bin/bash"),
        ("readline", "lib/libreadline.8.dylib"),
        ("readline", "lib/libhistory.8.dylib"),
        ("ncurses", "lib/libncursesw.6.dylib"),
        ("gettext", "lib/libintl.8.dylib"),
    ):
        path = (prefix / "opt" / package / name).resolve(strict=True)
        versions = cellar / package
        if (
            not path.is_file()
            or path.parent.parent.parent != versions
            or path.parent.name != Path(name).parent.name
        ):
            raise ValueError("unexpected Bash installation")
        if package == "bash" and not path.parent.parent.name.startswith("5."):
            raise ValueError("controlled Pi requires Bash 5")
        files.append(path)
    return tuple(files)


def confined(binary, home, private, work, api, *, shell_files=()):
    target = urlsplit(api)
    if sys.platform != "darwin" or target.hostname != "127.0.0.1" or not target.port:
        raise ValueError("the native adapter requires macOS and a loopback recorder")
    policy = """
    (version 1)
    (deny default)
    (import "system.sb")
    (allow process-exec process-fork signal sysctl-read mach-lookup
           file-read-metadata file-map-executable)
    (allow file-read* (subpath "/System") (subpath "/usr") (subpath "/bin")
           (subpath "/sbin") (subpath "/private/etc") (subpath "/dev")
           (subpath "/Library/Developer") (literal (param "BINARY")))
    ; Native private storage opens each ancestor directory without following links.
    (allow file-read-data (literal "/") (literal "/private") (literal "/private/tmp")
           (literal (param "ROOT")) (literal (param "TREE")))
    (allow file-read* file-write* (subpath (param "WORK")) (subpath (param "HOME"))
           (subpath (param "TEMP")) (literal "/dev/null"))
    (allow network-outbound (remote ip "localhost:PORT"))
    """.replace("PORT", str(target.port))
    grants = []
    for index, path in enumerate(shell_files):
        grants.extend(["-D", f"BASH{index}={path}"])
        policy += f'\n(allow file-read* (literal (param "BASH{index}")))'
    return [
        "/usr/bin/sandbox-exec",
        *grants,
        "-D",
        "BINARY=" + str(Path(binary).resolve()),
        "-D",
        "ROOT=" + str(private.parent),
        "-D",
        "TREE=" + str(home.parent),
        "-D",
        "WORK=" + str(work),
        "-D",
        "HOME=" + str(home),
        "-D",
        "TEMP=" + str(private),
        "-p",
        policy,
        str(binary),
    ]


def native(
    binary, home, private, work, api, model, record, env, task, *, controlled=False
):
    config(
        home / ".trogonai-agent/settings.json",
        {
            "provider": "loopback",
            "models": {"loopback": model},
            "session_titles": False,
            "context": False,
            "providers": {
                "loopback": {
                    "protocol": "openai-responses",
                    "base_url": api,
                    "auth": {"type": "bearer", "env": "LOOPBACK_KEY"},
                    "model_metadata": {
                        model: {
                            "context_window": record["model"]["context_window"],
                            "max_output_tokens": model_output_limit(
                                record["model"]["context_window"]
                            ),
                            "supports_tool_use": True,
                            "supports_vision": record["model"]["supports_images"],
                            "reasoning_efforts": ["low", "medium", "high"],
                        }
                    },
                }
            },
        },
    )
    # The system python3 shim delegates to Xcode and writes a cache outside
    # TMPDIR. Select the standalone tools only for the two generator probes.
    if record["case_id"] in {"fh.bash.output-recovery", "pi.bash.tail-recovery"}:
        directory = Path("/Library/Developer/CommandLineTools/usr/bin")
        if not (directory / "python3").is_file():
            raise ValueError("long-output probes require standalone command line tools")
        env["PATH"] = f"{directory}:/usr/bin:/bin"
        if record["case_id"] == "fh.bash.output-recovery":
            with (home / ".bash_profile").open("x") as profile:
                profile.write(f"export PATH={env['PATH']}\n")
    env.update(
        TROGONAI_AGENT_DISABLE_KEYCHAIN="1",
        TROGONAI_AGENT_AUTO_UPGRADE="0",
        TROGONAI_AGENT_BENCH="1",
    )
    shell_files = ()
    if controlled and record["case_id"].startswith("pi."):
        shell_files = bash_files()
        install_shell(private, env, shell_files[0])
    cmd = confined(binary, home, private, work, api, shell_files=shell_files)
    if record["case_id"] in RESUMES:
        return [*cmd, "--print-session-id", "--", task]
    return [*cmd, task]
