"""Errors raised by the replay contract."""

from __future__ import annotations

import base64
import binascii
import re
from typing import TYPE_CHECKING, Any, Literal

from durable_nats_sdk.journal import CallIdentity, DivergenceKind

if TYPE_CHECKING:
    from durable_nats_sdk.wire import EngineInfo

RETRY_POLICY_MISMATCH_CODE = "retry_policy_mismatch"
PAYLOAD_TOO_LARGE_CODE = "payload_too_large"
CANCEL_NOT_FOUND_CODE = "not_found"
CANCEL_UNSUPPORTED_REASON_VERSION_CODE = "unsupported_reason_version"
CANCEL_ID_CONFLICT_CODE = "cancel_id_conflict"
CANCEL_NOT_ACQUIRED_CODE = "not_acquired"
CANCEL_LEASE_HOLDER_MISMATCH_CODE = "lease_holder_mismatch"
CANCEL_ACK_CONFLICT_CODE = "ack_conflict"
CANCEL_RECONCILE_CONFLICT_CODE = "reconcile_conflict"
CANCEL_PARENT_CANCELED_CODE = "parent_canceled"
SIGNAL_CONFLICT_CODE = "conflict"
SIGNAL_WORKFLOW_FINISHED_CODE = "workflow_finished"
SIGNAL_GENERATION_CLOSED_CODE = "generation_closed"
SIGNAL_EXPIRED_CODE = "expired"
SIGNAL_INBOX_FULL_CODE = "inbox_full"

SIGNAL_ERROR_CODES = frozenset(
    {
        SIGNAL_CONFLICT_CODE,
        SIGNAL_WORKFLOW_FINISHED_CODE,
        SIGNAL_GENERATION_CLOSED_CODE,
        SIGNAL_EXPIRED_CODE,
        SIGNAL_INBOX_FULL_CODE,
    }
)

SIGNAL_ERROR_CODE_STATUS = {
    SIGNAL_CONFLICT_CODE: 409,
    SIGNAL_WORKFLOW_FINISHED_CODE: 409,
    SIGNAL_GENERATION_CLOSED_CODE: 409,
    SIGNAL_EXPIRED_CODE: 410,
    SIGNAL_INBOX_FULL_CODE: 429,
}

SIGNAL_ERROR_CODE_CONNECT_HTTP = {
    SIGNAL_CONFLICT_CODE: 409,
    SIGNAL_WORKFLOW_FINISHED_CODE: 409,
    SIGNAL_GENERATION_CLOSED_CODE: 409,
    SIGNAL_EXPIRED_CODE: 400,
    SIGNAL_INBOX_FULL_CODE: 429,
}

SignalErrorCode = Literal[
    "conflict",
    "workflow_finished",
    "generation_closed",
    "expired",
    "inbox_full",
]

PayloadLimitKind = Literal["transport", "state"]

_STATE_LIMIT_MESSAGE = re.compile(
    r"resulting state of ([0-9]+) bytes exceeds the ([0-9]+) byte payload limit"
)
_HTTP_BODY_LIMIT_MESSAGE = re.compile(
    r"request body size exceeds limit ([0-9]+)"
)
_SIGNAL_ERROR_MESSAGE = re.compile(
    r"\bsignal\.[a-z]+ failed: ([a-z][a-z0-9_]*): "
)
_CANCEL_ERROR_MESSAGE = re.compile(
    r"\bfailed: ([a-z][a-z0-9_]*): "
)

CANCEL_ERROR_CODES = frozenset(
    {
        CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
        CANCEL_ID_CONFLICT_CODE,
        CANCEL_NOT_ACQUIRED_CODE,
        CANCEL_LEASE_HOLDER_MISMATCH_CODE,
        CANCEL_ACK_CONFLICT_CODE,
        CANCEL_RECONCILE_CONFLICT_CODE,
        CANCEL_PARENT_CANCELED_CODE,
    }
)


def signal_error_code_token(message: object) -> str | None:
    """Return the engine code token embedded in a signal failure message."""
    if not isinstance(message, str):
        return None
    match = _SIGNAL_ERROR_MESSAGE.search(message)
    return match.group(1) if match is not None else None


def signal_error_code_from_message(message: object) -> str | None:
    """Return a known signal refusal code from a Connect error message."""
    code = signal_error_code_token(message)
    return code if code in SIGNAL_ERROR_CODES else None


