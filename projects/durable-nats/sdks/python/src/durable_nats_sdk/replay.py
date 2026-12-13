"""Offline replay debugger.

Re-runs a stored execution with the code currently registered, without
writing anything: every call is checked against the journal, settled
children return their stored outcome, and the first call that would write
(create a promise, settle a child, suspend) stops the replay.
"""

from __future__ import annotations

import re
from collections import Counter
from collections.abc import Callable, Mapping
from typing import Any

from durable_nats_sdk.codec import (
    Codec,
    JsonCodec,
    ProtectedCodec,
    decode_with_context,
    is_lifecycle_settlement,
)
from durable_nats_sdk.durable import CoroutineEngine, _make_envelope, _promise_get
from durable_nats_sdk.errors import (
    AuthenticationFailed,
    NondeterminismError,
    ProtectionError,
)
from durable_nats_sdk.journal import FN_TAG, TARGET_TAG
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.protection import PayloadProtection, canonical_encode
from durable_nats_sdk.report import (
    Completed,
    Corrupt,
    Diverged,
    Failed,
    PendingReplaySummary,
    ReplayedCall,
    ReplayHalt,
    ReplayRecorder,
    ReplayReport,
)
from durable_nats_sdk.wire import DurablePromise

REPLAY_READ_KINDS = frozenset(
    {
        "engine.info",
        "promise.get",
        "promise.search",
        "task.get",
        "task.search",
        "schedule.get",
        "schedule.search",
        "run.inspect",
        "compensation.get",
    }
)

_REPLAY_TRACKED_OPERATIONS = REPLAY_READ_KINDS | frozenset(
    {
        "promise.create",
        "promise.settle",
        "promise.register_listener",
        "promise.register_callback",
        "promise.timeout",
        "task.create",
        "task.acquire",
        "task.release",
        "task.suspend",
        "task.fulfill",
        "task.fence",
        "task.halt",
        "task.continue",
        "task.heartbeat",
        "task.timeout",
        "schedule.create",
        "schedule.delete",
        "schedule.timeout",
        "signal.send",
        "signal.receive",
        "signal.bind",
        "signal.receipt",
        "signal.close",
        "debug.start",
        "debug.stop",
        "debug.reset",
        "debug.tick",
        "debug.snap",
        "subscribe",
    }
)


def _replay_codec(
    protection: PayloadProtection | Mapping[str, Any] | None,
    origin: str | None,
) -> Codec:
    if protection is None:
        return JsonCodec()
    if isinstance(protection, Mapping):
        protection = PayloadProtection.from_mapping(protection)
    if not isinstance(protection, PayloadProtection):
        raise TypeError("payload_protection must be a PayloadProtection or mapping")
    if origin is None:
        if len(protection.origins) != 1:
            raise ValueError("origin is required when replaying a protected origin")
        origin = next(iter(protection.origins))
    return ProtectedCodec(origin, protection)


class ReplayWriteError(RuntimeError):
    """A replay attempted an operation that could mutate stored state."""

    def __init__(self, operation: str) -> None:
        self.operation = operation
        super().__init__(f"replay attempted a write: {operation}")


