"""Actor inboxes for LocalNetwork. Call only under its state lock."""

from __future__ import annotations

from copy import deepcopy
from typing import Any, NamedTuple
from uuid import uuid4

from durable_nats_sdk.wire import Value

_Address = tuple[str, str]
_Record = dict[str, Any]
_Objects = dict[str, dict[str, _Record]]
_Reply = tuple[int, str | _Record]
_MAX_UINT32 = 2**32 - 1
_ACTION_FIELDS = {
    "submit": {"method", "input", "maxAttempts"},
    "get": set(),
    "cancel": set(),
    "suspend": {"waitId"},
    "resume": set(),
    "steer": {"instruction"},
    "send": {"messageId", "targetName", "targetKey", "payload"},
    "claim": {"method", "leaseMs"},
    "renew": {"turnToken", "leaseMs"},
    "checkpoint": {"turnToken", "checkpointIndex", "state", "progress"},
    "complete": {"turnToken", "checkpointIndex", "state", "result"},
    "fail": {"turnToken", "retryable"},
}

_OPTIONAL_ACTION_FIELDS = {
    "resume": {"waitId", "value"},
    "suspend": {"turnToken"},
    "steer": {"turnToken"},
    "send": {"turnToken"},
    "checkpoint": {"messages"},
    "complete": {"messages"},
}


class LiveWaiter(NamedTuple):
    expires_at: int
    after_sequence: int


def _identifier(value: Any) -> bool:
    return isinstance(value, str) and bool(value) and "\0" not in value


def _valid(data: _Record) -> bool:
    action = data.get("action")
    if not isinstance(action, str) or action not in _ACTION_FIELDS:
        return False
    fields = {"name", "action"} | _ACTION_FIELDS[action]
    optional = _OPTIONAL_ACTION_FIELDS.get(action, set())
    if action != "claim":
        fields.update(("key", "invocationId"))
    if action == "submit":
        data.setdefault("maxAttempts", 3)
    if not fields <= data.keys() or data.keys() - fields - optional:
        return False
    for field in (fields | optional) & data.keys() & {
        "name", "key", "invocationId", "turnToken", "method",
        "waitId", "messageId", "targetName", "targetKey",
    }:
        if not _identifier(data[field]):
            return False
    for field, low, high in (
        ("leaseMs", 1000, 300_000),
        ("checkpointIndex", 0, _MAX_UINT32),
        ("maxAttempts", 1, 100),
    ):
        if field in fields and (
            type(data[field]) is not int or not low <= data[field] <= high
        ):
            return False
    if "retryable" in fields and type(data["retryable"]) is not bool:
        return False
    for field in (fields | optional) & data.keys() & {
        "input", "state", "progress", "result", "value", "instruction", "payload",
    }:
        try:
            payload = Value.model_validate(data[field], strict=True)
        except ValueError:
            return False
        if not _identifier(payload.data):
            return False
        data[field] = payload.model_dump_wire()
        if field == "input" and not payload.headers:
            data[field].pop("headers", None)
    if "messages" in data:
        messages = data["messages"]
        if not isinstance(messages, list):
            return False
        for message in messages:
            if not isinstance(message, dict) or not all(
                _identifier(message.get(field))
                for field in ("messageId", "targetName", "targetKey")
            ):
                return False
            try:
                payload = Value.model_validate(message.get("payload"), strict=True)
            except ValueError:
                return False
            if not _identifier(payload.data):
                return False
            message["payload"] = payload.model_dump_wire()
    return True


def _conflict(code: str) -> _Reply:
    return 409, {"code": code, "message": code}


def _public(record: _Record) -> _Record:
    return deepcopy({k: v for k, v in record.items() if not k.startswith("_")})