def signal_error_code(error: BaseException) -> str | None:
    """Read the engine signal refusal code from either transport."""
    data = getattr(error, "data", None)
    if isinstance(data, dict):
        code = data.get("code")
        if isinstance(code, str) and code in SIGNAL_ERROR_CODES:
            return code
        from_message = signal_error_code_from_message(data.get("message"))
        if from_message is not None:
            return from_message
    if isinstance(data, str):
        from_message = signal_error_code_from_message(data)
        if from_message is not None:
            return from_message
    return signal_error_code_from_message(str(error))


def task_error_data_from_message(
    kind: str, status: int, message: object
) -> dict[str, str] | None:
    """Restore only the Connect bridge's exact version-admission refusal."""
    if status != 409 or kind not in ("task.acquire", "task.create"):
        return None
    if not isinstance(message, str) or not message.startswith(
        f"{kind} failed: version_mismatch: "
    ):
        return None
    return {"code": "version_mismatch", "reason": "version_mismatch", "message": message}


def signal_error_code_status(code: str) -> int | None:
    """Return the engine status for a known signal refusal code."""
    return SIGNAL_ERROR_CODE_STATUS.get(code)


SIGNAL_ERROR_DETAIL_TYPE = "durable_nats.v1.SignalErrorDetail"


def signal_error_data_from_details(
    details: object, fallback_message: object = None
) -> dict[str, Any] | None:
    """Read the structured signal detail attached to a Connect error.

    New engines include the detail in both protobuf (`value`) and JSON
    (`debug`) form. The JSON form keeps the SDK independent of a protobuf
    runtime; `value` is the canonical Connect representation and is decoded
    when no JSON representation is present.
    """
    if not isinstance(details, list):
        return None
    for entry in details:
        if not isinstance(entry, dict):
            continue
        type_url = entry.get("type")
        if type_url not in (
            SIGNAL_ERROR_DETAIL_TYPE,
            f"type.googleapis.com/{SIGNAL_ERROR_DETAIL_TYPE}",
        ):
            continue
        debug = entry.get("debug")
        if (
            isinstance(debug, dict)
            and isinstance(debug.get("code"), str)
            and debug["code"] in SIGNAL_ERROR_CODES
        ):
            return dict(debug)
        value = entry.get("value")
        if isinstance(value, str):
            decoded = _decode_signal_error_detail(value, fallback_message)
            if decoded is not None:
                return decoded
    return None


def _decode_signal_error_detail(
    value: str, fallback_message: object
) -> dict[str, Any] | None:
    try:
        padded = value + "=" * (-len(value) % 4)
        data = base64.b64decode(padded, validate=True)
    except (binascii.Error, ValueError):
        return None

    pos = 0
    code: str | None = None
    message: str | None = None
    receipt: dict[str, Any] | None = None
    retryable: bool | None = None
    active_generation: int | None = None
    task_id: str | None = None

    while pos < len(data):
        field_result = _proto_field(data, pos)
        if field_result is None:
            return None
        field, wire, pos = field_result
        if field == 1 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            code, pos = result
        elif field == 2 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            message, pos = result
        elif field == 3 and wire == 2:
            result = _proto_bytes(data, pos)
            if result is None:
                return None
            raw_receipt, pos = result
            receipt = _decode_signal_receipt(raw_receipt)
        elif field == 4 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            raw_retryable, pos = result
            retryable = raw_retryable != 0
        elif field == 5 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            active_generation, pos = result
        elif field == 6 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            task_id, pos = result
        else:
            pos = _proto_skip(data, pos, wire)
            if pos is None:
                return None

    if code not in SIGNAL_ERROR_CODES:
        return None
    decoded: dict[str, Any] = {"code": code}
    if message is None and isinstance(fallback_message, str):
        message = fallback_message
    if message is not None:
        decoded["message"] = message
    if receipt is not None:
        decoded["receipt"] = receipt
    if retryable is not None:
        decoded["retryable"] = retryable
    if active_generation is not None:
        decoded["activeGeneration"] = active_generation
    if task_id:
        decoded["taskId"] = task_id
    return decoded


