"""Coroutine execution engine for the durable-nats Python SDK.

User functions may be:
  1. Plain async functions  - awaited directly (no replay).
  2. Plain sync functions   - called directly (no replay).
  3. Generator functions    - driven by this engine with deterministic replay.

Generator protocol
------------------
The generator yields :class:`~durable_nats_sdk.effects.Effect` objects.
For each effect the engine:

1. Computes a deterministic child promise ID: ``f"{parent_id}/{seq}"``.
2. Checks whether that child promise is already settled (via ``promise.get``).
   - If settled  -> feed the value back with ``gen.send(value)`` without
     re-executing any side effects.
   - If pending  -> execute the child (create promise + optionally local run).
     For LFI effects the child is executed inline (recursive call to the
     engine). For LFC/remote effects the parent suspends via ``task.suspend``
     and waits for the server to re-deliver the ``execute`` message.
3. When the generator is exhausted (StopIteration), the engine resolves the
   parent promise and fulfills the task.

Divergence and interruption
---------------------------
Each child records its call identity in its tags. A call that finds a child
with a different identity raises :class:`NondeterminismError`; the worker
releases the task instead of settling it. An inline child of a function
registered as not idempotent that is still pending in the loaded journal is
rejected as interrupted instead of being run again.

Replay
------
On each ``execute`` message the engine rebuilds the generator from the start,
replaying all already-settled children by fetching their promise values and
injecting them via ``gen.send`` without re-executing side effects. Only the
first unsettled step actually executes new work.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import math
import random
import uuid
from collections.abc import Callable
from dataclasses import dataclass, replace
from typing import Any

from durable_nats_sdk.cancellation import CancellationState
from durable_nats_sdk.codec import (
    NO_VALUE,
    Codec,
    JsonCodec,
    decode_with_context,
    encode_with_context,
    failure_with_context,
    is_empty_value,
    is_lifecycle_settlement,
    protected_failure_summary,
)
from durable_nats_sdk.compensation import (
    COMPENSATION_CAPABILITY,
    CompensationActionObservation,
    CompensationActionUnknownError,
    CompensationFailureInput,
    CompensationRecord,
    CompensationResult,
    Compensations,
    ResolvedCompensationAction,
    compensation_child_id,
    compensation_run_result,
    compensation_unknown_evidence,
    compensation_unknown_failure,
    compensation_unknown_from_failure,
    compensation_unknown_value,
    is_compensation_unknown_value,
    require_compensation_capability,
)
from durable_nats_sdk.context import Context
from durable_nats_sdk.effects import (
    CompensationEffect,
    DetachedEffect,
    Effect,
    ExternalWaitEffect,
    LfcEffect,
    LfiEffect,
    NowEffect,
    RaceBranchEffect,
    RaceEffect,
    RandomEffect,
    SignalBindEffect,
    SignalReceiveEffect,
    SleepEffect,
    UuidEffect,
    VersionEffect,
)
from durable_nats_sdk.errors import (
    AttemptAbortedError,
    AttemptSuspendedError,
    CompensationNotFoundError,
    EffectInterruptedError,
    EngineDiscoveryError,
    EngineIncompatibleError,
    NondeterminismError,
    NotExternalError,
    ParentCanceledError,
    ProtectionError,
    RaceBranchTimeoutError,
    RaceRejectedError,
    RaceSettlementOrderError,
    RunCanceledError,
    StoreUnavailableError,
    SuspendRefusedError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.events import ReplayTracker
from durable_nats_sdk.journal import (
    ARGS_TAG,
    ERROR_HEADER,
    FN_TAG,
    GLOBAL_SCOPE,
    INTERRUPTED,
    NOW_FN,
    PARENT_TAG,
    RACE_FN,
    RANDOM_FN,
    SCOPE_TAG,
    TARGET_TAG,
    TIMER_TAG,
    UUID_FN,
    VERSION_TAG,
    CallIdentity,
    DivergenceKind,
    Journal,
    args_digest,
)
from durable_nats_sdk.network import (
    MalformedReplyError,
    Network,
    ServerError,
    UnknownReplyError,
    discover_engine,
    is_ambiguous_reply,
    is_infrastructure_error,
    network_now_ms,
)
from durable_nats_sdk.protection import (
    canonical_decode,
    canonical_encode,
)
from durable_nats_sdk.race import RaceResult, TimedWaitResult
from durable_nats_sdk.report import (
    CallKind,
    Corrupt,
    Frontier,
    NewEffect,
    OutcomeState,
    ReplayedCall,
    ReplayHalt,
    ReplayRecorder,
    StoredOutcome,
)
from durable_nats_sdk.signals import (
    SignalBindOptions,
    SignalReceiveOptions,
    Signals,
)
from durable_nats_sdk.waits import (
    EXTERNAL_WAIT_TAG,
    EXTERNAL_WAIT_TIMEOUT_AT,
    external_wait_create_data,
    is_external_wait,
)
from durable_nats_sdk.wire import (
    FUNCTION_VERSION_TAG,
    SETTLEMENT_SEQUENCE_CAPABILITY,
    VERSION,
    DurablePromise,
    Envelope,
    Head,
    PromiseCreateData,
    PromiseSettleData,
    Value,
    normalize_function_version,
    split_function_reference,
)

logger = logging.getLogger(__name__)

_JOURNAL_LIMIT = 32
_DEFAULT_TIMEOUT_MS = 24 * 60 * 60 * 1000
NEVER_EXPIRES = 2**63 - 1

SHOULD_RESUME_STATUS = 300

_ATTEMPT_ENDING = (
    AttemptSuspendedError,
    NondeterminismError,
    StoreUnavailableError,
    SuspendRefusedError,
    ProtectionError,
)


@dataclass(frozen=True)
class TaskLease:
    """The task a worker holds while an engine runs, and the version it acquired.

    Children are promises, not tasks: a remote call made anywhere under the
    task suspends this task.
    """

    task_id: str
    version: int


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(**{"corrId": "", "version": VERSION, "workflow:origin": ""}),
        data=data,
    )


def _logical_child_arguments(
    codec: Codec, args: tuple[Any, ...], kwargs: dict[str, Any]
) -> tuple[tuple[Any, ...], dict[str, Any]]:
    """Return the logical arguments a remote child would decode."""
    if not getattr(codec, "protected", False):
        return args, kwargs
    try:
        logical = canonical_decode(
            canonical_encode({"args": list(args), "kwargs": kwargs})
        )
    except (TypeError, ValueError, OverflowError, RecursionError):
        raise UnsupportedEnvelope(
            "invalid_plaintext",
            origin=getattr(codec, "origin", None),
            field="param",
        ) from None
    return tuple(logical["args"]), logical["kwargs"]


async def _promise_get(network: Network, promise_id: str) -> DurablePromise | None:
    """Fetch a promise, returning None on 404."""
    try:
        env = _make_envelope("promise.get", {"id": promise_id})
        resp = await network.send(env)
        return DurablePromise.model_validate(resp.data["promise"])
    except ServerError as e:
        if e.status == 404 and not isinstance(e, UnknownReplyError):
            return None
        raise


async def _journal_page(
    network: Network, child_id: str, batch: bool
) -> list[DurablePromise]:
    """Read the child at ``child_id`` and any consecutive children sent with it."""
    request: dict[str, Any] = {"id": child_id}
    if batch:
        request["journalLimit"] = _JOURNAL_LIMIT
    resp = await network.send(_make_envelope("promise.get", request))
    try:
        tail = resp.data.get("journalTail", [])
        if not isinstance(tail, list):
            raise ValueError("journalTail is not a list")
        if len(tail) >= (_JOURNAL_LIMIT if batch else 1):
            raise ValueError("journal response exceeds requested limit")
        return [
            DurablePromise.model_validate(entry)
            for entry in [resp.data["promise"], *tail]
        ]
    except (AttributeError, KeyError, ValueError) as e:
        raise MalformedReplyError(
            f"invalid journal response at {child_id}: {e}", retryable=False
        ) from e


async def load_journal(network: Network, parent_id: str) -> Journal:
    """Read ``<parent>/0``, ``<parent>/1``, ... in bounded pages until a 404.

    Only a 404 ends the journal: byte limits and older engines can return short
    pages before the end.
    """
    children: dict[str, DurablePromise] = {}
    seq = 0
    batch = True
    while True:
        child_id = f"{parent_id}/{seq}"
        try:
            try:
                page = await _journal_page(network, child_id, batch)
            except ServerError as e:
                # Older Connect servers may reject the unknown request field.
                if not batch or e.status != 400 or isinstance(e, UnknownReplyError):
                    raise
                batch = False
                page = await _journal_page(network, child_id, batch)
            for child in page:
                expected = f"{parent_id}/{seq}"
                if child.id != expected:
                    raise MalformedReplyError(
                        f"nonconsecutive journal response: expected {expected}",
                        retryable=False,
                    )
                children[expected] = child
                seq += 1
        except ServerError as e:
            if e.status == 404 and not isinstance(e, UnknownReplyError):
                return Journal(children)
            if is_ambiguous_reply(e):
                raise
            raise StoreUnavailableError(
                f"journal load failed at {child_id}: {e}"
            ) from e
        except Exception as e:
            if is_ambiguous_reply(e):
                raise
            raise StoreUnavailableError(
                f"journal load failed at {child_id}: {e}"
            ) from e


def interrupted_value(codec: Codec, promise_id: str | None = None) -> Value:
    if getattr(codec, "protected", False):
        return failure_with_context(
            codec,
            {"name": "Interrupted", "message": INTERRUPTED},
            error_kind=INTERRUPTED,
            promise_id=promise_id,
            field="value",
        )
    return codec.encode(INTERRUPTED).model_copy(
        update={"headers": {ERROR_HEADER: INTERRUPTED}}
    )


def is_interrupted(promise: DurablePromise) -> bool:
    return (promise.value.headers or {}).get(ERROR_HEADER) == INTERRUPTED


async def _promise_create(
    network: Network,
    codec: JsonCodec,
    promise_id: str,
    param: Any,
    tags: dict[str, str] | None = None,
    timeout_ms: int | None = None,
    never_expires: bool = False,
) -> DurablePromise:
    """Create a promise, idempotent (returns existing on 200)."""
    now_ms = network_now_ms(network)
    codec.validate_tags(tags)
    if param is NO_VALUE or param is None and not getattr(codec, "protected", False):
        encoded_param = Value()
    else:
        encoded_param = encode_with_context(
            codec,
            param,
            promise_id=promise_id,
            field="param",
        )
    timeout_at = (
        NEVER_EXPIRES
        if never_expires
        else now_ms + (timeout_ms if timeout_ms is not None else _DEFAULT_TIMEOUT_MS)
    )

    create_data = PromiseCreateData(
        id=promise_id,
        timeoutAt=timeout_at,
        param=encoded_param,
        tags=tags or {},
    )
    env = _make_envelope("promise.create", create_data.to_dict())
    resp = await network.send(env)
    return DurablePromise.model_validate(resp.data["promise"])


async def _settle_promise(
    network: Network,
    codec: JsonCodec,
    promise_id: str,
    state: str,
    value: Any,
    headers: dict[str, str] | None = None,
) -> DurablePromise | None:
    """Settle a promise with state='resolved'|'rejected'.

    Returns the record the engine retained when the reply carries one. A settle
    that loses to an earlier one gets the first settlement back, so the returned
    value can differ from ``value``.
    """
    if value is NO_VALUE and not (
        getattr(codec, "protected", False) and state.startswith("rejected")
    ):
        encoded_value = Value()
    elif getattr(codec, "protected", False):
        outcome = "rejected" if state.startswith("rejected") else "resolved"
        if outcome == "rejected":
            error_kind = (headers or {}).get(ERROR_HEADER, "application")
            unexpected = set(headers or {}) - {ERROR_HEADER}
            if unexpected:
                raise UnsupportedEnvelope(
                    "forbidden_clear_metadata",
                    origin=getattr(codec, "origin", None),
                    field="value",
                    promise_id=promise_id,
                )
            encoded_value = failure_with_context(
                codec,
                None if value is NO_VALUE else value,
                error_kind=error_kind,
                promise_id=promise_id,
                field="value",
            )
        else:
            encoded_value = encode_with_context(
                codec,
                value,
                promise_id=promise_id,
                field="value",
                headers=headers,
                outcome=outcome,
            )
    else:
        if isinstance(value, BaseException):
            value = str(value)
        encoded_value = codec.encode(value) if value is not None else Value()
        if headers:
            encoded_value = encoded_value.model_copy(update={"headers": headers})
    settle = PromiseSettleData(id=promise_id, state=state, value=encoded_value)
    env = _make_envelope("promise.settle", settle.to_dict())
    try:
        resp = await network.send(env)
    except ServerError as e:
        # 409 means already settled - idempotent. An unknown reply is never
        # treated as a settlement, even when its HTTP status is 409.
        if e.status != 409 or isinstance(e, UnknownReplyError):
            raise
        return None
    retained = (resp.data or {}).get("promise") if resp is not None else None
    return DurablePromise.model_validate(retained) if retained else None


def _is_suspendable_promise(promise: DurablePromise) -> bool:
    """Whether the engine accepts this promise as a task.suspend target."""
    tags = promise.tags
    return (
        bool(tags.get(TARGET_TAG))
        or tags.get(TIMER_TAG) == "true"
        or tags.get(EXTERNAL_WAIT_TAG) == "true"
        or tags.get("workflow:scope") == "global"
    )


class CoroutineEngine:
    """Drives a generator coroutine with deterministic replay.

    One instance per task execution. On each ``execute`` the engine runs
    the generator from scratch, replaying settled children instantly, until
    it either finishes or hits an unsettled child (at which point it
    suspends via ``task.suspend``).

    With a ``recorder`` the engine runs read-only: nothing is created,
    settled, or suspended, and the run stops with a :class:`ReplayHalt` at
    the first call it cannot answer from the journal.
    """

    def __init__(
        self,
        network: Network,
        codec: JsonCodec,
        registry: dict[str, Callable[..., Any]],
        task_id: str,
        pid: str,
        dependencies: dict[str, Any] | None = None,
        worker_target: str | None = None,
        non_idempotent: frozenset[str] = frozenset(),
        recorder: ReplayRecorder | None = None,
        lease: TaskLease | None = None,
        retry_attempt: int = 0,
        retry_attempt_scope: str = "worker-local",
        replay_tracker: ReplayTracker | None = None,
        cancellation: CancellationState | None = None,
        defer_external_wait: bool = False,
    ) -> None:
        self._network = network
        self._codec = codec
        self._registry = registry
        self._task_id = task_id
        self._pid = pid
        self._dependencies = dependencies or {}
        self._worker_target = worker_target
        self._non_idempotent = non_idempotent
        self._recorder = recorder
        self._lease = lease
        self._retry_attempt = retry_attempt
        self._retry_attempt_scope = retry_attempt_scope
        self._replay_tracker = replay_tracker
        self._cancellation = cancellation or CancellationState(task_id)
        self._defer_external_wait = defer_external_wait
        self._journal = Journal()
        self._effect_failed = False
        self._new_effect_started = False
        self._race_tasks: set[asyncio.Task[None]] = set()
        self._race_task_errors: list[BaseException] = []
        self._settled_by_compensation = False
        self._compensation_open = False
        self._compensation_lease: TaskLease | None = None
        self._compensation_record: CompensationRecord | None = None

    @property
    def effect_failed(self) -> bool:
        """Whether a call failed on the server or the network during the run."""
        return self._effect_failed

    @property
    def new_effect_started(self) -> bool:
        """Whether this attempt created or executed an effect."""
        return self._new_effect_started

    @property
    def settled_by_compensation(self) -> bool:
        """Whether a terminal compensation record settled the root."""
        return self._settled_by_compensation

    @property
    def compensation_open(self) -> bool:
        """Whether the run's compensation record is open, so the root cannot settle."""
        return self._compensation_open

    @property
    def compensation_record(self) -> CompensationRecord | None:
        """The most recent compensation record observed by this engine."""
        return self._compensation_record

    async def run_unless_aborted(
        self, fn: Callable[..., Any], args: tuple, kwargs: dict
    ) -> Any:
        """Like `run`, but never lets a function outcome stand after a call failed.

        Raises `AttemptAbortedError` when a call failed on the server or the
        network, even if the function caught the failure and returned.
        """
        try:
            result = await self.run(fn, args, kwargs)
        except _ATTEMPT_ENDING:
            raise
        except Exception as exc:
            if self._effect_failed:
                raise AttemptAbortedError(
                    f"a call failed on the server or the network: {exc}"
                ) from exc
            raise
        if self._effect_failed:
            raise AttemptAbortedError(
                "a call failed on the server or the network and the function returned"
            )
        return result

    async def run(self, fn: Callable[..., Any], args: tuple, kwargs: dict) -> Any:
        """Execute `fn` with the coroutine engine.

        Returns the final value. Raises on error.
        For generator functions: drives the generator with replay.
        For async/sync functions: calls directly (no replay).
        """
        ctx = Context(
            corr_id=self._task_id,
            attempt=0,
            dependencies=self._dependencies,
            retry_attempt=self._retry_attempt,
            retry_attempt_scope=self._retry_attempt_scope,
            cancellation=self._cancellation,
        )

        if inspect.isgeneratorfunction(fn):
            return await self._drive_generator(fn, ctx, args, kwargs)
        else:
            self._new_effect_started = True
            result = fn(ctx, *args, **kwargs)
            if asyncio.iscoroutine(result):
                result = await result
            return result

    async def _drive_generator(
        self,
        fn: Callable[..., Any],
        ctx: Context,
        args: tuple,
        kwargs: dict,
    ) -> Any:
        """Drive a generator coroutine to completion with replay.

        Replays already-settled children instantly; suspends on the first
        unsettled one.
        """
        self._journal = await load_journal(self._network, self._task_id)
        ctx._reset_seq()
        gen = fn(ctx, *args, **kwargs)

        value_to_send: Any = None
        exc_to_throw: BaseException | None = None

        while True:
            # Step the generator
            try:
                if exc_to_throw is not None:
                    effect = gen.throw(exc_to_throw)
                    exc_to_throw = None
                else:
                    effect = gen.send(value_to_send)
                    value_to_send = None
            except StopIteration as stop:
                if not self._effect_failed:
                    self._check_unconsumed(ctx)
                return stop.value
            except (*_ATTEMPT_ENDING, ReplayHalt):
                raise
            except Exception:
                if not self._effect_failed:
                    self._check_unconsumed(ctx)
                raise

            # Dispatch the effect
            try:
                value_to_send = await self._dispatch_effect(effect)
            except (*_ATTEMPT_ENDING, ReplayHalt):
                gen.close()
                raise
            except Exception as e:
                if is_ambiguous_reply(e):
                    gen.close()
                    raise
                if is_infrastructure_error(e):
                    self._effect_failed = True
                exc_to_throw = e

    async def _dispatch_effect(self, effect: Effect) -> Any:
        """Execute one effect, with replay if the child is already settled."""
        self._cancellation.raise_if_canceled(self._task_id)
        try:
            return await self._dispatch_effect_inner(effect)
        except ParentCanceledError as exc:
            self._cancellation.observe(parent_id=exc.parent or None)
            raise

    async def _dispatch_effect_inner(self, effect: Effect) -> Any:
        if isinstance(effect, CompensationEffect):
            self._new_effect_started = True
            return await self._dispatch_compensation(effect)
        if isinstance(effect, SignalBindEffect):
            self._new_effect_started = True
            return await self._dispatch_signal_bind(effect)
        if isinstance(effect, SignalReceiveEffect):
            self._new_effect_started = True
            return await self._dispatch_signal_receive(effect)
        if isinstance(effect, RaceEffect):
            return await self._dispatch_race(effect)
        if isinstance(effect, ExternalWaitEffect):
            return await self._dispatch_external(effect)
        if isinstance(effect, VersionEffect):
            return await self._dispatch_version(effect)

        kind, identity, fn_name = self._describe(effect)
        stored = self._journal.get(effect.child_id)
        if stored is not None:
            self._check_identity(stored, identity)
            self._check_args(stored, effect)

        if self._recorder is not None:
            return self._replay_call(effect, kind, fn_name, stored)
        if isinstance(effect, (DetachedEffect, SleepEffect)):
            if stored is None:
                self._new_effect_started = True
        elif stored is None or not stored.is_settled:
            self._new_effect_started = True
        if self._replay_tracker is not None and stored is not None:
            if isinstance(effect, DetachedEffect) or stored.is_settled:
                self._replay_tracker.replayed_steps += 1
        if isinstance(effect, (NowEffect, RandomEffect, UuidEffect)):
            return await self._dispatch_recorded(effect, stored, identity)
        if isinstance(effect, SleepEffect):
            return await self._dispatch_sleep(effect, stored, identity)
        if isinstance(effect, DetachedEffect):
            return await self._dispatch_detached(effect, stored, identity, fn_name)
        return await self._dispatch_invoke(effect, stored, identity, fn_name)

    def _halt_signal_replay(self, child_id: str, kind: CallKind) -> None:
        if self._recorder is not None:
            raise ReplayHalt(NewEffect(child_id, kind, None))

    async def _dispatch_signal_bind(self, effect: SignalBindEffect) -> Any:
        self._halt_signal_replay(
            f"{self._task_id}/signal.bind/{effect.inbox}/{effect.generation}",
            CallKind.SIGNAL_BIND,
        )
        if self._lease is None:
            raise RuntimeError("ctx.signal_bind requires a worker task context")
        signals = Signals(self._network, self._codec)
        return await signals.bind(
            SignalBindOptions(
                inbox=effect.inbox,
                generation=effect.generation,
                task_id=self._lease.task_id,
            )
        )

    async def _dispatch_signal_receive(self, effect: SignalReceiveEffect) -> Any:
        self._halt_signal_replay(
            f"{self._task_id}/signal.receive/{effect.inbox}/{effect.signal}",
            CallKind.SIGNAL_RECEIVE,
        )
        if self._lease is None:
            raise RuntimeError("ctx.signal_receive requires a worker task context")
        signals = Signals(self._network, self._codec)
        result = await signals.receive(
            SignalReceiveOptions(
                inbox=effect.inbox,
                signal=effect.signal,
                task_id=self._lease.task_id,
                version=self._lease.version,
                generation=effect.generation,
                cursor=effect.cursor,
                wait=effect.wait,
            )
        )
        if result.waiting and result.message is None:
            # signal.receive already suspended the task in the engine. The
            # worker must not send task.suspend for this suspension.
            raise AttemptSuspendedError(
                self._lease.task_id, f"signal:{effect.inbox}/{effect.signal}"
            )
        return result

    def _effect_name_version(
        self, effect: LfiEffect | LfcEffect | DetachedEffect
    ) -> tuple[str, str | None]:
        return _effect_function_ref(effect.fn, effect.version, self._registry)

    def _describe(self, effect: Effect) -> tuple[CallKind, CallIdentity, str | None]:
        if isinstance(effect, SleepEffect):
            return CallKind.SLEEP, CallIdentity.timer(), None
        if isinstance(effect, NowEffect):
            return CallKind.NOW, CallIdentity.function(NOW_FN), NOW_FN
        if isinstance(effect, RandomEffect):
            return CallKind.RANDOM, CallIdentity.function(RANDOM_FN), RANDOM_FN
        if isinstance(effect, UuidEffect):
            return CallKind.UUID, CallIdentity.function(UUID_FN), UUID_FN
        name, version = self._effect_name_version(effect)
        if isinstance(effect, LfcEffect):
            kind = CallKind.RPC
        elif isinstance(effect, DetachedEffect):
            kind = CallKind.DETACHED
        else:
            kind = CallKind.STEP
        fn_ref = name if version is None else f"{name}@{version}"
        return kind, CallIdentity.function(fn_ref), fn_ref

    def _check_identity(self, stored: DurablePromise, found: CallIdentity) -> None:
        self._codec.validate_tags(stored.tags)
        expected = CallIdentity.from_tags(stored.tags)
        expected_ref, expected_explicit = _stored_call_identity(stored)
        found_ref = _call_identity_ref(found)
        if expected is None or expected_ref == found_ref:
            return
        if not expected_explicit and _legacy_identity_matches(expected_ref, found_ref):
            return
        self._mark_replay_diverged()
        raise NondeterminismError(stored.id, expected, found)

    def _mark_replay_diverged(self) -> None:
        if self._replay_tracker is not None:
            self._replay_tracker.matched = False

    def _check_unconsumed(self, ctx: Context) -> None:
        claimed = ctx._seq
        if len(self._journal) <= claimed:
            return
        child_id = f"{self._task_id}/{claimed}"
        stored = self._journal.get(child_id)
        identity = CallIdentity.from_tags(stored.tags) if stored is not None else None
        self._mark_replay_diverged()
        raise NondeterminismError(
            child_id,
            f"{child_id} {identity if identity is not None else 'unknown'}",
            "returned",
            DivergenceKind.UNCONSUMED,
        )

    @staticmethod
    def _effect_args_digest(
        effect: Effect,
        codec: Codec | None = None,
        alias: str | None = None,
    ) -> str | None:
        if isinstance(effect, (LfiEffect, LfcEffect, DetachedEffect)):
            arguments = {"args": list(effect.args), "kwargs": effect.kwargs}
            if codec is None:
                return args_digest(JsonCodec.canonical_bytes(arguments))
            return codec.fingerprint(arguments, alias=alias)
        return None

    def _check_args(self, stored: DurablePromise, effect: Effect) -> None:
        arguments = (
            {"args": list(effect.args), "kwargs": effect.kwargs}
            if isinstance(effect, (LfiEffect, LfcEffect, DetachedEffect))
            else None
        )
        current = self._effect_args_digest(effect, self._codec)
        recorded = stored.tags.get(ARGS_TAG)
        if current is None:
            return
        if getattr(self._codec, "protected", False):
            if not recorded:
                raise UnsupportedEnvelope(
                    "forbidden_clear_metadata",
                    origin=self._codec.origin,
                    field="param",
                    promise_id=stored.id,
                )
            assert arguments is not None
            if self._codec.verify_fingerprint(recorded, arguments):
                return
        elif not recorded or recorded == current:
            return
        elif recorded.startswith("v1."):
            raise UnsupportedEnvelope(
                "protection_not_configured",
                field="param",
                promise_id=stored.id,
            )
        self._mark_replay_diverged()
        raise NondeterminismError(stored.id, recorded, current, DivergenceKind.ARGS)

    def _decode_promise_value(
        self,
        promise: DurablePromise,
        *,
        field: str = "value",
        outcome: str | None = None,
    ) -> Any:
        self._codec.validate_tags(promise.tags)
        return decode_with_context(
            self._codec,
            promise.value if field == "value" else promise.param,
            promise_id=promise.id,
            field=field,
            outcome=outcome,
        )

    def _settled_value(self, promise: DurablePromise) -> Any:
        if promise.is_resolved:
            value = self._decode_promise_value(promise, outcome="resolved")
            if promise.tags.get(TIMER_TAG) == "true" and not is_empty_value(
                promise.value
            ):
                raise ValueError("timer promise resolved with an application value")
            return value
        if is_lifecycle_settlement(promise.state, promise.value):
            raise ValueError("child promise rejected: None")
        protected = getattr(self._codec, "protected", False)
        if protected:
            reason = self._decode_promise_value(promise, outcome="rejected")
            if is_interrupted(promise):
                raise EffectInterruptedError(promise.id)
            raise ValueError(
                f"child promise rejected: {protected_failure_summary(reason)}"
            )
        if is_interrupted(promise):
            raise EffectInterruptedError(promise.id)
        reason = self._decode_promise_value(promise, outcome="rejected")
        raise ValueError(f"child promise rejected: {reason}")

    def _stored_outcome(
        self, promise: DurablePromise, *, decode_value: bool = True
    ) -> StoredOutcome:
        if promise.is_pending:
            return StoredOutcome(OutcomeState.PENDING)
        state = OutcomeState.RESOLVED if promise.is_resolved else OutcomeState.REJECTED
        if not decode_value:
            return StoredOutcome(state)
        if is_lifecycle_settlement(promise.state, promise.value):
            return StoredOutcome(state, None)
        return StoredOutcome(
            state,
            self._decode_promise_value(
                promise,
                outcome="resolved" if promise.is_resolved else "rejected",
            ),
        )

    def _replay_call(
        self,
        effect: Effect,
        kind: CallKind,
        fn_name: str | None,
        stored: DurablePromise | None,
    ) -> Any:
        """Answer a call from the journal without writing, or halt the replay."""
        assert self._recorder is not None
        child_id = effect.child_id
        if stored is None:
            raise ReplayHalt(NewEffect(child_id, kind, fn_name))
        empty_timer = (
            kind is CallKind.SLEEP
            and stored.is_resolved
            and is_empty_value(stored.value)
        )
        self._recorder.record(
            ReplayedCall(
                seq=int(child_id.rsplit("/", 1)[1]),
                child_id=child_id,
                kind=kind,
                fn=fn_name,
                outcome=self._stored_outcome(stored, decode_value=not empty_timer),
            )
        )
        if kind is CallKind.DETACHED:
            return child_id
        if stored.is_pending:
            raise ReplayHalt(Frontier(child_id))
        if kind is CallKind.SLEEP:
            if empty_timer:
                return None
            return self._settled_value(stored)
        return self._settled_value(stored)

    async def _dispatch_version(self, effect: VersionEffect) -> int:
        """Decide a code-change version, persisting the decision unless replaying."""
        try:
            marker = await _promise_get(self._network, effect.marker_id)
        except Exception as e:
            if is_ambiguous_reply(e):
                raise
            raise StoreUnavailableError(f"version marker read failed: {e}") from e
        if marker is not None and marker.is_resolved:
            return int(self._decode_promise_value(marker, outcome="resolved"))

        if marker is not None:
            version = int(self._decode_promise_value(marker, field="param"))
        else:
            version = 0 if effect.position < len(self._journal) else effect.latest
        if self._recorder is not None:
            return version

        try:
            self._new_effect_started = True
            if marker is None:
                await _promise_create(
                    self._network,
                    self._codec,
                    effect.marker_id,
                    version,
                    tags={VERSION_TAG: effect.change_id},
                    never_expires=True,
                )
            await _settle_promise(
                self._network, self._codec, effect.marker_id, "resolved", version
            )
        except Exception as e:
            if isinstance(e, ParentCanceledError):
                raise
            if isinstance(e, ProtectionError):
                raise
            if is_ambiguous_reply(e):
                raise
            raise StoreUnavailableError(f"version marker write failed: {e}") from e
        return version

    async def _dispatch_external(self, effect: ExternalWaitEffect) -> Any:
        """Create or read the external promise, then suspend until it settles."""
        if self._recorder is not None:
            return await self._replay_external(effect)

        wait_id = effect.wait_id
        promise = await _promise_get(self._network, wait_id.value)
        if promise is None:
            create = external_wait_create_data(wait_id, effect.timeout_at)
            self._new_effect_started = True
            self._codec.validate_tags(create.tags)
            env = _make_envelope("promise.create", create.to_dict())
            resp = await self._network.send(env)
            promise = DurablePromise.model_validate(resp.data["promise"])

        if not is_external_wait(promise):
            raise NotExternalError(wait_id.value)
        if promise.is_settled:
            return self._settled_value(promise)

        if self._defer_external_wait:
            task_id = self._lease.task_id if self._lease is not None else self._task_id
            raise AttemptSuspendedError(task_id, wait_id.value)
        await self._suspend_on(wait_id.value)
        return await self._poll_until_settled(wait_id.value)

    async def _replay_external(self, effect: ExternalWaitEffect) -> Any:
        """Answer an external wait read-only, or halt at its frontier."""
        assert self._recorder is not None
        wait_id = effect.wait_id.value
        promise = await _promise_get(self._network, wait_id)
        if promise is None:
            raise ReplayHalt(NewEffect(wait_id, CallKind.EXTERNAL, None))
        if not is_external_wait(promise):
            raise NotExternalError(wait_id)
        self._recorder.record(
            ReplayedCall(
                seq=None,
                child_id=wait_id,
                kind=CallKind.EXTERNAL,
                fn=None,
                outcome=self._stored_outcome(promise),
            )
        )
        if promise.is_pending:
            raise ReplayHalt(Frontier(wait_id))
        return self._settled_value(promise)

    async def _require_settlement_sequence(self) -> None:
        """Fail before a race creates anything when the engine cannot order it."""
        try:
            info = await discover_engine(self._network)
        except EngineIncompatibleError:
            raise
        except EngineDiscoveryError as e:
            raise StoreUnavailableError(f"engine discovery failed: {e}") from e
        if SETTLEMENT_SEQUENCE_CAPABILITY in info.capabilities:
            return
        raise EngineIncompatibleError(
            "race requires engine capability: " + SETTLEMENT_SEQUENCE_CAPABILITY,
            missing_capabilities=frozenset({SETTLEMENT_SEQUENCE_CAPABILITY}),
            engine_info=info,
        )

    def _race_branch_identity(
        self, branch: RaceBranchEffect
    ) -> tuple[CallIdentity, str | None]:
        if isinstance(branch, SleepEffect):
            return CallIdentity.timer(), None
        name, version = self._effect_name_version(branch)
        fn_ref = name if version is None else f"{name}@{version}"
        return CallIdentity.function(fn_ref), fn_ref

    def _race_branch_id(self, branch: RaceBranchEffect) -> str:
        if isinstance(branch, ExternalWaitEffect):
            return branch.wait_id.value
        return branch.child_id

    def _race_branch_descriptor(
        self, branch: RaceBranchEffect, alias: str | None = None
    ) -> dict[str, Any]:
        if isinstance(branch, LfiEffect):
            name, version = self._effect_name_version(branch)
            descriptor = {
                "kind": "lfi",
                "id": branch.child_id,
                "fn": name,
                "args": self._effect_args_digest(branch, self._codec, alias=alias),
            }
            if version is not None:
                descriptor["version"] = version
            return descriptor
        if isinstance(branch, LfcEffect):
            name, version = self._effect_name_version(branch)
            descriptor = {
                "kind": "lfc",
                "id": branch.child_id,
                "fn": name,
                "args": self._effect_args_digest(branch, self._codec, alias=alias),
            }
            if version is not None:
                descriptor["version"] = version
            return descriptor
        if isinstance(branch, SleepEffect):
            return {
                "kind": "sleep",
                "id": branch.child_id,
                "durationMs": max(0, math.ceil(branch.duration * 1000)),
            }
        return {
            "kind": "external",
            "id": branch.wait_id.value,
            "timeoutAt": branch.timeout_at,
        }

    def _race_args_digest(self, effect: RaceEffect, alias: str | None = None) -> str:
        descriptors = [
            self._race_branch_descriptor(branch, alias=alias)
            for branch in effect.branches
        ]
        return self._codec.fingerprint(descriptors)

    def _check_race_choice(self, choice: DurablePromise, effect: RaceEffect) -> None:
        self._check_identity(choice, CallIdentity.function(RACE_FN))
        recorded = choice.tags.get(ARGS_TAG)
        current = self._race_args_digest(effect)
        if getattr(self._codec, "protected", False):
            if not recorded:
                raise UnsupportedEnvelope(
                    "forbidden_clear_metadata",
                    origin=self._codec.origin,
                    field="param",
                    promise_id=choice.id,
                )
            alias = self._codec.fingerprint_alias(recorded)
            descriptors = [
                self._race_branch_descriptor(branch, alias=alias)
                for branch in effect.branches
            ]
            if self._codec.verify_fingerprint(recorded, descriptors):
                return
        elif not recorded or recorded == current:
            return
        elif recorded.startswith("v1."):
            raise UnsupportedEnvelope(
                "protection_not_configured",
                field="param",
                promise_id=choice.id,
            )
        self._mark_replay_diverged()
        raise NondeterminismError(choice.id, recorded, current, DivergenceKind.ARGS)

    async def _read_race_choice(self, effect: RaceEffect) -> DurablePromise | None:
        choice = self._journal.get(effect.choice_id)
        if choice is None:
            choice = await _promise_get(self._network, effect.choice_id)
        if choice is not None:
            self._check_race_choice(choice, effect)
        return choice

    async def _ensure_race_choice(self, effect: RaceEffect) -> DurablePromise:
        choice = await self._read_race_choice(effect)
        if choice is not None:
            return choice
        param = {
            "race": [self._race_branch_descriptor(branch) for branch in effect.branches]
        }
        self._new_effect_started = True
        choice = await _promise_create(
            self._network,
            self._codec,
            effect.choice_id,
            param,
            tags={
                FN_TAG: RACE_FN,
                ARGS_TAG: self._race_args_digest(effect),
                PARENT_TAG: self._task_id,
            },
            never_expires=True,
        )
        self._check_race_choice(choice, effect)
        return choice

    async def _read_race_branch(
        self, branch: RaceBranchEffect
    ) -> DurablePromise | None:
        if isinstance(branch, ExternalWaitEffect):
            promise = await _promise_get(self._network, branch.wait_id.value)
            if promise is not None and not is_external_wait(promise):
                raise NotExternalError(branch.wait_id.value)
            return promise
        stored = self._journal.get(branch.child_id)
        if stored is None:
            stored = await _promise_get(self._network, branch.child_id)
        if stored is not None:
            identity, _ = self._race_branch_identity(branch)
            self._check_identity(stored, identity)
            if isinstance(branch, (LfiEffect, LfcEffect)):
                self._check_args(stored, branch)
        return stored

    async def _ensure_race_branch(
        self,
        branch: RaceBranchEffect,
        *,
        allow_unbounded_external: bool,
    ) -> tuple[DurablePromise, bool]:
        from_journal = (
            not isinstance(branch, ExternalWaitEffect)
            and self._journal.get(branch.child_id) is not None
        )
        stored = await self._read_race_branch(branch)
        if stored is not None:
            if (
                isinstance(branch, ExternalWaitEffect)
                and stored.is_pending
                and not allow_unbounded_external
                and stored.timeout_at >= EXTERNAL_WAIT_TIMEOUT_AT
            ):
                raise RaceBranchTimeoutError(
                    "an external race branch must have a finite timeout_at"
                )
            return stored, from_journal
        if isinstance(branch, ExternalWaitEffect):
            create = external_wait_create_data(branch.wait_id, branch.timeout_at)
            self._new_effect_started = True
            self._codec.validate_tags(create.tags)
            env = _make_envelope("promise.create", create.to_dict())
            resp = await self._network.send(env)
            stored = DurablePromise.model_validate(resp.data["promise"])
            if not is_external_wait(stored):
                raise NotExternalError(branch.wait_id.value)
            return stored, False
        if isinstance(branch, SleepEffect):
            duration_ms = max(0, math.ceil(branch.duration * 1000))
            self._new_effect_started = True
            stored = await _promise_create(
                self._network,
                self._codec,
                branch.child_id,
                {"sleep": branch.duration},
                tags={TIMER_TAG: "true", PARENT_TAG: self._task_id},
                timeout_ms=duration_ms,
            )
            self._check_identity(stored, CallIdentity.timer())
            return stored, False
        identity, fn_name = self._race_branch_identity(branch)
        name, version = self._effect_name_version(branch)
        param = {
            "func": fn_name,
            "args": list(branch.args),
            "kwargs": branch.kwargs,
        }
        tags = {
            FN_TAG: name,
            ARGS_TAG: self._effect_args_digest(branch, self._codec),
            PARENT_TAG: self._task_id,
        }
        if version is not None:
            tags[FUNCTION_VERSION_TAG] = version
        if isinstance(branch, LfcEffect) and self._worker_target is not None:
            tags[TARGET_TAG] = self._worker_target
        self._new_effect_started = True
        stored = await _promise_create(
            self._network,
            self._codec,
            branch.child_id,
            param,
            tags=tags,
        )
        self._check_identity(stored, identity)
        self._check_args(stored, branch)
        return stored, False

    async def _refresh_race_branch(self, branch: RaceBranchEffect) -> DurablePromise:
        promise = await self._read_race_branch(branch)
        if promise is None:
            raise StoreUnavailableError(
                f"race branch promise is missing: {self._race_branch_id(branch)}"
            )
        return promise

    def _select_race_winner(self, branch_promises: list[DurablePromise]) -> int | None:
        best: tuple[int, int] | None = None
        for index, promise in enumerate(branch_promises):
            if not promise.is_settled:
                continue
            if promise.settlement_seq is None:
                raise RaceSettlementOrderError(promise.id)
            key = (promise.settlement_seq, index)
            if best is None or key < best:
                best = key
        return None if best is None else best[1]

    async def _start_race_lfi(
        self,
        branch: LfiEffect,
        stored: DurablePromise,
        from_journal: bool,
        *,
        detach: bool = False,
    ) -> None:
        if not stored.is_pending:
            return
        self._new_effect_started = True
        _, fn_name = self._race_branch_identity(branch)
        if from_journal and fn_name in self._non_idempotent:
            await _settle_promise(
                self._network,
                self._codec,
                branch.child_id,
                "rejected",
                INTERRUPTED,
                headers={ERROR_HEADER: INTERRUPTED},
            )
            return
        fn = branch.fn if callable(branch.fn) else self._registry.get(fn_name or "")
        if fn is None:
            await _settle_promise(
                self._network,
                self._codec,
                branch.child_id,
                "rejected",
                f"function not found in registry: {branch.fn}",
            )
            return
        try:
            await self._execute_local(branch, branch.child_id, detach=detach)
        except _ATTEMPT_ENDING:
            raise
        except RunCanceledError:
            raise
        except Exception as e:
            if is_ambiguous_reply(e) or is_infrastructure_error(e):
                raise

    async def _wait_for_any_race_branch(self, promise_ids: list[str]) -> None:
        delay = 0.1
        while True:
            if self._race_task_errors:
                return
            for promise_id in promise_ids:
                promise = await _promise_get(self._network, promise_id)
                if promise is not None and promise.is_settled:
                    return
            await asyncio.sleep(delay)
            delay = min(delay * 2, 1.0)

    def _decode_race_choice(self, choice: DurablePromise) -> tuple[int, str]:
        try:
            value = self._decode_promise_value(choice, outcome="resolved")
        except ProtectionError:
            raise
        except Exception as e:
            raise StoreUnavailableError(
                f"race choice {choice.id} is unreadable: {e}"
            ) from e
        if not isinstance(value, dict):
            raise StoreUnavailableError(f"race choice {choice.id} has an invalid value")
        index = value.get("index")
        promise_id = value.get("promiseId")
        if (
            isinstance(index, bool)
            or not isinstance(index, int)
            or not isinstance(promise_id, str)
            or not promise_id
        ):
            raise StoreUnavailableError(
                f"race choice {choice.id} has an invalid winner"
            )
        return index, promise_id

    async def _record_race_choice(
        self,
        effect: RaceEffect,
        winner_index: int,
        winner_id: str,
    ) -> DurablePromise:
        choice = await self._ensure_race_choice(effect)
        if choice.is_settled:
            return choice
        self._new_effect_started = True
        retained = await _settle_promise(
            self._network,
            self._codec,
            effect.choice_id,
            "resolved",
            {"index": winner_index, "promiseId": winner_id},
        )
        if retained is not None and retained.is_settled:
            return retained
        settled = await _promise_get(self._network, effect.choice_id)
        if settled is None or not settled.is_settled:
            raise StoreUnavailableError(
                f"race choice {effect.choice_id} was not recorded"
            )
        return settled

    async def _cleanup_losing_timers(
        self, effect: RaceEffect, winner_index: int
    ) -> None:
        for index, branch in enumerate(effect.branches):
            if index == winner_index or not isinstance(branch, SleepEffect):
                continue
            timer = await _promise_get(self._network, branch.child_id)
            if timer is not None and timer.is_pending:
                self._new_effect_started = True
                await _settle_promise(
                    self._network,
                    self._codec,
                    branch.child_id,
                    "resolved",
                    NO_VALUE,
                )

    def _race_branch_value(self, promise: DurablePromise, index: int) -> Any:
        if promise.is_resolved:
            return self._decode_promise_value(promise, outcome="resolved")
        if getattr(self._codec, "protected", False) and is_interrupted(promise):
            self._decode_promise_value(promise, outcome="rejected")
            raise EffectInterruptedError(promise.id)
        if is_interrupted(promise):
            raise EffectInterruptedError(promise.id)
        if promise.settlement_seq is None:
            raise RaceSettlementOrderError(promise.id)
        if is_lifecycle_settlement(promise.state, promise.value):
            reason = None
            summary = None
        else:
            reason = self._decode_promise_value(promise, outcome="rejected")
            summary = (
                protected_failure_summary(reason)
                if getattr(self._codec, "protected", False)
                else None
            )
        raise RaceRejectedError(
            index=index,
            promise_id=promise.id,
            reason=reason,
            state=promise.state,
            settlement_seq=promise.settlement_seq,
            summary=summary,
        )

    def _race_outcome(
        self,
        effect: RaceEffect,
        winner_index: int,
        winner: DurablePromise,
    ) -> RaceResult | TimedWaitResult:
        if winner.settlement_seq is None:
            raise RaceSettlementOrderError(winner.id)
        branch = effect.branches[winner_index]
        branch_value = (
            None
            if isinstance(branch, SleepEffect)
            and winner.is_resolved
            and is_empty_value(winner.value)
            else self._race_branch_value(winner, winner_index)
        )
        if effect.timed_wait:
            if effect.timer_index is not None and winner_index == effect.timer_index:
                return TimedWaitResult(
                    value=None,
                    timed_out=True,
                    index=winner_index,
                    promise_id=winner.id,
                    settlement_seq=winner.settlement_seq,
                    state=winner.state,
                )
            return TimedWaitResult(
                value=branch_value,
                timed_out=False,
                index=winner_index,
                promise_id=winner.id,
                settlement_seq=winner.settlement_seq,
                state=winner.state,
            )
        return RaceResult(
            index=winner_index,
            promise_id=winner.id,
            value=branch_value,
            settlement_seq=winner.settlement_seq,
            state=winner.state,
        )

    async def _finish_recorded_race(
        self, effect: RaceEffect, choice: DurablePromise
    ) -> RaceResult | TimedWaitResult:
        winner_index, winner_id = self._decode_race_choice(choice)
        if winner_index < 0 or winner_index >= len(effect.branches):
            self._mark_replay_diverged()
            raise NondeterminismError(
                choice.id,
                f"a branch index below {len(effect.branches)}",
                str(winner_index),
                DivergenceKind.CHOICE,
            )
        branch_promises = [
            await self._refresh_race_branch(branch) for branch in effect.branches
        ]
        winner = branch_promises[winner_index]
        if winner.id != winner_id:
            self._mark_replay_diverged()
            raise NondeterminismError(
                choice.id,
                f"{winner_id} at index {winner_index}",
                winner.id,
                DivergenceKind.CHOICE,
            )
        if not winner.is_settled:
            self._mark_replay_diverged()
            raise NondeterminismError(
                choice.id,
                f"{winner_id} to be settled",
                f"{winner.id} is {winner.state}",
                DivergenceKind.CHOICE,
            )
        await self._cleanup_losing_timers(effect, winner_index)
        return self._race_outcome(effect, winner_index, winner)

    async def _dispatch_race(self, effect: RaceEffect) -> RaceResult | TimedWaitResult:
        if self._recorder is not None:
            return await self._replay_race(effect)

        await self._require_settlement_sequence()

        choice = await self._read_race_choice(effect)
        if choice is not None and choice.is_settled:
            return await self._finish_recorded_race(effect, choice)

        branch_promises: list[DurablePromise] = []
        from_journal: list[bool] = []
        for branch in effect.branches:
            stored, was_in_journal = await self._ensure_race_branch(
                branch,
                allow_unbounded_external=effect.allow_unbounded_external,
            )
            branch_promises.append(stored)
            from_journal.append(was_in_journal)

        for branch, stored, was_in_journal in zip(
            effect.branches, branch_promises, from_journal
        ):
            if isinstance(branch, LfiEffect) and stored.is_pending:
                task = asyncio.create_task(
                    self._run_race_lfi_branch(branch, stored, was_in_journal)
                )
                self._race_tasks.add(task)
                task.add_done_callback(self._race_tasks.discard)

        await self._ensure_race_choice(effect)

        while True:
            if self._race_task_errors:
                raise self._race_task_errors.pop(0)
            branch_promises = [
                await self._refresh_race_branch(branch) for branch in effect.branches
            ]
            winner_index = self._select_race_winner(branch_promises)
            if winner_index is not None:
                recorded = await self._record_race_choice(
                    effect,
                    winner_index,
                    branch_promises[winner_index].id,
                )
                return await self._finish_recorded_race(effect, recorded)

            pending = [p for p in branch_promises if p.is_pending]
            if not pending:
                raise StoreUnavailableError("race has no pending branch")

            internal = [
                promise for promise in pending if not _is_suspendable_promise(promise)
            ]
            if self._lease is None or internal:
                await self._wait_for_any_race_branch(
                    [promise.id for promise in pending]
                )
            else:
                should_resume = await self._suspend_on_many(
                    [promise.id for promise in pending]
                )
                if not should_resume:
                    raise AttemptSuspendedError(self._lease.task_id, pending[0].id)

            await asyncio.sleep(0)
            if self._race_task_errors:
                raise self._race_task_errors.pop(0)
            choice = await self._read_race_choice(effect)
            if choice is not None and choice.is_settled:
                return await self._finish_recorded_race(effect, choice)

    async def _replay_race(self, effect: RaceEffect) -> RaceResult | TimedWaitResult:
        assert self._recorder is not None
        choice = await self._read_race_choice(effect)
        if choice is not None:
            self._recorder.record(
                ReplayedCall(
                    seq=self._race_seq(effect.choice_id),
                    child_id=effect.choice_id,
                    kind=CallKind.RACE,
                    fn=RACE_FN,
                    outcome=self._stored_outcome(choice),
                )
            )

        branch_promises: list[DurablePromise] = []
        for branch in effect.branches:
            promise = await self._read_race_branch(branch)
            kind, fn_name = self._race_replay_kind(branch)
            if promise is None:
                raise ReplayHalt(NewEffect(self._race_branch_id(branch), kind, fn_name))
            self._recorder.record(
                ReplayedCall(
                    seq=(
                        None
                        if isinstance(branch, ExternalWaitEffect)
                        else self._race_seq(branch.child_id)
                    ),
                    child_id=self._race_branch_id(branch),
                    kind=kind,
                    fn=fn_name,
                    outcome=self._stored_outcome(
                        promise,
                        decode_value=not isinstance(branch, SleepEffect),
                    ),
                )
            )
            branch_promises.append(promise)

        if choice is None:
            raise ReplayHalt(NewEffect(effect.choice_id, CallKind.RACE, RACE_FN))
        if choice.is_pending:
            raise ReplayHalt(Frontier(effect.choice_id))

        try:
            winner_index, winner_id = self._decode_race_choice(choice)
        except StoreUnavailableError as e:
            raise ReplayHalt(Corrupt(str(e))) from e
        if (
            winner_index < 0
            or winner_index >= len(effect.branches)
            or branch_promises[winner_index].id != winner_id
        ):
            raise ReplayHalt(Corrupt("race choice names an unknown branch"))
        winner = branch_promises[winner_index]
        if winner.is_pending:
            raise ReplayHalt(Frontier(winner.id))
        return self._race_outcome(effect, winner_index, winner)

    async def _run_race_lfi_branch(
        self,
        branch: LfiEffect,
        stored: DurablePromise,
        from_journal: bool,
    ) -> None:
        try:
            await self._start_race_lfi(branch, stored, from_journal, detach=True)
        except asyncio.CancelledError:
            raise
        except Exception as e:
            self._race_task_errors.append(e)

    def _race_replay_kind(
        self, branch: RaceBranchEffect
    ) -> tuple[CallKind, str | None]:
        if isinstance(branch, LfiEffect):
            return CallKind.STEP, self._race_branch_identity(branch)[1]
        if isinstance(branch, LfcEffect):
            return CallKind.RPC, self._race_branch_identity(branch)[1]
        if isinstance(branch, SleepEffect):
            return CallKind.SLEEP, None
        return CallKind.EXTERNAL, None

    @staticmethod
    def _race_seq(child_id: str) -> int:
        return int(child_id.rsplit("/", 1)[1])

    async def _dispatch_invoke(
        self,
        effect: LfiEffect | LfcEffect,
        stored: DurablePromise | None,
        identity: CallIdentity,
        fn_name: str | None,
    ) -> Any:
        """Handle LFI / LFC effects with deterministic replay."""
        child_id = effect.child_id
        from_journal = stored is not None

        if stored is None:
            name, version = self._effect_name_version(effect)
            fn_ref = name if version is None else f"{name}@{version}"
            param = {"func": fn_ref, "args": list(effect.args), "kwargs": effect.kwargs}
            # For LFC children, set workflow:target so the network creates a task
            # and dispatches an execute message. LFI runs inline so target is
            # irrelevant.
            tags = {
                FN_TAG: name,
                ARGS_TAG: self._effect_args_digest(effect, self._codec),
                PARENT_TAG: self._task_id,
            }
            if version is not None:
                tags[FUNCTION_VERSION_TAG] = version
            if isinstance(effect, LfcEffect) and self._worker_target is not None:
                tags[TARGET_TAG] = self._worker_target
            stored = await _promise_create(
                self._network, self._codec, child_id, param, tags=tags
            )
            self._check_identity(stored, identity)
            self._check_args(stored, effect)

        if stored.is_settled:
            return self._settled_value(stored)

        if isinstance(effect, LfiEffect):
            if from_journal and fn_name in self._non_idempotent:
                await _settle_promise(
                    self._network,
                    self._codec,
                    child_id,
                    "rejected",
                    INTERRUPTED,
                    headers={ERROR_HEADER: INTERRUPTED},
                )
                raise EffectInterruptedError(child_id)
            return await self._execute_local(effect, child_id)

        # Remote: suspend parent and let server dispatch to a worker
        await self._suspend_on(child_id)
        return await self._poll_until_settled(child_id)

    async def _execute_local(
        self, effect: LfiEffect, child_id: str, *, detach: bool = False
    ) -> Any:
        """Run child function inline and settle the child promise.

        ``detach`` runs the child without the parent's task lease so it can
        settle independently while a race waits on sibling branches.
        """
        if callable(effect.fn):
            fn = effect.fn
        else:
            name, version = self._effect_name_version(effect)
            fn_ref = name if version is None else f"{name}@{version}"
            fn = self._registry.get(fn_ref)
        if fn is None:
            raise ValueError(f"function not found in registry: {effect.fn}")

        child_engine = CoroutineEngine(
            network=self._network,
            codec=self._codec,
            registry=self._registry,
            task_id=child_id,
            pid=self._pid,
            dependencies=self._dependencies,
            worker_target=self._worker_target,
            non_idempotent=self._non_idempotent,
            lease=None if detach else self._lease,
            retry_attempt=self._retry_attempt,
            retry_attempt_scope=self._retry_attempt_scope,
            replay_tracker=self._replay_tracker,
            cancellation=self._cancellation,
        )
        args, kwargs = _logical_child_arguments(self._codec, effect.args, effect.kwargs)
        try:
            result = await child_engine.run_unless_aborted(fn, args, kwargs)
            self._cancellation.raise_if_canceled(child_id)
            retained = await _settle_promise(
                self._network, self._codec, child_id, "resolved", result
            )
            if (
                getattr(self._codec, "protected", False)
                and retained is not None
                and retained.is_settled
            ):
                return self._settled_value(retained)
            return result
        except _ATTEMPT_ENDING:
            raise
        except RunCanceledError:
            raise
        except Exception as e:
            if is_ambiguous_reply(e):
                raise
            if self._cancellation.canceled:
                raise
            await _settle_promise(self._network, self._codec, child_id, "rejected", e)
            raise

    async def _dispatch_recorded(
        self,
        effect: NowEffect | RandomEffect | UuidEffect,
        stored: DurablePromise | None,
        identity: CallIdentity,
    ) -> int | float | str:
        """Record a now/random/UUID value as an inline child, or return the stored one."""
        child_id = effect.child_id
        if isinstance(effect, NowEffect):
            fn_name = NOW_FN
        elif isinstance(effect, RandomEffect):
            fn_name = RANDOM_FN
        else:
            fn_name = UUID_FN
        if stored is None:
            stored = await _promise_create(
                self._network,
                self._codec,
                child_id,
                NO_VALUE,
                tags={FN_TAG: fn_name, PARENT_TAG: self._task_id},
            )
            self._check_identity(stored, identity)
        if stored.is_settled:
            return self._settled_value(stored)
        if isinstance(effect, NowEffect):
            value = network_now_ms(self._network)
        elif isinstance(effect, RandomEffect):
            value = random.random()
        else:
            value = str(uuid.uuid4())
        retained = await _settle_promise(
            self._network, self._codec, child_id, "resolved", value
        )
        # Another attempt may have recorded first. The journal's value is the one
        # every replay will see, so it wins over the one generated here.
        if retained is not None and retained.is_settled:
            return self._settled_value(retained)
        return value

    async def _dispatch_sleep(
        self,
        effect: SleepEffect,
        stored: DurablePromise | None,
        identity: CallIdentity,
    ) -> None:
        """Wait on the durable timer promise for this sleep."""
        child_id = effect.child_id

        if stored is None:
            duration_ms = max(0, math.ceil(effect.duration * 1000))
            stored = await _promise_create(
                self._network,
                self._codec,
                child_id,
                {"sleep": effect.duration},
                tags={TIMER_TAG: "true", PARENT_TAG: self._task_id},
                timeout_ms=duration_ms,
            )
            self._check_identity(stored, identity)

        settled = await self._wait_for_settlement(child_id)
        if settled.is_resolved and is_empty_value(settled.value):
            return
        self._settled_value(settled)

    async def _dispatch_detached(
        self,
        effect: DetachedEffect,
        stored: DurablePromise | None,
        identity: CallIdentity,
        fn_name: str | None,
    ) -> str:
        """Handle detached fire-and-forget invocation."""
        child_id = effect.child_id

        if stored is not None:
            return child_id  # already created

        name, version = self._effect_name_version(effect)
        fn_ref = name if version is None else f"{name}@{version}"
        param = {"func": fn_ref, "args": list(effect.args), "kwargs": effect.kwargs}
        tags = {
            FN_TAG: name,
            ARGS_TAG: self._effect_args_digest(effect, self._codec),
            SCOPE_TAG: GLOBAL_SCOPE,
        }
        if version is not None:
            tags[FUNCTION_VERSION_TAG] = version
        created = await _promise_create(
            self._network,
            self._codec,
            child_id,
            param,
            tags=tags,
        )
        self._check_identity(created, identity)
        self._check_args(created, effect)

        # Fire and forget - schedule as background task
        fn = effect.fn if callable(effect.fn) else self._registry.get(fn_ref)
        if fn is not None:
            child_engine = CoroutineEngine(
                network=self._network,
                codec=self._codec,
                registry=self._registry,
                task_id=child_id,
                pid=self._pid,
                dependencies=self._dependencies,
                worker_target=self._worker_target,
                non_idempotent=self._non_idempotent,
            )
            args, kwargs = _logical_child_arguments(
                self._codec, effect.args, effect.kwargs
            )
            asyncio.create_task(
                _run_detached(
                    child_engine, fn, args, kwargs, child_id, self._network, self._codec
                )
            )
        return child_id

    # ------------------------------------------------------------------
    # Compensation
    # ------------------------------------------------------------------

    async def _resolve_compensation_lease(self) -> TaskLease:
        if self._lease is not None:
            return self._lease
        if self._compensation_lease is not None:
            return self._compensation_lease
        supports = getattr(self._network, "supports", None)
        if not callable(supports) or not supports(COMPENSATION_CAPABILITY):
            raise EngineIncompatibleError(
                "compensation requires a worker task lease",
                missing_capabilities=frozenset({COMPENSATION_CAPABILITY}),
            )
        task: dict[str, Any] | None = None
        try:
            response = await self._network.send(
                _make_envelope("task.get", {"id": self._task_id})
            )
            task = response.data.get("task")
        except ServerError as exc:
            if exc.status != 404:
                raise
        if (
            isinstance(task, dict)
            and task.get("state") == "acquired"
            and task.get("pid") == self._pid
        ):
            self._compensation_lease = TaskLease(
                self._task_id, int(task.get("version", 0))
            )
            return self._compensation_lease
        version = int(task.get("version", 0)) if isinstance(task, dict) else 0
        response = await self._network.send(
            _make_envelope(
                "task.acquire",
                {
                    "id": self._task_id,
                    "version": version,
                    "pid": self._pid,
                    "ttl": 30_000,
                },
            )
        )
        acquired = response.data.get("task") or {}
        self._compensation_lease = TaskLease(
            self._task_id, int(acquired.get("version", 0))
        )
        return self._compensation_lease

    async def _stored_compensation_original_failure(
        self, run_id: str
    ) -> CompensationFailureInput | None:
        try:
            current = await Compensations(self._network, self._codec).get(run_id)
        except CompensationNotFoundError:
            return None
        original = current.record.original_failure
        return CompensationFailureInput(
            childId=original.child_id,
            value=original.value,
        )

    async def _resolve_compensation_original_failure(
        self,
        effect: CompensationEffect,
        *,
        lease: TaskLease | None = None,
    ) -> CompensationFailureInput:
        # begin runs once per acquired task lease, and a suspend/resume inside
        # one dispatch reuses the record rather than calling begin again. A
        # lease version above one therefore means an earlier attempt may have
        # declared the plan. Reuse its Value: sealing again would use a fresh
        # nonce and change the compensation intent.
        attempt_version = (
            lease.version
            if lease is not None
            else self._lease.version
            if self._lease is not None
            else None
        )
        if (
            getattr(self._codec, "protected", False)
            and attempt_version is not None
            and attempt_version > 1
        ):
            stored = await self._stored_compensation_original_failure(effect.run_id)
            if stored is not None:
                return stored
        if effect.original_failure is not None:
            if isinstance(effect.original_failure, CompensationFailureInput):
                return effect.original_failure
            return CompensationFailureInput.model_validate(effect.original_failure)
        child_id = effect.failure_child_id
        if child_id is not None:
            child = await _promise_get(self._network, child_id)
            if child is not None and child.is_rejected:
                if not getattr(self._codec, "protected", False):
                    return CompensationFailureInput(childId=child_id, value=child.value)
                if not is_lifecycle_settlement(child.state, child.value):
                    decoded = self._codec.decode(
                        child.value,
                        promise_id=child_id,
                        field="value",
                        outcome="rejected",
                    )
                    return CompensationFailureInput(
                        childId=child_id,
                        value=failure_with_context(
                            self._codec,
                            decoded,
                            error_kind=(child.value.headers or {}).get(
                                ERROR_HEADER, "application"
                            ),
                            promise_id=effect.run_id,
                            field="value",
                        ),
                    )
        failure = effect.failure
        if getattr(self._codec, "protected", False):
            if isinstance(failure, dict) and set(failure).issubset({"data", "headers"}):
                raise UnsupportedEnvelope(
                    "invalid_value",
                    origin=getattr(self._codec, "origin", None),
                    field="value",
                    promise_id=effect.run_id,
                )
            value = failure_with_context(
                self._codec,
                failure,
                error_kind="application",
                promise_id=effect.run_id,
                field="value",
            )
        elif isinstance(failure, BaseException):
            value = self._codec.encode(str(failure))
        else:
            value = self._codec.encode(failure)
        return CompensationFailureInput(childId=child_id, value=value)

    @staticmethod
    def _compensation_batches(
        actions: list[Any],
    ) -> list[list[Any]]:
        ordered = sorted(
            actions,
            key=lambda action: (action.order, action.declaration_index),
        )
        batches: list[list[Any]] = []
        consumed: set[str] = set()
        for action in ordered:
            if action.action_id in consumed:
                continue
            if action.group is not None:
                group = [
                    candidate
                    for candidate in ordered
                    if candidate.group == action.group
                ]
                for member in group:
                    consumed.add(member.action_id)
                batches.append(group)
                continue
            consumed.add(action.action_id)
            batches.append([action])
        return batches

    @staticmethod
    def _compensation_action_can_execute(action: Any) -> bool:
        if action.outcome is not None:
            return False
        return action.state in ("not_started", "in_progress")

    @staticmethod
    def _proposed_compensation_intent(
        effect: CompensationEffect,
    ) -> tuple[tuple[Any, ...], ...]:
        actions = effect.actions
        return tuple(
            (
                action.action_id,
                action.target_child_id,
                compensation_child_id(effect.run_id, action.action_id),
                index,
                action.order if action.order is not None else len(actions) - index - 1,
                action.group or "",
            )
            for index, action in enumerate(actions)
        )

    @staticmethod
    def _stored_compensation_intent(
        record: CompensationRecord,
    ) -> tuple[tuple[Any, ...], ...]:
        return tuple(
            (
                action.action_id,
                action.target_child_id,
                action.compensation_child_id,
                action.declaration_index,
                action.order,
                action.group or "",
            )
            for action in record.actions
        )

    @staticmethod
    def _compensation_evidence(
        definition: ResolvedCompensationAction,
        outcome: str,
        value: Any = None,
        error: BaseException | None = None,
    ) -> str | None:
        evidence = definition.evidence
        if callable(evidence):
            observed = evidence(
                CompensationActionObservation(
                    outcome=outcome,  # type: ignore[arg-type]
                    value=value,
                    error=error,
                )
            )
            if observed is not None:
                return observed
        elif evidence is not None:
            return evidence
        if outcome != "completed" and error is not None:
            return str(error)
        return None

    async def _settle_compensation_child(
        self, child_id: str, state: str, value: Any
    ) -> DurablePromise:
        settle = PromiseSettleData(id=child_id, state=state, value=value)
        env = _make_envelope("promise.settle", settle.to_dict())
        response = await self._network.send(env)
        return DurablePromise.model_validate(response.data["promise"])

    async def _ensure_compensation_child(
        self,
        action: Any,
        definition: ResolvedCompensationAction,
        effect: CompensationEffect,
    ) -> tuple[DurablePromise, bool]:
        fn_name = (
            definition.fn_name
            or getattr(definition.run, "__name__", "")
            or definition.action_key
        )
        args = tuple(definition.args)
        kwargs = dict(definition.kwargs)
        arguments = {"args": list(args), "kwargs": kwargs}
        current_arguments = self._codec.fingerprint(arguments)
        child_id = action.compensation_child_id
        existing = await _promise_get(self._network, child_id)
        if existing is not None:
            recorded_fn = existing.tags.get(FN_TAG)
            if recorded_fn is not None and recorded_fn != fn_name:
                raise NondeterminismError(
                    child_id, recorded_fn, fn_name, DivergenceKind.IDENTITY
                )
            self._check_compensation_child_arguments(
                child_id, existing, arguments, current_arguments
            )
            return existing, True
        tags = {
            FN_TAG: fn_name,
            ARGS_TAG: current_arguments,
            PARENT_TAG: effect.run_id,
            SCOPE_TAG: "local",
            "workflow:branch": effect.run_id,
            "workflow:invoke": fn_name,
            "workflow:compensation": "true",
            "workflow:compensation-action": action.action_id,
        }
        param = {"func": fn_name, "args": list(args), "kwargs": kwargs}
        timeout_ms = None
        if effect.parent_timeout > 0:
            timeout_ms = max(0, effect.parent_timeout - network_now_ms(self._network))
        created = await _promise_create(
            self._network,
            self._codec,
            child_id,
            param,
            tags=tags,
            timeout_ms=timeout_ms,
        )
        self._check_compensation_child_arguments(
            child_id, created, arguments, current_arguments
        )
        return created, False

    def _check_compensation_child_arguments(
        self,
        child_id: str,
        child: DurablePromise,
        arguments: dict[str, Any],
        current: str,
    ) -> None:
        recorded = child.tags.get(ARGS_TAG)
        if not recorded:
            return
        if getattr(self._codec, "protected", False):
            if self._codec.verify_fingerprint(recorded, arguments):
                return
        elif recorded == current:
            return
        elif recorded.startswith("v1."):
            raise UnsupportedEnvelope(
                "protection_not_configured",
                field="param",
                promise_id=child_id,
            )
        self._mark_replay_diverged()
        raise NondeterminismError(child_id, recorded, current, DivergenceKind.ARGS)

    def _settled_compensation_outcome(
        self,
        child: DurablePromise,
        action: Any,
        definition: ResolvedCompensationAction,
    ) -> dict[str, Any]:
        protected = getattr(self._codec, "protected", False)
        unknown = False
        marker_evidence: str | None = None
        observed_value: Any = None
        if child.is_resolved:
            observed_value = self._decode_promise_value(child, outcome="resolved")
        elif protected:
            if not is_empty_value(child.value) and not is_lifecycle_settlement(
                child.state, child.value
            ):
                self._codec.validate_tags(child.tags)
                decoded = self._decode_promise_value(child, outcome="rejected")
                marker = compensation_unknown_from_failure(decoded)
                unknown = marker.unknown
                if marker.unknown:
                    marker_evidence = marker.evidence
        else:
            unknown = is_interrupted(child) or is_compensation_unknown_value(
                child.value
            )
            marker_evidence = compensation_unknown_evidence(child.value)
        outcome = (
            "completed" if child.is_resolved else "unknown" if unknown else "failed"
        )
        evidence = (
            marker_evidence
            if outcome == "unknown"
            else self._compensation_evidence(
                definition,
                outcome,
                value=observed_value,
            )
        )
        return {
            "type": "outcome",
            "action_id": action.action_id,
            "outcome": outcome,
            "child_id": child.id,
            "value": child.value,
            "evidence": evidence,
            "allowed_resolutions": definition.allowed_resolutions,
        }

    async def _run_compensation_child(
        self,
        definition: ResolvedCompensationAction,
        child_id: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
    ) -> Any:
        child_engine = CoroutineEngine(
            network=self._network,
            codec=self._codec,
            registry=self._registry,
            task_id=child_id,
            pid=self._pid,
            dependencies=self._dependencies,
            worker_target=self._worker_target,
            non_idempotent=self._non_idempotent,
            lease=self._lease,
            retry_attempt=self._retry_attempt,
            retry_attempt_scope=self._retry_attempt_scope,
            replay_tracker=self._replay_tracker,
            cancellation=self._cancellation,
            defer_external_wait=True,
        )
        return await child_engine.run_unless_aborted(definition.run, args, kwargs)

    def _compensation_action_idempotent(
        self,
        definition: ResolvedCompensationAction,
        fn_name: str,
    ) -> bool:
        if definition.idempotent is not None:
            return definition.idempotent
        if definition.fn_name is not None:
            return fn_name not in self._non_idempotent
        if fn_name in self._non_idempotent:
            return False
        registered = [ref for ref, fn in self._registry.items() if fn is definition.run]
        return not any(ref in self._non_idempotent for ref in registered)

    async def _execute_compensation_action(
        self,
        action: Any,
        definition: ResolvedCompensationAction,
        effect: CompensationEffect,
    ) -> dict[str, Any]:
        child, existed = await self._ensure_compensation_child(
            action, definition, effect
        )
        if not child.is_pending:
            return self._settled_compensation_outcome(child, action, definition)

        fn_name = (
            definition.fn_name
            or getattr(definition.run, "__name__", "")
            or definition.action_key
        )
        idempotent = self._compensation_action_idempotent(definition, fn_name)
        resumed_external_wait = (
            action.state == "in_progress" and action.external_wait_id is not None
        )
        if existed and not idempotent and not resumed_external_wait:
            interrupted = interrupted_value(self._codec, child.id)
            settled = await self._settle_compensation_child(
                child.id, "rejected", interrupted
            )
            return self._settled_compensation_outcome(settled, action, definition)

        retry = definition.retry
        if retry is None:
            from durable_nats_sdk.retry import NeverRetry

            retry = NeverRetry()
        invocation_args = tuple(definition.args)
        invocation_kwargs = dict(definition.kwargs)
        if getattr(self._codec, "protected", False):
            self._codec.validate_tags(child.tags)
            decoded_param = self._codec.decode(
                child.param,
                promise_id=child.id,
                field="param",
            )
            if not isinstance(decoded_param, dict):
                raise UnsupportedEnvelope(
                    "invalid_value",
                    origin=getattr(self._codec, "origin", None),
                    field="param",
                    promise_id=child.id,
                )
            raw_args = decoded_param.get("args")
            raw_kwargs = decoded_param.get("kwargs")
            if not isinstance(raw_args, list) or not isinstance(raw_kwargs, dict):
                raise UnsupportedEnvelope(
                    "invalid_value",
                    origin=getattr(self._codec, "origin", None),
                    field="param",
                    promise_id=child.id,
                )
            invocation_args = tuple(raw_args)
            invocation_kwargs = dict(raw_kwargs)
        attempt = 0
        while True:
            try:
                value = await self._run_compensation_child(
                    definition,
                    child.id,
                    invocation_args,
                    invocation_kwargs,
                )
                encoded = encode_with_context(
                    self._codec,
                    value,
                    promise_id=child.id,
                    field="value",
                    outcome="resolved",
                )
                settled = await self._settle_compensation_child(
                    child.id, "resolved", encoded
                )
            except AttemptSuspendedError as exc:
                return {
                    "type": "suspended",
                    "action_id": action.action_id,
                    "awaiting": [exc.awaited_id],
                }
            except CompensationActionUnknownError as exc:
                evidence = exc.evidence
                if evidence is None and isinstance(definition.evidence, str):
                    evidence = definition.evidence
                if getattr(self._codec, "protected", False):
                    value = failure_with_context(
                        self._codec,
                        compensation_unknown_failure(str(exc), evidence),
                        error_kind="application",
                        promise_id=child.id,
                        field="value",
                    )
                else:
                    value = compensation_unknown_value(evidence)
                settled = await self._settle_compensation_child(
                    child.id, "rejected", value
                )
                return self._settled_compensation_outcome(settled, action, definition)
            except _ATTEMPT_ENDING:
                raise
            except Exception as exc:
                if (
                    is_ambiguous_reply(exc)
                    or is_infrastructure_error(exc)
                    or isinstance(
                        exc,
                        (
                            ProtectionError,
                            NondeterminismError,
                            RunCanceledError,
                            EffectInterruptedError,
                            SuspendRefusedError,
                            StoreUnavailableError,
                        ),
                    )
                ):
                    raise
                attempt += 1
                delay = retry.next(attempt)
                if delay is None:
                    value = failure_with_context(
                        self._codec,
                        exc,
                        error_kind="application",
                        promise_id=child.id,
                        field="value",
                    )
                    settled = await self._settle_compensation_child(
                        child.id, "rejected", value
                    )
                    return self._settled_compensation_outcome(
                        settled, action, definition
                    )
                if delay > 0:
                    await asyncio.sleep(delay)
            else:
                return self._settled_compensation_outcome(settled, action, definition)

    async def _dispatch_compensation(self, effect: CompensationEffect) -> Any:
        await require_compensation_capability(self._network)
        namespace = Compensations(self._network, self._codec)
        if self._recorder is not None:
            try:
                result = await namespace.get(effect.run_id)
            except Exception as exc:
                from durable_nats_sdk.errors import CompensationNotFoundError

                if isinstance(exc, CompensationNotFoundError):
                    raise ReplayHalt(
                        NewEffect(
                            f"{effect.run_id}/compensation",
                            CallKind.COMPENSATION,
                            None,
                        )
                    ) from None
                raise
            if getattr(self._codec, "protected", False):
                original = result.record.original_failure
                self._codec.decode(
                    original.value,
                    promise_id=effect.run_id,
                    field="value",
                    outcome="rejected",
                )
                for action in result.record.actions:
                    child = await _promise_get(
                        self._network, action.compensation_child_id
                    )
                    if child is None or child.is_pending:
                        continue
                    if is_lifecycle_settlement(child.state, child.value):
                        continue
                    self._codec.validate_tags(child.tags)
                    self._codec.decode(
                        child.value,
                        promise_id=child.id,
                        field="value",
                        outcome="resolved" if child.is_resolved else "rejected",
                    )
            self._compensation_record = result.record
            proposed = self._proposed_compensation_intent(effect)
            stored = self._stored_compensation_intent(result.record)
            if proposed != stored:
                self._mark_replay_diverged()
                raise NondeterminismError(
                    effect.run_id,
                    repr(stored),
                    repr(proposed),
                    DivergenceKind.IDENTITY,
                )
            return compensation_run_result(result)

        lease = await self._resolve_compensation_lease()
        original_failure = await self._resolve_compensation_original_failure(
            effect, lease=lease
        )
        begun = await namespace.begin(
            effect.run_id,
            pid=self._pid,
            version=lease.version,
            original_failure=original_failure,
            actions=[
                {
                    "actionId": action.action_id,
                    "targetChildId": action.target_child_id,
                    **({"order": action.order} if action.order is not None else {}),
                    **({"group": action.group} if action.group is not None else {}),
                }
                for action in effect.actions
            ],
        )
        record = begun.record
        promise = begun.promise
        self._compensation_record = record
        if effect.parent_timeout <= 0 < promise.timeout_at:
            effect = replace(effect, parent_timeout=promise.timeout_at)
        definitions = {action.action_id: action for action in effect.actions}

        if record.outcome is not None or record.phase == "interrupted":
            self._settled_by_compensation = True
            return compensation_run_result(begun)

        while True:
            restart = False
            for batch in self._compensation_batches(record.actions):
                if record.outcome is not None:
                    break
                if (
                    record.intervention is not None
                    and record.intervention.status == "open"
                ):
                    break
                executable = [
                    action
                    for action in batch
                    if self._compensation_action_can_execute(action)
                ]
                if not executable:
                    continue
                for action in executable:
                    if action.state != "not_started":
                        continue
                    started = await namespace.report_action(
                        effect.run_id,
                        pid=self._pid,
                        version=lease.version,
                        action_id=action.action_id,
                    )
                    record = started.record
                    promise = started.promise
                    self._compensation_record = record

                execution_tasks = [
                    asyncio.ensure_future(
                        self._execute_compensation_action(
                            action,
                            definitions[action.action_id],
                            effect,
                        )
                    )
                    for action in executable
                ]
                try:
                    executions = await asyncio.gather(*execution_tasks)
                except BaseException:
                    for task in execution_tasks:
                        if not task.done():
                            task.cancel()
                    await asyncio.gather(*execution_tasks, return_exceptions=True)
                    raise
                suspended = [
                    execution
                    for execution in executions
                    if execution["type"] == "suspended"
                ]
                outcomes = [
                    execution
                    for execution in executions
                    if execution["type"] == "outcome"
                ]
                for suspension in suspended:
                    waiting = await namespace.report_action(
                        effect.run_id,
                        pid=self._pid,
                        version=lease.version,
                        action_id=suspension["action_id"],
                        external_wait_id=(
                            suspension["awaiting"][0]
                            if suspension["awaiting"]
                            else None
                        ),
                        wait_reason="compensation action suspended",
                    )
                    record = waiting.record
                    promise = waiting.promise
                    self._compensation_record = record
                ordered = [
                    *[e for e in outcomes if e["outcome"] == "completed"],
                    *[e for e in outcomes if e["outcome"] == "unknown"],
                    *[e for e in outcomes if e["outcome"] == "failed"],
                ]
                for outcome in ordered:
                    report: dict[str, Any] = {
                        "outcome": outcome["outcome"],
                    }
                    if outcome.get("evidence") is not None:
                        report["evidence"] = outcome["evidence"]
                    if outcome["outcome"] != "completed":
                        report["failure"] = {
                            "childId": outcome["child_id"],
                            "value": outcome["value"],
                        }
                    if outcome.get("allowed_resolutions") is not None:
                        report["allowed_resolutions"] = list(
                            outcome["allowed_resolutions"]
                        )
                    reported = await namespace.report_action(
                        effect.run_id,
                        pid=self._pid,
                        version=lease.version,
                        action_id=outcome["action_id"],
                        outcome=report["outcome"],
                        evidence=report.get("evidence"),
                        failure=report.get("failure"),
                        allowed_resolutions=report.get("allowed_resolutions"),
                    )
                    record = reported.record
                    promise = reported.promise
                    self._compensation_record = record

                if record.outcome is not None or record.phase == "interrupted":
                    break
                if (
                    record.intervention is not None
                    and record.intervention.status == "open"
                ):
                    break
                if suspended:
                    awaited_ids = list(
                        dict.fromkeys(
                            item
                            for execution in suspended
                            for item in execution["awaiting"]
                            if item
                        )
                    )
                    if awaited_ids and self._lease is not None:
                        should_resume = await self._suspend_on_many(awaited_ids)
                        if should_resume:
                            refreshed = await namespace.get(effect.run_id)
                            record = refreshed.record
                            promise = refreshed.promise
                            self._compensation_record = record
                            restart = True
                            break
                    awaited = awaited_ids[0] if awaited_ids else effect.run_id
                    raise AttemptSuspendedError(
                        self._lease.task_id
                        if self._lease is not None
                        else effect.run_id,
                        awaited,
                    )
            if not restart:
                break

        result = compensation_run_result(
            CompensationResult(compensation=record, promise=promise)
        )
        self._compensation_record = record
        if record.outcome is not None:
            self._settled_by_compensation = True
        else:
            self._compensation_open = True
        return result

    async def _suspend_on(self, awaited_id: str) -> None:
        """Suspend the held task, registering a callback on `awaited_id`.

        Without a lease, as in a detached child that outlives the attempt
        that started it, there is no task to suspend and the call is awaited.
        After a successful suspend the attempt ends with
        :class:`AttemptSuspendedError`. When the server answers that the
        awaited promise already settled, the task is not suspended and the
        call carries on.

        Each action must be a full request envelope `{kind, data}` (head
        defaults to empty on the server). Sending the flat
        `{awaiter, awaited}` shape produces a 400 from the real server.
        """
        if self._lease is None:
            return
        action = {
            "kind": "promise.register_callback",
            "data": {"awaiter": self._lease.task_id, "awaited": awaited_id},
        }
        env = _make_envelope(
            "task.suspend",
            {
                "id": self._lease.task_id,
                "version": self._lease.version,
                "actions": [action],
            },
        )
        try:
            resp = await self._network.send(env)
        except Exception as e:
            if is_infrastructure_error(e):
                raise StoreUnavailableError(f"task.suspend failed: {e}") from e
            if isinstance(e, UnknownReplyError):
                raise
            if not isinstance(e, ServerError):
                raise
            raise SuspendRefusedError(self._lease.task_id, e.status) from e
        if resp.head.status != SHOULD_RESUME_STATUS:
            raise AttemptSuspendedError(self._lease.task_id, awaited_id)

    async def _suspend_on_many(self, awaited_ids: list[str]) -> bool:
        """Suspend on several promises in one task.suspend.

        Returns True when the engine reports that at least one awaited
        promise had already settled, so the caller must re-read the branches
        instead of treating the task as suspended.
        """
        if self._lease is None:
            return False
        actions = [
            {
                "kind": "promise.register_callback",
                "data": {"awaiter": self._lease.task_id, "awaited": awaited_id},
            }
            for awaited_id in awaited_ids
        ]
        env = _make_envelope(
            "task.suspend",
            {
                "id": self._lease.task_id,
                "version": self._lease.version,
                "actions": actions,
            },
        )
        try:
            resp = await self._network.send(env)
        except Exception as e:
            if is_infrastructure_error(e):
                raise StoreUnavailableError(f"task.suspend failed: {e}") from e
            if isinstance(e, UnknownReplyError):
                raise
            if not isinstance(e, ServerError):
                raise
            raise SuspendRefusedError(self._lease.task_id, e.status) from e
        return resp.head.status == SHOULD_RESUME_STATUS

    async def _poll_until_settled(self, promise_id: str) -> Any:
        """Poll until a promise is settled, then return its value."""
        promise = await self._wait_for_settlement(promise_id)
        return self._settled_value(promise)

    async def _wait_for_settlement(self, promise_id: str) -> DurablePromise:
        delay = 0.1
        max_delay = 4.0
        while True:
            p = await _promise_get(self._network, promise_id)
            if p is not None and p.is_settled:
                return p
            await self._network.wait_for_promise(promise_id, delay)
            delay = min(delay * 2, max_delay)


