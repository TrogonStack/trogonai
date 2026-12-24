"""Place the platform's Bash 5 at the same disposable path on both sides."""

import json
from pathlib import Path


def install_shell(private, env, executable):
    shell = private / "bin/bash"
    shell.parent.mkdir(mode=0o700)
    shell.symlink_to(executable)
    env["PATH"] = f"{shell.parent}:{env['PATH']}"
    return shell


def reference_shell(home, private, env):
    shell = install_shell(private, env, Path("/bin/bash"))
    with (home / ".pi/agent/settings.json").open("x") as stream:
        json.dump({"shellPath": str(shell)}, stream)
