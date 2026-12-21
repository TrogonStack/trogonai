from __future__ import annotations

import os

from openenv.harbor import seams

from trogonai_harbor.seam import (
    CREDENTIAL_ENV,
    IMPORT_PATH,
    SEAM_NAME,
    register,
)


def test_registration_is_idempotent_and_does_not_touch_process_env() -> None:
    previous = seams.SEAMS.get(SEAM_NAME)
    try:
        assert register() == SEAM_NAME
        assert register() == SEAM_NAME
        seam = seams.get(SEAM_NAME)
        assert seam.import_path == IMPORT_PATH
        assert seam.status == "untested"

        model_name, kwargs, agent_env, proc_env = seam.resolve(
            base_url="https://capture.example.test",
            session="session-abc",
            model="Qwen/Qwen3.5-2B",
            step_limit=7,
        )

        assert model_name == "Qwen3.5-2B"
        assert kwargs == {
            "capture_base_url": "https://capture.example.test",
            "model_alias": "Qwen3.5-2B",
            "credential_env": CREDENTIAL_ENV,
            "provider_id": "openenv-capture",
            "max_agent_steps": 7,
        }
        assert agent_env == {
            CREDENTIAL_ENV: "session-abc",
        }
        # The credential is agent-phase scoped, never process-global.
        assert proc_env == {}
        assert CREDENTIAL_ENV not in os.environ
    finally:
        if previous is None:
            seams.SEAMS.pop(SEAM_NAME, None)
        else:
            seams.SEAMS[SEAM_NAME] = previous


def test_custom_import_path_resolves_to_the_registered_seam() -> None:
    previous = seams.SEAMS.get(SEAM_NAME)
    try:
        register()
        seam = seams.get(IMPORT_PATH)
        assert seam.name == IMPORT_PATH
        assert seam.import_path == IMPORT_PATH
        assert seam.status == "untested"
        assert seam.kwargs is not None
        assert seam.kwargs("https://capture.example.test", "s", "m") == {
            "capture_base_url": "https://capture.example.test",
            "model_alias": "m",
            "credential_env": CREDENTIAL_ENV,
            "provider_id": "openenv-capture",
        }
    finally:
        if previous is None:
            seams.SEAMS.pop(SEAM_NAME, None)
        else:
            seams.SEAMS[SEAM_NAME] = previous
