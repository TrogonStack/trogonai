"""`mise run check:harness-sealed`: what harness:sealed lets through."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SEALED = Path(__file__).resolve().parents[2] / "tasks/harness/sealed"
MISSING = shutil.which("ssh-agent") is None or (sys.platform != "darwin" and shutil.which("bwrap") is None)


@unittest.skipIf(MISSING, "needs ssh-agent, and bwrap on Linux")
class Sealed(unittest.TestCase):
    def setUp(self) -> None:
        # Short, so the agent socket fits in a unix address.
        self.dir = Path(tempfile.mkdtemp(prefix="sealed-")).resolve()
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)

    def sealed(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SEALED), *args],
            cwd=self.dir,
            env=os.environ | env,
            capture_output=True,
            text=True,
            timeout=300,
        )

    def test_github_and_ssh_credentials_stay_out(self) -> None:
        socket = self.dir / "agent.sock"
        agent = subprocess.Popen(["ssh-agent", "-D", "-a", str(socket)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(agent.wait)
        self.addCleanup(agent.terminate)
        # Without a live agent, "ssh-add=2" below would prove nothing.
        live = os.environ | {"SSH_AUTH_SOCK": str(socket)}
        for _ in range(200):
            if subprocess.run(["ssh-add", "-l"], env=live, capture_output=True).returncode == 1:
                break
            time.sleep(0.05)
        else:
            self.fail("ssh-agent did not start")
        script = (
            'echo "token=${GH_TOKEN:-none}${GITHUB_TOKEN:-none} agent=${SSH_AUTH_SOCK:-none}";'
            ' SSH_AUTH_SOCK="$1" ssh-add -l >/dev/null 2>&1; echo "ssh-add=$?";'
            ' if command -v gh >/dev/null; then gh auth status >/dev/null 2>&1; echo "gh=$?"; fi;'
            ' echo "helper=[$(git config credential.helper)]"'
        )
        run = self.sealed(
            "--", "sh", "-c", script, "sh", str(socket),
            GH_TOKEN="ghp_fake", GITHUB_TOKEN="ghp_fake", SSH_AUTH_SOCK=str(socket),
        )  # fmt: skip
        self.assertIn("token=nonenone agent=none", run.stdout, run.stderr)
        self.assertIn("ssh-add=2", run.stdout)
        if shutil.which("gh"):
            self.assertIn("gh=1", run.stdout)
        self.assertIn("helper=[]", run.stdout)

    def test_a_token_cannot_be_passed_back_in(self) -> None:
        run = self.sealed("--pass-env", "GH_TOKEN", "--", "true", GH_TOKEN="ghp_fake")
        self.assertEqual(run.returncode, 2, run.stderr)

    def test_the_command_runs_only_when_every_mcp_server_is_ready(self) -> None:
        config = self.dir / "mcp.json"
        config.write_text('{"mcpServers": {"one": {}, "two": {}, "off": {"enabled": false}}}')
        agent = self.dir / "trogonai-agent"
        for states, code in (
            ({"one": "ready", "two": "ready", "off": "disabled"}, 0),
            ({"one": "ready", "two": "failed"}, 3),
            ({"one": "ready"}, 3),
        ):
            with self.subTest(states=states):
                lines = "".join(f"  {name} source=profile status={state}\n" for name, state in states.items())
                agent.write_text(f"#!/bin/sh\ncat <<'END'\nMCP health:\n{lines}END\n")
                agent.chmod(0o755)
                run = self.sealed("--mcp-config", str(config), "--agent", str(agent), "--", "echo", "ran")
                self.assertEqual(run.returncode, code, run.stderr)
                self.assertEqual("ran" in run.stdout, code == 0)


if __name__ == "__main__":
    unittest.main()
