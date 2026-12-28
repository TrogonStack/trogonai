from __future__ import annotations

import asyncio
import json
import re
from collections.abc import Callable
from typing import TYPE_CHECKING, Any

import httpx
from pydantic import TypeAdapter

from durable_nats_sdk.errors import (
    SIGNAL_ERROR_CODE_CONNECT_HTTP,
    SIGNAL_ERROR_CODE_STATUS,
    SIGNAL_ERROR_CODES,
    PayloadTooLargeError,
    cancellation_error_from_reply,
    compensation_error_from_reply,
    payload_too_large_from_http_body_reply,
    payload_too_large_from_state_reply,
    signal_error_data_from_details,
    signal_error_code_token,
    task_error_data_from_message,
)
from durable_nats_sdk.network import (
    LazyNatsNetwork,
    MalformedReplyError,
    NatsNetwork,
    Network,
    ServerError,
    UnknownReplyError,
    new_corr_id,
)
from durable_nats_sdk.signals import (
    normalize_signal_receipt,
    normalize_signal_receive_data,
)
from durable_nats_sdk.wire import (
    RETRY_FAILURE_CLASSES,
    VERSION,
    ResponseEnvelope,
    ResponseHead,
    TaskRetryDecision,
    WorkerDeclaration,
    validate_retry_policy_id,
)

if TYPE_CHECKING:
    from durable_nats_sdk.wire import Envelope

DEFAULT_CONNECT_BODY_LIMIT = 4 * 1024 * 1024

_CONNECT_ERROR_CODE_TO_STATUS: dict[str, int] = {
    "invalid_argument": 400,
    "not_found": 404,
    "already_exists": 409,
    "failed_precondition": 422,
    "permission_denied": 403,
    "unimplemented": 501,
    "internal": 500,
    "unavailable": 503,
}

# SignalService follows the Connect protocol mapping. The legacy services
# above intentionally keep their historical status choices.
SIGNAL_CONNECT_CODE_TO_HTTP: dict[str, int] = {
    "canceled": 499,
    "invalid_argument": 400,
    "failed_precondition": 400,
    "out_of_range": 400,
    "unauthenticated": 401,
    "permission_denied": 403,
    "not_found": 404,
    "already_exists": 409,
    "aborted": 409,
    "resource_exhausted": 429,
    "internal": 500,
    "unknown": 500,
    "data_loss": 500,
    "unimplemented": 501,
    "unavailable": 503,
    "deadline_exceeded": 504,
}

_KIND_TO_ENDPOINT: dict[str, tuple[str, str]] = {
    "engine.info": ("EngineService", "Info"),
    "promise.get": ("PromiseService", "Get"),
    "promise.search": ("PromiseService", "Search"),
    "promise.create": ("PromiseService", "Create"),
    "promise.settle": ("PromiseService", "Settle"),
    "promise.register_callback": ("PromiseService", "RegisterCallback"),
    "promise.register_listener": ("PromiseService", "RegisterListener"),
    "task.get": ("TaskService", "Get"),
    "task.create": ("TaskService", "Create"),
    "task.acquire": ("TaskService", "Acquire"),
    "task.release": ("TaskService", "Release"),
    "task.heartbeat": ("TaskService", "Heartbeat"),
    "task.fulfill": ("TaskService", "Fulfill"),
    "task.suspend": ("TaskService", "Suspend"),
    "task.fence": ("TaskService", "Fence"),
    "task.halt": ("TaskService", "Halt"),
    "task.continue": ("TaskService", "Continue"),
    "schedule.get": ("ScheduleService", "Get"),
    "schedule.create": ("ScheduleService", "Create"),
    "schedule.delete": ("ScheduleService", "Delete"),
    "worker.announce": ("WorkerService", "Announce"),
    "object.get": ("ObjectService", "GetObject"),
    "object.invoke": ("ObjectService", "InvokeObject"),
    "object.commit": ("ObjectService", "CommitObject"),
    "object.turn": ("ObjectService", "TurnObject"),
    "object.turn.commit": ("ObjectService", "CommitObjectTurn"),
    "signal.send": ("SignalService", "Send"),
    "signal.receive": ("SignalService", "Receive"),
    "signal.bind": ("SignalService", "Bind"),
    "signal.receipt": ("SignalService", "Receipt"),
    "signal.close": ("SignalService", "Close"),
    "cancel.request": ("CancelService", "Request"),
    "cancel.get": ("CancelService", "Get"),
    "cancel.ack": ("CancelService", "Ack"),
    "cancel.reconcile": ("CancelService", "Reconcile"),
    "compensation.begin": ("CompensationService", "Begin"),
    "compensation.action_report": ("CompensationService", "ReportAction"),
    "compensation.intervention_open": (
        "CompensationService",
        "OpenIntervention",
    ),
    "compensation.resolve": ("CompensationService", "Resolve"),
    "compensation.get": ("CompensationService", "Get"),
}

