"""Recovery cases shared with the other SDKs through conformance/recovery/cases.json."""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.network import Network, network_now_ms
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Completed, Corrupt
from durable_nats_sdk.worker import Worker
from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()
_FIXTURE_PATH = (
    Path(__file__).resolve().parents[3] / "conformance" / "recovery" / "cases.json"
)
_FIXTURE = json.loads(_FIXTURE_PATH.read_text())
_CASES = _FIXTURE["cases"]
_CASES_BY_ID = {case["id"]: case for case in _CASES}
_UNSUPPORTED_DECODE_REASON = (
    "Python does not yet expose the shared structured decode error fields"
)


@dataclass
class RecoveryEnv:
    client: Client
    network: Network
    worker: Worker


@dataclass
class Observation:
    root_state: str
    result: Any
    stored_value: Any
    step_executions: dict[str, int]
    provider_calls: dict[str, int]
    replay_outcome: Any
    replay_step_executions: dict[str, int]
    replay_provider_calls: dict[str, int]


def _unique(prefix: str) -> str:
    return f"{prefix}-{uuid.uuid4().hex}"


@asynccontextmanager
async def _recovery_env(backend: str, request: Any) -> AsyncIterator[RecoveryEnv]:
    if backend == "local":
        client = Client.local(group=_unique("recovery-local"))
        network: Network = client._network
        try:
            yield RecoveryEnv(client, network, client.worker())
        finally:
            await client.close()
        return

    if not _E2E_ENABLED:
        pytest.skip(_SKIP_MSG)
    engine = request.getfixturevalue("live_engine")
    client = await Client.connect(
        engine.nats_url,
        engine.http_url,
        group=_unique("recovery-live"),
    )
    try:
        yield RecoveryEnv(client, client._network, client.worker())
    finally:
        await client.close()


async def _task(env: RecoveryEnv, task_id: str) -> Any:
    response = await env.network.send(_make_envelope("task.get", {"id": task_id}))
    return response.data["task"]


async def _deliver(env: RecoveryEnv, task_id: str) -> None:
    task = await _task(env, task_id)
    await env.worker._execute_task(task_id, int(task["version"]))


async def _wait_for_task_state(
    env: RecoveryEnv, task_id: str, state: str, timeout: float = HANG_DEADLINE
) -> None:
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while True:
        task = await _task(env, task_id)
        if task["state"] == state:
            return
        if loop.time() >= deadline:
            raise AssertionError(
                f"task {task_id} stayed {task['state']!r}, expected {state!r}"
            )
        await asyncio.sleep(0.01)


async def _wait_for_root_terminal(
    env: RecoveryEnv, root_id: str, timeout: float = HANG_DEADLINE
) -> Any:
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while True:
        stored = await env.client.promises.get(root_id)
        if not stored.is_pending:
            return stored
        if loop.time() >= deadline:
            raise AssertionError(f"root {root_id} stayed pending")
        await asyncio.sleep(0.01)


async def _create_raw_root(
    env: RecoveryEnv, root_id: str, fn_name: str, param: dict[str, Any]
) -> None:
    await env.network.send(
        _make_envelope(
            "promise.create",
            {
                "id": root_id,
                "timeoutAt": network_now_ms(env.network) + 3_600_000,
                "param": param,
                "tags": {
                    "workflow:fn": fn_name,
                    "workflow:target": env.client.worker_address,
                },
            },
        )
    )


def _flatten_steps(steps: list[dict[str, Any]]) -> Iterator[dict[str, Any]]:
    for step in steps:
        yield step
        yield from _flatten_steps(step.get("childSteps") or [])


def _wait_id(root_id: str, wait: str) -> str:
    return f"{root_id}.wait.{wait}"


def _build_registry(
    case: dict[str, Any],
    root_id: str,
    step_executions: dict[str, int],
    provider_calls: dict[str, int],
) -> dict[str, Any]:
    registry: dict[str, Any] = {}

    def run_step(ctx: Context, step: dict[str, Any]) -> Any:
        if step["kind"] == "external":
            return (yield ctx.external(_wait_id(root_id, step["wait"])))
        if step.get("childSteps"):
            return (yield ctx.step(f"child.{step['id']}"))
        return (yield ctx.step(f"provider.{step['id']}"))

    def register_step(step: dict[str, Any]) -> None:
        if step["kind"] != "step":
            return
        if step.get("childSteps"):
            name = f"child.{step['id']}"

            def child(ctx: Context, step: dict[str, Any] = step) -> Any:
                step_executions[step["id"]] += 1
                results: dict[str, Any] = {}
                for nested in step.get("childSteps") or []:
                    results[nested["id"]] = yield from run_step(ctx, nested)
                return results

            registry[name] = child
            for nested in step["childSteps"]:
                register_step(nested)
            return

        provider = step.get("provider")
        if provider is None:
            raise AssertionError(f"step {step['id']} has no provider")
        name = f"provider.{step['id']}"

        def provide(
            ctx: Context,
            step: dict[str, Any] = step,
            provider: str = provider,
        ) -> Any:
            step_executions[step["id"]] += 1
            provider_calls[provider] += 1
            return step.get("result")

        registry[name] = provide

    for step in case["workflow"]["steps"]:
        register_step(step)

    def workflow(ctx: Context) -> Any:
        steps = case["workflow"]["steps"]
        results: dict[str, Any] = {}
        for step in steps:
            results[step["id"]] = yield from run_step(ctx, step)
        if len(steps) == 1:
            return results[steps[0]["id"]]
        return results

    registry[case["workflow"]["name"]] = workflow
    return registry


