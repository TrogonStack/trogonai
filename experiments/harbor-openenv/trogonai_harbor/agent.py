"""Harbor installed-agent adapter for the native ``trogonai-agent`` CLI.

The adapter installs the pinned Linux release (the same archive the
self-upgrader consumes), writes an isolated profile whose only provider is the
OpenEnv capture proxy, and runs ``trogonai-agent ask --json`` in the task
workspace. The agent's own exit/outcome is recorded in ``trogonai-outcome.json``
and ``AgentContext.metadata`` so it stays separate from the verifier reward.
"""

from __future__ import annotations

import json
import os
import shlex
import uuid
from pathlib import Path, PurePosixPath
from typing import Annotated, Any, Literal, override
from urllib.parse import urlsplit

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent
from harbor.agents.options import Env, InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from pydantic import Field

from .seam import (
    CREDENTIAL_ENV,
    MAX_STEPS_ENV,
    PROFILE_ENV,
    PROVIDER_ID,
    SCRIPT_ENGINE_ENV,
    SEAM_NAME,
)

DEFAULT_RELEASE_VERSION = "0.0.1"
DEFAULT_RELEASE_REPOSITORY = "TrogonStack/trogonai"
DEFAULT_BINARY_PATH = PurePosixPath("/tmp/trogonai-agent-install/trogonai")
DEFAULT_ARTIFACT_PATH = PurePosixPath("/tmp/trogonai-agent-release.tar.gz")
LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
# A task can be graded after a normal finish or exhaustion of its step or time budget.
GRADEABLE_EXIT_CODES = frozenset({0, 6, 124})
# How often a keep-sessions run snapshots the native session store, and how
# long the final best-effort snapshot may take.
SESSION_SNAPSHOT_INTERVAL_SECONDS = 20
SESSION_SNAPSHOT_TIMEOUT_SECONDS = 30
SESSION_SECRET_PLACEHOLDER = "[redacted]"


class TrogonAIOptions(InstalledAgentOptions):
    """User-facing options, all of which arrive through ``AgentConfig.kwargs``."""

    capture_base_url: str = Field(
        default="",
        description="OpenEnv capture proxy URL. HTTPS unless the host is loopback.",
    )
    model_alias: str = Field(
        default="",
        description="Model name the agent sends to the capture proxy.",
    )
    credential_env: str = Field(
        default=CREDENTIAL_ENV,
        description="Env var holding the per-rollout capture session id.",
    )
    provider_id: str = Field(
        default=PROVIDER_ID,
        description="Configured provider id written into the profile.",
    )
    max_agent_steps: Annotated[
        int | None,
        Env(MAX_STEPS_ENV, fallback=MAX_STEPS_ENV),
    ] = Field(default=None, ge=0, description="Native agent step cap.")
    max_duration_seconds: Annotated[
        int | None,
        Env("TROGONAI_AGENT_MAX_DURATION", fallback="TROGONAI_AGENT_MAX_DURATION"),
    ] = Field(default=600, ge=1, description="Native --max-duration value.")
    keep_sessions: Annotated[
        bool,
        Env(
            "TROGONAI_AGENT_KEEP_SESSIONS",
            fallback="TROGONAI_AGENT_KEEP_SESSIONS",
        ),
    ] = Field(
        default=False,
        description=(
            "Save native session events under the trial's logs, including on "
            "timeout. Off by default; enabling it drops --no-save."
        ),
    )
    # Not read from the host's environment: a variable left set there would give
    # scripts to the arm of a comparison that is meant to go without.
    script_engine: Literal["djs"] | None = Field(
        default=None,
        description="Engine that runs scripts, which offers `run_script`. Off by default.",
    )
    context_window: int = Field(default=32768, ge=1)
    max_output_tokens: int = Field(default=8192, ge=1)
    binary_path: str = Field(
        default=str(DEFAULT_BINARY_PATH),
        description="Installed CLI path inside the sandbox.",
    )
    artifact_path: str | None = Field(
        default=None,
        description="Host path to a trogonai-<platform>.tar.gz release archive.",
    )
    artifact_url: str | None = Field(
        default=None,
        description=(
            "Release archive URL. May contain {version} and {platform}. "
            "Defaults to the configured GitHub release."
        ),
    )
    artifact_sha256: str | None = Field(
        default=None,
        description="Expected archive digest. Defaults to the adjacent .sha256 asset.",
    )
    release_repository: str = Field(default=DEFAULT_RELEASE_REPOSITORY)
    ca_file: str | None = Field(
        default=None,
        description=(
            "Host CA bundle to trust inside the sandbox, for a TLS-inspecting "
            "capture endpoint. Uploaded, never read for its value here."
        ),
    )