_FENCE_KIND_MAP = {
    "promise.create": "TASK_FENCE_KIND_PROMISE_CREATE",
    "promise.settle": "TASK_FENCE_KIND_PROMISE_SETTLE",
}

_GONE_ERROR_DETAIL_TYPE = "durable_nats.v1.GoneErrorDetail"


def _has_gone_detail(details: object) -> bool:
    return isinstance(details, list) and any(
        isinstance(detail, dict)
        and detail.get("value") == ""
        and detail.get("type") in (
            _GONE_ERROR_DETAIL_TYPE,
            f"type.googleapis.com/{_GONE_ERROR_DETAIL_TYPE}",
        )
        for detail in details
    )


def _normalize_value(v: Any) -> Any:
    if not isinstance(v, dict):
        return v
    result = dict(v)
    if result.get("data") == "":
        result.pop("data", None)
    if result.get("headers") == {} or result.get("headers") is None:
        result.pop("headers", None)
    if not result:
        return None
    return result


def _normalize_optional_counter(record: dict[str, Any], key: str) -> None:
    if key not in record:
        return
    value = record[key]
    if isinstance(value, bool):
        record.pop(key, None)
        return
    if isinstance(value, int):
        if value < 0:
            record.pop(key, None)
        return
    if isinstance(value, str):
        try:
            parsed = int(value)
        except ValueError:
            record.pop(key, None)
            return
        if parsed < 0:
            record.pop(key, None)
        else:
            record[key] = parsed
        return
    record.pop(key, None)


def _normalize_optional_int64(record: dict[str, Any], key: str) -> None:
    if key not in record:
        return
    value = record[key]
    if isinstance(value, bool):
        record.pop(key, None)
        return
    if isinstance(value, int):
        return
    if isinstance(value, str):
        try:
            record[key] = int(value)
        except ValueError:
            record.pop(key, None)
        return
    record.pop(key, None)


def _int64_value(value: Any) -> int:
    if isinstance(value, bool):
        return 0
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value)
        except ValueError:
            return 0
    return 0


def _encode_http_body(body: dict[str, Any]) -> bytes:
    """Serialize a Connect JSON body exactly as the HTTP client sends it."""
    return json.dumps(
        body, ensure_ascii=False, separators=(",", ":"), allow_nan=False
    ).encode("utf-8")


_WORKER_DECLARATION_ADAPTER = TypeAdapter(WorkerDeclaration)


def _encode_declaration(value: Any) -> list[dict[str, Any]]:
    declaration = _WORKER_DECLARATION_ADAPTER.validate_python(value)
    return [pair.model_dump_wire() for pair in declaration]