def _decode_signal_receipt(data: bytes) -> dict[str, Any] | None:
    pos = 0
    inbox: str | None = None
    signal: str | None = None
    message_id: str | None = None
    sequence: int | None = None
    state: str | None = None
    payload_hash: str | None = None
    timeout_at: int | None = None
    accepted_at: int | None = None
    delivered_at: int | None = None
    delivery_count: int | None = None
    generation: int | None = None

    while pos < len(data):
        field_result = _proto_field(data, pos)
        if field_result is None:
            return None
        field, wire, pos = field_result
        if field == 1 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            inbox, pos = result
        elif field == 2 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            signal, pos = result
        elif field == 3 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            message_id, pos = result
        elif field == 4 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            sequence, pos = result
        elif field == 5 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            state, pos = result
        elif field == 6 and wire == 2:
            result = _proto_string(data, pos)
            if result is None:
                return None
            payload_hash, pos = result
        elif field == 7 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            timeout_at, pos = result
        elif field == 8 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            accepted_at, pos = result
        elif field == 9 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            delivered_at, pos = result
        elif field == 10 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            delivery_count, pos = result
        elif field == 11 and wire == 0:
            result = _proto_varint(data, pos)
            if result is None:
                return None
            generation, pos = result
        else:
            pos = _proto_skip(data, pos, wire)
            if pos is None:
                return None

    if not all(isinstance(value, str) for value in (inbox, signal, message_id, state, payload_hash)):
        return None
    receipt: dict[str, Any] = {
        "inbox": inbox,
        "signal": signal,
        "messageId": message_id,
        "sequence": sequence or 0,
        "state": state,
        "payloadHash": payload_hash,
        "acceptedAt": accepted_at or 0,
        "deliveryCount": delivery_count or 0,
        "generation": generation or 0,
    }
    if timeout_at is not None:
        receipt["timeoutAt"] = timeout_at
    if delivered_at is not None:
        receipt["deliveredAt"] = delivered_at
    return receipt


def _proto_varint(data: bytes, pos: int) -> tuple[int, int] | None:
    value = 0
    for index in range(10):
        if pos >= len(data):
            return None
        byte = data[pos]
        pos += 1
        if index == 9 and byte > 1:
            return None
        value |= (byte & 0x7F) << (index * 7)
        if byte & 0x80 == 0:
            return value, pos
    return None


def _proto_bytes(data: bytes, pos: int) -> tuple[bytes, int] | None:
    result = _proto_varint(data, pos)
    if result is None:
        return None
    length, pos = result
    end = pos + length
    if end > len(data):
        return None
    return data[pos:end], end


def _proto_string(data: bytes, pos: int) -> tuple[str, int] | None:
    result = _proto_bytes(data, pos)
    if result is None:
        return None
    raw, pos = result
    try:
        return raw.decode("utf-8"), pos
    except UnicodeDecodeError:
        return None


def _proto_field(data: bytes, pos: int) -> tuple[int, int, int] | None:
    result = _proto_varint(data, pos)
    if result is None:
        return None
    tag, pos = result
    field = tag >> 3
    if field == 0:
        return None
    return field, tag & 0x07, pos


def _proto_skip(data: bytes, pos: int, wire: int) -> int | None:
    if wire == 0:
        result = _proto_varint(data, pos)
        return None if result is None else result[1]
    if wire == 1:
        end = pos + 8
        return end if end <= len(data) else None
    if wire == 2:
        result = _proto_bytes(data, pos)
        return None if result is None else result[1]
    if wire == 5:
        end = pos + 4
        return end if end <= len(data) else None
    return None


class ServerError(Exception):
    """Raised when the server returns HTTP-equivalent status >= 400."""

    def __init__(self, status: int, kind: str, data: object) -> None:
        self.status = status
        self.kind = kind
        self.data = data
        super().__init__(f"server error: status={status} kind={kind} data={data}")

    @property
    def is_infrastructure(self) -> bool:
        """Whether the status reports a server fault rather than a refused request."""
        return self.status == 0 or self.status >= 500


class CancellationError(ServerError):
    """Base class for durable cancellation refusals.

    ``record`` is the retained cancellation record when the engine returned
    one, including conflict replies. It is also available as
    ``cancellation``.
    """

    code = "cancellation_error"

    def __init__(
        self,
        status: int,
        kind: str,
        data: object,
        *,
        record: object | None = None,
    ) -> None:
        super().__init__(status, kind, data)
        self.record = record
        self.cancellation = record


class CancellationNotFoundError(CancellationError):
    code = CANCEL_NOT_FOUND_CODE


class UnsupportedReasonVersionError(CancellationError):
    code = CANCEL_UNSUPPORTED_REASON_VERSION_CODE


class CancelIdConflictError(CancellationError):
    code = CANCEL_ID_CONFLICT_CODE


class NotAcquiredError(CancellationError):
    code = CANCEL_NOT_ACQUIRED_CODE


class LeaseHolderMismatchError(CancellationError):
    code = CANCEL_LEASE_HOLDER_MISMATCH_CODE


class AckConflictError(CancellationError):
    code = CANCEL_ACK_CONFLICT_CODE


class ReconcileConflictError(CancellationError):
    code = CANCEL_RECONCILE_CONFLICT_CODE