class TrogonAIAgent(BaseInstalledAgent):
    """The native TrogonAI agent, installed from its release archive."""

    capabilities = AgentCapabilities(base_url=True, atif=False)
    options_model = TrogonAIOptions
    options: TrogonAIOptions

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        # The capture session id is a bearer credential. Never reuse it as a
        # profile directory name: outcomes and logs must not carry it.
        self._profile_id = uuid.uuid4().hex
        # These are host-side inputs. Read them here rather than declaring
        # them as agent env, which would copy host paths into the sandbox.
        host_inputs = {
            key: value
            for key, env_name in (
                ("artifact_path", "TROGONAI_AGENT_ARTIFACT"),
                ("ca_file", "TROGONAI_HARBOR_EXTRA_CA_FILE"),
            )
            if getattr(self.options, key) is None
            and (value := os.environ.get(env_name))
        }
        if host_inputs:
            self.options = self.options.model_copy(update=host_inputs)
        # Fail at construction, before a sandbox is billed: the profile must
        # name a capture URL the native provider will accept.
        self._capture_api_base()

    @staticmethod
    @override
    def name() -> str:
        return SEAM_NAME

    @override
    def get_version_command(self) -> str | None:
        return f"{shlex.quote(self.options.binary_path)} --version"

    def _capture_url(self) -> str:
        return (self.options.capture_base_url or self.options.base_url or "").strip()

    def _capture_api_base(self) -> str:
        base = self._capture_url().rstrip("/")
        if not base:
            raise ValueError("capture_base_url is required")
        parsed = urlsplit(base)
        if parsed.scheme not in {"http", "https"} or not parsed.hostname:
            raise ValueError(f"capture_base_url is not an HTTP URL: {base!r}")
        if parsed.scheme == "http" and parsed.hostname not in LOOPBACK_HOSTS:
            raise ValueError(
                "capture_base_url must use HTTPS unless the host is loopback; "
                f"got {base!r}"
            )
        return base if parsed.path.endswith("/v1") else f"{base}/v1"

    def _model_alias(self) -> str:
        model = (self.options.model_alias or self.model_name or "").strip()
        if not model:
            raise ValueError("model_alias or model_name is required")
        return model

    def _profile_dir(self) -> PurePosixPath:
        configured = self._get_env(PROFILE_ENV)
        if configured:
            return PurePosixPath(configured)
        return PurePosixPath("/tmp") / f"trogonai-agent-{self._profile_id}"

    def _release_version(self) -> str:
        return self.options.version or DEFAULT_RELEASE_VERSION

    def _platform_slug(self, machine: str) -> str:
        normalized = machine.strip().lower()
        if normalized in {"x86_64", "amd64"}:
            return "linux-x86_64"
        if normalized in {"aarch64", "arm64"}:
            return "linux-aarch64"
        raise RuntimeError(f"no trogonai-agent release for machine {machine!r}")

    def _artifact_url(self, platform: str) -> str:
        version = self._release_version()
        template = self.options.artifact_url
        if template:
            return template.format(version=version, platform=platform)
        return (
            f"https://github.com/{self.options.release_repository}"
            f"/releases/download/trogonai-agent%40v{version}/trogonai-{platform}.tar.gz"
        )

    async def _remote_platform(self, environment: BaseEnvironment) -> str:
        result = await self.exec_as_agent(environment, command="uname -m")
        machine = (getattr(result, "stdout", "") or "").strip()
        if not machine:
            raise RuntimeError("could not determine the sandbox architecture")
        return self._platform_slug(machine)

    async def _verify_archive(
        self,
        environment: BaseEnvironment,
        archive: PurePosixPath,
        *,
        expected: str | None,
    ) -> None:
        if expected is None:
            return
        expected = expected.strip().split()[0].lower()
        if len(expected) != 64 or any(c not in "0123456789abcdef" for c in expected):
            raise ValueError("artifact_sha256 must be a SHA-256 hex digest")
        result = await self.exec_as_agent(
            environment,
            command=f"sha256sum {shlex.quote(str(archive))}",
        )
        actual = (getattr(result, "stdout", "") or "").split()
        if not actual or actual[0].lower() != expected:
            raise RuntimeError(
                f"release archive digest mismatch for {archive}: "
                f"expected {expected}, got {actual[0] if actual else 'nothing'}"
            )

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        binary = PurePosixPath(self.options.binary_path)
        archive = DEFAULT_ARTIFACT_PATH

        if self.options.artifact_path:
            await self.ensure_system_dependencies(environment, ("tar", "coreutils"))
            source = Path(self.options.artifact_path).expanduser()
            if not source.is_file():
                raise RuntimeError(f"release artifact not found: {source}")
            await environment.upload_file(source, str(archive))
            expected = self.options.artifact_sha256
            if expected is None:
                checksum = Path(f"{source}.sha256")
                if checksum.is_file():
                    expected = checksum.read_text(encoding="utf-8").split()[0]
        else:
            await self.ensure_system_dependencies(
                environment, ("curl", "ca_certificates", "tar", "coreutils")
            )
            platform = await self._remote_platform(environment)
            url = self._artifact_url(platform)
            expected = self.options.artifact_sha256
            if expected is None:
                checksum_url = f"{url}.sha256"
                checksum = await self.exec_as_agent(
                    environment,
                    command=f"curl -fsSL {shlex.quote(checksum_url)}",
                )
                if getattr(checksum, "return_code", 1) != 0:
                    raise RuntimeError(
                        f"could not fetch {checksum_url}; supply artifact_path "
                        "or artifact_sha256"
                    )
                expected = (getattr(checksum, "stdout", "") or "").split()[0]
            download = await self.exec_as_agent(
                environment,
                command=f"curl -fsSL {shlex.quote(url)} -o {shlex.quote(str(archive))}",
            )
            if getattr(download, "return_code", 1) != 0:
                raise RuntimeError(
                    f"could not download {url}: "
                    f"{getattr(download, 'stderr', '') or getattr(download, 'stdout', '')}"
                )

        await self._verify_archive(environment, archive, expected=expected)
        install = await self.exec_as_agent(
            environment,
            command=(
                "set -euo pipefail; "
                f"mkdir -p {shlex.quote(str(binary.parent))}; "
                f"tar -xzf {shlex.quote(str(archive))} -C {shlex.quote(str(binary.parent))}; "
                f"chmod 0755 {shlex.quote(str(binary))}; "
                f"{shlex.quote(str(binary))} --version"
            ),
        )
        if getattr(install, "return_code", 1) != 0:
            raise RuntimeError(
                "the installed trogonai-agent did not run: "
                f"{getattr(install, 'stderr', '') or getattr(install, 'stdout', '')}"
            )
        lines = [
            line.strip()
            for line in (getattr(install, "stdout", "") or "").splitlines()
            if line.strip()
        ]
        reported = lines[-1] if lines else ""
        expected_version = self._release_version()
        if reported != expected_version:
            raise RuntimeError(
                f"installed trogonai-agent reports {reported!r}, expected "
                f"{expected_version!r}"
            )

        # Harbor 0.25 has no separate configure hook: Fx writes its settings
        # from install() for the same reason. Newer Harbor versions call
        # configure() themselves, and the operation is idempotent.
        await self.configure(environment)

    def _settings(self) -> dict[str, Any]:
        model = self._model_alias()
        return {
            "session_titles": False,
            "providers": {
                self.options.provider_id: {
                    "protocol": "openai-chat-completions",
                    "base_url": self._capture_api_base(),
                    "auth": {
                        "type": "bearer",
                        "env": self.options.credential_env,
                    },
                    "model_metadata": {
                        model: {
                            "context_window": self.options.context_window,
                            "max_output_tokens": self.options.max_output_tokens,
                            "supports_tool_use": True,
                        }
                    },
                }
            },
        }

    @override
    async def configure(self, environment: BaseEnvironment) -> None:
        profile = self._profile_dir()
        await self.exec_as_agent(
            environment,
            command=f"mkdir -p {shlex.quote(str(profile))}",
        )
        await self._upload_config_text(
            environment,
            content=json.dumps(self._settings(), indent=2),
            remote_path=str(profile / "settings.json"),
            filename="settings.json",
        )
        # The native profile store refuses a group/world-writable settings
        # file. Harbor's upload helper only chmods when it knows a default
        # user, which it does not for every environment.
        await self.exec_as_agent(
            environment,
            command=(
                f"chmod 700 {shlex.quote(str(profile))} && "
                f"chmod 600 {shlex.quote(str(profile / 'settings.json'))}"
            ),
        )
        if self.options.ca_file:
            ca = Path(self.options.ca_file).expanduser()
            if not ca.is_file():
                raise RuntimeError(f"extra CA file not found: {ca}")
            await self._upload_config_text(
                environment,
                content=ca.read_text(encoding="utf-8"),
                remote_path=str(profile / "extra-ca.pem"),
                filename="extra-ca.pem",
            )
            await self.exec_as_agent(
                environment,
                command=f"chmod 600 {shlex.quote(str(profile / 'extra-ca.pem'))}",
            )

    @staticmethod
    def _parse_result(stdout: str) -> dict[str, Any] | None:
        for line in reversed(stdout.splitlines()):
            line = line.strip()
            if not line:
                continue
            try:
                value = json.loads(line)
            except (ValueError, RecursionError):
                continue
            if isinstance(value, dict) and "exit_code" in value:
                return value
        return None

    @staticmethod
    def _int(value: Any) -> int | None:
        return value if type(value) is int else None

    def _outcome(
        self,
        *,
        result: dict[str, Any] | None,
        process_exit_code: int,
        profile: PurePosixPath,
        model: str,
    ) -> dict[str, Any]:
        result = result or {}
        return {
            "agent": SEAM_NAME,
            "agent_version": self.version(),
            "model_alias": model,
            "resolved_provider": result.get("resolved_provider"),
            "agent_session_id": result.get("session_id"),
            "agent_exit_code": self._int(result.get("exit_code")),
            "process_exit_code": process_exit_code,
            "agent_error": result.get("error"),
            "steps": result.get("steps"),
            "tool_calls": result.get("tool_calls"),
            "model_calls": result.get("model_calls"),
            "usage": result.get("usage"),
            "final_output": result.get("final_output"),
            "max_agent_steps": self.options.max_agent_steps,
            "max_duration_seconds": self.options.max_duration_seconds,
            "keep_sessions": self.options.keep_sessions,
            "script_engine": self.options.script_engine,
            "capture_api_base": self._capture_api_base(),
            "credential_env": self.options.credential_env,
            "profile_dir": str(profile),
            "result_present": bool(result),
        }

    @staticmethod
    def _apply_usage(context: AgentContext, usage: Any) -> None:
        if not isinstance(usage, dict):
            return
        input_tokens = TrogonAIAgent._int(usage.get("input_tokens"))
        output_tokens = TrogonAIAgent._int(usage.get("output_tokens"))
        cache_read = TrogonAIAgent._int(usage.get("cache_read_tokens"))
        if input_tokens is not None:
            context.n_input_tokens = input_tokens
        if output_tokens is not None:
            context.n_output_tokens = output_tokens
        if cache_read is not None:
            context.n_cache_tokens = cache_read

    async def _read_remote(
        self, environment: BaseEnvironment, path: PurePosixPath
    ) -> str:
        result = await self.exec_as_agent(
            environment,
            command=f"cat {shlex.quote(str(path))} 2>/dev/null || true",
        )
        return getattr(result, "stdout", "") or ""

    def _snapshot_function(self, profile: PurePosixPath, logs: PurePosixPath) -> str:
        """Shell function that copies sessions privately and redacts the credential.

        The copy goes through a private temporary directory so a session file
        holding the per-rollout bearer token is scrubbed before it reaches the
        mounted log directory.
        """
        source = shlex.quote(str(profile / "sessions"))
        destination = shlex.quote(str(logs / "sessions"))
        credential_var = shlex.quote(self.options.credential_env)
        placeholder = SESSION_SECRET_PLACEHOLDER
        return (
            "snapshot_sessions() {\n"
            f"  local src={source} dst={destination} tmp\n"
            '  [ -d "$src" ] || return 0\n'
            f"  local secret_var={credential_var}\n"
            '  local secret="${!secret_var:-}"\n'
            '  tmp="$(mktemp -d "${TMPDIR:-/tmp}/trogonai-sessions.XXXXXX")" || return 0\n'
            '  (umask 077; cp -R "$src"/. "$tmp"/ 2>/dev/null) || true\n'
            "  if command -v find >/dev/null 2>&1; then\n"
            '    find "$tmp" -type l -delete 2>/dev/null || true\n'
            "  fi\n"
            '  if [ -n "$secret" ]; then\n'
            '    LC_ALL=C grep -rIl -F -- "$secret" "$tmp" 2>/dev/null | '
            "while IFS= read -r f; do\n"
            '      local out="${f}.redact.$$"\n'
            '      while IFS= read -r line || [ -n "$line" ]; do\n'
            f'        printf \'%s\\n\' "${{line//"$secret"/{placeholder}}}"\n'
            '      done < "$f" > "$out" && mv "$out" "$f" && chmod 600 "$f"\n'
            "    done\n"
            "  fi\n"
            '  mkdir -p "$dst" || { rm -rf "$tmp"; return 0; }\n'
            '  (umask 077; cp -R "$tmp"/. "$dst"/ 2>/dev/null) || true\n'
            '  chmod -R go-rwx "$dst" 2>/dev/null || true\n'
            '  rm -rf "$tmp"\n'
            "}\n"
        )

    async def _snapshot_sessions(
        self,
        environment: BaseEnvironment,
        profile: PurePosixPath,
        logs: PurePosixPath,
        env: dict[str, str],
    ) -> None:
        try:
            await self.exec_as_agent(
                environment,
                command=f"{self._snapshot_function(profile, logs)}snapshot_sessions\n",
                env=env,
                timeout_sec=SESSION_SNAPSHOT_TIMEOUT_SECONDS,
            )
        except Exception:  # noqa: BLE001 - a failed snapshot must not mask the run
            return
        self._redact_local_sessions(env)

    def _redact_local_sessions(self, env: dict[str, str]) -> None:
        secret = env.get(self.options.credential_env)
        if not secret:
            return
        sessions = self.logs_dir / "sessions"
        if not sessions.is_dir():
            return
        needle = secret.encode()
        replacement = SESSION_SECRET_PLACEHOLDER.encode()
        for path in sorted(sessions.rglob("*")):
            if path.is_symlink() or not path.is_file():
                continue
            try:
                data = path.read_bytes()
                if needle not in data:
                    continue
                path.write_bytes(data.replace(needle, replacement))
                path.chmod(0o600)
            except OSError:
                continue

    @override
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        profile = self._profile_dir()
        model = self._model_alias()
        binary = self.options.binary_path

        env = {
            # Harbor applies AgentConfig.env through a scoped exec context;
            # include it here too so direct callers and tests see the same
            # per-rollout credential without relying on ambient process state.
            **self._extra_env,
            **self.resolve_env_vars(),
            PROFILE_ENV: str(profile),
            "NO_COLOR": "1",
        }
        if self.options.max_agent_steps is not None:
            env[MAX_STEPS_ENV] = str(self.options.max_agent_steps)
        if self.options.script_engine is not None:
            env[SCRIPT_ENGINE_ENV] = self.options.script_engine
        if self.options.ca_file:
            env["TROGONAI_AGENT_EXTRA_CA_FILE"] = str(profile / "extra-ca.pem")

        args = [binary, "ask", "--json"]
        if not self.options.keep_sessions:
            args.append("--no-save")
        args.extend(
            [
                "--yolo",
                "--provider",
                self.options.provider_id,
                "--model",
                model,
            ]
        )
        if self.options.max_duration_seconds is not None:
            args.extend(["--max-duration", str(self.options.max_duration_seconds)])
        args.extend(["--", instruction])

        logs = PurePosixPath(self.environment_logs_dir)
        stdout_path = logs / "trogonai-ask.jsonl"
        stderr_path = logs / "trogonai-ask.stderr"
        exit_path = logs / "trogonai-exit-code"
        run_command = (
            f"{shlex.join(args)} > {shlex.quote(str(stdout_path))} "
            f"2> {shlex.quote(str(stderr_path))}; "
            "status=$?; "
            f"printf '%s' \"$status\" > {shlex.quote(str(exit_path))}; "
            "exit 0"
        )
        if self.options.keep_sessions:
            cleanup = (
                'kill "$snap" 2>/dev/null; wait "$snap" 2>/dev/null; snapshot_sessions'
            )
            command = (
                f"{self._snapshot_function(profile, logs)}"
                "( while sleep "
                f"{SESSION_SNAPSHOT_INTERVAL_SECONDS}; do snapshot_sessions; done ) "
                ">/dev/null 2>&1 & snap=$!; "
                "trap 'exit 143' TERM; trap 'exit 130' INT; trap 'exit 129' HUP; "
                f"trap {shlex.quote(cleanup)} EXIT; "
                f"{run_command}"
            )
        else:
            command = run_command

        completed = False
        try:
            await self.exec_as_agent(
                environment,
                command=command,
                env=env,
                cwd=environment.task_env_config.workdir,
            )
            completed = True
        finally:
            if self.options.keep_sessions:
                if completed:
                    self._redact_local_sessions(env)
                else:
                    await self._snapshot_sessions(environment, profile, logs, env)

        stdout = await self._read_remote(environment, stdout_path)
        stderr = await self._read_remote(environment, stderr_path)
        raw_exit = await self._read_remote(environment, exit_path)
        try:
            process_exit_code = int(raw_exit.strip())
        except ValueError:
            process_exit_code = 1

        result = self._parse_result(stdout)
        outcome = self._outcome(
            result=result,
            process_exit_code=process_exit_code,
            profile=profile,
            model=model,
        )
        if stderr.strip():
            outcome["stderr_tail"] = stderr.strip()[-4000:]
        # Never the value: whether the per-rollout credential reached the
        # agent command is useful evidence on its own.
        outcome["credential_forwarded"] = bool(env.get(self.options.credential_env))

        outcome_path = logs / "trogonai-outcome.json"
        await self._upload_config_text(
            environment,
            content=json.dumps(outcome, indent=2),
            remote_path=str(outcome_path),
            filename="trogonai-outcome.json",
        )
        self.logs_dir.mkdir(parents=True, exist_ok=True)
        (self.logs_dir / "trogonai-outcome.json").write_text(
            json.dumps(outcome, indent=2), encoding="utf-8"
        )

        context.metadata = {**(context.metadata or {}), "trogonai_agent": outcome}
        if result is None:
            raise RuntimeError(
                "trogonai-agent produced no JSON result "
                f"(process exit {process_exit_code}); see {outcome_path}"
            )
        self._apply_usage(context, result.get("usage"))
        if outcome["agent_exit_code"] != process_exit_code:
            raise RuntimeError(
                f"trogonai-agent result disagrees with process exit code "
                f"{process_exit_code}; see {outcome_path}"
            )
        if process_exit_code not in GRADEABLE_EXIT_CODES:
            raise RuntimeError(
                f"trogonai-agent failed with exit code {process_exit_code}; "
                f"see {outcome_path}"
            )