def _build_http_body(kind: str, data: dict[str, Any], origin: str) -> dict[str, Any]:
    body: dict[str, Any] = {"origin": origin}

    if kind == "promise.get":
        body["id"] = data["id"]
        if data.get("journalLimit"):
            body["journalLimit"] = data["journalLimit"]

    elif kind == "promise.search":
        for key in ("state", "tags", "limit", "cursor", "inventoryToken"):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "promise.create":
        body["id"] = data["id"]
        body["timeoutAt"] = data.get("timeoutAt", 0)
        body["param"] = data.get("param", {})
        body["tags"] = data.get("tags", {})

    elif kind == "promise.settle":
        body["id"] = data["id"]
        body["state"] = data["state"]
        body["value"] = data.get("value", {})

    elif kind == "promise.register_callback":
        body["awaiter"] = data["awaiter"]
        body["awaited"] = data["awaited"]

    elif kind == "promise.register_listener":
        body["awaited"] = data["awaited"]
        body["address"] = data["address"]

    elif kind == "task.get":
        body["id"] = data["id"]

    elif kind == "task.create":
        action = data.get("action", {})
        action_data = action.get("data", action)
        body["pid"] = data.get("pid", "")
        body["ttl"] = data.get("ttl", 0)
        body["action"] = {
            "promiseId": action_data.get("id", ""),
            "promiseTimeoutAt": action_data.get("timeoutAt", 0),
            "promiseParam": action_data.get("param", {}),
            "promiseTags": action_data.get("tags", {}),
        }

    elif kind == "task.acquire":
        body["id"] = data["id"]
        body["version"] = data.get("version", 0)
        body["pid"] = data.get("pid", "")
        body["ttl"] = data.get("ttl", 0)
        declaration = data.get("declaration")
        if declaration is not None:
            encoded_declaration = _encode_declaration(declaration)
            if encoded_declaration:
                body["declaration"] = encoded_declaration

    elif kind == "worker.announce":
        body["group"] = data["group"]
        declaration = data.get("declaration")
        if declaration is not None:
            encoded_declaration = _encode_declaration(declaration)
            if encoded_declaration:
                body["declaration"] = encoded_declaration

    elif kind == "task.release":
        body["id"] = data["id"]
        body["version"] = data.get("version", 0)
        retry = data.get("retry")
        if retry is not None:
            decision = (
                retry
                if isinstance(retry, TaskRetryDecision)
                else TaskRetryDecision.model_validate(retry)
            )
            body["retry"] = decision.model_dump_wire()

    elif kind == "task.heartbeat":
        body["pid"] = data.get("pid", "")
        body["tasks"] = [{"id": t["id"], "version": t.get("version", 0)} for t in data.get("tasks", [])]

    elif kind == "task.fulfill":
        action = data.get("action", {})
        action_data = action.get("data", action)
        body["id"] = data["id"]
        body["version"] = data.get("version", 0)
        body["action"] = {
            "promiseState": action_data.get("state", ""),
            "promiseValue": action_data.get("value", {}),
        }

    elif kind == "task.suspend":
        raw_actions = data.get("actions", [])
        callbacks = []
        for a in raw_actions:
            if isinstance(a, str):
                a = json.loads(a)
            a_data = a.get("data", a)
            callbacks.append({"awaiter": a_data.get("awaiter", ""), "awaited": a_data.get("awaited", "")})
        body["id"] = data["id"]
        body["version"] = data.get("version", 0)
        body["callbacks"] = callbacks

    elif kind == "task.fence":
        action = data.get("action", {})
        action_kind = action.get("kind", "")
        action_data = action.get("data", {})
        mapped_kind = _FENCE_KIND_MAP.get(action_kind, action_kind)
        fence_action: dict[str, Any] = {"kind": mapped_kind}
        if action_kind == "promise.create":
            fence_action["promiseId"] = action_data.get("id", "")
            fence_action["promiseTimeoutAt"] = action_data.get("timeoutAt", 0)
            fence_action["promiseParam"] = action_data.get("param", {})
            fence_action["promiseTags"] = action_data.get("tags", {})
        elif action_kind == "promise.settle":
            fence_action["promiseId"] = action_data.get("id", "")
            fence_action["promiseState"] = action_data.get("state", "")
            fence_action["promiseValue"] = action_data.get("value", {})
        body["id"] = data["id"]
        body["version"] = data.get("version", 0)
        body["action"] = fence_action

    elif kind == "task.halt" or kind == "task.continue" or kind == "schedule.get":
        body["id"] = data["id"]

    elif kind == "schedule.create":
        body["id"] = data["id"]
        body["cron"] = data.get("cron", "")
        body["promiseId"] = data.get("promiseId", "")
        body["promiseTimeout"] = data.get("promiseTimeout", 0)
        body["promiseParam"] = data.get("promiseParam", {})
        body["promiseTags"] = data.get("promiseTags", {})

    elif kind == "schedule.delete":
        body["id"] = data["id"]

    elif kind == "cancel.request":
        body["id"] = data["id"]
        body["cancelId"] = data["cancelId"]
        reason = data.get("reason", {})
        body["reason"] = {
            "version": reason.get("version", 1),
            "code": reason.get("code", ""),
            "detail": reason.get("detail", ""),
        }
        if data.get("requester") is not None:
            body["requester"] = data["requester"]

    elif kind == "cancel.get":
        body["id"] = data["id"]

    elif kind == "cancel.ack":
        body["id"] = data["id"]
        body["pid"] = data.get("pid", "")
        body["version"] = data.get("version", 0)
        body["effect"] = data.get("effect", {})
        body["cleanup"] = data.get("cleanup", {})

    elif kind == "cancel.reconcile":
        body["id"] = data["id"]
        body["outcome"] = data.get("outcome", "")
        body["evidence"] = data.get("evidence", "")

    elif kind == "object.invoke":
        body.update({k: v for k, v in data.items() if k != "origin"})

    elif kind == "object.turn":
        for key in ("name", "key", "action", "leaseMs", "turnToken", "waiterId"):
            if key in data:
                body[key] = data[key]

    elif kind in ("object.get", "object.commit", "object.turn.commit"):
        body["name"] = data["name"]
        body["key"] = data["key"]
        if "commandId" in data:
            body["commandId"] = data["commandId"]
        if kind == "object.turn.commit":
            body["turnToken"] = data["turnToken"]
        if kind != "object.get":
            body["expectedVersion"] = data["expectedVersion"]
            body["state"] = data["state"]
            for key in ("fingerprint", "result"):
                if key in data:
                    body[key] = data[key]

    elif kind == "signal.send":
        body["inbox"] = data["inbox"]
        body["signal"] = data["signal"]
        body["messageId"] = data["messageId"]
        body["payload"] = data.get("payload", {})
        for key in ("timeoutAt", "generation", "inboxCapacity", "signalCapacity"):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "signal.receive":
        body["inbox"] = data["inbox"]
        body["signal"] = data["signal"]
        body["cursor"] = data.get("cursor", 0)
        body["wait"] = data.get("wait", False)
        for key in ("taskId", "version", "generation"):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "signal.bind":
        body["inbox"] = data["inbox"]
        body["generation"] = data["generation"]
        body["taskId"] = data["taskId"]

    elif kind == "signal.receipt":
        body["inbox"] = data["inbox"]
        body["signal"] = data["signal"]
        body["messageId"] = data["messageId"]

    elif kind == "signal.close":
        body["inbox"] = data["inbox"]

    elif kind == "compensation.begin":
        body["id"] = data["id"]
        body["pid"] = data.get("pid", "")
        body["version"] = data.get("version", 0)
        body["recordVersion"] = data.get("recordVersion", 1)
        body["originalFailure"] = data.get("originalFailure", {})
        body["actions"] = data.get("actions", [])

    elif kind == "compensation.action_report":
        body["id"] = data["id"]
        body["pid"] = data.get("pid", "")
        body["version"] = data.get("version", 0)
        body["actionId"] = data.get("actionId", "")
        for key in (
            "outcome",
            "failure",
            "evidence",
            "externalWaitId",
            "waitReason",
            "allowedResolutions",
        ):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "compensation.intervention_open":
        body["id"] = data["id"]
        body["pid"] = data.get("pid", "")
        body["version"] = data.get("version", 0)
        body["actionId"] = data.get("actionId", "")
        body["failure"] = data.get("failure", {})
        for key in ("evidence", "allowedResolutions", "externalWaitId"):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "compensation.resolve":
        body["id"] = data["id"]
        body["actionId"] = data.get("actionId", "")
        body["resolution"] = data.get("resolution", "")
        for key in ("evidence", "actionOutcome"):
            if data.get(key) is not None:
                body[key] = data[key]

    elif kind == "compensation.get":
        body["id"] = data["id"]

    return body