async def _run_detached(
    engine: CoroutineEngine,
    fn: Callable,
    args: tuple,
    kwargs: dict,
    child_id: str,
    network: Network,
    codec: Codec,
) -> None:
    """Run a detached function as a background task."""
    try:
        result = await engine.run_unless_aborted(fn, args, kwargs)
        await _settle_promise(network, codec, child_id, "resolved", result)
    except _ATTEMPT_ENDING:
        logger.error("detached child left unsettled child_id=%s", child_id)
    except Exception as e:
        try:
            await _settle_promise(network, codec, child_id, "rejected", e)
        except ProtectionError as protection_error:
            await _settle_detached_failure(network, codec, child_id, protection_error)


async def _settle_detached_failure(
    network: Network,
    codec: Codec,
    child_id: str,
    error: ProtectionError,
) -> None:
    """Settle a detached child whose application failure cannot be encoded."""
    logger.error(
        "detached child failure could not be encoded child_id=%s reason=%s",
        child_id,
        error.reason,
    )
    failure = {
        "name": "ProtectionError",
        "message": "detached child failure could not be encoded",
    }
    try:
        await _settle_promise(
            network,
            codec,
            child_id,
            "rejected",
            failure,
            headers={ERROR_HEADER: "protection_failed"},
        )
    except Exception:  # noqa: BLE001
        logger.error("detached child left unsettled child_id=%s", child_id)


