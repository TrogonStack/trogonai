"""Tests for wire model serialization.

Validates that Pydantic models serialize with correct camelCase keys and
that None fields are omitted (matching the Rust serde skip_serializing_if semantics).
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from durable_nats_sdk.network import (
    publish_subject,
    versioned_queue_group,
    versioned_worker_subject,
    worker_subject,
)


def test_subjects_match_the_shared_full_origin_vectors():
    cases = json.loads((Path(__file__).parents[3] / "conformance/routing_subjects.json").read_text())
    for case in cases:
        origin = case["text"] * case["repeat"] + case["suffix"]
        assert publish_subject(origin) == case["requestSubject"], case["name"]
        assert worker_subject(origin) == case["workerSubject"], case["name"]


def test_versioned_subjects_extend_the_shared_worker_vectors():
    cases = json.loads((Path(__file__).parents[3] / "conformance/routing_subjects.json").read_text())
    for case in cases:
        group = case["text"] * case["repeat"] + case["suffix"]
        assert versioned_worker_subject(group, "v2") == (
            f"{case['workerSubject']}.v2"
        ), case["name"]
    assert versioned_queue_group("charge", "v2") == "charge.v2"
    with pytest.raises(ValueError, match="function version"):
        versioned_worker_subject("g", "bad.version")

from durable_nats_sdk.wire import (
    DurablePromise,
    Envelope,
    Head,
    Task,
    Value,
    VERSION,
    PromiseCreateData,
    PromiseSettleData,
)


class TestHeadSerialization:
    def test_corr_id_uses_camel_case_alias(self):
        head = Head(**{"corrId": "abc-123", "version": VERSION, "workflow:origin": "mygroup"})
        d = head.model_dump_wire()
        assert "corrId" in d
        assert "corr_id" not in d
        assert d["corrId"] == "abc-123"

    def test_workflow_origin_included_when_nonempty(self):
        head = Head(**{"corrId": "x", "version": VERSION, "workflow:origin": "mygroup"})
        d = head.model_dump_wire()
        assert d.get("workflow:origin") == "mygroup"

    def test_workflow_origin_omitted_when_empty(self):
        head = Head(**{"corrId": "x", "version": VERSION, "workflow:origin": ""})
        d = head.model_dump_wire()
        assert "workflow:origin" not in d


class TestValueSerialization:
    def test_none_fields_omitted(self):
        v = Value()
        d = v.model_dump_wire()
        assert "data" not in d
        assert "headers" not in d

    def test_data_included_when_set(self):
        v = Value(data="aGVsbG8=")
        d = v.model_dump_wire()
        assert d["data"] == "aGVsbG8="
        assert "headers" not in d

    def test_headers_included_when_set(self):
        v = Value(headers={"content-type": "application/json"})
        d = v.model_dump_wire()
        assert d["headers"] == {"content-type": "application/json"}
        assert "data" not in d


class TestEnvelopeSerialization:
    def test_envelope_round_trip_bytes(self):
        head = Head(**{"corrId": "test-123", "version": VERSION, "workflow:origin": "mygroup"})
        env = Envelope(kind="promise.get", head=head, data={"id": "my-promise"})
        raw = env.to_bytes()
        parsed = json.loads(raw)
        assert parsed["kind"] == "promise.get"
        assert parsed["head"]["corrId"] == "test-123"
        assert parsed["head"]["workflow:origin"] == "mygroup"
        assert parsed["data"]["id"] == "my-promise"

    def test_envelope_origin_omitted_when_empty(self):
        head = Head(**{"corrId": "xyz", "version": VERSION, "workflow:origin": ""})
        env = Envelope(kind="promise.get", head=head, data={"id": "p1"})
        raw = env.to_bytes()
        parsed = json.loads(raw)
        assert "workflow:origin" not in parsed["head"]

    def test_envelope_version_in_head(self):
        head = Head(**{"corrId": "c1", "version": VERSION, "workflow:origin": ""})
        env = Envelope(kind="promise.create", head=head, data={"id": "p2", "timeoutAt": 9999})
        raw = env.to_bytes()
        parsed = json.loads(raw)
        assert parsed["head"]["version"] == VERSION


class TestPromiseDeserialization:
    def test_promise_parses_camel_case(self):
        raw = {
            "id": "my-promise",
            "state": "pending",
            "param": {"data": None},
            "value": {"data": None},
            "tags": {},
            "timeoutAt": 9999999,
            "createdAt": 1000,
        }
        p = DurablePromise.model_validate(raw)
        assert p.id == "my-promise"
        assert p.timeout_at == 9999999
        assert p.created_at == 1000
        assert p.is_pending
        assert not p.is_settled

    def test_promise_settled_at_optional(self):
        raw = {
            "id": "p2",
            "state": "resolved",
            "param": {},
            "value": {"data": "dGVzdA"},
            "tags": {},
            "timeoutAt": 1,
            "createdAt": 0,
            "settledAt": 500,
        }
        p = DurablePromise.model_validate(raw)
        assert p.is_resolved
        assert p.settled_at == 500

    def test_promise_settled_at_absent_is_none(self):
        raw = {
            "id": "p3",
            "state": "pending",
            "param": {},
            "value": {},
            "tags": {},
            "timeoutAt": 1,
            "createdAt": 0,
        }
        p = DurablePromise.model_validate(raw)
        assert p.settled_at is None

    def test_settlement_sequence_absent_stays_absent(self):
        raw = {
            "id": "p4",
            "state": "resolved",
            "param": {},
            "value": {},
            "tags": {},
            "timeoutAt": 1,
            "createdAt": 0,
            "settledAt": 1,
        }
        p = DurablePromise.model_validate(raw)

        assert p.settlement_seq is None
        dumped = p.model_dump(by_alias=True, exclude_none=True)
        assert "settlementSeq" not in dumped

    def test_settlement_sequence_round_trips_as_an_integer(self):
        p = DurablePromise.model_validate(
            {
                "id": "p5",
                "state": "resolved",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 1,
                "createdAt": 0,
                "settledAt": 1,
                "settlementSeq": 7,
            }
        )

        assert p.settlement_seq == 7
        dumped = p.model_dump(by_alias=True, exclude_none=True)
        assert dumped["settlementSeq"] == 7


class TestTaskDeserialization:
    def test_attempt_absent_stays_absent(self):
        task = Task.model_validate(
            {
                "id": "t1",
                "state": "acquired",
                "version": 2,
                "resumes": [],
                "ttl": 5_000,
                "pid": "worker-1",
            }
        )

        assert task.attempt is None
        dumped = task.model_dump(by_alias=True, exclude_none=True)
        assert "attempt" not in dumped

    def test_attempt_round_trips_as_an_integer(self):
        task = Task.model_validate(
            {
                "id": "t2",
                "state": "acquired",
                "version": 2,
                "resumes": [],
                "ttl": 5_000,
                "pid": "worker-1",
                "attempt": 3,
            }
        )

        assert task.attempt == 3
        dumped = task.model_dump(by_alias=True, exclude_none=True)
        assert dumped["attempt"] == 3

    def test_parked_counters_require_non_negative_json_integers(self):
        parked = {
            "reason": "version_unavailable",
            "function": "work",
            "version": "v2",
            "subject": "nats://workers.main.v2",
            "dispatchCount": 1,
            "lastDispatchAt": 1700000000000,
        }
        base = {"id": "t3", "state": "pending", "version": 0, "resumes": []}

        for field, value in (
            ("dispatchCount", "1"),
            ("dispatchCount", -1),
            ("lastDispatchAt", "1700000000000"),
        ):
            raw = {**base, "parked": {**parked, field: value}}
            with pytest.raises(ValueError):
                Task.model_validate(raw)


class TestPromiseCreateDataDict:
    def test_create_data_to_dict_has_camel_timeout(self):
        v = Value(data="abc")
        d = PromiseCreateData(id="p1", timeoutAt=12345, param=v, tags={"k": "v"}).to_dict()
        assert "timeoutAt" in d
        assert d["timeoutAt"] == 12345
        assert d["id"] == "p1"

    def test_empty_param_produces_empty_dict(self):
        d = PromiseCreateData(id="p1", timeoutAt=1).to_dict()
        assert d["param"] == {}


class TestPromiseSettleDataDict:
    def test_resolve_data(self):
        v = Value(data="aGVsbG8")
        d = PromiseSettleData(id="p1", state="resolved", value=v).to_dict()
        assert d["state"] == "resolved"
        assert d["value"]["data"] == "aGVsbG8"

    def test_reject_data(self):
        d = PromiseSettleData(id="p1", state="rejected").to_dict()
        assert d["state"] == "rejected"
        assert d["value"] == {}
