"""Durable signal inbox operations.

A logical signal inbox belongs to one origin and survives workflow
generations. Messages are deduplicated by ``(inbox, signal, messageId)``
and carry a per-signal sequence. Receives consume through a logical cursor,
so an accepted but unconsumed message crosses generation rollover exactly
once.

``Signals`` is the caller-facing API. Workflow code running in a task can
use :meth:`durable_nats_sdk.context.Context.signal_bind` and
:meth:`durable_nats_sdk.context.Context.signal_receive` to bind its task
generation and consume from the inbox.
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any, Mapping

from durable_nats_sdk.codec import (
    Codec,
    JsonCodec,
    decode_with_context,
)
from durable_nats_sdk.errors import (
    SIGNAL_ERROR_CODES,
    SIGNAL_ERROR_CODE_STATUS,
    ProtectionError,
    SignalErrorCode,
    UnsupportedEnvelope,
)
from durable_nats_sdk.network import MalformedReplyError, Network, ServerError
from durable_nats_sdk.protection import make_signal_binding
from durable_nats_sdk.wire import (
    SIGNAL_INBOX_CAPABILITY,
    Envelope,
    Head,
    Value,
    VERSION,
)

_MISSING = object()


def _integer(value: Any, default: int = 0) -> int:
    if isinstance(value, bool):
        return default
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value)
        except ValueError:
            return default
    return default


def _require_positive_generation(generation: Any) -> None:
    """Reject a generation the engine would refuse, before anything is sent."""
    if isinstance(generation, bool) or not isinstance(generation, int) or generation < 1:
        raise ValueError("signal generation must be a positive integer")


def _optional_integer(value: Any) -> int | None:
    if value is None or isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value)
        except ValueError:
            return None
    return None


def _payload(value: Any) -> dict[str, Any] | None:
    if value is None:
        return {}
    if not isinstance(value, dict):
        return None
    headers = value.get("headers")
    data = value.get("data")
    normalized: dict[str, Any] = {}
    if isinstance(headers, dict) and headers:
        normalized["headers"] = headers
    if isinstance(data, str) and data:
        normalized["data"] = data
    return normalized


def normalize_signal_receipt(value: Any) -> dict[str, Any] | None:
    """Normalize a receipt from either transport.

    Connect decodes proto int64 and uint64 fields as JSON strings, so the
    numeric fields accept both numbers and strings.
    """
    if not isinstance(value, dict):
        return None
    inbox = value.get("inbox")
    signal = value.get("signal")
    message_id = value.get("messageId")
    state = value.get("state")
    payload_hash = value.get("payloadHash")
    if not all(isinstance(item, str) for item in (inbox, signal, message_id, state, payload_hash)):
        return None

    receipt: dict[str, Any] = {
        "inbox": inbox,
        "signal": signal,
        "messageId": message_id,
        "sequence": _integer(value.get("sequence")),
        "state": state,
        "payloadHash": payload_hash,
        "acceptedAt": _integer(value.get("acceptedAt")),
        "deliveryCount": _integer(value.get("deliveryCount")),
        "generation": _integer(value.get("generation")),
    }
    timeout_at = _optional_integer(value.get("timeoutAt"))
    if timeout_at is not None:
        receipt["timeoutAt"] = timeout_at
    delivered_at = _optional_integer(value.get("deliveredAt"))
    if delivered_at is not None:
        receipt["deliveredAt"] = delivered_at
    return receipt


def normalize_signal_delivery(value: Any) -> dict[str, Any] | None:
    """Normalize a delivery.

    NATS flattens the receipt into the delivery object while Connect nests it
    under ``receipt``.
    """
    if not isinstance(value, dict):
        return None
    raw_receipt = value.get("receipt")
    receipt = normalize_signal_receipt(
        raw_receipt if isinstance(raw_receipt, dict) else value
    )
    if receipt is None:
        return None
    payload = _payload(value.get("payload", {}))
    if payload is None:
        return None
    return {**receipt, "payload": payload}


def normalize_signal_receive_data(value: Any) -> dict[str, Any] | None:
    """Normalize the payload of a ``signal.receive`` response."""
    if not isinstance(value, dict) or "message" not in value:
        return None
    raw_message = value.get("message")
    if raw_message is None:
        message = None
    elif isinstance(raw_message, dict):
        message = normalize_signal_delivery(raw_message)
        if message is None:
            return None
    else:
        return None

    normalized: dict[str, Any] = {
        "message": message,
        "waiting": value.get("waiting") is True,
        "replay": value.get("replay") is True,
        "activeGeneration": _integer(value.get("activeGeneration")),
        "compacted": value.get("compacted") is True,
    }
    if "receipt" in value and value.get("receipt") is not None:
        receipt = normalize_signal_receipt(value.get("receipt"))
        if receipt is None:
            return None
        normalized["receipt"] = receipt
    return normalized


@dataclass(frozen=True, slots=True)
class SignalReceipt:
    """The retained receipt for one ``(inbox, signal, messageId)`` identity."""

    inbox: str
    signal: str
    message_id: str
    sequence: int
    state: str
    payload_hash: str
    timeout_at: int | None = None
    accepted_at: int = 0
    delivered_at: int | None = None
    delivery_count: int = 0
    generation: int = 0

    @classmethod
    def from_normalized(cls, value: Mapping[str, Any]) -> "SignalReceipt":
        return cls(
            inbox=str(value["inbox"]),
            signal=str(value["signal"]),
            message_id=str(value["messageId"]),
            sequence=_integer(value.get("sequence")),
            state=str(value["state"]),
            payload_hash=str(value["payloadHash"]),
            timeout_at=_optional_integer(value.get("timeoutAt")),
            accepted_at=_integer(value.get("acceptedAt")),
            delivered_at=_optional_integer(value.get("deliveredAt")),
            delivery_count=_integer(value.get("deliveryCount")),
            generation=_integer(value.get("generation")),
        )

    @property
    def messageId(self) -> str:
        return self.message_id

    @property
    def payloadHash(self) -> str:
        return self.payload_hash

    @property
    def timeoutAt(self) -> int | None:
        return self.timeout_at

    @property
    def acceptedAt(self) -> int:
        return self.accepted_at

    @property
    def deliveredAt(self) -> int | None:
        return self.delivered_at

    @property
    def deliveryCount(self) -> int:
        return self.delivery_count


@dataclass(frozen=True, slots=True)
class SignalMessage:
    """A consumed message with its codec-decoded payload."""

    receipt: SignalReceipt
    payload: Any


@dataclass(frozen=True, slots=True)
class SignalDelivery:
    """A consumed message in its wire shape, before codec decoding."""

    receipt: SignalReceipt
    payload: Value


@dataclass(frozen=True, slots=True)
class SignalSendOptions:
    inbox: str
    signal: str
    message_id: str
    payload: Any = field(default_factory=dict)
    timeout_at: int | None = None
    generation: int | None = None
    inbox_capacity: int | None = None
    signal_capacity: int | None = None


@dataclass(frozen=True, slots=True)
class SignalReceiveOptions:
    inbox: str
    signal: str
    task_id: str | None = None
    version: int | None = None
    generation: int | None = None
    cursor: int | None = None
    wait: bool = False


@dataclass(frozen=True, slots=True)
class SignalBindOptions:
    inbox: str
    generation: int
    task_id: str


@dataclass(frozen=True, slots=True)
class SignalReceiptOptions:
    inbox: str
    signal: str
    message_id: str


@dataclass(frozen=True, slots=True)
class SignalCloseOptions:
    inbox: str


@dataclass(frozen=True, slots=True)
class SignalSendResult:
    receipt: SignalReceipt
    duplicate: bool
    active_generation: int

    @property
    def activeGeneration(self) -> int:
        return self.active_generation


@dataclass(frozen=True, slots=True)
class SignalReceiveResult:
    message: SignalMessage | None
    waiting: bool
    replay: bool
    active_generation: int
    compacted: bool = False
    receipt: SignalReceipt | None = None

    @property
    def activeGeneration(self) -> int:
        return self.active_generation


@dataclass(frozen=True, slots=True)
class SignalBindResult:
    inbox: str
    active_generation: int
    task_id: str

    @property
    def activeGeneration(self) -> int:
        return self.active_generation

    @property
    def taskId(self) -> str:
        return self.task_id


@dataclass(frozen=True, slots=True)
class SignalReceiptResult:
    receipt: SignalReceipt
    active_generation: int

    @property
    def activeGeneration(self) -> int:
        return self.active_generation


@dataclass(frozen=True, slots=True)
class SignalCloseResult:
    inbox: str
    state: str


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(**{"corrId": "", "version": VERSION, "workflow:origin": ""}),
        data=data,
    )


def _signal_error_identity(inbox: str, signal: str, message_id: str) -> str:
    """Render a signal identity for error context, never for the AAD."""
    identity = json.dumps(
        [inbox, signal, message_id], ensure_ascii=False, separators=(",", ":")
    )
    return f"signal:{identity}"


def _encode_payload(
    codec: Codec,
    payload: Any,
    *,
    inbox: str,
    signal: str,
    message_id: str,
) -> dict[str, Any]:
    identity = _signal_error_identity(inbox, signal, message_id)
    if getattr(codec, "protected", False):
        if isinstance(payload, Value):
            raise UnsupportedEnvelope(
                "invalid_value",
                origin=getattr(codec, "origin", None),
                field="signal",
                promise_id=identity,
            )
        value = codec.encode(
            payload,
            promise_id=identity,
            field="signal",
            signal_binding=make_signal_binding(inbox, signal, message_id),
        )
    else:
        value = payload if isinstance(payload, Value) else codec.encode(payload)
    if not isinstance(value, Value):
        value = Value.model_validate(value)
    return value.model_dump_wire()


class Signals:
    """Client-side API for the durable signal inbox."""

    def __init__(self, network: Network, codec: Codec | None = None) -> None:
        self._network = network
        self._codec = codec if codec is not None else JsonCodec()

    @staticmethod
    def _malformed(operation: str, detail: str) -> MalformedReplyError:
        return MalformedReplyError(
            f"{operation} returned a malformed reply: {detail}",
            retryable=False,
        )

    async def _send(self, kind: str, data: dict[str, Any]) -> dict[str, Any]:
        response = await self._network.send(_make_envelope(kind, data))
        if response.head.status >= 400:
            raise ServerError(response.head.status, kind, response.data)
        if not isinstance(response.data, dict):
            raise self._malformed(kind, "response data is not an object")
        return response.data

    @staticmethod
    def _send_options(
        options: SignalSendOptions | str | None,
        signal: str | None,
        message_id: str | None,
        inbox: str | None,
        payload: Any,
        timeout_at: int | None,
        generation: int | None,
        inbox_capacity: int | None,
        signal_capacity: int | None,
    ) -> SignalSendOptions:
        if isinstance(options, SignalSendOptions):
            return options
        if isinstance(options, str):
            if inbox is not None:
                raise TypeError("inbox was provided twice")
            inbox = options
        elif options is not None:
            raise TypeError("options must be SignalSendOptions or an inbox string")
        if inbox is None or signal is None or message_id is None:
            raise TypeError("send requires inbox, signal, and message_id")
        return SignalSendOptions(
            inbox=inbox,
            signal=signal,
            message_id=message_id,
            payload={} if payload is _MISSING else payload,
            timeout_at=timeout_at,
            generation=generation,
            inbox_capacity=inbox_capacity,
            signal_capacity=signal_capacity,
        )

    async def send(
        self,
        options: SignalSendOptions | str | None = None,
        signal: str | None = None,
        message_id: str | None = None,
        *,
        inbox: str | None = None,
        payload: Any = _MISSING,
        timeout_at: int | None = None,
        generation: int | None = None,
        inbox_capacity: int | None = None,
        signal_capacity: int | None = None,
    ) -> SignalSendResult:
        """Append a message to a logical inbox."""
        opts = self._send_options(
            options,
            signal,
            message_id,
            inbox,
            payload,
            timeout_at,
            generation,
            inbox_capacity,
            signal_capacity,
        )
        data: dict[str, Any] = {
            "inbox": opts.inbox,
            "signal": opts.signal,
            "messageId": opts.message_id,
            "payload": _encode_payload(
                self._codec,
                opts.payload,
                inbox=opts.inbox,
                signal=opts.signal,
                message_id=opts.message_id,
            ),
        }
        if opts.timeout_at is not None:
            data["timeoutAt"] = opts.timeout_at
        if opts.generation is not None:
            data["generation"] = opts.generation
        if opts.inbox_capacity is not None:
            data["inboxCapacity"] = opts.inbox_capacity
        if opts.signal_capacity is not None:
            data["signalCapacity"] = opts.signal_capacity
        response = await self._send("signal.send", data)
        receipt = normalize_signal_receipt(response.get("receipt"))
        if receipt is None:
            raise self._malformed("signal.send", "receipt is missing or invalid")
        return SignalSendResult(
            receipt=SignalReceipt.from_normalized(receipt),
            duplicate=response.get("duplicate") is True,
            active_generation=_integer(response.get("activeGeneration")),
        )

    @staticmethod
    def _receive_options(
        options: SignalReceiveOptions | str | None,
        signal: str | None,
        inbox: str | None,
        task_id: str | None,
        version: int | None,
        generation: int | None,
        cursor: int | None,
        wait: bool,
    ) -> SignalReceiveOptions:
        if isinstance(options, SignalReceiveOptions):
            return options
        if isinstance(options, str):
            if inbox is not None:
                raise TypeError("inbox was provided twice")
            inbox = options
        elif options is not None:
            raise TypeError("options must be SignalReceiveOptions or an inbox string")
        if inbox is None or signal is None:
            raise TypeError("receive requires inbox and signal")
        return SignalReceiveOptions(
            inbox=inbox,
            signal=signal,
            task_id=task_id,
            version=version,
            generation=generation,
            cursor=cursor,
            wait=wait,
        )

    async def receive(
        self,
        options: SignalReceiveOptions | str | None = None,
        signal: str | None = None,
        *,
        inbox: str | None = None,
        task_id: str | None = None,
        version: int | None = None,
        generation: int | None = None,
        cursor: int | None = None,
        wait: bool = False,
    ) -> SignalReceiveResult:
        """Consume the next message for a signal."""
        opts = self._receive_options(
            options,
            signal,
            inbox,
            task_id,
            version,
            generation,
            cursor,
            wait,
        )
        if opts.generation is not None:
            _require_positive_generation(opts.generation)
        data: dict[str, Any] = {"inbox": opts.inbox, "signal": opts.signal}
        if opts.task_id is not None:
            data["taskId"] = opts.task_id
        if opts.version is not None:
            data["version"] = opts.version
        if opts.generation is not None:
            data["generation"] = opts.generation
        if opts.cursor is not None:
            data["cursor"] = opts.cursor
        data["wait"] = opts.wait
        response = await self._send("signal.receive", data)
        normalized = normalize_signal_receive_data(response)
        if normalized is None:
            raise self._malformed(
                "signal.receive", "message must be null or a valid delivery"
            )

        message = None
        raw_message = normalized["message"]
        if raw_message is not None:
            try:
                message_id = raw_message["messageId"]
                identity = _signal_error_identity(
                    opts.inbox, opts.signal, message_id
                )
                binding = make_signal_binding(
                    opts.inbox, opts.signal, message_id
                )
                if getattr(self._codec, "protected", False):
                    payload = self._codec.decode(
                        raw_message["payload"],
                        promise_id=identity,
                        field="signal",
                        signal_binding=binding,
                    )
                else:
                    payload_value = Value.model_validate(raw_message["payload"])
                    payload = decode_with_context(
                        self._codec,
                        payload_value,
                        promise_id=identity,
                        field="signal",
                    )
            except Exception as exc:
                if isinstance(exc, ProtectionError):
                    raise
                raise self._malformed(
                    "signal.receive", "message payload could not be decoded"
                ) from exc
            message = SignalMessage(
                receipt=SignalReceipt.from_normalized(raw_message),
                payload=payload,
            )
        receipt = (
            SignalReceipt.from_normalized(normalized["receipt"])
            if "receipt" in normalized
            else None
        )
        return SignalReceiveResult(
            message=message,
            waiting=normalized["waiting"],
            replay=normalized["replay"],
            active_generation=normalized["activeGeneration"],
            compacted=normalized["compacted"],
            receipt=receipt,
        )

    @staticmethod
    def _bind_options(
        options: SignalBindOptions | str | None,
        generation: int | None,
        task_id: str | None,
        inbox: str | None,
    ) -> SignalBindOptions:
        if isinstance(options, SignalBindOptions):
            return options
        if isinstance(options, str):
            if inbox is not None:
                raise TypeError("inbox was provided twice")
            inbox = options
        elif options is not None:
            raise TypeError("options must be SignalBindOptions or an inbox string")
        if inbox is None or generation is None or task_id is None:
            raise TypeError("bind requires inbox, generation, and task_id")
        return SignalBindOptions(inbox=inbox, generation=generation, task_id=task_id)

    async def bind(
        self,
        options: SignalBindOptions | str | None = None,
        generation: int | None = None,
        task_id: str | None = None,
        *,
        inbox: str | None = None,
    ) -> SignalBindResult:
        """Activate or confirm the generation bound to a workflow task."""
        opts = self._bind_options(options, generation, task_id, inbox)
        _require_positive_generation(opts.generation)
        response = await self._send(
            "signal.bind",
            {
                "inbox": opts.inbox,
                "generation": opts.generation,
                "taskId": opts.task_id,
            },
        )
        return SignalBindResult(
            inbox=response.get("inbox")
            if isinstance(response.get("inbox"), str)
            else opts.inbox,
            active_generation=_integer(response.get("activeGeneration")),
            task_id=response.get("taskId")
            if isinstance(response.get("taskId"), str)
            else opts.task_id,
        )

    @staticmethod
    def _receipt_options(
        options: SignalReceiptOptions | str | None,
        signal: str | None,
        message_id: str | None,
        inbox: str | None,
    ) -> SignalReceiptOptions:
        if isinstance(options, SignalReceiptOptions):
            return options
        if isinstance(options, str):
            if inbox is not None:
                raise TypeError("inbox was provided twice")
            inbox = options
        elif options is not None:
            raise TypeError("options must be SignalReceiptOptions or an inbox string")
        if inbox is None or signal is None or message_id is None:
            raise TypeError("receipt requires inbox, signal, and message_id")
        return SignalReceiptOptions(
            inbox=inbox, signal=signal, message_id=message_id
        )

    async def receipt(
        self,
        options: SignalReceiptOptions | str | None = None,
        signal: str | None = None,
        message_id: str | None = None,
        *,
        inbox: str | None = None,
    ) -> SignalReceiptResult:
        """Read the retained receipt for one message identity."""
        opts = self._receipt_options(options, signal, message_id, inbox)
        response = await self._send(
            "signal.receipt",
            {
                "inbox": opts.inbox,
                "signal": opts.signal,
                "messageId": opts.message_id,
            },
        )
        receipt = normalize_signal_receipt(response.get("receipt"))
        if receipt is None:
            raise self._malformed(
                "signal.receipt", "receipt is missing or invalid"
            )
        return SignalReceiptResult(
            receipt=SignalReceipt.from_normalized(receipt),
            active_generation=_integer(response.get("activeGeneration")),
        )

    async def close(
        self,
        options: SignalCloseOptions | str | None = None,
        *,
        inbox: str | None = None,
    ) -> SignalCloseResult:
        """Mark the logical inbox terminal and compact its payloads."""
        if isinstance(options, SignalCloseOptions):
            opts = options
        elif isinstance(options, str):
            if inbox is not None:
                raise TypeError("inbox was provided twice")
            opts = SignalCloseOptions(inbox=options)
        elif options is None:
            if inbox is None:
                raise TypeError("close requires inbox")
            opts = SignalCloseOptions(inbox=inbox)
        else:
            raise TypeError("options must be SignalCloseOptions or an inbox string")
        response = await self._send("signal.close", {"inbox": opts.inbox})
        return SignalCloseResult(
            inbox=response.get("inbox")
            if isinstance(response.get("inbox"), str)
            else opts.inbox,
            state=response.get("state")
            if isinstance(response.get("state"), str)
            else "",
        )


SignalNamespace = Signals
SignalClient = Signals
SignalSendOutcome = SignalSendResult
SignalReceiveOutcome = SignalReceiveResult
SignalBindOutcome = SignalBindResult
SignalReceiptLookup = SignalReceiptResult
SignalCloseOutcome = SignalCloseResult

__all__ = [
    "SIGNAL_ERROR_CODES",
    "SIGNAL_ERROR_CODE_STATUS",
    "SIGNAL_INBOX_CAPABILITY",
    "SignalErrorCode",
    "SignalBindOptions",
    "SignalBindResult",
    "SignalClient",
    "SignalCloseOptions",
    "SignalCloseOutcome",
    "SignalCloseResult",
    "SignalDelivery",
    "SignalMessage",
    "SignalNamespace",
    "SignalReceipt",
    "SignalReceiptOptions",
    "SignalReceiptLookup",
    "SignalReceiptResult",
    "SignalReceiveOptions",
    "SignalReceiveOutcome",
    "SignalReceiveResult",
    "SignalSendOptions",
    "SignalSendOutcome",
    "SignalSendResult",
    "Signals",
    "normalize_signal_delivery",
    "normalize_signal_receipt",
    "normalize_signal_receive_data",
]