class ParentCanceledError(CancellationError):
    """A child or marker create was fenced by its canceled parent."""

    code = CANCEL_PARENT_CANCELED_CODE

    def __init__(
        self,
        parent: str,
        status: int = 409,
        kind: str = "",
        data: object = None,
    ) -> None:
        super().__init__(status, kind, data)
        self.parent = parent
        self.parent_id = parent


class RunCanceledError(Exception):
    """The next durable context operation after cancellation observation."""

    def __init__(
        self,
        run_id: str,
        *,
        parent_id: str | None = None,
        notice: object | None = None,
    ) -> None:
        super().__init__(f"run canceled: {run_id}")
        self.run_id = run_id
        self.parent_id = parent_id
        self.notice = notice


class CleanupHookAlreadyRegisteredError(ValueError):
    """A handler registered more than one cancellation cleanup hook."""

    def __init__(self, run_id: str) -> None:
        super().__init__(f"cleanup hook already registered for run {run_id}")
        self.run_id = run_id


def cancellation_error_code_token(message: object) -> str | None:
    """Return the engine code embedded in a Connect cancellation message."""
    if not isinstance(message, str):
        return None
    match = _CANCEL_ERROR_MESSAGE.search(message)
    return match.group(1) if match is not None else None


def _error_code(data: object) -> str | None:
    if isinstance(data, dict):
        code = data.get("code")
        if isinstance(code, str):
            if code in CANCEL_ERROR_CODES or code == CANCEL_NOT_FOUND_CODE:
                return code
            from_message = cancellation_error_code_token(data.get("message"))
            return from_message or code
        return cancellation_error_code_token(data.get("message"))
    if isinstance(data, str):
        return cancellation_error_code_token(data)
    return None


def _marker_owner(promise_id: str) -> str | None:
    for separator in ("/inflight/", ".inflight.", "/version/", ".version."):
        if separator in promise_id:
            return promise_id.split(separator, 1)[0]
    return None


def _request_parent(kind: str, request_data: object) -> str | None:
    if not isinstance(request_data, dict):
        return None
    action = request_data.get("action")
    action_data = action.get("data", action) if isinstance(action, dict) else None
    for container in (request_data, action_data):
        if not isinstance(container, dict):
            continue
        tags = container.get("tags")
        if isinstance(tags, dict):
            parent = tags.get("workflow:parent")
            if isinstance(parent, str) and parent:
                return parent
    promise_id = request_data.get("id")
    if kind in ("promise.create", "task.create") and isinstance(promise_id, str):
        return _marker_owner(promise_id)
    if isinstance(action_data, dict):
        action_id = action_data.get("id")
        if isinstance(action_id, str):
            return _marker_owner(action_id)
    return None


def _reply_record(data: object) -> object | None:
    if not isinstance(data, dict):
        return None
    raw = data.get("cancellation")
    if not isinstance(raw, dict):
        return None
    try:
        from durable_nats_sdk.cancellation import CancellationRecord

        return CancellationRecord.model_validate(raw)
    except Exception:
        return raw


def cancellation_error_from_reply(
    status: int,
    kind: str,
    data: object,
    request_data: object = None,
) -> ServerError | None:
    """Map a documented cancellation refusal to its typed SDK error.

    Non-cancellation failures return None so callers keep their existing
    error behavior.
    """
    code = _error_code(data)
    if code is None:
        return None
    if code == CANCEL_NOT_FOUND_CODE and kind.startswith("cancel."):
        return CancellationNotFoundError(status, kind, data)
    if code == CANCEL_UNSUPPORTED_REASON_VERSION_CODE and kind == "cancel.request":
        return UnsupportedReasonVersionError(status, kind, data)
    if code == CANCEL_ID_CONFLICT_CODE and kind == "cancel.request":
        return CancelIdConflictError(
            status, kind, data, record=_reply_record(data)
        )
    if code == CANCEL_NOT_ACQUIRED_CODE and kind == "cancel.ack":
        return NotAcquiredError(status, kind, data)
    if code == CANCEL_LEASE_HOLDER_MISMATCH_CODE and kind == "cancel.ack":
        return LeaseHolderMismatchError(status, kind, data)
    if code == CANCEL_ACK_CONFLICT_CODE and kind == "cancel.ack":
        return AckConflictError(
            status, kind, data, record=_reply_record(data)
        )
    if code == CANCEL_RECONCILE_CONFLICT_CODE and kind == "cancel.reconcile":
        return ReconcileConflictError(
            status, kind, data, record=_reply_record(data)
        )
    if code == CANCEL_PARENT_CANCELED_CODE and kind in (
        "promise.create",
        "task.create",
    ):
        parent = None
        if isinstance(data, dict):
            raw_parent = data.get("parent")
            if isinstance(raw_parent, str) and raw_parent:
                parent = raw_parent
        if parent is None:
            parent = _request_parent(kind, request_data)
        return ParentCanceledError(parent or "", status, kind, data)
    return None


