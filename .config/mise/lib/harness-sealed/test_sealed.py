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
DRIVERS = Path(__file__).resolve().parents[4] / "experiments/harness-benchmarks"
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

    def start_agent(self, socket: Path) -> None:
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

    def test_github_and_ssh_credentials_stay_out(self) -> None:
        socket = self.dir / "agent.sock"
        self.start_agent(socket)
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

    def test_a_masked_directory_may_have_any_name_and_hold_the_agent_socket(self) -> None:
        config = self.dir / "c\u00f6nfig"
        config.mkdir()
        (config / "hosts.yml").write_text("secret")
        self.start_agent(config / "agent.sock")
        # Search only: the file is still readable by name, though not listable.
        config.chmod(0o300)
        self.addCleanup(config.chmod, 0o700)
        run = self.sealed(
            "--", "cat", str(config / "hosts.yml"), GH_CONFIG_DIR=str(config), SSH_AUTH_SOCK=str(config / "agent.sock")
        )  # fmt: skip
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertNotIn("secret", run.stdout)

    def test_sigterm_stops_the_command(self) -> None:
        ready = self.dir / "ready"
        script = 'trap \'kill $!; exit 7\' TERM; sleep 30 & touch "$1"; wait'
        wrapper = subprocess.Popen([sys.executable, str(SEALED), "--", "sh", "-c", script, "sh", str(ready)], cwd=self.dir)
        self.addCleanup(wrapper.kill)
        for _ in range(600):
            if ready.exists():
                break
            time.sleep(0.05)
        wrapper.terminate()
        # bwrap does not forward signals; --die-with-parent kills the command.
        self.assertEqual(wrapper.wait(timeout=20), 7 if sys.platform == "darwin" else 143)

    def test_a_token_or_a_variable_the_seal_sets_cannot_be_passed_back_in(self) -> None:
        for name in ("GH_TOKEN", "HOME", "HARNESS_SEALED", "GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"):
            with self.subTest(name=name):
                run = self.sealed("--pass-env", name, "--", "true", **{name: os.environ.get(name, "1")})
                self.assertEqual(run.returncode, 2, run.stderr)

    def test_a_system_git_helper_the_seal_cannot_block_is_refused(self) -> None:
        git = self.dir / "git"
        for helper, code in (("!token-printer", 2), ("\\n/tmp/helper", 2), ("store", 0), ("", 0)):
            with self.subTest(helper=helper):
                git.write_text(f"#!/bin/sh\nprintf 'credential.helper\\n{helper}\\0'\n")
                git.chmod(0o755)
                run = self.sealed("--", "true", PATH=f"{self.dir}{os.pathsep}{os.environ['PATH']}")
                self.assertEqual(run.returncode, code, run.stderr)

    def test_a_driver_enters_the_seal_and_reads_a_masked_profile_from_the_copy(self) -> None:
        config = self.dir / "config"
        config.mkdir()
        profile = config / "settings.json"
        profile.write_text('{"provider": "p", "providers": {"p": {"auth": {"env": "PILOT_KEY"}}}}')
        driver = self.dir / "driver.py"
        driver.write_text(
            f"import os, sys\nfrom pathlib import Path\nsys.path.insert(0, {str(DRIVERS)!r})\n"
            "import sealed\nread = sealed.enter(settings=Path(sys.argv[1]))\n"
            "print(os.environ['HARNESS_SEALED'], os.environ.get('PILOT_KEY'), os.environ.get('OTHER'),"
            " read != Path(sys.argv[1]), read.read_text() == sys.argv[2])\n"
        )
        # Drivers run elsewhere, so servers in the launch directory do not gate them.
        (self.dir / ".mcp.json").write_text('{"mcpServers": {"elsewhere": {}}}')
        env = {name: value for name, value in os.environ.items() if name != "HARNESS_SEALED"}
        run = subprocess.run(
            [sys.executable, str(driver), str(profile), profile.read_text()],
            cwd=self.dir,
            env=env | {"GH_CONFIG_DIR": str(config), "PILOT_KEY": "key", "OTHER": "left-behind"},
            capture_output=True,
            text=True,
            timeout=300,
        )
        self.assertEqual(run.stdout.strip(), "1 key None True True", run.stderr)

    def test_the_command_runs_only_when_every_mcp_server_is_ready(self) -> None:
        config = self.dir / "mcp.json"
        config.write_text('{"mcpServers": {"one": {}, "two": {}, "off": {"enabled": false}}}')
        # The profile's entry wins, so the workspace cannot turn "off" back on.
        (self.dir / ".mcp.json").write_text('{"mcpServers": {"off": {}}}')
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
