from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
from pathlib import Path
from types import SimpleNamespace

import pytest
from harbor.models.agent.context import AgentContext

from trogonai_harbor.agent import TrogonAIAgent
from trogonai_harbor.scripted import ScriptedUpstream
from trogonai_harbor.seam import CREDENTIAL_ENV, PROFILE_ENV, SEAM_NAME


class LocalEnvironment:
    """A Harbor environment that runs commands on the host.

    It is deliberately small: the real adapter still builds the profile, the
    command, and the outcome. Only the sandbox boundary is replaced.
    """

    default_user = None

    def __init__(self, workspace: Path, logs: Path) -> None:
        self.workspace = workspace
        self.logs = logs
        self.task_env_config = SimpleNamespace(workdir=str(workspace))
        workspace.mkdir(parents=True, exist_ok=True)
        logs.mkdir(parents=True, exist_ok=True)

    async def exec(
        self,
        command: str,
        cwd: str | None = None,
        env: dict[str, str] | None = None,
        timeout_sec: int | None = None,
        user: str | int | None = None,
    ) -> SimpleNamespace:
        merged = os.environ.copy()
        merged.update(env or {})
        completed = await asyncio.to_thread(
            subprocess.run,
            ["bash", "-lc", command],
            cwd=cwd or self.workspace,
            env=merged,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            check=False,
        )
        return SimpleNamespace(
            return_code=completed.returncode,
            stdout=completed.stdout,
            stderr=completed.stderr,
        )

    async def upload_file(self, source_path: str | Path, target_path: str) -> None:
        target = Path(target_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source_path, target)


@pytest.mark.parametrize("exit_code", [4, 6, 124])
def test_adapter_distinguishes_provider_failure_from_budget_stop(
    tmp_path: Path, exit_code: int
) -> None:
    binary = tmp_path / "trogonai"
    binary.write_text(
        f"#!/bin/sh\nprintf '%s\\n' '{{\"exit_code\": {exit_code}}}'\nexit {exit_code}\n"
    )
    binary.chmod(0o700)
    logs = tmp_path / "logs"
    environment = LocalEnvironment(tmp_path / "workspace", logs)
    agent = TrogonAIAgent(
        logs_dir=logs,
        environment_logs_dir=logs,
        model_name="scripted-model",
        capture_base_url="http://127.0.0.1:8000",
        binary_path=str(binary),
        version="0.0.1",
    )
    context = AgentContext()

    async def run() -> None:
        await agent.run("Create answer.txt", environment, context)

    if exit_code == 4:
        with pytest.raises(RuntimeError, match="failed with exit code 4"):
            asyncio.run(run())
    else:
        asyncio.run(run())

    assert context.metadata["trogonai_agent"]["agent_exit_code"] == exit_code
    outcome = json.loads((logs / "trogonai-outcome.json").read_text())
    assert outcome["process_exit_code"] == exit_code


def test_native_cli_round_trip_through_the_adapter(tmp_path) -> None:
    binary = os.environ.get("TROGONAI_AGENT_BINARY")
    if not binary:
        pytest.skip("set TROGONAI_AGENT_BINARY to the built native CLI")
    if not Path(binary).is_file():
        pytest.skip(f"TROGONAI_AGENT_BINARY does not exist: {binary}")

    workspace = tmp_path / "workspace"
    logs = tmp_path / "logs"
    profile = tmp_path / "profile"
    environment = LocalEnvironment(workspace, logs)

    with ScriptedUpstream(
        tool_arguments={"path": "answer.txt", "content": "harbor-smoke-ok"},
        final_text="Done.",
    ) as upstream:
        agent = TrogonAIAgent(
            logs_dir=logs,
            environment_logs_dir=logs,
            model_name="scripted-model",
            extra_env={
                CREDENTIAL_ENV: "session-fixture",
                PROFILE_ENV: str(profile),
            },
            capture_base_url=upstream.base_url,
            model_alias="scripted-model",
            credential_env=CREDENTIAL_ENV,
            provider_id="openenv-capture",
            max_agent_steps=4,
            max_duration_seconds=60,
            binary_path=binary,
            version="0.0.1",
        )

        async def run() -> None:
            await agent.configure(environment)
            context = SimpleNamespace(metadata=None)
            await agent.run(
                "Create answer.txt containing exactly: harbor-smoke-ok",
                environment,
                context,
            )
            return context

        context = asyncio.run(run())

        assert (workspace / "answer.txt").read_text() == "harbor-smoke-ok"
        assert len(upstream.requests) == 2

        first = upstream.requests[0]
        headers = {key.lower(): value for key, value in first.headers.items()}
        assert headers.get("authorization") == "Bearer session-fixture", headers
        tool_names = {
            tool.get("function", {}).get("name")
            for tool in first.body.get("tools") or []
        }
        assert "write_file" in tool_names

        second_messages = upstream.requests[1].body.get("messages") or []
        tool_messages = [
            message for message in second_messages if message.get("role") == "tool"
        ]
        assert tool_messages, "the second request did not carry the tool result"
        assert any(
            "answer.txt" in str(message.get("content")) for message in tool_messages
        )

        outcome = context.metadata["trogonai_agent"]
        assert outcome["agent"] == SEAM_NAME
        assert outcome["agent_exit_code"] == 0
        assert outcome["process_exit_code"] == 0
        assert outcome["model_alias"] == "scripted-model"
        assert outcome["max_agent_steps"] == 4
        assert outcome["max_duration_seconds"] == 60
        assert outcome["credential_env"] == CREDENTIAL_ENV
        assert outcome["profile_dir"] == str(profile)
        assert outcome["result_present"] is True
        assert outcome["model_calls"]["total"] == 2
        assert "session-fixture" not in json.dumps(outcome)

        settings = json.loads(
            (Path(outcome["profile_dir"]) / "settings.json").read_text()
        )
        assert settings["providers"]["openenv-capture"]["base_url"] == upstream.base_url
        saved = json.loads((logs / "trogonai-outcome.json").read_text())
        assert saved["agent_exit_code"] == 0
        assert "session-fixture" not in json.dumps(saved)
