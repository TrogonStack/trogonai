"""Conformance tests against shared engine-generated fixtures.

Fixtures live at ../../conformance/ relative to this file (i.e.
durable-execution/conformance/). No Docker or network required.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.connect_network import (
    _CONNECT_ERROR_CODE_TO_STATUS,
    _KIND_TO_ENDPOINT,
    _build_http_body,
    _reconstruct_response,
)
from durable_nats_sdk.network import ServerError
from durable_nats_sdk.wire import (
    VERSION,
    DurablePromise,
    Envelope,
    Head,
    ResponseEnvelope,
    ResponseHead,
    Schedule,
    Task,
)

_FIXTURE_DIR = Path(__file__).parent.parent.parent.parent / "conformance"


def _load_fixture(name: str) -> dict[str, Any]:
    return json.loads((_FIXTURE_DIR / name).read_text())


def _response_envelope_as_dict(env: ResponseEnvelope) -> dict[str, Any]:
    return {
        "kind": env.kind,
        "head": {
            "corrId": env.head.corr_id,
            "status": env.head.status,
            "version": env.head.version,
        },
        "data": env.data,
    }


def _assert_envelope_equal(actual: dict[str, Any], expected: dict[str, Any], label: str) -> None:
    assert actual["kind"] == expected["kind"], f"{label}: kind mismatch"
    assert actual["head"]["corrId"] == expected["head"]["corrId"], f"{label}: corrId mismatch"
    assert actual["head"]["status"] == expected["head"]["status"], f"{label}: status mismatch"
    assert actual["head"]["version"] == expected["head"]["version"], f"{label}: version mismatch"
    assert actual["data"] == expected["data"], f"{label}: data mismatch"


def _origin_from_head(head: dict[str, Any]) -> str:
    return head.get("workflow:origin", "")


def _reconstruct_from_http(
    kind: str,
    corr_id: str,
    http_status: int,
    body: dict[str, Any],
    request_data: dict[str, Any] | None = None,
) -> ResponseEnvelope:
    if http_status >= 400:
        code = body.get("code", "")
        message = body.get("message", "")
        status = _CONNECT_ERROR_CODE_TO_STATUS.get(code, 500)
        raise ServerError(status, kind, message)

    return _reconstruct_response(kind, corr_id, body, request_data or {})


# ---------------------------------------------------------------------------
# Section 1: wire envelope round-trip (wire_scenario.json)
# ---------------------------------------------------------------------------

class TestWireScenario:
    @pytest.fixture(scope="class")
    @classmethod
    def scenario(cls) -> dict[str, Any]:
        return _load_fixture("wire_scenario.json")

    def _parse_request_envelope(self, raw: dict[str, Any]) -> Envelope:
        head_raw = raw["head"]
        head = Head(
            corrId=head_raw["corrId"],
            version=head_raw.get("version", VERSION),
            **{"workflow:origin": head_raw.get("workflow:origin", "")},
        )
        return Envelope(kind=raw["kind"], head=head, data=raw["data"])

    def _parse_response_envelope(self, raw: dict[str, Any]) -> ResponseEnvelope:
        head_raw = raw["head"]
        head = ResponseHead(
            corrId=head_raw["corrId"],
            status=head_raw["status"],
            version=head_raw.get("version", VERSION),
        )
        return ResponseEnvelope(kind=raw["kind"], head=head, data=raw["data"])

    def _envelope_to_wire_dict(self, env: Envelope) -> dict[str, Any]:
        return {
            "kind": env.kind,
            "head": env.head.model_dump_wire(),
            "data": env.data,
        }

    def _response_to_dict(self, env: ResponseEnvelope) -> dict[str, Any]:
        d: dict[str, Any] = {
            "kind": env.kind,
            "head": {
                "corrId": env.head.corr_id,
                "status": env.head.status,
                "version": env.head.version,
            },
        }
        d["data"] = env.data
        return d

    @pytest.mark.parametrize("step_index", range(17))
    def test_request_envelope_round_trips(self, scenario: dict[str, Any], step_index: int) -> None:
        step = scenario["steps"][step_index]
        raw_req = step["request"]
        label = f"step {step['step']}: {step['description']} (request)"

        env = self._parse_request_envelope(raw_req)
        assert env.kind == raw_req["kind"], f"{label}: kind"
        assert env.head.corr_id == raw_req["head"]["corrId"], f"{label}: corrId"
        assert env.head.version == raw_req["head"]["version"], f"{label}: version"
        assert env.data == raw_req["data"], f"{label}: data"

        wire = self._envelope_to_wire_dict(env)
        assert wire["kind"] == raw_req["kind"]
        assert wire["head"]["corrId"] == raw_req["head"]["corrId"]
        assert wire["head"]["version"] == raw_req["head"]["version"]

        if raw_req["head"].get("workflow:origin"):
            assert wire["head"]["workflow:origin"] == raw_req["head"]["workflow:origin"]
        else:
            assert "workflow:origin" not in wire["head"]

        assert wire["data"] == raw_req["data"]

    @pytest.mark.parametrize("step_index", range(17))
    def test_response_envelope_round_trips(self, scenario: dict[str, Any], step_index: int) -> None:
        step = scenario["steps"][step_index]
        raw_resp = step["response"]
        label = f"step {step['step']}: {step['description']} (response)"

        env = self._parse_response_envelope(raw_resp)
        assert env.kind == raw_resp["kind"], f"{label}: kind"
        assert env.head.corr_id == raw_resp["head"]["corrId"], f"{label}: corrId"
        assert env.head.status == raw_resp["head"]["status"], f"{label}: status"
        assert env.head.version == raw_resp["head"]["version"], f"{label}: version"
        assert env.data == raw_resp["data"], f"{label}: data"

    @pytest.mark.parametrize("step_index", range(17))
    def test_optional_record_metadata_round_trips(
        self, scenario: dict[str, Any], step_index: int
    ) -> None:
        data = scenario["steps"][step_index]["response"]["data"]
        if not isinstance(data, dict):
            return

        if "promise" in data:
            raw_promise = data["promise"]
            promise = DurablePromise.model_validate(raw_promise)
            dumped = promise.model_dump(by_alias=True, exclude_none=True)
            if "settlementSeq" in raw_promise:
                assert promise.settlement_seq == raw_promise["settlementSeq"]
                assert dumped["settlementSeq"] == raw_promise["settlementSeq"]
            else:
                assert promise.settlement_seq is None
                assert "settlementSeq" not in dumped

        if "task" in data:
            raw_task = data["task"]
            task = Task.model_validate(raw_task)
            dumped = task.model_dump(by_alias=True, exclude_none=True)
            if "attempt" in raw_task:
                assert task.attempt == raw_task["attempt"]
                assert dumped["attempt"] == raw_task["attempt"]
            else:
                assert task.attempt is None
                assert "attempt" not in dumped

    @pytest.mark.parametrize("step_index", [0, 1, 2, 9, 12])
    def test_promise_in_response_parses_as_durable_promise(
        self, scenario: dict[str, Any], step_index: int
    ) -> None:
        step = scenario["steps"][step_index]
        raw_resp = step["response"]
        label = f"step {step['step']}: {step['description']}"

        data = raw_resp["data"]
        assert isinstance(data, dict) and "promise" in data, f"{label}: expected promise in data"

        promise = DurablePromise.model_validate(data["promise"])
        fixture_promise = data["promise"]
        assert promise.id == fixture_promise["id"], f"{label}: promise.id"
        assert promise.state == fixture_promise["state"], f"{label}: promise.state"
        assert promise.timeout_at == fixture_promise["timeoutAt"], f"{label}: promise.timeoutAt"
        assert promise.created_at == fixture_promise["createdAt"], f"{label}: promise.createdAt"

        dumped = promise.model_dump(by_alias=True, exclude_none=True)
        assert dumped["id"] == fixture_promise["id"]
        assert dumped["timeoutAt"] == fixture_promise["timeoutAt"]
        assert dumped["createdAt"] == fixture_promise["createdAt"]
        assert dumped["state"] == fixture_promise["state"]

    def test_task_in_response_parses_as_task(self, scenario: dict[str, Any]) -> None:
        step = scenario["steps"][4]
        raw_task = step["response"]["data"]["task"]
        task = Task.model_validate(raw_task)
        assert task.id == raw_task["id"]
        assert task.version == raw_task["version"]
        assert task.state == raw_task["state"]
        assert task.resumes == []
        assert task.pid == raw_task["pid"]
        assert task.ttl == raw_task["ttl"]

    def test_schedule_in_response_parses_as_schedule(self, scenario: dict[str, Any]) -> None:
        step = scenario["steps"][15]
        raw_sched = step["response"]["data"]["schedule"]
        sched = Schedule.model_validate(raw_sched)
        assert sched.id == raw_sched["id"]
        assert sched.cron == raw_sched["cron"]
        assert sched.created_at == raw_sched["createdAt"]
        assert sched.next_run_at == raw_sched["nextRunAt"]
        assert sched.promise_id == raw_sched["promiseId"]
        assert sched.promise_timeout == raw_sched["promiseTimeout"]

        dumped = sched.model_dump(by_alias=True, exclude_none=True)
        assert dumped["id"] == raw_sched["id"]
        assert dumped["cron"] == raw_sched["cron"]
        assert dumped["createdAt"] == raw_sched["createdAt"]
        assert dumped["nextRunAt"] == raw_sched["nextRunAt"]


# ---------------------------------------------------------------------------
# Section 2: HTTP request mapping (http_translation.json requests)
# ---------------------------------------------------------------------------

class TestHttpRequestMapping:
    @pytest.fixture(scope="class")
    @classmethod
    def translation(cls) -> dict[str, Any]:
        return _load_fixture("http_translation.json")

    @pytest.mark.parametrize("case_index", range(19))
    def test_request_body_and_endpoint(
        self, translation: dict[str, Any], case_index: int
    ) -> None:
        case = translation["requests"][case_index]
        label = f"requests[{case_index}]: {case['case']}"

        envelope = case["envelope"]
        expected = case["expected"]

        kind = envelope["kind"]
        data = envelope["data"]
        origin = _origin_from_head(envelope["head"])

        assert kind in _KIND_TO_ENDPOINT, f"{label}: kind not in endpoint map"
        service, method = _KIND_TO_ENDPOINT[kind]
        assert service == expected["service"], f"{label}: service"
        assert method == expected["method"], f"{label}: method"

        body = _build_http_body(kind, data, origin)
        assert body == expected["body"], f"{label}: HTTP body mismatch\n  got: {body}\n  expected: {expected['body']}"


# ---------------------------------------------------------------------------
# Section 3: HTTP response reconstruction (http_translation.json responses)
# ---------------------------------------------------------------------------


def _parse_int64_fields(obj: Any) -> Any:
    if isinstance(obj, str):
        try:
            return int(obj)
        except ValueError:
            return obj
    if isinstance(obj, dict):
        return {k: _parse_int64_fields(v) for k, v in obj.items()}
    if isinstance(obj, list):
        return [_parse_int64_fields(i) for i in obj]
    return obj


def _normalize_http_body(body: dict[str, Any]) -> dict[str, Any]:
    return _parse_int64_fields(body)


class TestHttpResponseReconstruction:
    @pytest.fixture(scope="class")
    @classmethod
    def translation(cls) -> dict[str, Any]:
        return _load_fixture("http_translation.json")

    def _run_reconstruction(
        self,
        case: dict[str, Any],
    ) -> dict[str, Any]:
        kind = case["kind"]
        corr_id = case["corrId"]
        http_status = case["httpStatus"]
        raw_body = case["body"]

        body = _normalize_http_body(raw_body)

        request_data: dict[str, Any] = {}
        engine_resp = case.get("engineResponse", {})
        if isinstance(engine_resp.get("data"), dict):
            action = engine_resp["data"].get("action", {})
            if action:
                request_data = {"action": {"kind": action.get("kind", "")}}

        try:
            env = _reconstruct_from_http(kind, corr_id, http_status, body, request_data)
            return _response_envelope_as_dict(env)
        except ServerError as e:
            return {
                "kind": kind,
                "head": {
                    "corrId": corr_id,
                    "status": e.status,
                    "version": VERSION,
                },
                "data": e.data,
            }

    @pytest.mark.parametrize(
        "case_index",
        [i for i in range(12) if True],
    )
    def test_response_reconstruction(
        self, translation: dict[str, Any], case_index: int
    ) -> None:
        case = translation["responses"][case_index]
        label = f"responses[{case_index}]: {case['case']}"


        actual = self._run_reconstruction(case)
        expected = case["engineResponse"]


        assert actual["kind"] == expected["kind"], f"{label}: kind"
        assert actual["head"]["corrId"] == expected["head"]["corrId"], f"{label}: corrId"
        assert actual["head"]["status"] == expected["head"]["status"], f"{label}: status"
        assert actual["head"]["version"] == expected["head"]["version"], f"{label}: version"
        assert actual["data"] == expected["data"], (
            f"{label}: data mismatch\n  got: {actual['data']}\n  expected: {expected['data']}"
        )