def _fn_name(fn: Callable, registry: dict[str, Callable]) -> str:
    """Find the registered name for a callable, or use __name__."""
    for name, registered_fn in registry.items():
        if registered_fn is fn:
            return name
    return getattr(fn, "__name__", str(fn))


def _call_identity_ref(identity: CallIdentity) -> str | None:
    if identity.fn is None:
        return None
    name, version = split_function_reference(identity.fn)
    return name if version is None else f"{name}@{version}"


def _legacy_identity_matches(expected_ref: str | None, found_ref: str | None) -> bool:
    if expected_ref is None or found_ref is None:
        return False
    expected_name, expected_version = split_function_reference(expected_ref)
    found_name, found_version = split_function_reference(found_ref)
    if expected_name != found_name:
        return False
    legacy_versions = {None, "1"}
    return expected_version in legacy_versions and found_version in legacy_versions


def _stored_call_identity(
    promise: DurablePromise,
) -> tuple[str | None, bool]:
    tags = promise.tags
    if tags.get(TIMER_TAG, "") == "true":
        return None, False
    name = tags.get(FN_TAG, "") or tags.get(TARGET_TAG, "")
    if not name:
        return None, False
    base, reference_version = split_function_reference(name)
    version = tags.get(FUNCTION_VERSION_TAG)
    explicit = version is not None
    if version is None:
        version = reference_version
    ref = base if version is None else f"{base}@{version}"
    return ref, explicit


def _effect_function_ref(
    fn: str | Callable[..., Any],
    version: str | None,
    registry: dict[str, Callable],
) -> tuple[str, str | None]:
    """Resolve a child's function name and explicit deployment version.

    A callable's registry key never supplies the version: call-site version
    is explicit. String references may use ``name@version`` sugar.
    """
    if isinstance(fn, str):
        name, reference_version = split_function_reference(fn)
    else:
        name, _ = split_function_reference(_fn_name(fn, registry))
        reference_version = None
    requested = normalize_function_version(version)
    if reference_version is not None:
        reference_version = normalize_function_version(reference_version)
        if requested is not None and requested != reference_version:
            raise ValueError("version option conflicts with the name@version reference")
        requested = reference_version
    return name, requested
