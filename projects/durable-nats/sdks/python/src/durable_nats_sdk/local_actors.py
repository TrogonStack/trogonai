"""Actor inboxes for LocalNetwork. Call only under its state lock."""

from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from copy import deepcopy
from typing import Any, NamedTuple
from uuid import uuid4

from durable_nats_sdk.protection import KEY_ALIAS_HEADER
from durable_nats_sdk.wire import Value

_Address = tuple[str, str]
_CanAdmit = Callable[[_Address, bool], bool]
_Record = dict[str, Any]
_Objects = dict[str, dict[str, _Record]]
_Reply = tuple[int, str | _Record]
_MAX_UINT32 = 2**32 - 1
_TERMINAL = ("succeeded", "failed", "cancelled")
_ACTION_FIELDS = {
    "submit": {"method", "input", "maxAttempts"},
    "get": set(),
    "inspect": {"key"},
    "cancel": set(),
    "suspend": {"waitId"},
    "resume": set(),
    "steer": {"instruction"},
    "enqueueinstruction": {"instructionId", "instruction"},
    "readsteering": {"turnToken"},
    "waitchild": {"turnToken", "targetName", "targetKey", "childInvocationId"},
    "send": {"messageId", "targetName", "targetKey", "payload"},
    "claim": {"method", "leaseMs"},
    "renew": {"turnToken", "leaseMs"},
    "checkpoint": {"turnToken", "checkpointIndex", "state", "progress"},
    "complete": {"turnToken", "checkpointIndex", "state", "result"},
    "fail": {"turnToken", "retryable"},
}

_OPTIONAL_ACTION_FIELDS = {
    "inspect": {"afterSequence", "limit"},
    "resume": {"waitId", "value"},
    "suspend": {"turnToken"},
    "steer": {"turnToken"},
    "enqueueinstruction": {"turnToken"},
    "send": {"turnToken"},
    "checkpoint": {"messages", "ackSteeringThrough"},
    "complete": {"messages", "ackSteeringThrough"},
}


class LiveWaiter(NamedTuple):
    expires_at: int
    after_sequence: int


def is_protected(value: _Record) -> bool:
    return KEY_ALIAS_HEADER in (value.get("headers") or {})


def state_accepts(current: _Record, pending: _Record | None, protected: bool) -> bool:
    return (
        (not current or is_protected(current["state"]) == protected)
        and (pending is None or is_protected(pending["input"]) == protected)
    )


def _identifier(value: Any) -> bool:
    return isinstance(value, str) and bool(value) and "\0" not in value