def _install(env: RecoveryEnv, registry: dict[str, Any]) -> None:
    for name, fn in registry.items():
        env.worker.register(name, fn)


def _restart(env: RecoveryEnv, registry: dict[str, Any]) -> None:
    env.worker = env.client.worker()
    _install(env, registry)


async def _settle_wait(env: RecoveryEnv, root_id: str, wait: str, value: Any) -> None:
    await env.client.waits.resolve(_wait_id(root_id, wait), value)


async def _run_case(
    case: dict[str, Any], backend: str, request: Any
) -> Observation:
    async with _recovery_env(backend, request) as env:
        root_id = _unique(f"recovery-{case['id']}")
        step_executions = {
            step["id"]: 0
            for step in _flatten_steps(case["workflow"]["steps"])
            if step["kind"] == "step"
        }
        provider_calls = {
            step["provider"]: 0
            for step in _flatten_steps(case["workflow"]["steps"])
            if step.get("provider") is not None
        }
        registry = _build_registry(
            case, root_id, step_executions, provider_calls
        )
        _install(env, registry)

        for pre in case["injection"].get("preSettle", []):
            await _settle_wait(env, root_id, pre["wait"], pre["value"])

        workflow = case["workflow"]
        if "input" in workflow:
            await _create_raw_root(
                env, root_id, workflow["name"], workflow["input"]["param"]
            )
        else:
            await env.client.workflows.start(root_id, workflow["name"], [])

        shape = workflow["shape"]
        if shape == "step":
            await _deliver(env, root_id)
            if case["injection"].get("redeliverAfterRestart"):
                _restart(env, registry)
                await _deliver(env, root_id)
        elif shape == "external-wait":
            await _deliver(env, root_id)
        else:
            await _deliver(env, root_id)
            await _wait_for_task_state(env, root_id, "suspended")
            _restart(env, registry)
            settlement = case["injection"]["settleAfterRestart"]
            await _settle_wait(
                env, root_id, settlement["wait"], settlement["value"]
            )
            await _wait_for_task_state(env, root_id, "pending")
            await _deliver(env, root_id)

        stored = await _wait_for_root_terminal(env, root_id)
        result = CODEC.decode(stored.value) if stored.is_resolved else None
        stored_value = CODEC.decode(stored.value) if stored.is_rejected else None
        executed_before_replay = dict(step_executions)
        provider_calls_before_replay = dict(provider_calls)
        replay_report = await replay(env.network, registry, root_id)
        return Observation(
            root_state=stored.state,
            result=result,
            stored_value=stored_value,
            step_executions=executed_before_replay,
            provider_calls=provider_calls_before_replay,
            replay_outcome=replay_report.outcome,
            replay_step_executions=dict(step_executions),
            replay_provider_calls=dict(provider_calls),
        )


@pytest.mark.parametrize("backend", ["local", "live"])
@pytest.mark.parametrize("case", _CASES, ids=lambda case: case["id"])
async def test_shared_recovery_case(
    case: dict[str, Any], backend: str, request: Any
) -> None:
    if case["expect"].get("error") is not None:
        pytest.skip(_UNSUPPORTED_DECODE_REASON)

    observed = await _run_case(case, backend, request)
    expected = case["expect"]

    assert observed.root_state == expected["rootState"]
    assert observed.result == expected["result"]
    assert observed.step_executions == expected["stepExecutions"]
    assert observed.provider_calls == expected["providerCalls"]
    assert observed.replay_outcome == Completed(expected["result"], True)
    assert observed.replay_step_executions == observed.step_executions
    assert observed.replay_provider_calls == observed.provider_calls


@pytest.mark.parametrize("backend", ["local", "live"])
async def test_decoder_rejection_keeps_python_specific_coverage(
    backend: str, request: Any
) -> None:
    case = _CASES_BY_ID["decoder-rejects-payload"]
    observed = await _run_case(case, backend, request)

    assert observed.root_state == "rejected"
    assert observed.stored_value == "failed to decode param"
    assert observed.step_executions == {"charge": 0}
    assert observed.provider_calls == {"charge": 0}
    assert isinstance(observed.replay_outcome, Corrupt)
    assert observed.replay_step_executions == {"charge": 0}
    assert observed.replay_provider_calls == {"charge": 0}
