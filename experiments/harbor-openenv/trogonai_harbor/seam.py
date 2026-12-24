"""The one piece of per-agent knowledge OpenEnv needs: the capture wiring.

OpenEnv's ``custom(import_path)`` refuses an arbitrary installed agent unless
``openenv.harbor.seams.SEAMS`` has an entry for it. We register this seam
in-process from the repo-owned bootstrap instead of editing the installed
OpenEnv package.

The credential is the capture session id. It travels only through
``Seam.agent_env``, which Harbor scopes to the agent phase, so it never reaches
the verifier. ``Seam.env`` is deliberately empty: a process-global credential
would leak into the grader.
"""

from __future__ import annotations

from typing import Any

SEAM_NAME = "trogonai-agent"
PROVIDER_ID = "openenv-capture"
CREDENTIAL_ENV = "TROGONAI_HARBOR_API_KEY"
PROFILE_ENV = "TROGONAI_AGENT_HOME"
MAX_STEPS_ENV = "TROGONAI_AGENT_MAX_AGENT_STEPS"
SCRIPT_ENGINE_ENV = "TROGONAI_AGENT_SCRIPT_SANDBOX"
IMPORT_PATH = "trogonai_harbor.agent:TrogonAIAgent"


def _kwargs(base_url: str, session: str, model: str) -> dict[str, Any]:
    """Constructor kwargs for the installed agent.

    ``session`` is intentionally not here: the credential belongs in
    ``agent_env`` so Harbor injects it only into agent-phase commands.
    """
    return {
        "capture_base_url": base_url,
        "model_alias": model,
        "credential_env": CREDENTIAL_ENV,
        "provider_id": PROVIDER_ID,
    }


def _step_limit(limit: int) -> dict[str, Any]:
    """Native step cap, passed as an agent option and applied to the CLI env."""
    return {"max_agent_steps": limit}


def build_seam() -> Any:
    from openenv.harbor.seams import Seam

    return Seam(
        name=SEAM_NAME,
        dialect="openai_chat",
        model_fmt="{model}",
        import_path=IMPORT_PATH,
        agent_env={
            CREDENTIAL_ENV: "{session}",
        },
        env={},
        kwargs=_kwargs,
        step_limit=_step_limit,
        status="untested",
        notes=(
            "Native trogonai-agent. The capture URL and per-rollout session id "
            "are written to an isolated TROGONAI_AGENT_HOME profile; the session "
            "id is the bearer credential. Not yet qualified end to end."
        ),
    )


def register(*, replace_existing: bool = False) -> str:
    """Register the seam in OpenEnv's in-process registry.

    Re-registering the same repo-owned seam is idempotent. A different seam
    already using the name is refused unless ``replace_existing`` is set, so a
    caller cannot silently shadow an upstream entry.
    """
    from openenv.harbor import seams

    existing = seams.SEAMS.get(SEAM_NAME)
    if existing is not None and not replace_existing:
        if existing.import_path == IMPORT_PATH:
            return SEAM_NAME
        raise RuntimeError(
            f"{SEAM_NAME!r} is already registered by {existing.import_path!r}; "
            "pass replace_existing=True to override it"
        )
    seams.SEAMS[SEAM_NAME] = build_seam()
    return SEAM_NAME