def _valid(data: _Record) -> bool:
    action = data.get("action")
    if not isinstance(action, str) or action not in _ACTION_FIELDS:
        return False
    fields = {"name", "action"} | _ACTION_FIELDS[action]
    optional = _OPTIONAL_ACTION_FIELDS.get(action, set())
    if action not in ("claim", "inspect"):
        fields.update(("key", "invocationId"))
    if action == "submit":
        data.setdefault("maxAttempts", 3)
    if not fields <= data.keys() or data.keys() - fields - optional:
        return False
    for field in (fields | optional) & data.keys() & {
        "name", "key", "invocationId", "turnToken", "method",
        "waitId", "messageId", "targetName", "targetKey",
        "childInvocationId", "instructionId",
    }:
        if not _identifier(data[field]):
            return False
    for field, low, high in (
        ("leaseMs", 1000, 300_000),
        ("checkpointIndex", 0, _MAX_UINT32),
        ("maxAttempts", 1, 100),
        ("limit", 1, 100),
        ("afterSequence", 0, _MAX_UINT32),
        ("ackSteeringThrough", 0, _MAX_UINT32),
    ):
        if field in data and (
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
        if field in ("input", "instruction", "payload") and not payload.headers:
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
            if not payload.headers:
                message["payload"].pop("headers", None)
    return True


def _conflict(code: str) -> _Reply:
    return 409, {"code": code, "message": code}


def _public(record: _Record) -> _Record:
    return deepcopy({k: v for k, v in record.items() if not k.startswith("_")})


def _inspect(records: dict[str, _Record], data: _Record) -> _Reply:
    after, limit = data.get("afterSequence", 0), data.get("limit", 50)
    entries: list[_Record] = []
    page = {"status": "inspected", "name": data["name"], "key": data["key"], "entries": entries}
    fields = (
        "invocationId", "sequence", "method", "status", "attempt",
        "maxAttempts", "checkpointIndex", "child", "waitId",
    )
    for record in records.values():
        if record["sequence"] <= after:
            continue
        if len(entries) == limit:
            page["nextSequence"] = entries[-1]["sequence"]
            break
        entry = {k: deepcopy(record[k]) for k in fields if k in record}
        entry["pendingInstructions"] = len(record.get("_instructions", ()))
        entry["leaseExpirations"] = record.get("_leaseExpirations", 0)
        entries.append(entry)
    return 200, page


def _enqueue(record: _Record, data: _Record) -> _Reply:
    if "turnToken" in data and data["turnToken"] != record.get("_token"):
        return _conflict("turn_lost")
    instruction_id = data["instructionId"]
    fingerprint = hashlib.sha256(json.dumps(data["instruction"], sort_keys=True).encode()).hexdigest()
    previous = record.get("_accepted", {}).get(instruction_id)
    if previous is not None:
        if previous != fingerprint:
            return _conflict("instruction_conflict")
        return 200, _public(record)
    if record["status"] in _TERMINAL:
        return _conflict("invocation_finished")
    pending = record.setdefault("_instructions", [])
    if len(pending) >= 100:
        return _conflict("instruction_limit")
    sequence = record.get("_acknowledged", 0) + len(pending) + 1
    if sequence > _MAX_UINT32:
        return _conflict("sequence_exhausted")
    record.setdefault("_accepted", {})[instruction_id] = fingerprint
    pending.append({
        "sequence": sequence, "instructionId": instruction_id,
        "instruction": deepcopy(data["instruction"]),
    })
    return 200, _public(record)


class LocalActors:
    def __init__(self) -> None:
        self.records: dict[_Address, dict[str, _Record]] = {}
        # Ordered IDs preserve FIFO through retries and allow arbitrary cancellation.
        self.pending: dict[_Address, dict[str, None]] = {}
        self.messages: dict[str, _Record] = {}

    def _finish(self, record: _Record, status: str) -> None:
        record.pop("_token", None)
        record.pop("_expiresAt", None)
        record.pop("_readThrough", None)
        record.pop("child", None)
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

    def _commit_messages(
        self, source: _Address, messages: list[_Record],
        can_admit: _CanAdmit,
    ) -> _Reply | None:
        intents: dict[str, _Record] = {}
        modes: dict[_Address, bool] = {}
        for message in messages:
            message_id = message["messageId"]
            target = (message["targetName"], message["targetKey"])
            recipient = self.records.get(target, {}).get(message_id)
            if recipient is not None and (
                recipient["method"] != "message" or recipient["input"] != message["payload"]
            ):
                return _conflict("recipient_conflict")
            intent = {
                "messageId": message_id,
                "sourceName": source[0],
                "sourceKey": source[1],
                "targetName": target[0],
                "targetKey": target[1],
                "payload": deepcopy(message["payload"]),
                "delivered": False,
            }
            existing = self.messages.get(message_id) or intents.get(message_id)
            if existing is not None:
                if any(
                    existing[field] != intent[field]
                    for field in ("sourceName", "sourceKey", "targetName", "targetKey", "payload")
                ):
                    return _conflict("message_conflict")
            else:
                if recipient is None:
                    # A batch can create the first two entries for the same recipient.
                    mode = is_protected(message["payload"])
                    if modes.setdefault(target, mode) != mode or not can_admit(target, mode):
                        return _conflict("state_protection_conflict")
                intents[message_id] = intent
        self.messages.update(intents)
        return None

    def dispatch_messages(self, now: int, can_admit: _CanAdmit) -> int:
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
            if len(records) == _MAX_UINT32 or not can_admit(address, is_protected(intent["payload"])):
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

    def pending_head(self, address: _Address) -> _Record | None:
        queue = self.pending.get(address)
        return self.records[address][next(iter(queue))] if queue else None

    def _expire(self, address: _Address, now: int) -> _Record | None:
        first = self.pending_head(address)
        if not first:
            return None
        if first["status"] == "running" and first["_expiresAt"] <= now:
            first["_leaseExpirations"] = first.get("_leaseExpirations", 0) + 1
            self._fail(first, True)
            return self.pending_head(address)
        return first

    def head(self, address: _Address, now: int) -> _Record | None:
        first = self._expire(address, now)
        if first and "child" in first:
            child = first["child"]
            target = (child["name"], child["key"])
            self._expire(target, now)
            if self.records[target][child["invocationId"]]["status"] in _TERMINAL:
                self._finish(first, "queued")
        return first

    def _wait_for_child(self, record: _Record, data: _Record, now: int) -> _Reply:
        address = (data["targetName"], data["targetKey"])
        child_id = data["childInvocationId"]
        target = self.records.get(address, {}).get(child_id)
        if target is None:
            return 404, "invocation not found"
        self._expire(address, now)
        if target["status"] in _TERMINAL:
            self._finish(record, "queued")
        else:
            # A child behind a suspended head depends on the head's child too.
            seen = {(record["name"], record["key"])}
            cursor = address
            while True:
                if cursor in seen:
                    return _conflict("child_cycle")
                seen.add(cursor)
                head = self.head(cursor, now)
                if not head or "child" not in head:
                    break
                cursor = (head["child"]["name"], head["child"]["key"])
            self._finish(record, "suspended")
            record["child"] = {"name": address[0], "key": address[1], "invocationId": child_id}
        record.pop("_resumeValue", None)
        record["_continueAttempt"] = True
        return 200, _public(record)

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
        can_admit: _CanAdmit,
    ) -> _Reply:
        data = request.copy()
        if not _valid(data):
            return 400, "invalid actor invocation"
        action = data["action"]
        if action == "claim":
            return self._claim(data, now, objects, turns, waiters)

        address = (data["name"], data["key"])
        self.head(address, now)
        records = self.records.get(address, {})
        if action == "inspect":
            return _inspect(records, data)
        invocation_id = data["invocationId"]
        record = records.get(invocation_id)
        if action == "submit":
            if record is not None:
                if any(
                    record[k] != data[k] for k in ("method", "input", "maxAttempts")
                ):
                    return _conflict("invocation_conflict")
                return 200, _public(record)
            if not can_admit(address, is_protected(data["input"])):
                return _conflict("state_protection_conflict")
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
            if record["status"] != "suspended" or "waitId" not in record or data.get("waitId") != record["waitId"]:
                return _conflict("not_suspended")
            if "_resumeValue" in record and "value" in data:
                return _conflict("resume_pending")
            record["status"] = "queued"
            record.pop("waitId", None)
            if "value" in data:
                record["_resumeValue"] = data["value"]
            self.pending.setdefault(address, {}).setdefault(invocation_id, None)
            return 200, _public(record)
        if action == "enqueueinstruction":
            return _enqueue(record, data)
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
                self._finish(record, "suspended")
                record["waitId"] = data["waitId"]
                return 200, _public(record)
            if conflict := self._commit_messages(address, [data], can_admit):
                return conflict
            return 200, _public(record)
        if record.get("_token") != data["turnToken"]:
            return _conflict("turn_lost")
        if action == "waitchild":
            return self._wait_for_child(record, data, now)
        if action == "readsteering":
            batch = record.get("_instructions", [])
            record["_readThrough"] = record.get("_acknowledged", 0) + len(batch)
            return 200, {**_public(record), "instructions": deepcopy(batch)}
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
            if not state_accepts(current, record, is_protected(data["state"])):
                return _conflict("state_protection_conflict")
            acknowledged = record.get("_acknowledged", 0)
            through = data.get("ackSteeringThrough")
            if through and not acknowledged <= through <= record.get("_readThrough", 0):
                return _conflict("invalid_ack")
            prefix = through - acknowledged if through else 0
            if action == "complete" and prefix < len(record.get("_instructions", ())):
                if through is None:
                    return _conflict("steering_pending")
                self._finish(record, "queued")
                record["_continueAttempt"] = True
                return 200, _public(record)
            if action == "checkpoint" and record["checkpointIndex"] == _MAX_UINT32:
                return _conflict("checkpoint_exhausted")
            version = current.get("version", 0)
            if version >= 2**53 - 1:
                return _conflict("version_exhausted")
            if conflict := self._commit_messages(address, data.get("messages", []), can_admit):
                return conflict
            if prefix:
                del record["_instructions"][:prefix]
                record["_acknowledged"] = through
            if action == "checkpoint":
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