class PayloadTooLargeError(ServerError):
    """A request exceeded a transport or engine state payload limit.

    ``operation`` is the engine operation that refused the value. ``size`` is
    the observed byte count when the transport can measure it, and ``limit``
    is the byte ceiling. ``limit_kind`` distinguishes the broker or HTTP body
    limit (``transport``) from the engine state budget (``state``). The error
    never carries the rejected payload.
    """

    code = PAYLOAD_TOO_LARGE_CODE
    retryable = False

    def __init__(
        self,
        operation: str,
        *,
        size: int | None,
        limit: int,
        limit_kind: PayloadLimitKind,
        status: int = 400,
        data: object | None = None,
    ) -> None:
        if limit_kind not in ("transport", "state"):
            raise ValueError("limit_kind must be 'transport' or 'state'")
        if size is not None and (
            isinstance(size, bool) or not isinstance(size, int) or size < 0
        ):
            raise ValueError("size must be a non-negative integer or None")
        if isinstance(limit, bool) or not isinstance(limit, int) or limit < 0:
            raise ValueError("limit must be a non-negative integer")
        if data is None:
            if size is None:
                data = (
                    f"{operation}: payload exceeds the {limit_kind} limit "
                    f"of {limit} bytes"
                )
            else:
                data = (
                    f"{operation}: payload of {size} bytes exceeds the "
                    f"{limit_kind} limit of {limit} bytes"
                )
        super().__init__(status, operation, data)
        self.operation = operation
        self.size = size
        self.limit = limit
        self.limit_kind = limit_kind

    @property
    def observed_size(self) -> int | None:
        """Alias for ``size`` that names the measured byte count."""
        return self.size


def payload_too_large_from_state_reply(
    operation: str, status: int, data: object
) -> PayloadTooLargeError | None:
    """Map the engine's documented state-budget refusal, if this is one."""
    if status != 400 or not isinstance(data, str):
        return None
    match = _STATE_LIMIT_MESSAGE.fullmatch(data.strip())
    if match is None:
        return None
    return PayloadTooLargeError(
        operation,
        size=int(match.group(1)),
        limit=int(match.group(2)),
        limit_kind="state",
        status=status,
        data=data,
    )


def payload_too_large_from_http_body_reply(
    operation: str, status: int, code: str, message: object
) -> PayloadTooLargeError | None:
    """Map the HTTP library's body-limit refusal, if this is one."""
    if status != 429 or code != "resource_exhausted":
        return None
    if not isinstance(message, str):
        return None
    match = _HTTP_BODY_LIMIT_MESSAGE.fullmatch(message.strip())
    if match is None:
        return None
    return PayloadTooLargeError(
        operation,
        size=None,
        limit=int(match.group(1)),
        limit_kind="transport",
        status=status,
        data=message,
    )


class RetryPolicyMismatchError(Exception):
    """The engine retained a retry budget owned by a different policy.

    The run is rejected terminally instead of executing under an
    incompatible budget. ``expected_policy_id`` is the retained identity and
    ``provided_policy_id`` is the identity derived from the policy this
    worker registered.
    """

    def __init__(
        self,
        task_id: str,
        version: int,
        expected_policy_id: str | None,
        provided_policy_id: str | None,
        *,
        message: str | None = None,
    ) -> None:
        detail = message or (
            f"retry policy mismatch on task {task_id}: retained "
            f"{expected_policy_id or 'unknown'}, worker registered "
            f"{provided_policy_id or 'unknown'}"
        )
        super().__init__(detail)
        self.task_id = task_id
        self.version = version
        self.expected_policy_id = expected_policy_id
        self.provided_policy_id = provided_policy_id


class EngineDiscoveryError(Exception):
    """Base class for an unsuccessful engine capability negotiation."""


class EngineUnavailableError(EngineDiscoveryError):
    """The engine did not answer discovery; a later attempt may succeed."""


class EngineIncompatibleError(EngineDiscoveryError):
    """The responding engine cannot satisfy the worker's capability contract."""

    def __init__(
        self,
        message: str,
        *,
        missing_capabilities: frozenset[str] = frozenset(),
        engine_info: EngineInfo | None = None,
    ) -> None:
        super().__init__(message)
        self.missing_capabilities = missing_capabilities
        self.engine_info = engine_info


