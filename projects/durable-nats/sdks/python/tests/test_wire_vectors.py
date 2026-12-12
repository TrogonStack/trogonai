"""Reader checks for the shared public wire vector corpus.

The fixtures live in ``conformance/`` at the component root. These tests pin
the Python SDK's actual behavior, including differences from the other SDKs.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest
from pydantic import ValidationError

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import (
    _CONNECT_ERROR_CODE_TO_STATUS,
    _build_http_body,
    _reconstruct_response,
)
from durable_nats_sdk.journal import args_digest
from durable_nats_sdk.wire import (
    DurablePromise,
    Envelope,
    ResponseEnvelope,
    Schedule,
    Task,
    TaskAcquireData,
    TaskReleaseData,
    TaskRetryDecision,
    Value,
    WorkerAnnounceData,
    validate_function_version,
)

_CONFORMANCE_DIR = Path(__file__).parent.parent.parent.parent / "conformance"


def _load(name: str) -> Any:
    return json.loads((_CONFORMANCE_DIR / name).read_text())


_WIRE = _load("wire_vectors.json")
_TRANSPORT = _load("transport_vectors.json")
_LEGACY = _load("legacy/wire_scenario_legacy.json")
_CODEC = JsonCodec()


def _dump_value(value: Value) -> dict[str, Any]:
    return value.model_dump(by_alias=True, exclude_none=True)


@pytest.mark.parametrize("case", _WIRE["valueVectors"], ids=lambda case: case["id"])
def test_value_vectors_match_python_reader(case: dict[str, Any]) -> None:
    expected = case["pythonSdk"]
    try:
        value = Value.model_validate(case["json"])
    except ValidationError:
        assert expected["action"] == "reject", case["id"]
        return

    assert expected["action"] == "accept", case["id"]
    assert _dump_value(value) == expected["normalized"], case["id"]


@pytest.mark.parametrize("case", _WIRE["codecVectors"], ids=lambda case: case["id"])
def test_codec_vectors_match_python_reader(case: dict[str, Any]) -> None:
    expected = case["pythonSdk"]
    try:
        value = Value.model_validate(case["value"])
    except ValidationError:
        assert expected["decode"] == "reject", case["id"]
        return

    if expected["decode"] == "error":
        with pytest.raises(Exception):
            _CODEC.decode(value)
        return

    decoded = _CODEC.decode(value)
    if expected["decode"] == "empty":
        assert decoded is None, case["id"]
    else:
        assert expected["decode"] == "value", case["id"]
        assert decoded == expected["decoded"], case["id"]


def test_python_codec_encoding_and_ascii_escaping() -> None:
    assert _CODEC.encode({"a": 1}).data == "eyJhIjoxfQ"
    assert _CODEC.encode(None).data == "bnVsbA"
    assert _CODEC.encode("héllo").data == "ImhcdTAwZTlsbG8i"


@pytest.mark.parametrize("case", _WIRE["responseVectors"], ids=lambda case: case["id"])
def test_response_vectors_match_python_reader(case: dict[str, Any]) -> None:
    expected = case["readers"]["pythonSdk"]

    if case["id"] == "structured-connect-error":
        code = case["httpBody"]["code"]
        assert _CONNECT_ERROR_CODE_TO_STATUS.get(code, 500) == expected["status"]
        assert case["httpBody"]["message"] == expected["data"]
        return

    if case["id"] == "malformed-json":
        with pytest.raises(json.JSONDecodeError):
            json.loads(case["rawText"])
        assert expected["envelope"] == "reject"
        return

    try:
        envelope = ResponseEnvelope.model_validate(case["envelope"])
    except ValidationError:
        assert expected["envelope"] == "reject", case["id"]
        return

    assert expected["envelope"] == "accept", case["id"]

    if "status" in expected:
        assert envelope.head.status == expected["status"], case["id"]
    if "version" in expected:
        assert envelope.head.version == expected["version"], case["id"]
    if "data" in expected:
        assert envelope.data == expected["data"], case["id"]
    if "revision" in expected:
        assert envelope.data["inventoryRevision"] == expected["revision"], case["id"]

    if case["id"] == "unknown-fields":
        dumped = envelope.model_dump(by_alias=True)
        assert ("futureTop" in dumped) is expected["topLevelPreserved"]
        assert ("futureData" in envelope.data) is expected["dataUnknownPreserved"]
        promise = DurablePromise.model_validate(envelope.data["promise"])
        promise_dump = promise.model_dump(by_alias=True, exclude_none=True)
        assert ("futurePromise" in promise_dump) is expected["promiseUnknownPreserved"]
        assert "futureParam" not in promise_dump["param"]

    if case["id"] == "null-param-in-promise":
        with pytest.raises(ValidationError):
            DurablePromise.model_validate(envelope.data["promise"])
        assert expected["promise"] == "reject"


@pytest.mark.parametrize("case", _WIRE["digestVectors"], ids=lambda case: case["id"])
def test_digest_vectors_match_python_sdk(case: dict[str, Any]) -> None:
    assert case["portable"] is False
    canonical = JsonCodec.canonical_bytes({"args": case["args"], "kwargs": {}})
    assert args_digest(canonical) == case["digests"]["pythonSdk"], case["id"]


@pytest.mark.parametrize("case", _TRANSPORT["cases"], ids=lambda case: case["id"])
def test_transport_vectors_match_python_http_body_builder(case: dict[str, Any]) -> None:
    data = case["data"]
    body = _build_http_body(case["kind"], data, _TRANSPORT["origin"])

    expected = dict(case["httpBody"])
    for key, default in (("timeoutAt", 0), ("param", {}), ("tags", {})):
        if key not in data:
            expected[key] = default
    assert body == expected, case["id"]


@pytest.mark.parametrize(
    "case",
    _TRANSPORT["versionTransportVectors"],
    ids=lambda case: case["id"],
)
@pytest.mark.parametrize("transport", ["nats", "http"])
def test_version_transport_vectors_match_python_encoder(
    case: dict[str, Any], transport: str
) -> None:
    if transport == "http":
        body = _build_http_body(
            case["kind"], case["natsData"], _TRANSPORT["origin"]
        )
        assert body == case["httpBody"], case["id"]
        return

    if case["kind"] == "task.acquire":
        request = TaskAcquireData.model_validate(case["natsData"])
    elif case["kind"] == "worker.announce":
        request = WorkerAnnounceData.model_validate(case["natsData"])
    else:
        pytest.fail(f"unknown version transport kind: {case['kind']}")
    assert request.model_dump_wire() == case["natsData"], case["id"]


def test_legacy_fixture_is_readable_by_python_sdk() -> None:
    for step in _LEGACY["steps"]:
        request = Envelope.model_validate(step["request"])
        response = ResponseEnvelope.model_validate(step["response"])
        assert request.head.version == _LEGACY["version"]
        assert response.head.version == _LEGACY["version"]
        assert response.kind == step["response"]["kind"]
        assert response.head.status >= 200

        if isinstance(response.data, dict):
            if "promise" in response.data:
                DurablePromise.model_validate(response.data["promise"])
            if "task" in response.data:
                Task.model_validate(response.data["task"])
            if "schedule" in response.data:
                Schedule.model_validate(response.data["schedule"])
            if "preload" in response.data:
                for promise in response.data["preload"]:
                    DurablePromise.model_validate(promise)

        if step["step"] == 6:
            assert response.head.status == 200
        if step["step"] == 22:
            assert response.head.status == 422


_RECORD_DEFAULTS: dict[str, dict[str, Any]] = {
    "promise": {
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 0,
        "createdAt": 0,
    },
    "task": {"resumes": []},
}


def _record_model(record: str) -> type[DurablePromise] | type[Task]:
    return DurablePromise if record == "promise" else Task


@pytest.mark.parametrize(
    "case",
    [case for case in _WIRE["recordVectors"] if case["engine"]["action"] == "accept"],
    ids=lambda case: case["id"],
)
def test_accepted_record_vectors_preserve_optional_fields(
    case: dict[str, Any],
) -> None:
    model = _record_model(case["record"])
    record = model.model_validate(case["json"])
    dumped = record.model_dump(by_alias=True, exclude_none=True)
    field = case["engine"]["field"]
    expected = case["engine"]["value"]

    if expected is None:
        assert field not in dumped, case["id"]
    else:
        assert dumped[field] == expected, case["id"]


@pytest.mark.parametrize(
    "case",
    [case for case in _WIRE["recordVectors"] if case["engine"]["action"] == "reject"],
    ids=lambda case: case["id"],
)
def test_rejected_record_vectors_do_not_decode_optional_fields(
    case: dict[str, Any],
) -> None:
    model = _record_model(case["record"])

    with pytest.raises(ValidationError):
        model.model_validate(case["json"])


@pytest.mark.parametrize(
    "case", _WIRE["retryDecisionVectors"], ids=lambda case: case["id"]
)
def test_retry_decision_vectors_match_python_reader(case: dict[str, Any]) -> None:
    expected = case["engine"]["action"]
    raw_retry = case["json"].get("retry")

    if expected == "reject":
        with pytest.raises(ValidationError):
            TaskRetryDecision.model_validate(raw_retry)
        with pytest.raises(ValidationError):
            _build_http_body("task.release", case["json"], _TRANSPORT["origin"])
        return

    if raw_retry is None:
        release = TaskReleaseData.model_validate(case["json"])
        assert release.retry is None
        body = _build_http_body(
            "task.release", case["json"], _TRANSPORT["origin"]
        )
        assert "retry" not in body
        return

    decision = TaskRetryDecision.model_validate(raw_retry)
    assert decision.model_dump_wire() == raw_retry, case["id"]
    body = _build_http_body("task.release", case["json"], _TRANSPORT["origin"])
    assert body["retry"] == raw_retry, case["id"]


@pytest.mark.parametrize("case", _TRANSPORT["recordVectors"], ids=lambda case: case["id"])
@pytest.mark.parametrize("transport", ["nats", "http"])
def test_transport_record_vectors_preserve_optional_fields(
    case: dict[str, Any], transport: str
) -> None:
    raw = case[transport]
    model = _record_model(case["record"])
    record = model.model_validate({**_RECORD_DEFAULTS[case["record"]], **raw})
    dumped = record.model_dump(by_alias=True, exclude_none=True)

    for field in (
        "settlementSeq",
        "attempt",
        "attemptCount",
        "policyId",
        "failureClass",
        "nextRetryAt",
    ):
        if field in raw:
            assert dumped[field] == raw[field], (case["id"], transport, field)
        else:
            assert field not in dumped, (case["id"], transport, field)


def test_connect_response_decodes_optional_counters_from_proto_int64() -> None:
    response = _reconstruct_response(
        "task.acquire",
        "corr",
        {
            "task": {
                "id": "task-1",
                "state": "acquired",
                "version": 2,
                "resumes": [],
                "attempt": "7",
            },
            "promise": {
                "id": "promise-1",
                "state": "resolved",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 100,
                "createdAt": 1,
                "settledAt": 50,
                "settlementSeq": "4",
            },
            "preload": [],
        },
        {},
    )

    assert response.data["task"]["attempt"] == 7
    assert response.data["promise"]["settlementSeq"] == 4


def test_connect_response_decodes_retry_envelope_from_proto_int64() -> None:
    response = _reconstruct_response(
        "task.acquire",
        "corr",
        {
            "task": {
                "id": "task-1",
                "state": "acquired",
                "version": 2,
                "resumes": [],
                "attempt": "7",
                "attemptCount": "3",
                "policyId": "policy-a",
                "failureClass": "business",
                "nextRetryAt": "1700000005000",
            },
            "promise": {
                "id": "promise-1",
                "state": "pending",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 100,
                "createdAt": 1,
            },
            "preload": [],
        },
        {},
    )

    task = Task.model_validate(response.data["task"])
    assert task.attempt_count == 3
    assert task.policy_id == "policy-a"
    assert task.failure_class == "business"
    assert task.next_retry_at == 1700000005000


@pytest.mark.parametrize("value", [None, "not-a-number", -1, 1.5])
def test_connect_response_omits_absent_or_invalid_optional_counters(
    value: Any,
) -> None:
    response = _reconstruct_response(
        "task.acquire",
        "corr",
        {
            "task": {
                "id": "task-1",
                "state": "acquired",
                "version": 2,
                "resumes": [],
                "attempt": value,
            },
            "promise": {
                "id": "promise-1",
                "state": "pending",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 100,
                "createdAt": 1,
                "settlementSeq": value,
            },
            "preload": [],
        },
        {},
    )

    assert "attempt" not in response.data["task"]
    assert "settlementSeq" not in response.data["promise"]


def test_connect_response_decodes_parking_from_proto_int64() -> None:
    response = _reconstruct_response(
        "task.get",
        "corr",
        {
            "task": {
                "id": "task-1",
                "state": "pending",
                "version": 0,
                "resumes": [],
                "parked": {
                    "reason": "version_unavailable",
                    "function": "work",
                    "version": "v2",
                    "subject": "nats://workers.main.v2",
                    "dispatchCount": "3",
                    "lastDispatchAt": "1700000000000",
                },
            }
        },
        {},
    )

    task = Task.model_validate(response.data["task"])
    assert task.parked is not None
    assert task.parked.dispatch_count == 3
    assert task.parked.last_dispatch_at == 1700000000000


@pytest.mark.parametrize(
    "case",
    _WIRE["versionTagVectors"],
    ids=lambda case: case["id"],
)
def test_version_tag_vectors_match_python_validator(case: dict[str, Any]) -> None:
    try:
        validate_function_version(case["version"])
    except ValueError:
        accepted = False
    else:
        accepted = True

    assert accepted is (case["engine"]["action"] == "accept"), case["id"]


@pytest.mark.parametrize(
    "case",
    _WIRE["announceVectors"],
    ids=lambda case: case["id"],
)
def test_announce_vectors_match_python_request_validation(
    case: dict[str, Any],
) -> None:
    try:
        WorkerAnnounceData.model_validate(
            {
                "group": case["group"],
                "declaration": case.get("declaration", []),
            }
        )
    except ValidationError:
        accepted = False
    else:
        accepted = True

    assert accepted is (case["engine"]["action"] == "accept"), case["id"]


@pytest.mark.parametrize("count", [256, 257])
def test_worker_declaration_list_is_bounded(count: int) -> None:
    declaration = [{"function": "work"} for _ in range(count)]

    if count == 256:
        request = WorkerAnnounceData(group="main", declaration=declaration)
        assert len(request.declaration) == 256
        return

    with pytest.raises(ValidationError):
        WorkerAnnounceData(group="main", declaration=declaration)


def test_worker_declaration_function_and_version_boundaries() -> None:
    with pytest.raises(ValidationError):
        WorkerAnnounceData(
            group="main", declaration=[{"function": "", "version": "v2"}]
        )

    assert validate_function_version("v" * 64) == "v" * 64
    with pytest.raises(ValueError):
        validate_function_version("v" * 65)


def test_worker_announce_legacy_pair_omits_the_absent_version() -> None:
    request = WorkerAnnounceData(
        group="main", declaration=[{"function": "legacy-work"}]
    )

    assert request.model_dump_wire() == {
        "group": "main",
        "declaration": [{"function": "legacy-work"}],
    }
