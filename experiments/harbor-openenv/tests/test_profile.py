from __future__ import annotations

import json

import pytest

from trogonai_harbor.agent import TrogonAIAgent


def make_agent(tmp_path, **overrides):
    values = {
        "logs_dir": tmp_path / "logs",
        "model_name": "scripted-model",
        "extra_env": {"TROGONAI_HARBOR_API_KEY": "session-test"},
        "capture_base_url": "https://capture.example.test",
        "model_alias": "scripted-model",
        "credential_env": "TROGONAI_HARBOR_API_KEY",
        "provider_id": "openenv-capture",
        "max_agent_steps": 5,
        "max_duration_seconds": 60,
    }
    values.update(overrides)
    return TrogonAIAgent(**values)


def test_profile_points_at_capture_with_a_bearer_env_reference(tmp_path) -> None:
    agent = make_agent(tmp_path)
    settings = agent._settings()
    provider = settings["providers"]["openenv-capture"]

    assert settings["session_titles"] is False
    assert provider["protocol"] == "openai-chat-completions"
    assert provider["base_url"] == "https://capture.example.test/v1"
    assert provider["auth"] == {
        "type": "bearer",
        "env": "TROGONAI_HARBOR_API_KEY",
    }
    assert provider["model_metadata"]["scripted-model"] == {
        "context_window": 32768,
        "max_output_tokens": 8192,
        "supports_tool_use": True,
    }
    assert "session-test" not in json.dumps(settings)


def test_loopback_http_capture_is_allowed(tmp_path) -> None:
    agent = make_agent(tmp_path, capture_base_url="http://127.0.0.1:8300")
    assert agent._capture_api_base() == "http://127.0.0.1:8300/v1"


def test_non_loopback_http_capture_is_refused(tmp_path) -> None:
    with pytest.raises(ValueError, match="must use HTTPS"):
        make_agent(tmp_path, capture_base_url="http://capture.example.test")


def test_outcome_keeps_agent_exit_and_limits_separate_from_reward(tmp_path) -> None:
    agent = make_agent(tmp_path)
    outcome = agent._outcome(
        result={
            "exit_code": 6,
            "error": "StepLimit",
            "final_output": "partial",
            "resolved_provider": {"name": "openenv-capture"},
            "session_id": "agent-session",
            "steps": 3,
            "tool_calls": [{"name": "write_file"}],
            "usage": {"input_tokens": 10, "output_tokens": 2},
        },
        process_exit_code=6,
        profile=agent._profile_dir(),
        model="scripted-model",
    )

    assert outcome["agent_exit_code"] == 6
    assert outcome["process_exit_code"] == 6
    assert outcome["agent_error"] == "StepLimit"
    assert outcome["model_alias"] == "scripted-model"
    assert outcome["max_agent_steps"] == 5
    assert outcome["max_duration_seconds"] == 60
    assert outcome["credential_env"] == "TROGONAI_HARBOR_API_KEY"
    assert "session-test" not in outcome["profile_dir"]
    assert "reward" not in outcome
    assert "session-test" not in json.dumps(outcome)


def test_the_default_archive_comes_from_the_component_tagged_release(tmp_path) -> None:
    agent = make_agent(tmp_path, version="1.2.3")
    assert agent._artifact_url("linux-x86_64") == (
        "https://github.com/TrogonStack/trogonai/releases/download/"
        "trogonai-agent%40v1.2.3/trogonai-linux-x86_64.tar.gz"
    )


def test_keep_sessions_is_off_by_default_and_opt_in_from_the_env(
    tmp_path, monkeypatch
) -> None:
    assert make_agent(tmp_path).options.keep_sessions is False
    monkeypatch.setenv("TROGONAI_AGENT_KEEP_SESSIONS", "1")
    assert make_agent(tmp_path).options.keep_sessions is True