class NondeterminismError(Exception):
    """A call did not match the child stored under its ID.

    This is not a failure of the function: the worker releases the task
    instead of settling the promise so a corrected deploy can resume the run.
    ``kind`` tells an identity mismatch from an argument digest mismatch and
    from stored children the function never reached. For ``ARGS`` the
    ``expected`` and ``found`` values are SHA-256 digests; for ``UNCONSUMED``
    ``child_id`` is the first unconsumed child, ``expected`` is its ID and
    identity, and ``found`` is ``"returned"``.
    """

    def __init__(
        self,
        child_id: str,
        expected: CallIdentity | str,
        found: CallIdentity | str,
        kind: DivergenceKind = DivergenceKind.IDENTITY,
    ) -> None:
        super().__init__(
            f"nondeterminism ({kind}) at {child_id}: stored child is {expected}, current call is {found}"
        )
        self.child_id = child_id
        self.expected = expected
        self.found = found
        self.kind = kind


class EffectInterruptedError(Exception):
    """A non-idempotent effect started and left no recorded outcome.

    The effect may or may not have happened. Named to avoid shadowing the
    builtin ``InterruptedError``.
    """

    def __init__(self, child_id: str) -> None:
        super().__init__(f"effect interrupted: {child_id}")
        self.child_id = child_id


class StoreUnavailableError(Exception):
    """The journal or a version marker could not be read or written.

    A transient error, not a function failure: the worker releases the task
    without consuming the retry policy.
    """


class AttemptAbortedError(StoreUnavailableError):
    """A call failed on the server or the network during the attempt.

    Raised in place of the function's own outcome, whether it returned a value,
    raised another error or let the failure propagate, so the attempt is
    released for retry without consuming the retry policy and nothing is
    settled.
    """


class RaceBranchTimeoutError(ValueError):
    """A race branch has no finite bound, so the race would wait forever."""


class NotExternalError(ValueError):
    """A promise used as an external wait lacks the external-wait tag.

    It remains a ``ValueError`` so callers that caught the older error keep
    working, while new code can handle the collision explicitly.
    """

    def __init__(self, wait_id: str) -> None:
        super().__init__(f'promise "{wait_id}" is not an external wait')
        self.wait_id = wait_id


ExternalWaitNotExternalError = NotExternalError


class RaceRejectedError(Exception):
    """The branch that settled first in a race was rejected.

    ``index`` is the branch position in the call, ``promise_id`` is the
    branch promise, and ``state`` is its terminal state. A rejection is a
    settlement, so it can win a race exactly like a resolved value.
    """

    def __init__(
        self,
        *,
        index: int,
        promise_id: str,
        reason: object,
        state: str,
        settlement_seq: int,
        summary: str | None = None,
    ) -> None:
        rendered = repr(reason) if summary is None else summary
        super().__init__(
            f"race branch {index} ({promise_id}) settled {state}: {rendered}"
        )
        self.index = index
        self.promise_id = promise_id
        self.reason = reason
        self.state = state
        self.settlement_seq = settlement_seq


class RaceSettlementOrderError(Exception):
    """A settled branch has no settlement sequence, so order is unknown."""

    def __init__(self, promise_id: str) -> None:
        super().__init__(
            f"settled branch {promise_id!r} has no settlement sequence"
        )
        self.promise_id = promise_id


class SuspendRefusedError(Exception):
    """The server refused to suspend a task this worker holds.

    Usually the lease was lost. The attempt stops without settling or
    releasing the task, leaving it to whichever worker owns it now.
    """

    def __init__(self, task_id: str, status: int) -> None:
        super().__init__(f"task.suspend refused for {task_id}: status={status}")
        self.task_id = task_id
        self.status = status


class AttemptSuspendedError(Exception):
    """The held task is suspended on a promise that is still pending.

    The attempt ends without releasing, rejecting or counting a failure. The
    server redelivers the task when the awaited promise settles and the
    function resumes from the journal.
    """

    def __init__(self, task_id: str, awaited_id: str) -> None:
        super().__init__(f"task {task_id} suspended on {awaited_id}")
        self.task_id = task_id
        self.awaited_id = awaited_id