class LocalActors:
    def __init__(self) -> None:
        self.records: dict[_Address, dict[str, _Record]] = {}
        # Ordered IDs preserve FIFO through retries and allow arbitrary cancellation.
        self.pending: dict[_Address, dict[str, None]] = {}
        self.messages: dict[str, _Record] = {}

    def _finish(self, record: _Record, status: str) -> None:
        record.pop("_token", None)
        record.pop("_expiresAt", None)
        record["status"] = status
        if status not in ("queued", "suspended"):
            record.pop("waitId", None)
            record.pop("_continueAttempt", None)
            record.pop("_resumeValue", None)
            address = (record["name"], record["key"])
            del self.pending[address][record["invocationId"]]

    def _fail(self, record: _Record, retry: bool) -> None:
        again = retry and record["attempt"] < record["maxAttempts"]
        self._finish(record, "queued" if again else "failed")

    def dispatch_messages(self, now: int) -> int:
        """Accept committed actor messages into their recipient inboxes."""
        delivered = 0
        pending = sorted(
            (message for message in self.messages.values() if not message.get("delivered")),
            key=lambda message: message["messageId"],
        )
        for intent in pending:
            address = (intent["targetName"], intent["targetKey"])
            self.head(address, now)
            records = self.records.setdefault(address, {})
            existing = records.get(intent["messageId"])
            if existing is not None:
                if (
                    existing["method"] == "message"
                    and existing["input"] == intent["payload"]
                ):
                    intent["delivered"] = True
                    delivered += 1
                continue
            if len(records) == _MAX_UINT32:
                continue
            record = {
                "name": intent["targetName"],
                "key": intent["targetKey"],
                "invocationId": intent["messageId"],
                "method": "message",
                "input": deepcopy(intent["payload"]),
                "maxAttempts": 3,
                "status": "queued",
                "sequence": len(records) + 1,
                "attempt": 0,
                "checkpointIndex": 0,
                "_acceptedAt": now,
            }
            records[intent["messageId"]] = record
            self.pending.setdefault(address, {})[intent["messageId"]] = None
            intent["delivered"] = True
            delivered += 1
        return delivered

    def head(self, address: _Address, now: int) -> _Record | None:
        queue = self.pending.get(address)
        if not queue:
            return None
        records = self.records[address]
        first = records[next(iter(queue))]
        if first["status"] == "running" and first["_expiresAt"] <= now:
            self._fail(first, True)
        return records[next(iter(queue))] if queue else None

    def _claim(
        self,
        data: _Record,
        now: int,
        objects: _Objects,
        turns: dict[_Address, _Record],
        waiters: dict[_Address, dict[str, LiveWaiter]],
    ) -> _Reply:
        def eligible():
            for address in self.pending:
                if address[0] != data["name"] or address in turns:
                    continue
                head = self.head(address, now)
                if (
                    not head
                    or head["status"] != "queued"
                    or head["method"] != data["method"]
                ):
                    continue
                first = next(iter(waiters.get(address, {}).values()), None)
                if first is None or first.after_sequence >= head["sequence"]:
                    yield head

        record = min(
            eligible(), key=lambda h: (h["_acceptedAt"], h["key"]), default=None
        )
        if record is None:
            return 200, {"status": "idle"}
        record["status"] = "running"
        if not record.pop("_continueAttempt", False):
            record["attempt"] += 1
        record["_expiresAt"] = now + data["leaseMs"]
        record["_token"] = uuid4().hex
        reply = _public(record)
        reply["turnToken"] = record["_token"]
        current = objects.get(record["name"], {}).get(record["key"])
        if current:
            reply["state"] = deepcopy(current["state"])
        record.pop("steering", None)
        if "_resumeValue" in record:
            reply["resumeValue"] = deepcopy(record["_resumeValue"])
        return 200, reply

    def handle(
        self,
        request: _Record,
        now: int,
        objects: _Objects,
        turns: dict[_Address, _Record],
        waiters: dict[_Address, dict[str, LiveWaiter]],
    ) -> _Reply:
        data = request.copy()
        if not _valid(data):
            return 400, "invalid actor invocation"
        action = data["action"]
        if action == "claim":
            return self._claim(data, now, objects, turns, waiters)

        address = (data["name"], data["key"])
        invocation_id = data["invocationId"]
        self.head(address, now)
        records = self.records.get(address, {})
        record = records.get(invocation_id)
        if action == "submit":
            if record is not None:
                if any(
                    record[k] != data[k] for k in ("method", "input", "maxAttempts")
                ):
                    return _conflict("invocation_conflict")
                return 200, _public(record)
            if len(records) == _MAX_UINT32:
                return _conflict("sequence_exhausted")
            data.pop("action")
            record = dict(
                data,
                status="queued",
                sequence=len(records) + 1,
                attempt=0,
                checkpointIndex=0,
                _acceptedAt=now,
            )
            self.records.setdefault(address, {})[invocation_id] = record
            self.pending.setdefault(address, {})[invocation_id] = None
            return 200, _public(record)
        if record is None:
            return 404, "invocation not found"
        if action == "cancel" and record["status"] in ("queued", "running", "suspended"):
            self._finish(record, "cancelled")
        if action in ("get", "cancel"):
            return 200, _public(record)
        if action == "resume":
            if record["status"] != "suspended" or data.get("waitId") != record["waitId"]:
                return _conflict("not_suspended")
            if "_resumeValue" in record and "value" in data:
                return _conflict("resume_pending")
            record["status"] = "queued"
            record.pop("waitId", None)
            if "value" in data:
                record["_resumeValue"] = data["value"]
            self.pending.setdefault(address, {}).setdefault(invocation_id, None)
            return 200, _public(record)
        if action == "steer":
            if record["status"] in ("succeeded", "failed", "cancelled"):
                return _conflict("invocation_finished")
            token = data.get("turnToken")
            if token is not None and record.get("_token") != token:
                return _conflict("turn_lost")
            record["steering"] = data["instruction"]
            return 200, _public(record)
        if action in ("suspend", "send"):
            token = data.get("turnToken")
            owns = token is not None and record.get("_token") == token
            if action == "suspend":
                allowed = owns if token is not None else record["status"] == "queued"
            else:
                allowed = token is None or owns
            if not allowed:
                return _conflict("turn_lost")
            if action == "suspend":
                if owns:
                    record["_continueAttempt"] = True
                    record.pop("_resumeValue", None)
                record["status"] = "suspended"
                record["waitId"] = data["waitId"]
                record.pop("_token", None)
                record.pop("_expiresAt", None)
                return 200, _public(record)
            intent = {
                "messageId": data["messageId"],
                "sourceName": data["name"],
                "sourceKey": data["key"],
                "targetName": data["targetName"],
                "targetKey": data["targetKey"],
                "payload": deepcopy(data["payload"]),
                "delivered": False,
            }
            existing = self.messages.get(data["messageId"])
            if existing is not None and any(
                existing[field] != intent[field]
                for field in ("targetName", "targetKey", "payload")
            ):
                return _conflict("message_conflict")
            self.messages.setdefault(data["messageId"], intent)
            return 200, _public(record)
        if record.get("_token") != data["turnToken"]:
            return _conflict("turn_lost")
        if action == "renew":
            record["_expiresAt"] = now + data["leaseMs"]
        elif action == "fail":
            record.pop("_resumeValue", None)
            self._fail(record, data["retryable"])
        else:
            if data["checkpointIndex"] != record["checkpointIndex"]:
                return _conflict("turn_lost")
            name, key = address
            current = objects.get(name, {}).get(key, {})
            version = current.get("version", 0)
            if version >= 2**53 - 1:
                return _conflict("version_exhausted")
            intents: list[_Record] = []
            for message in data.get("messages", []):
                intent = {
                    "messageId": message["messageId"],
                    "sourceName": name,
                    "sourceKey": key,
                    "targetName": message["targetName"],
                    "targetKey": message["targetKey"],
                    "payload": deepcopy(message["payload"]),
                    "delivered": False,
                }
                existing = self.messages.get(message["messageId"])
                if existing is not None and any(
                    existing[field] != intent[field]
                    for field in ("targetName", "targetKey", "payload")
                ):
                    return _conflict("message_conflict")
                if existing is None:
                    intents.append(intent)
            self.messages.update({intent["messageId"]: intent for intent in intents})
            if action == "checkpoint":
                if record["checkpointIndex"] == _MAX_UINT32:
                    return _conflict("checkpoint_exhausted")
                record.pop("_resumeValue", None)
                record["progress"] = data["progress"]
                record["checkpointIndex"] += 1
            else:
                record["result"] = data["result"]
                self._finish(record, "succeeded")
            objects.setdefault(name, {})[key] = {
                "version": version + 1,
                "state": data["state"],
                "receipts": current.get("receipts", {}),
            }
        return 200, _public(record)