class ReadOnlyNetwork(Network):
    """Network wrapper that permits only read operations.

    The wrapped network may be a local backend or a live transport. Every
    call is counted by operation kind in ``calls``; the keys are the known
    protocol operations plus ``other``, so arbitrary operation names cannot
    grow the mapping. ``subscribe`` and ``close`` are refused so a replay
    cannot consume deliveries or tear down the caller's transport.
    """

    def __init__(
        self,
        inner: Network,
        *,
        spy: Callable[[str], None] | None = None,
    ) -> None:
        self._inner = inner
        self._spy = spy
        self._calls: Counter[str] = Counter()

    @property
    def calls(self) -> Mapping[str, int]:
        return dict(self._calls)

    def _record(self, operation: str) -> None:
        key = operation if operation in _REPLAY_TRACKED_OPERATIONS else "other"
        self._calls[key] += 1
        if self._spy is not None:
            self._spy(operation)

    async def send(self, envelope: Any) -> Any:
        operation = envelope.kind
        self._record(operation)
        if operation not in REPLAY_READ_KINDS:
            raise ReplayWriteError(operation)
        return await self._inner.send(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        self._record("subscribe")
        raise ReplayWriteError("subscribe")

    async def close(self) -> None:
        return None

    @property
    def delivery_state(self) -> str | None:
        return self._inner.delivery_state

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        self._inner.add_connection_listener(callback)

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        self._inner._remove_connection_listener(callback)


def _resolve_root_fn(
    root: DurablePromise,
    param: Any,
    registry: Mapping[str, Callable[..., Any]],
) -> tuple[Callable[..., Any], tuple, dict]:
    candidates = [root.tags.get(FN_TAG, "")]
    args: tuple = ()
    kwargs: dict = {}
    if isinstance(param, dict):
        candidates.append(param.get("func", ""))
        args = tuple(param.get("args", ()))
        kwargs = param.get("kwargs", {})
    candidates.append(root.tags.get(TARGET_TAG, ""))
    for name in candidates:
        if name and name in registry:
            return registry[name], args, kwargs
    raise LookupError(
        f"no function registered for root {root.id}: tried {[c for c in candidates if c]}"
    )


def _without_stack_fields(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {
            key: _without_stack_fields(item)
            for key, item in value.items()
            if key != "stack"
        }
    if isinstance(value, list):
        return [_without_stack_fields(item) for item in value]
    return value


def _matches_stored_result(codec: Codec, stored: Any, value: Any) -> bool:
    if getattr(codec, "protected", False):
        return canonical_encode(stored) == canonical_encode(value)
    return stored == value


def _matches_stored_failure(codec: Codec, error: BaseException, stored: Any) -> bool:
    if not getattr(codec, "protected", False):
        return str(error) == stored
    if not isinstance(stored, Mapping):
        return False
    return _without_stack_fields(codec.failure_object(error)) == _without_stack_fields(
        stored
    )


def _safe_error_text(error: BaseException) -> str:
    try:
        return str(error)
    except Exception:  # noqa: BLE001
        return type(error).__name__


def _corrupt_report(
    root_id: str,
    calls: tuple[ReplayedCall, ...],
    error: BaseException,
    *,
    protected: bool,
) -> ReplayReport:
    return ReplayReport(
        root_id=root_id,
        calls=calls,
        outcome=Corrupt(_safe_error_text(error)),
        protected=protected,
    )


async def replay(
    network: Network,
    registry: Mapping[str, Callable[..., Any]],
    root_id: str,
    *,
    payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
    origin: str | None = None,
) -> ReplayReport:
    """Replay the execution rooted at ``root_id`` against ``registry``.

    ``registry`` maps function names (``name`` or ``name@version``) to
    callables and may hold patched code. Nothing is written to the network
    and no worker is contacted.
    """
    guarded = ReadOnlyNetwork(network)
    codec = _replay_codec(payload_protection, origin)
    root = await _promise_get(guarded, root_id)
    if root is None:
        raise LookupError(f"promise not found: {root_id}")

    async def root_value_promise_id() -> str:
        if not getattr(codec, "protected", False):
            return root_id
        try:
            response = await guarded.send(
                _make_envelope("compensation.get", {"id": root_id})
            )
        except ServerError as exc:
            if exc.status == 404:
                return root_id
            raise
        record = response.data.get("compensation")
        if not isinstance(record, Mapping):
            return root_id
        original_failure = record.get("originalFailure")
        if not isinstance(original_failure, Mapping):
            return root_id
        child_id = original_failure.get("childId")
        return child_id if isinstance(child_id, str) and child_id else root_id

    async def decode_root_value(outcome: str) -> Any:
        try:
            return decode_with_context(
                codec,
                root.value,
                promise_id=root.id,
                field="value",
                outcome=outcome,
            )
        except AuthenticationFailed:
            if not getattr(codec, "protected", False):
                raise
            promise_id = await root_value_promise_id()
            if promise_id == root.id:
                raise
            return decode_with_context(
                codec,
                root.value,
                promise_id=promise_id,
                field="value",
                outcome=outcome,
            )

    try:
        codec.validate_tags(root.tags)
        param = decode_with_context(
            codec, root.param, promise_id=root.id, field="param"
        )
    except Exception as err:
        return ReplayReport(
            root_id=root_id,
            calls=(),
            outcome=Corrupt(str(err)),
            protected=codec.protected,
        )
    fn, args, kwargs = _resolve_root_fn(root, param, registry)

    recorder = ReplayRecorder()
    engine = CoroutineEngine(
        network=guarded,
        codec=codec,
        registry=dict(registry),
        task_id=root_id,
        pid="replay",
        recorder=recorder,
    )

    try:
        value = await engine.run(fn, args, kwargs)
    except ReplayHalt as halt:
        outcome = halt.outcome
    except ReplayWriteError:
        raise
    except NondeterminismError as err:
        outcome = Diverged(err.child_id, err.expected, err.found, err.kind)
    except ProtectionError as err:
        outcome = Corrupt(str(err))
    except Exception as err:
        if root.is_resolved:
            try:
                await decode_root_value("resolved")
            except Exception as decode_err:  # noqa: BLE001
                return _corrupt_report(
                    root_id,
                    tuple(recorder.calls),
                    decode_err,
                    protected=codec.protected,
                )
            outcome = Failed(_safe_error_text(err))
        elif root.is_rejected and not is_lifecycle_settlement(root.state, root.value):
            try:
                stored = await decode_root_value("rejected")
            except Exception as decode_err:
                return _corrupt_report(
                    root_id,
                    tuple(recorder.calls),
                    decode_err,
                    protected=codec.protected,
                )
            try:
                matches = _matches_stored_failure(codec, err, stored)
            except Exception:  # noqa: BLE001
                matches = False
            outcome = Failed(_safe_error_text(err), matches)
        else:
            outcome = Failed(_safe_error_text(err))
    else:
        stored = None
        if root.is_settled and not is_lifecycle_settlement(root.state, root.value):
            try:
                stored = await decode_root_value(
                    "resolved" if root.is_resolved else "rejected"
                )
            except Exception as decode_err:
                return _corrupt_report(
                    root_id,
                    tuple(recorder.calls),
                    decode_err,
                    protected=codec.protected,
                )
        if root.is_resolved:
            try:
                matches = _matches_stored_result(codec, stored, value)
            except Exception:  # noqa: BLE001
                matches = False
        else:
            matches = None
        outcome = Completed(value, matches)

    return ReplayReport(
        root_id=root_id,
        calls=tuple(recorder.calls),
        outcome=outcome,
        protected=codec.protected,
    )


_CHILD_ID = re.compile(r".+/\d+$")
DEFAULT_PAGE_SIZE = 100


def _inventory_integer(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str) and value.isdecimal():
        return int(value)
    return None


async def replay_pending(
    network: Network,
    registry: Mapping[str, Callable[..., Any]],
    function: str,
    page_size: int = DEFAULT_PAGE_SIZE,
    limit: int | None = None,
    *,
    payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
    origin: str | None = None,
) -> PendingReplaySummary:
    """Replay every pending root run of ``function`` against ``registry``.

    Runs are listed with ``promise.search`` (state ``pending``, tag
    ``workflow:fn`` equal to ``function``), following cursors. Roots are told
    from children by ID: every child is named ``<parent>/<seq>``, so a result
    whose ID ends in ``/<digits>`` is skipped. Version and in-flight markers
    carry no ``workflow:fn`` tag, and recorded now/random/UUID promises carry a
    reserved one, so the tag filter already excludes them. A root whose own ID
    ends in ``/<digits>`` is therefore not found. ``limit`` caps the runs
    replayed. Nothing is written: only ``promise.search`` and ``promise.get``
    are used.
    """
    guarded = ReadOnlyNetwork(network)
    reports: list[ReplayReport] = []
    counts: dict[str, int] = {}
    cursor: str | None = None
    truncated = False
    inventory_uncertain = False
    seen_root_ids: set[str] = set()
    last_root_id: str | None = None
    inventory_token: str | None = None
    inventory_revision: int | None = None
    inventory_count: int | None = None
    while True:
        data: dict[str, Any] = {
            "state": "pending",
            "tags": {FN_TAG: function},
            "limit": page_size,
        }
        if cursor is not None:
            data["cursor"] = cursor
        if inventory_token is not None:
            data["inventoryToken"] = inventory_token
        resp = await guarded.send(_make_envelope("promise.search", data))
        page_promises = resp.data.get("promises", [])
        next_cursor = resp.data.get("cursor")
        page_token = resp.data.get("inventoryToken")
        page_revision = _inventory_integer(resp.data.get("inventoryRevision"))
        page_count = _inventory_integer(resp.data.get("inventoryCount"))
        page_complete = resp.data.get("inventoryComplete")
        if (
            not isinstance(page_token, str)
            or page_revision is None
            or page_count is None
            or not isinstance(page_complete, bool)
            or page_complete != (next_cursor is None)
            or (inventory_token is not None and page_token != inventory_token)
            or (inventory_revision is not None and page_revision != inventory_revision)
            or (inventory_count is not None and page_count != inventory_count)
        ):
            inventory_uncertain = True
        inventory_token = page_token if isinstance(page_token, str) else None
        inventory_revision = page_revision
        inventory_count = page_count
        if page_size and len(page_promises) >= page_size and not next_cursor:
            inventory_uncertain = True
        for raw in page_promises:
            promise = DurablePromise.model_validate(raw)
            if _CHILD_ID.match(promise.id):
                continue
            if promise.id in seen_root_ids or (
                last_root_id is not None and promise.id <= last_root_id
            ):
                inventory_uncertain = True
            seen_root_ids.add(promise.id)
            last_root_id = promise.id
            if limit is not None and len(reports) >= limit:
                truncated = True
                break
            report = await replay(
                guarded,
                registry,
                promise.id,
                payload_protection=payload_protection,
                origin=origin,
            )
            reports.append(report)
            name = type(report.outcome).__name__
            counts[name] = counts.get(name, 0) + 1
        if truncated:
            break
        cursor = next_cursor
        if not cursor:
            break
    return PendingReplaySummary(
        function=function,
        reports=tuple(reports),
        counts=counts,
        truncated=truncated,
        inventory_uncertain=inventory_uncertain,
        protected=payload_protection is not None,
    )