class ResultWaitTimeoutError(TimeoutError):
    """The caller's end-to-end wait for a result reached its deadline.

    The durable run is not settled, cancelled, or otherwise changed by the
    wait. It may still complete, and a later wait can return its value.
    ``first_error`` is the first transport failure observed while waiting,
    when there was one.
    """

    def __init__(
        self,
        promise_id: str,
        timeout: float,
        first_error: BaseException | None = None,
    ) -> None:
        super().__init__(f"result wait for {promise_id!r} exceeded {timeout:g}s")
        self.promise_id = promise_id
        self.timeout = timeout
        self.first_error = first_error


class ProtectionError(Exception):
    """Base class for redacted payload-protection failures."""

    code = "protection_error"

    def __init__(
        self,
        reason: str,
        *,
        alias: str | None = None,
        origin: str | None = None,
        field: str | None = None,
        promise_id: str | None = None,
    ) -> None:
        self.reason = reason
        self.alias = alias
        self.origin = origin
        self.field = field
        self.promise_id = promise_id
        super().__init__(f"{type(self).__name__}: {reason}")


class KeyNotFound(ProtectionError):
    """The configured keyring does not contain the named alias."""

    code = "key_not_found"


class AuthenticationFailed(ProtectionError):
    """Authenticated decryption failed for a protected Value."""

    code = "authentication_failed"


class UnsupportedEnvelope(ProtectionError):
    """A Value is not a supported protected envelope in this context."""

    code = "unsupported_envelope"


class ProtectionDependencyError(ProtectionError):
    """The optional dependency required for payload protection is absent."""

    code = "protection_dependency_missing"

    def __init__(self) -> None:
        super().__init__("cryptography_unavailable")
        self.args = (
            "ProtectionDependencyError: cryptography_unavailable: "
            "install 'durable-nats-sdk[protection]'",
        )


KeyNotFoundError = KeyNotFound
AuthenticationFailedError = AuthenticationFailed
UnsupportedEnvelopeError = UnsupportedEnvelope


# ---- Durable run compensation errors ----

COMPENSATION_NOT_FOUND_CODE = "not_found"
COMPENSATION_ACTION_NOT_FOUND_CODE = "compensation_action_not_found"
COMPENSATION_UNSUPPORTED_VERSION_CODE = "unsupported_compensation_version"
COMPENSATION_PLAN_CONFLICT_CODE = "compensation_plan_conflict"
COMPENSATION_INVALID_PLAN_CODE = "invalid_compensation_plan"
COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE = "compensation_action_outcome_conflict"
COMPENSATION_OPEN_CODE = "compensation_open"
COMPENSATION_CLOSED_CODE = "compensation_closed"
COMPENSATION_INTERVENTION_CONFLICT_CODE = "intervention_conflict"
COMPENSATION_RESOLUTION_CONFLICT_CODE = "resolution_conflict"
COMPENSATION_INVALID_RESOLUTION_CODE = "invalid_resolution"
COMPENSATION_RUN_NOT_PENDING_CODE = "run_not_pending"
COMPENSATION_NOT_ACQUIRED_CODE = "not_acquired"
COMPENSATION_LEASE_HOLDER_MISMATCH_CODE = "lease_holder_mismatch"

COMPENSATION_ERROR_CODES = frozenset(
    {
        COMPENSATION_NOT_FOUND_CODE,
        COMPENSATION_ACTION_NOT_FOUND_CODE,
        COMPENSATION_UNSUPPORTED_VERSION_CODE,
        COMPENSATION_PLAN_CONFLICT_CODE,
        COMPENSATION_INVALID_PLAN_CODE,
        COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE,
        COMPENSATION_OPEN_CODE,
        COMPENSATION_CLOSED_CODE,
        COMPENSATION_INTERVENTION_CONFLICT_CODE,
        COMPENSATION_RESOLUTION_CONFLICT_CODE,
        COMPENSATION_INVALID_RESOLUTION_CODE,
        COMPENSATION_RUN_NOT_PENDING_CODE,
        COMPENSATION_NOT_ACQUIRED_CODE,
        COMPENSATION_LEASE_HOLDER_MISMATCH_CODE,
    }
)

_COMPENSATION_ERROR_MESSAGE = re.compile(r"failed: ([a-z][a-z0-9_]*): ")


class CompensationError(ServerError):
    """Base class for a documented durable compensation refusal.

    ``record`` is the retained compensation record when the engine returned
    one, including conflict replies. It is also available as
    ``compensation``.
    """

    code = "compensation_error"

    def __init__(
        self,
        status: int,
        kind: str,
        data: object,
        *,
        record: object | None = None,
    ) -> None:
        super().__init__(status, kind, data)
        self.record = record
        self.compensation = record


class CompensationNotFoundError(CompensationError):
    code = COMPENSATION_NOT_FOUND_CODE


