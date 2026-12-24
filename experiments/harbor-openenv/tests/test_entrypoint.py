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

from trogonai_harbor import agent as agent_module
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


@pytest.mark.parametrize(("engine", "seen"), [(None, "off"), ("djs", "djs")])
def test_the_script_engine_reaches_the_agent_only_when_asked_for(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, engine: str | None, seen: str
) -> None:
    monkeypatch.delenv("TROGONAI_AGENT_SCRIPT_SANDBOX", raising=False)
    binary = _session_binary(
        tmp_path,
        'printf "%s" "${TROGONAI_AGENT_SCRIPT_SANDBOX:-off}" > "$PWD/engine.txt"\n'
        "printf '%s\\n' '{\"exit_code\": 0}'\n",
    )
    environment = LocalEnvironment(tmp_path / "workspace", tmp_path / "logs")
    agent = _session_agent(tmp_path, binary, script_engine=engine)
    context = AgentContext()
    asyncio.run(agent.run("Create answer.txt", environment, context))
    assert (tmp_path / "workspace" / "engine.txt").read_text() == seen
    assert context.metadata["trogonai_agent"]["script_engine"] == engine


def _session_binary(tmp_path: Path, body: str) -> Path:
    binary = tmp_path / "trogonai"
    binary.write_text("#!/bin/bash\n" + body)
    binary.chmod(0o700)
    return binary


def _session_agent(tmp_path: Path, binary: Path, **overrides) -> TrogonAIAgent:
    return TrogonAIAgent(
        logs_dir=tmp_path / "logs",
        environment_logs_dir=tmp_path / "logs",
        model_name="scripted-model",
        extra_env={
            CREDENTIAL_ENV: "session-fixture",
            PROFILE_ENV: str(tmp_path / "profile"),
        },
        capture_base_url="http://127.0.0.1:8000",
        binary_path=str(binary),
        version="0.0.1",
        **overrides,
    )


def test_keep_sessions_is_opt_in_and_saves_timeout_events(tmp_path: Path) -> None:
    binary = _session_binary(
        tmp_path,
        'printf "%s\\n" "$@" > "$PWD/argv.txt"\n'
        'mkdir -p "$TROGONAI_AGENT_HOME/sessions/sess-1"\n'
        'printf \'%s\\n\' \'{"type":"tool_call","name":"shell"}\' '
        '> "$TROGONAI_AGENT_HOME/sessions/sess-1/events.jsonl"\n'
        'printf \'{"type":"refusal","secret":"%s"}\\n\' '
        '"$TROGONAI_HARBOR_API_KEY" '
        '>> "$TROGONAI_AGENT_HOME/sessions/sess-1/events.jsonl"\n'
        'printf \'%s\\n\' \'{"exit_code":124,"error":"TimedOut"}\'\n'
        "exit 124\n",
    )

    off = tmp_path / "off"
    environment = LocalEnvironment(off / "workspace", off / "logs")
    agent = _session_agent(off, binary)
    asyncio.run(agent.run("Create answer.txt", environment, AgentContext()))
    assert "--no-save" in (off / "workspace" / "argv.txt").read_text().splitlines()
    assert not (off / "logs" / "sessions").exists()

    on = tmp_path / "on"
    environment = LocalEnvironment(on / "workspace", on / "logs")
    agent = _session_agent(on, binary, keep_sessions=True)
    context = AgentContext()
    asyncio.run(agent.run("Create answer.txt", environment, context))
    assert "--no-save" not in (on / "workspace" / "argv.txt").read_text().splitlines()
    assert context.metadata["trogonai_agent"]["keep_sessions"] is True

    events = on / "logs" / "sessions" / "sess-1" / "events.jsonl"
    text = events.read_text()
    assert '"tool_call"' in text
    assert '"refusal"' in text
    assert "[redacted]" in text
    assert "session-fixture" not in text
    assert events.stat().st_mode & 0o077 == 0
    assert not list((on / "logs" / "sessions").rglob("settings.json"))


def test_keep_sessions_snapshots_while_the_agent_is_running(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(agent_module, "SESSION_SNAPSHOT_INTERVAL_SECONDS", 0.05)
    binary = _session_binary(
        tmp_path,
        'mkdir -p "$TROGONAI_AGENT_HOME/sessions/sess-1"\n'
        "printf '%s\\n' '{\"type\":\"started\"}' "
        '> "$TROGONAI_AGENT_HOME/sessions/sess-1/events.jsonl"\n'
        "sleep 0.6\n"
        "printf '%s\\n' '{\"type\":\"finished\"}' "
        '>> "$TROGONAI_AGENT_HOME/sessions/sess-1/events.jsonl"\n'
        "printf '%s\\n' '{\"exit_code\":0}'\n",
    )
    workspace = tmp_path / "workspace"
    logs = tmp_path / "logs"
    environment = LocalEnvironment(workspace, logs)
    agent = _session_agent(tmp_path, binary, keep_sessions=True)
    events = logs / "sessions" / "sess-1" / "events.jsonl"

    async def run() -> None:
        task = asyncio.create_task(
            agent.run("Create answer.txt", environment, AgentContext())
        )
        for _ in range(100):
            if events.exists() and '"started"' in events.read_text():
                break
            await asyncio.sleep(0.02)
        assert events.exists() and '"started"' in events.read_text()
        assert not task.done()
        await task

    asyncio.run(run())
    text = events.read_text()
    assert '"started"' in text
    assert '"finished"' in text


class HangingEnvironment(LocalEnvironment):
    def __init__(self, workspace: Path, logs: Path, profile: Path) -> None:
        super().__init__(workspace, logs)
        self.profile = profile

    async def exec(
        self,
        command: str,
        cwd: str | None = None,
        env: dict[str, str] | None = None,
        timeout_sec: int | None = None,
        user: str | int | None = None,
    ) -> SimpleNamespace:
        if "snap=$!" in command:
            session = self.profile / "sessions" / "sess-timeout"
            session.mkdir(parents=True, exist_ok=True)
            (session / "events.jsonl").write_text(
                '{"type":"tool_call","name":"shell"}\n', encoding="utf-8"
            )
            await asyncio.sleep(60)
        return await super().exec(
            command, cwd=cwd, env=env, timeout_sec=timeout_sec, user=user
        )


def test_keep_sessions_saves_events_when_the_run_is_cancelled(tmp_path: Path) -> None:
    binary = _session_binary(tmp_path, "exit 0\n")
    profile = tmp_path / "profile"
    environment = HangingEnvironment(tmp_path / "workspace", tmp_path / "logs", profile)
    agent = _session_agent(tmp_path, binary, keep_sessions=True)

    async def run() -> None:
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(
                agent.run("Create answer.txt", environment, AgentContext()),
                timeout=0.1,
            )

    asyncio.run(run())
    events = tmp_path / "logs" / "sessions" / "sess-timeout" / "events.jsonl"
    assert '"tool_call"' in events.read_text()