def _compensation_record(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        return {}
    record = dict(raw)
    for key in ("createdAt", "updatedAt", "terminalAt", "settledAt"):
        _normalize_optional_int64(record, key)
    actions = record.get("actions")
    if isinstance(actions, list):
        normalized_actions = []
        for entry in actions:
            if not isinstance(entry, dict):
                continue
            action = dict(entry)
            _normalize_optional_int64(action, "reportedAt")
            reports = action.get("reports")
            if isinstance(reports, list):
                normalized_reports = []
                for report in reports:
                    if isinstance(report, dict):
                        item = dict(report)
                        _normalize_optional_int64(item, "reportedAt")
                        normalized_reports.append(item)
                action["reports"] = normalized_reports
            normalized_actions.append(action)
        record["actions"] = normalized_actions

    def _intervention(value: Any) -> Any:
        if not isinstance(value, dict):
            return value
        item = dict(value)
        for key in ("openedAt", "resolvedAt"):
            _normalize_optional_int64(item, key)
        return item

    if "intervention" in record:
        record["intervention"] = _intervention(record["intervention"])
    if isinstance(record.get("interventions"), list):
        record["interventions"] = [
            _intervention(entry) for entry in record["interventions"]
        ]
    return record


def _reconstruct_response(kind: str, corr_id: str, http_body: dict[str, Any], request_data: dict[str, Any]) -> ResponseEnvelope:
    # The actor status is part of the invocation record, not the response code.
    status = 200 if kind == "object.invoke" else (http_body.get("status") or 200)

    def _promise(raw: Any) -> dict[str, Any]:
        if not isinstance(raw, dict):
            return {}
        p = dict(raw)
        p.setdefault("timeoutAt", 0)
        p.setdefault("createdAt", 0)
        p.setdefault("tags", {})
        norm_param = _normalize_value(p.get("param"))
        p["param"] = norm_param if norm_param is not None else {}
        norm_value = _normalize_value(p.get("value"))
        p["value"] = norm_value if norm_value is not None else {}
        _normalize_optional_counter(p, "settlementSeq")
        return p

    def _task(raw: Any) -> dict[str, Any]:
        if not isinstance(raw, dict):
            return {}
        t = dict(raw)
        t.setdefault("version", 0)
        t.setdefault("resumes", [])
        _normalize_optional_counter(t, "attempt")
        _normalize_optional_counter(t, "attemptCount")
        _normalize_optional_int64(t, "nextRetryAt")
        policy_id = t.get("policyId")
        if policy_id is not None:
            try:
                if not isinstance(policy_id, str):
                    raise ValueError("policyId must be a string")
                t["policyId"] = validate_retry_policy_id(policy_id)
            except ValueError:
                t.pop("policyId", None)
        failure_class = t.get("failureClass")
        if failure_class is not None and failure_class not in RETRY_FAILURE_CLASSES:
            t.pop("failureClass", None)
        parked = t.get("parked")
        if isinstance(parked, dict):
            normalized_parked = dict(parked)
            _normalize_optional_counter(normalized_parked, "dispatchCount")
            _normalize_optional_int64(normalized_parked, "lastDispatchAt")
            t["parked"] = normalized_parked
        return t

    data: dict[str, Any]

    if kind in ("promise.get", "promise.create", "promise.settle", "promise.register_callback", "promise.register_listener"):
        promise_raw = http_body.get("promise")
        if promise_raw is not None:
            data = {"promise": _promise(promise_raw)}
        else:
            data = {}
        if kind == "promise.get":
            for key in ("journalTail", "journal_tail"):
                if key in http_body:
                    tail = http_body[key]
                    # Malformed values stay as they are for the journal reader.
                    data["journalTail"] = (
                        [_promise(p) for p in tail] if isinstance(tail, list) else tail
                    )
                    break
            for key in ("journalComplete", "journal_complete"):
                if key in http_body:
                    data["journalComplete"] = http_body[key]
                    break

    elif kind == "promise.search":
        data = {"promises": [_promise(p) for p in http_body.get("promises") or []]}
        if http_body.get("cursor"):
            data["cursor"] = http_body["cursor"]
        for key in ("inventoryToken", "inventoryRevision", "inventoryCount", "inventoryComplete"):
            if key in http_body:
                data[key] = http_body[key]

    elif kind == "task.get":
        data = {"task": _task(http_body.get("task", {}))}

    elif kind in ("task.create", "task.acquire"):
        preload = http_body.get("preload", [])
        if not isinstance(preload, list):
            preload = []
        data = {
            "task": _task(http_body.get("task", {})),
            "promise": _promise(http_body.get("promise", {})),
            "preload": preload,
        }

    elif kind == "task.suspend":
        if http_body.get("status") == 300:
            preload = http_body.get("preload", [])
            if not isinstance(preload, list):
                preload = []
            data = {"preload": preload}
        else:
            data = {}

    elif kind == "task.fulfill":
        data = {"promise": _promise(http_body.get("promise", {}))}

    elif kind == "task.fence":
        preload = http_body.get("preload", [])
        if not isinstance(preload, list):
            preload = []
        action_promise_raw = http_body.get("actionPromise")
        action_status = http_body.get("actionStatus", 0)
        req_action = request_data.get("action", {})
        req_action_kind = req_action.get("kind", "")
        fence_action: dict[str, Any] = {
            "kind": req_action_kind,
            "head": {"corrId": corr_id, "status": action_status, "version": VERSION},
            "data": {"promise": _promise(action_promise_raw) if action_promise_raw else {}},
        }
        data = {"action": fence_action, "preload": preload}

    elif kind in ("task.release", "task.halt", "task.continue"):
        data = {}

    elif kind == "task.heartbeat":
        data = {}
        if "cancellations" in http_body:
            data["cancellations"] = http_body["cancellations"]

    elif kind in (
        "compensation.begin",
        "compensation.action_report",
        "compensation.intervention_open",
        "compensation.resolve",
        "compensation.get",
    ):
        data = {
            "compensation": _compensation_record(http_body.get("compensation")),
            "promise": _promise(http_body.get("promise", {})),
        }
        if "created" in http_body:
            data["created"] = http_body["created"]

    elif kind in (
        "cancel.request",
        "cancel.get",
        "cancel.ack",
        "cancel.reconcile",
    ):
        data = {}
        if "cancellation" in http_body:
            data["cancellation"] = http_body["cancellation"]
        if "promise" in http_body:
            data["promise"] = _promise(http_body["promise"])
        if "created" in http_body:
            data["created"] = http_body["created"]

    elif kind in ("schedule.get", "schedule.create"):
        sched = dict(http_body.get("schedule", {}))
        sched.setdefault("promiseTags", {})
        data = {"schedule": sched}

    elif kind == "schedule.delete":
        data = {}

    elif kind in ("object.turn", "object.invoke"):
        data = dict(http_body)
        # Protobuf JSON omits empty repeated fields.
        if kind == "object.invoke" and request_data.get("action") == "inspect":
            data.setdefault("entries", [])
        if kind == "object.invoke" and request_data.get("action") == "readsteering":
            data.setdefault("instructions", [])

    elif kind in ("object.get", "object.commit", "object.turn.commit"):
        data = dict(http_body)
        if isinstance(data.get("receipt"), dict):
            data["receipt"] = dict(data["receipt"])
        for record in (data, data.get("receipt")):
            if isinstance(record, dict):
                value = record.get("version")
                if isinstance(value, str) and re.fullmatch(r"0|[1-9][0-9]*", value):
                    record["version"] = int(value)

    elif kind == "signal.send":
        data = {
            "receipt": normalize_signal_receipt(http_body.get("receipt")),
            "duplicate": http_body.get("duplicate") is True,
            "activeGeneration": _int64_value(http_body.get("activeGeneration")),
        }

    elif kind == "signal.receive":
        normalized = normalize_signal_receive_data(http_body)
        data = normalized if normalized is not None else dict(http_body)

    elif kind == "signal.bind":
        data = {
            "inbox": http_body.get("inbox", ""),
            "activeGeneration": _int64_value(http_body.get("activeGeneration")),
            "taskId": http_body.get("taskId", ""),
        }

    elif kind == "signal.receipt":
        data = {
            "receipt": normalize_signal_receipt(http_body.get("receipt")),
            "activeGeneration": _int64_value(http_body.get("activeGeneration")),
        }

    elif kind == "signal.close":
        data = {
            "inbox": http_body.get("inbox", ""),
            "state": http_body.get("state", ""),
        }

    else:
        data = dict(http_body)

    return ResponseEnvelope(
        kind=kind,
        head=ResponseHead(corrId=corr_id, status=status, version=VERSION),
        data=data,
    )


def _signal_connect_error(
    kind: str,
    code: str,
    message: object,
    http_status: int,
    details: object = None,
) -> Exception:
    expected_http_status = SIGNAL_CONNECT_CODE_TO_HTTP.get(code)
    if expected_http_status is None or expected_http_status != http_status:
        return UnknownReplyError(
            http_status,
            kind,
            message,
            code=code or None,
        )

    structured = signal_error_data_from_details(details, message)
    if structured is not None:
        if SIGNAL_ERROR_CODE_CONNECT_HTTP[structured["code"]] != http_status:
            return UnknownReplyError(
                http_status,
                kind,
                message,
                code=structured["code"],
            )
        return ServerError(
            SIGNAL_ERROR_CODE_STATUS[structured["code"]],
            kind,
            structured,
        )

    token = signal_error_code_token(message)
    if token is None:
        return ServerError(expected_http_status, kind, message)
    if token not in SIGNAL_ERROR_CODES:
        return UnknownReplyError(
            expected_http_status,
            kind,
            message,
            code=token,
        )
    if SIGNAL_ERROR_CODE_CONNECT_HTTP[token] != http_status:
        return UnknownReplyError(
            http_status,
            kind,
            message,
            code=token,
        )
    return ServerError(
        SIGNAL_ERROR_CODE_STATUS[token],
        kind,
        {"code": token, "message": message},
    )


class ConnectNetwork(Network):
    """Connect-RPC HTTP transport wrapper.

    Intercepts request envelopes and routes known kinds over HTTP to
    `http_url`. The inner NATS network handles subscribe/close and is
    used as fallback for `debug.*` kinds and any unrecognized kind.

    The request timeout covers the complete HTTP operation. A timeout leaves
    mutation outcome uncertain and callers must reconcile durable identity.
    """

    def __init__(
        self,
        inner: NatsNetwork | LazyNatsNetwork,
        http_url: str,
        http_client: httpx.AsyncClient,
        request_timeout: float = 30.0,
        body_limit: int = DEFAULT_CONNECT_BODY_LIMIT,
    ) -> None:
        self._inner = inner
        self._http_url = http_url.rstrip("/")
        self._http_client = http_client
        if request_timeout <= 0:
            raise ValueError("request_timeout must be positive")
        if (
            isinstance(body_limit, bool)
            or not isinstance(body_limit, int)
            or body_limit < 1
        ):
            raise ValueError("body_limit must be positive")
        self._request_timeout = request_timeout
        self._body_limit = body_limit

    @classmethod
    def wrap(
        cls,
        inner: NatsNetwork | LazyNatsNetwork,
        http_url: str,
        request_timeout: float = 30.0,
        body_limit: int = DEFAULT_CONNECT_BODY_LIMIT,
    ) -> ConnectNetwork:
        client = httpx.AsyncClient(timeout=30.0)
        return cls(inner, http_url, client, request_timeout, body_limit)

    @property
    def body_limit(self) -> int:
        """The encoded HTTP request-body ceiling applied before sending."""
        return self._body_limit

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        kind = envelope.kind

        if kind not in _KIND_TO_ENDPOINT:
            return await self._inner.send(envelope)

        corr_id = new_corr_id()
        envelope.head.corr_id = corr_id
        envelope.head.version = VERSION

        origin = envelope.head.origin or getattr(self._inner, "_origin", "")
        service, method = _KIND_TO_ENDPOINT[kind]
        url = f"{self._http_url}/durable_nats.v1.{service}/{method}"
        body = _build_http_body(kind, envelope.data, origin)
        encoded_body = _encode_http_body(body)
        if len(encoded_body) > self._body_limit:
            raise PayloadTooLargeError(
                kind,
                size=len(encoded_body),
                limit=self._body_limit,
                limit_kind="transport",
                status=429,
            )

        try:
            async with asyncio.timeout(self._request_timeout):
                response = await self._http_client.post(url, json=body)
        except TimeoutError as exc:
            raise TimeoutError(
                f"Connect request exceeded {self._request_timeout:g}s: {kind}"
            ) from exc

        if response.status_code >= 400:
            try:
                parsed = response.json()
            except ValueError:
                parsed = None
            err = parsed if isinstance(parsed, dict) else {}
            code = err.get("code", "")
            if not isinstance(code, str):
                code = ""
            message = err.get("message", response.text)
            body_limit_error = payload_too_large_from_http_body_reply(
                kind, response.status_code, code, message
            )
            if body_limit_error is not None:
                raise body_limit_error
            if kind.startswith("signal."):
                raise _signal_connect_error(
                    kind,
                    code,
                    message,
                    response.status_code,
                    err.get("details"),
                )
            if (
                response.status_code == 400
                and code == "failed_precondition"
                and _has_gone_detail(err.get("details"))
            ):
                raise ServerError(410, kind, message)
            compensation_status = _CONNECT_ERROR_CODE_TO_STATUS.get(
                code, response.status_code
            )
            compensation_error = compensation_error_from_reply(
                compensation_status,
                kind,
                message,
            )
            if compensation_error is not None:
                raise compensation_error
            if kind.startswith("cancel.") or code == "already_exists":
                engine_status = _CONNECT_ERROR_CODE_TO_STATUS.get(code)
                if engine_status is not None:
                    error_data = {"code": code, "message": message}
                    mapped = cancellation_error_from_reply(
                        engine_status,
                        kind,
                        error_data,
                        envelope.data,
                    )
                    if mapped is not None:
                        raise mapped
                    if kind.startswith("cancel."):
                        raise ServerError(engine_status, kind, error_data)
            status = _CONNECT_ERROR_CODE_TO_STATUS.get(code)
            if status is None:
                if kind == "engine.info":
                    raise ServerError(response.status_code, kind, message)
                raise UnknownReplyError(
                    response.status_code,
                    kind,
                    message,
                    code=code or None,
                )
            state_limit_error = payload_too_large_from_state_reply(
                kind, status, message
            )
            if state_limit_error is not None:
                raise state_limit_error
            task_error_data = task_error_data_from_message(kind, status, message)
            if task_error_data is not None:
                raise ServerError(status, kind, task_error_data)
            raise ServerError(status, kind, message)

        try:
            resp = _reconstruct_response(kind, corr_id, response.json(), envelope.data)
        except (ValueError, AttributeError) as exc:
            raise MalformedReplyError(
                f"unparseable {kind} reply from {url}: {exc}",
                retryable=False,
            ) from exc

        if resp.head.status >= 400:
            raise ServerError(resp.head.status, resp.kind, resp.data)

        return resp

    @property
    def delivery_state(self) -> str | None:
        return getattr(self._inner, "delivery_state", None)

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        add = getattr(self._inner, "add_connection_listener", None)
        if add is not None:
            add(callback)

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        remove = getattr(self._inner, "_remove_connection_listener", None)
        if remove is not None:
            remove(callback)

    async def subscribe(self, subject: str, queue_group: str | None = None):
        return await self._inner.subscribe(subject, queue_group)

    async def close(self) -> None:
        await self._http_client.aclose()
        await self._inner.close()