class CompensationActionNotFoundError(CompensationError):
    code = COMPENSATION_ACTION_NOT_FOUND_CODE


class UnsupportedCompensationVersionError(CompensationError):
    code = COMPENSATION_UNSUPPORTED_VERSION_CODE


class CompensationPlanConflictError(CompensationError):
    code = COMPENSATION_PLAN_CONFLICT_CODE


class InvalidCompensationPlanError(CompensationError):
    code = COMPENSATION_INVALID_PLAN_CODE


class CompensationActionOutcomeConflictError(CompensationError):
    code = COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE


class CompensationOpenError(CompensationError):
    code = COMPENSATION_OPEN_CODE


class CompensationClosedError(CompensationError):
    code = COMPENSATION_CLOSED_CODE


class CompensationInterventionConflictError(CompensationError):
    code = COMPENSATION_INTERVENTION_CONFLICT_CODE


class ResolutionConflictError(CompensationError):
    code = COMPENSATION_RESOLUTION_CONFLICT_CODE


class InvalidResolutionError(CompensationError):
    code = COMPENSATION_INVALID_RESOLUTION_CODE


class CompensationRunNotPendingError(CompensationError):
    code = COMPENSATION_RUN_NOT_PENDING_CODE


class CompensationNotAcquiredError(CompensationError):
    code = COMPENSATION_NOT_ACQUIRED_CODE


class CompensationLeaseHolderMismatchError(CompensationError):
    code = COMPENSATION_LEASE_HOLDER_MISMATCH_CODE


def _compensation_error_code(data: object) -> str | None:
    if isinstance(data, dict):
        code = data.get("code")
        if isinstance(code, str):
            if code in COMPENSATION_ERROR_CODES:
                return code
            message = data.get("message")
            if isinstance(message, str):
                match = _COMPENSATION_ERROR_MESSAGE.search(message)
                if match is not None:
                    return match.group(1)
            return None
        return None
    if isinstance(data, str):
        match = _COMPENSATION_ERROR_MESSAGE.search(data)
        if match is not None:
            return match.group(1)
    return None


def _compensation_reply_record(data: object) -> object | None:
    if not isinstance(data, dict):
        return None
    raw = data.get("compensation")
    if not isinstance(raw, dict):
        return None
    try:
        from durable_nats_sdk.compensation import CompensationRecord

        return CompensationRecord.model_validate(raw)
    except Exception:  # noqa: BLE001
        return raw


def compensation_error_from_reply(
    status: int,
    kind: str,
    data: object,
    *,
    record: object | None = None,
) -> CompensationError | None:
    """Map a documented compensation refusal to its typed SDK error.

    Non-compensation failures return None so callers keep their existing
    error behavior. ``not_found`` is only a compensation error on a
    compensation operation.
    """
    code = _compensation_error_code(data)
    if code is None or code not in COMPENSATION_ERROR_CODES:
        return None
    if code == COMPENSATION_NOT_FOUND_CODE and not kind.startswith("compensation."):
        return None
    retained = record if record is not None else _compensation_reply_record(data)
    cls = {
        COMPENSATION_NOT_FOUND_CODE: CompensationNotFoundError,
        COMPENSATION_ACTION_NOT_FOUND_CODE: CompensationActionNotFoundError,
        COMPENSATION_UNSUPPORTED_VERSION_CODE: UnsupportedCompensationVersionError,
        COMPENSATION_PLAN_CONFLICT_CODE: CompensationPlanConflictError,
        COMPENSATION_INVALID_PLAN_CODE: InvalidCompensationPlanError,
        COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE: CompensationActionOutcomeConflictError,
        COMPENSATION_OPEN_CODE: CompensationOpenError,
        COMPENSATION_CLOSED_CODE: CompensationClosedError,
        COMPENSATION_INTERVENTION_CONFLICT_CODE: CompensationInterventionConflictError,
        COMPENSATION_RESOLUTION_CONFLICT_CODE: ResolutionConflictError,
        COMPENSATION_INVALID_RESOLUTION_CODE: InvalidResolutionError,
        COMPENSATION_RUN_NOT_PENDING_CODE: CompensationRunNotPendingError,
        COMPENSATION_NOT_ACQUIRED_CODE: CompensationNotAcquiredError,
        COMPENSATION_LEASE_HOLDER_MISMATCH_CODE: CompensationLeaseHolderMismatchError,
    }[code]
    return cls(status, kind, data, record=retained)


# Convenience alias matching the TypeScript SDK name.
map_compensation_error = compensation_error_from_reply
