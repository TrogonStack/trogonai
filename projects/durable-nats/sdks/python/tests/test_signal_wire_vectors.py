"""Replay the shared signal wire vectors through the Python signal API."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.codec import Codec
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.signals import Signals
from durable_nats_sdk.wire import ResponseEnvelope, ResponseHead, Value, VERSION


_VECTORS = json.loads(
    (
        Path(__file__).resolve().parents[3] / "conformance" / "wire_vectors.json"
    ).read_text()
)["signalVectors"]
_NOW = 1_700_000_000_000


class _ValueCodec(Codec):
    def encode(self, value: Any) -> Value:
        return value if isinstance(value, Value) else Value.model_validate(value)

    def decode(self, value: Value) -> Any:
        return value


def _key(signal: str, message_id: str) -> str:
    return f"{signal}\0{message_id}"


def _assignment(generation: int, signal: str, cursor: int) -> str:
    return f"{generation}\0{signal}\0{cursor}"


def _hash(payload: Value) -> str:
    return json.dumps(
        {"headers": payload.headers or {}, "data": payload.data or ""},
        separators=(",", ":"),
    )


class _SignalVectorNetwork(Network):
    """Minimal in-memory implementation of the engine signal contract."""

    def __init__(self) -> None:
        self.inboxes: dict[str, dict[str, Any]] = {}

    def _inbox(self, inbox_id: str) -> dict[str, Any]:
        inbox = self.inboxes.get(inbox_id)
        if inbox is None:
            inbox = {
                "id": inbox_id,
                "state": "open",
                "activeGeneration": 0,
                "generationTask": None,
                "capacity": 1024,
                "signalCapacity": 256,
                "nextSequence": {},
                "dedupe": {},
                "messages": {},
                "index": {},
                "queued": 0,
                "queuedBySignal": {},
                "assignments": {},
                "receiveCursor": {},
            }
            self.inboxes[inbox_id] = inbox
        return inbox

    @staticmethod
    def _fail(kind: str, status: int, data: Any) -> None:
        raise ServerError(status, kind, data)

    @staticmethod
    def _ok(kind: str, data: Any) -> ResponseEnvelope:
        return ResponseEnvelope(
            kind=kind,
            head=ResponseHead(corrId="corr", status=200, version=VERSION),
            data=data,
        )

    @staticmethod
    def _receipt(inbox: dict[str, Any], dedupe: dict[str, Any]) -> dict[str, Any]:
        return dict(dedupe["receipt"])

    async def send(self, envelope: Any) -> ResponseEnvelope:
        data = envelope.data
        if envelope.kind == "signal.send":
            return self._send_signal(data)
        if envelope.kind == "signal.receive":
            return self._receive(data)
        if envelope.kind == "signal.bind":
            return self._bind(data)
        if envelope.kind == "signal.receipt":
            return self._receipt_lookup(data)
        if envelope.kind == "signal.close":
            return self._close(data)
        raise AssertionError(f"unexpected kind {envelope.kind}")

    def _send_signal(self, data: dict[str, Any]) -> ResponseEnvelope:
        kind = "signal.send"
        inbox_id = data["inbox"]
        signal = data["signal"]
        message_id = data["messageId"]
        payload = Value.model_validate(data.get("payload", {}))
        timeout_at = data.get("timeoutAt")
        generation = data.get("generation")
        if (timeout_at is not None and timeout_at < 0) or generation == 0:
            self._fail(kind, 400, "bad request")

        inbox = self._inbox(inbox_id)
        message_key = _key(signal, message_id)
        payload_hash = _hash(payload)
        dedupe = inbox["dedupe"].get(message_key)
        if dedupe is not None:
            if dedupe["payloadHash"] == payload_hash:
                return self._ok(
                    kind,
                    {
                        "receipt": self._receipt(inbox, dedupe),
                        "duplicate": True,
                        "activeGeneration": inbox["activeGeneration"],
                    },
                )
            self._fail(
                kind,
                409,
                {
                    "code": "conflict",
                    "message": "message id already accepted with a different payload",
                    "receipt": self._receipt(inbox, dedupe),
                },
            )
        if inbox["state"] == "terminal":
            self._fail(
                kind,
                409,
                {
                    "code": "workflow_finished",
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox["activeGeneration"],
                },
            )
        if (
            generation is not None
            and inbox["activeGeneration"] != 0
            and generation != inbox["activeGeneration"]
        ):
            self._fail(
                kind,
                409,
                {
                    "code": "generation_closed",
                    "message": "generation is not active",
                    "activeGeneration": inbox["activeGeneration"],
                },
            )
        if timeout_at is not None and timeout_at <= _NOW:
            self._fail(
                kind,
                410,
                {"code": "expired", "message": "signal deadline has passed"},
            )
        if data.get("inboxCapacity") is not None:
            inbox["capacity"] = data["inboxCapacity"]
        if data.get("signalCapacity") is not None:
            inbox["signalCapacity"] = data["signalCapacity"]
        if inbox["activeGeneration"] == 0 and generation is not None:
            inbox["activeGeneration"] = generation

        signal_queued = inbox["queuedBySignal"].get(signal, 0)
        if (
            inbox["queued"] >= inbox["capacity"]
            or signal_queued >= inbox["signalCapacity"]
        ):
            self._fail(
                kind,
                429,
                {
                    "code": "inbox_full",
                    "message": "signal inbox is full",
                    "retryable": True,
                    "activeGeneration": inbox["activeGeneration"],
                },
            )

        sequence = inbox["nextSequence"].get(signal, 1)
        inbox["nextSequence"][signal] = sequence + 1
        receipt: dict[str, Any] = {
            "inbox": inbox_id,
            "signal": signal,
            "messageId": message_id,
            "sequence": sequence,
            "state": "accepted",
            "payloadHash": payload_hash,
            "acceptedAt": _NOW,
            "deliveryCount": 0,
            "generation": generation
            if generation is not None
            else inbox["activeGeneration"],
        }
        if timeout_at is not None:
            receipt["timeoutAt"] = timeout_at
        inbox["messages"][message_key] = {
            "receipt": receipt,
            "payload": payload,
        }
        inbox["dedupe"][message_key] = {
            "receipt": receipt,
            "payloadHash": payload_hash,
        }
        index = inbox["index"].setdefault(signal, {})
        index[sequence] = message_key
        inbox["queued"] += 1
        inbox["queuedBySignal"][signal] = signal_queued + 1
        return self._ok(
            kind,
            {
                "receipt": dict(receipt),
                "duplicate": False,
                "activeGeneration": inbox["activeGeneration"],
            },
        )

    def _receive(self, data: dict[str, Any]) -> ResponseEnvelope:
        kind = "signal.receive"
        inbox_id = data["inbox"]
        signal = data["signal"]
        generation = data.get("generation", 0)
        cursor = data.get("cursor", 0)
        wait = data.get("wait") is True
        if generation == 0 or (wait and data.get("taskId") is None):
            self._fail(kind, 400, "bad request")
        inbox = self._inbox(inbox_id)
        if inbox["state"] == "terminal":
            self._fail(
                kind,
                409,
                {
                    "code": "workflow_finished",
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox["activeGeneration"],
                },
            )

        current = inbox["activeGeneration"]
        effective_generation = (
            (1 if current == 0 else current)
            if data.get("generation") is None
            else generation
        )
        if current == 0:
            inbox["activeGeneration"] = effective_generation
            inbox["generationTask"] = data.get("taskId")
        elif effective_generation > current:
            if data.get("taskId") is None:
                self._fail(kind, 400, "bad request")
            inbox["activeGeneration"] = effective_generation
            inbox["generationTask"] = data["taskId"]
        elif effective_generation < current:
            if _assignment(effective_generation, signal, cursor) not in inbox[
                "assignments"
            ]:
                self._fail(
                    kind,
                    409,
                    {
                        "code": "generation_closed",
                        "message": "generation is not active",
                        "activeGeneration": current,
                    },
                )
        elif inbox["generationTask"] is None and data.get("taskId") is not None:
            inbox["generationTask"] = data["taskId"]

        assignment = _assignment(effective_generation, signal, cursor)
        assigned = inbox["assignments"].get(assignment)
        if assigned is not None:
            message = inbox["messages"].get(assigned)
            if message is not None:
                return self._ok(
                    kind,
                    {
                        "message": {
                            **message["receipt"],
                            "payload": message["payload"].model_dump_wire(),
                        },
                        "waiting": False,
                        "replay": True,
                        "activeGeneration": inbox["activeGeneration"],
                    },
                )
            dedupe = inbox["dedupe"].get(assigned)
            if dedupe is not None:
                return self._ok(
                    kind,
                    {
                        "message": None,
                        "receipt": self._receipt(inbox, dedupe),
                        "compacted": True,
                        "replay": True,
                        "activeGeneration": inbox["activeGeneration"],
                    },
                )
            del inbox["assignments"][assignment]

        next_sequence = inbox["receiveCursor"].get(signal, 1)
        new_cursor = next_sequence
        found: str | None = None
        for sequence, message_key in sorted(inbox["index"].get(signal, {}).items()):
            if sequence < next_sequence:
                continue
            new_cursor = sequence + 1
            candidate = inbox["messages"].get(message_key)
            if candidate is not None and candidate["receipt"]["state"] == "accepted":
                found = message_key
                break
        inbox["receiveCursor"][signal] = new_cursor
        if found is None:
            return self._ok(
                kind,
                {
                    "message": None,
                    "waiting": wait,
                    "replay": False,
                    "activeGeneration": inbox["activeGeneration"],
                },
            )

        stored = inbox["messages"][found]
        stored["receipt"] = {
            **stored["receipt"],
            "state": "delivered",
            "deliveredAt": _NOW,
            "deliveryCount": stored["receipt"]["deliveryCount"] + 1,
        }
        dedupe = inbox["dedupe"].get(found)
        if dedupe is not None:
            dedupe["receipt"] = {
                **dedupe["receipt"],
                "state": "delivered",
                "deliveredAt": _NOW,
                "deliveryCount": stored["receipt"]["deliveryCount"],
            }
        inbox["assignments"][assignment] = found
        inbox["queued"] = max(0, inbox["queued"] - 1)
        inbox["queuedBySignal"][signal] = max(
            0, inbox["queuedBySignal"].get(signal, 0) - 1
        )
        return self._ok(
            kind,
            {
                "message": {
                    **stored["receipt"],
                    "payload": stored["payload"].model_dump_wire(),
                },
                "waiting": False,
                "replay": False,
                "activeGeneration": inbox["activeGeneration"],
            },
        )

    def _bind(self, data: dict[str, Any]) -> ResponseEnvelope:
        kind = "signal.bind"
        inbox_id = data["inbox"]
        generation = data["generation"]
        task_id = data["taskId"]
        if generation == 0 or not inbox_id or not task_id:
            self._fail(kind, 400, "bad request")
        inbox = self._inbox(inbox_id)
        if inbox["state"] == "terminal":
            self._fail(
                kind,
                409,
                {
                    "code": "workflow_finished",
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox["activeGeneration"],
                },
            )
        if generation < inbox["activeGeneration"]:
            self._fail(
                kind,
                409,
                {
                    "code": "generation_closed",
                    "message": "generation is not active",
                    "activeGeneration": inbox["activeGeneration"],
                },
            )
        if generation > inbox["activeGeneration"]:
            inbox["activeGeneration"] = generation
            inbox["generationTask"] = task_id
        elif inbox["generationTask"] is None:
            inbox["generationTask"] = task_id
        elif inbox["generationTask"] != task_id:
            self._fail(
                kind,
                409,
                {
                    "code": "conflict",
                    "message": "generation is bound to a different task",
                    "activeGeneration": inbox["activeGeneration"],
                    "taskId": inbox["generationTask"],
                },
            )
        return self._ok(
            kind,
            {
                "inbox": inbox_id,
                "activeGeneration": inbox["activeGeneration"],
                "taskId": task_id,
            },
        )

    def _receipt_lookup(self, data: dict[str, Any]) -> ResponseEnvelope:
        kind = "signal.receipt"
        inbox = self.inboxes.get(data["inbox"])
        stored = (
            inbox["dedupe"].get(_key(data["signal"], data["messageId"]))
            if inbox is not None
            else None
        )
        if inbox is None or stored is None:
            self._fail(kind, 404, "not found")
        return self._ok(
            kind,
            {
                "receipt": self._receipt(inbox, stored),
                "activeGeneration": inbox["activeGeneration"],
            },
        )

    def _close(self, data: dict[str, Any]) -> ResponseEnvelope:
        kind = "signal.close"
        inbox_id = data["inbox"]
        inbox = self.inboxes.get(inbox_id)
        if inbox is None:
            self._fail(kind, 404, "not found")
        inbox["state"] = "terminal"
        inbox["messages"].clear()
        inbox["index"].clear()
        inbox["assignments"].clear()
        inbox["queued"] = 0
        inbox["queuedBySignal"].clear()
        return self._ok(kind, {"inbox": inbox_id, "state": "terminal"})

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise AssertionError("not used")

    async def close(self) -> None:
        return None


def _error_field(error: ServerError, field: str) -> Any:
    data = error.data
    if isinstance(data, dict):
        if field in data:
            return data[field]
        receipt = data.get("receipt")
        if isinstance(receipt, dict):
            return receipt.get(field)
    return None


# The SDK refuses these requests before sending, so the engine's status for
# them is only reachable by a raw client.
_REFUSED_BEFORE_SENDING = {"bind-rejects-generation-zero"}


@pytest.mark.parametrize("vector", _VECTORS, ids=lambda vector: vector["id"])
async def test_signal_wire_vector(vector: dict[str, Any]) -> None:
    network = _SignalVectorNetwork()
    signals = Signals(network, _ValueCodec())

    for step in vector["steps"]:
        data = step["data"]
        expected = step["expect"]
        expected_status = expected["status"]
        if vector["id"] in _REFUSED_BEFORE_SENDING:
            with pytest.raises(ValueError, match="positive integer"):
                await signals.bind(
                    inbox=data["inbox"],
                    generation=data["generation"],
                    task_id=data["taskId"],
                )
            assert network.inboxes == {}
            continue
        try:
            if step["kind"] == "signal.send":
                result = await signals.send(
                    inbox=data["inbox"],
                    signal=data["signal"],
                    message_id=data["messageId"],
                    payload=data.get("payload", {}),
                    timeout_at=data.get("timeoutAt"),
                    generation=data.get("generation"),
                    inbox_capacity=data.get("inboxCapacity"),
                    signal_capacity=data.get("signalCapacity"),
                )
                assert expected_status == 200
                assert result.receipt.sequence == expected["sequence"]
                if "state" in expected:
                    assert result.receipt.state == expected["state"]
                if "duplicate" in expected:
                    assert result.duplicate is expected["duplicate"]
                if "activeGeneration" in expected:
                    assert result.active_generation == expected["activeGeneration"]
            elif step["kind"] == "signal.receive":
                result = await signals.receive(
                    inbox=data["inbox"],
                    signal=data["signal"],
                    generation=data.get("generation"),
                    cursor=data.get("cursor"),
                    wait=data.get("wait", False),
                )
                assert expected_status == 200
                if expected["message"] == "null":
                    assert result.message is None
                else:
                    assert result.message is not None
                    if "sequence" in expected:
                        assert result.message.receipt.sequence == expected["sequence"]
                    if "payload" in expected:
                        assert result.message.payload.data == expected["payload"]
                    if "deliveryCount" in expected:
                        assert (
                            result.message.receipt.delivery_count
                            == expected["deliveryCount"]
                        )
                if "waiting" in expected:
                    assert result.waiting is expected["waiting"]
                if "replay" in expected:
                    assert result.replay is expected["replay"]
                if "activeGeneration" in expected:
                    assert result.active_generation == expected["activeGeneration"]
            elif step["kind"] == "signal.bind":
                result = await signals.bind(
                    inbox=data["inbox"],
                    generation=data["generation"],
                    task_id=data["taskId"],
                )
                assert expected_status == 200
                if "inbox" in expected:
                    assert result.inbox == expected["inbox"]
                if "activeGeneration" in expected:
                    assert result.active_generation == expected["activeGeneration"]
                if "taskId" in expected:
                    assert result.task_id == expected["taskId"]
            elif step["kind"] == "signal.receipt":
                result = await signals.receipt(
                    inbox=data["inbox"],
                    signal=data["signal"],
                    message_id=data["messageId"],
                )
                assert expected_status == 200
                assert result.receipt.sequence == expected["sequence"]
                if "state" in expected:
                    assert result.receipt.state == expected["state"]
            elif step["kind"] == "signal.close":
                result = await signals.close(inbox=data["inbox"])
                assert expected_status == 200
                assert result.state == expected["inboxState"]
                assert len(network.inboxes[data["inbox"]]["messages"]) == expected[
                    "messages"
                ]
            else:
                raise AssertionError(f"unknown signal kind {step['kind']}")
        except ServerError as error:
            assert error.status == expected_status
            if "code" in expected:
                assert _error_field(error, "code") == expected["code"]
            if "sequence" in expected:
                assert _error_field(error, "sequence") == expected["sequence"]
            if "activeGeneration" in expected:
                assert (
                    _error_field(error, "activeGeneration")
                    == expected["activeGeneration"]
                )
            if "retryable" in expected:
                assert _error_field(error, "retryable") is expected["retryable"]
