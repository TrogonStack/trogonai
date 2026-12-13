"""Execution context injected into registered worker functions.

Generator functions yield effects using `yield ctx.lfi.run(...)` etc.
The engine intercepts each yielded effect and dispatches it durably.

Usage::

    def my_workflow(ctx, x):
        # yield an LfiEffect - engine executes child inline
        a = yield ctx.lfi.run(step_a, x)
        # yield another effect using the result
        b = yield ctx.lfi.run(step_b, a)
        return b

    def my_workflow_rpc(ctx, x):
        # yield an LfcEffect - engine dispatches to remote worker
        a = yield ctx.lfc.run("remote_step", x)
        return a

    def sleepy(ctx):
        yield ctx.sleep(2.0)   # sleep 2 seconds durably
        return "done"
"""

from __future__ import annotations

import inspect
import math
import warnings
from collections.abc import Callable
from dataclasses import replace
from typing import Any

from durable_nats_sdk.cancellation import CancellationState, CleanupHook
from durable_nats_sdk.compensation import (
    CompensationActionDefinition,
    CompensationPlan,
    validate_allowed_resolutions,
)
from durable_nats_sdk.effects import (
    CompensationEffect,
    DetachedEffect,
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
from durable_nats_sdk.errors import RaceBranchTimeoutError
from durable_nats_sdk.waits import (
    EXTERNAL_WAIT_TIMEOUT_AT,
    ExternalWaitId,
    validate_timeout_at,
)
from durable_nats_sdk.wire import normalize_function_version


class _LfiNamespace:
    """Namespace for `ctx.lfi.run(fn, *args, **kwargs)`.

    Returns an `LfiEffect` directly. Callers use `yield` on it::

        result = yield ctx.lfi.run(my_fn, arg1, arg2)
    """

    def __init__(self, ctx: Context) -> None:
        self._ctx = ctx

    def run(
        self,
        fn: str | Callable[..., Any],
        *args: Any,
        version: str | int | None = None,
        **kwargs: Any,
    ) -> LfiEffect:
        """Return an LfiEffect for yielding."""
        child_id = self._ctx._next_child_id()
        return LfiEffect(
            child_id=child_id,
            fn=fn,
            args=args,
            kwargs=kwargs,
            version=normalize_function_version(version),
        )


class _LfcNamespace:
    """Namespace for `ctx.lfc.run(fn_name, *args, **kwargs)` (RPC).

    Returns an `LfcEffect` directly. Callers use `yield` on it::

        result = yield ctx.lfc.run("remote_fn", arg1)
    """

    def __init__(self, ctx: Context) -> None:
        self._ctx = ctx

    def run(
        self,
        fn: str,
        *args: Any,
        version: str | int | None = None,
        **kwargs: Any,
    ) -> LfcEffect:
        """Return an LfcEffect for yielding."""
        child_id = self._ctx._next_child_id()
        return LfcEffect(
            child_id=child_id,
            fn=fn,
            args=args,
            kwargs=kwargs,
            version=normalize_function_version(version),
        )


class Context:
    """Execution context injected into registered worker functions.

    Properties:
        corr_id: Correlation ID of the current task/promise.
        attempt: Legacy 0-indexed attempt field. The Python worker always
            passes 0, so it is not an application retry counter.
        retry_attempt: Number of application failures already charged to the
            retry policy for this task (0-indexed). With run-wide accounting
            this is the engine-retained count and a replacement worker
            continues it; in the fallback it is worker-local. Never branch
            workflow logic on it.
        retry_attempt_scope: ``run-wide`` when the engine retains the count,
            ``worker-local`` when the worker process owns it. Telemetry only.

    Namespaces:
        lfi: Local-first invocation (``result = yield ctx.lfi.run(fn, *args)``).
        lfc: Local-first call / RPC (``result = yield ctx.lfc.run("fn", *args)``).

    Convenience methods:
        step(fn, *args): Durable child call, alias for ``ctx.lfi.run`` (returns effect to yield).
        run(fn, *args): Deprecated alias for ``ctx.step``. Use ``ctx.step`` instead.
        sleep(duration): Return a SleepEffect to yield.
        external(id): Return an ExternalWaitEffect to yield; resumes with the
            value of the one-time external promise at ``id``.
        signal_bind(inbox, generation): Return a SignalBindEffect to yield;
            binds the current task's generation to a durable signal inbox.
        signal_receive(inbox, signal, ...): Return a SignalReceiveEffect to
            yield; consumes one signal message or suspends while waiting.
        race(*branches): Return a RaceEffect to yield; resumes with the
            first branch the engine settled.
        wait_for(awaited, timeout): Return a RaceEffect to yield; resumes
            with a TimedWaitResult, or raises the awaited branch's failure.
        detached(fn, *args): Fire-and-forget child (returns DetachedEffect to yield).
        version(change_id, latest): Return a VersionEffect to yield; resolves to the version to follow.
        now(): Return a NowEffect to yield; resolves to recorded epoch milliseconds.
        random(): Return a RandomEffect to yield; resolves to a recorded float in [0, 1).
        uuid(): Return a UuidEffect to yield; resolves to a recorded RFC 4122 version 4 UUID string.
        get_dependency(key): Return an injected dependency by key.
    """

    def __init__(
        self,
        corr_id: str,
        attempt: int = 0,
        dependencies: dict[str, Any] | None = None,
        retry_attempt: int = 0,
        retry_attempt_scope: str = "worker-local",
        cancellation: CancellationState | None = None,
    ) -> None:
        self._corr_id = corr_id
        self._attempt = attempt
        self._retry_attempt = retry_attempt
        self._retry_attempt_scope = retry_attempt_scope
        self._dependencies: dict[str, Any] = dependencies or {}
        self._seq = 0
        self._last_child_id: str | None = None
        self._cancellation = cancellation or CancellationState(corr_id)
        self.lfi = _LfiNamespace(self)
        self.lfc = _LfcNamespace(self)

    @property
    def corr_id(self) -> str:
        return self._corr_id

    @property
    def attempt(self) -> int:
        return self._attempt

    @property
    def retry_attempt(self) -> int:
        """Application retry index for telemetry only.

        `0` is the first execution in this worker process. Each application
        failure charged to the retry policy increments it for the next
        execution. Transport failures, lease loss, suspension and replay
        divergence do not increment it. In the run-wide scope the engine
        retains it across worker replacement; in the worker-local scope a
        replacement starts again at 0. Branching workflow code on this value
        can change the replay path.
        """
        return self._retry_attempt

    @property
    def retry_attempt_scope(self) -> str:
        """Where the application retry counter lives, for telemetry only."""
        return self._retry_attempt_scope

    @property
    def cancellation_state(self) -> CancellationState:
        """The shared synchronous cancellation observation for this run."""
        return self._cancellation

    @property
    def canceled(self) -> bool:
        """Whether cancellation has been observed for this run."""
        return self._cancellation.canceled

    @property
    def is_canceled(self) -> bool:
        return self._cancellation.canceled

    @property
    def cancelled(self) -> bool:
        return self._cancellation.canceled

    @property
    def is_cancelled(self) -> bool:
        return self._cancellation.canceled

    @property
    def cancellation_requested(self) -> bool:
        return self._cancellation.canceled

    @property
    def cancellation(self) -> Any:
        """The cancellation record or heartbeat notice, when observed."""
        return self._cancellation.cancellation

    @property
    def cancellation_event(self) -> Any:
        """A synchronous event set when cancellation is observed."""
        return self._cancellation.event

    @property
    def cancellation_signal(self) -> Any:
        """Alias for :attr:`cancellation_event`."""
        return self._cancellation.event

    @property
    def cancellation_parent(self) -> str | None:
        """The parent named by a parent_canceled refusal, when any."""
        return self._cancellation.parent_id

    def register_cleanup_hook(self, hook: CleanupHook) -> CleanupHook:
        """Register the single cleanup hook for this execution.

        The hook runs after the worker observes cancellation and is bounded
        by the worker cleanup timeout. It may return a ``CleanupEffect`` or
        a mapping with ``certainty`` and optional ``evidence``.
        """
        if not callable(hook):
            raise TypeError("cleanup hook must be callable")
        self._cancellation.register_cleanup_hook(self._bind_cleanup_hook(hook))
        return hook

    def _bind_cleanup_hook(self, hook: CleanupHook) -> CleanupHook:
        try:
            signature = inspect.signature(hook)
        except (TypeError, ValueError):
            return hook
        positional = [
            parameter
            for parameter in signature.parameters.values()
            if parameter.kind
            in (
                inspect.Parameter.POSITIONAL_ONLY,
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
            )
        ]
        if len(positional) == 1:
            return lambda: hook(self)
        return hook

    def on_cancel(self, hook: CleanupHook) -> CleanupHook:
        """Alias for :meth:`register_cleanup_hook`."""
        return self.register_cleanup_hook(hook)

    def on_cleanup(self, hook: CleanupHook) -> CleanupHook:
        """Alias for :meth:`register_cleanup_hook`."""
        return self.register_cleanup_hook(hook)

    def _check_canceled(self) -> None:
        self._cancellation.raise_if_canceled(self._corr_id)

    def _next_child_id(self) -> str:
        """Generate a deterministic child promise ID."""
        self._check_canceled()
        child_id = f"{self._corr_id}/{self._seq}"
        self._seq += 1
        self._last_child_id = child_id
        return child_id

    def next_child_id(self) -> str:
        """Read the next ordinary child id without consuming it.

        Capture this before a step that may need compensation so the plan can
        name the child whose effect it compensates.
        """
        self._check_canceled()
        return f"{self._corr_id}/{self._seq}"

    @property
    def last_child_id(self) -> str | None:
        """The most recently claimed ordinary child id, when one exists."""
        return self._last_child_id

    def _reset_seq(self) -> None:
        """Reset sequence counter for replay."""
        self._seq = 0

    def step(
        self,
        fn: str | Callable[..., Any],
        *args: Any,
        version: str | int | None = None,
        **kwargs: Any,
    ) -> LfiEffect:
        """Durable child call, convenience alias for ``ctx.lfi.run(fn, *args, **kwargs)``.

        Returns an LfiEffect to yield::

            result = yield ctx.step(my_fn, arg1, arg2)
        """
        return self.lfi.run(fn, *args, version=version, **kwargs)

    def run(
        self,
        fn: str | Callable[..., Any],
        *args: Any,
        version: str | int | None = None,
        **kwargs: Any,
    ) -> LfiEffect:
        """Deprecated: use ``ctx.step(fn, *args, **kwargs)`` instead.

        Returns an LfiEffect to yield::

            result = yield ctx.run(my_fn, arg1, arg2)
        """
        warnings.warn(
            "ctx.run() is deprecated; use ctx.step() instead",
            DeprecationWarning,
            stacklevel=2,
        )
        return self.lfi.run(fn, *args, version=version, **kwargs)

    def sleep(self, duration: float) -> SleepEffect:
        """Return a SleepEffect to yield.

        Usage::

            yield ctx.sleep(2.5)   # suspend for 2.5 seconds
        """
        child_id = self._next_child_id()
        return SleepEffect(child_id=child_id, duration=duration)

    def external(
        self,
        id: str,
        *,
        timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT,
    ) -> ExternalWaitEffect:
        """Return an ExternalWaitEffect to yield, waiting for a one-time value.

        The ID is independent of the workflow sequence: the first settlement
        supplies the outcome and every replay returns it unchanged. A missing
        promise is created with ``workflow:external=true``. An ID already used
        for an ordinary promise is rejected rather than treated as an
        approval.

        Usage::

            decision = yield ctx.external("order-42/approval")
        """
        self._check_canceled()
        wait_id = ExternalWaitId.parse(id)
        return ExternalWaitEffect(
            wait_id=wait_id,
            timeout_at=validate_timeout_at(timeout_at),
        )

    def signal_bind(self, inbox: str, generation: int) -> SignalBindEffect:
        """Return a SignalBindEffect to yield.

        Binds the current task to a durable signal inbox generation. The
        engine supplies the task ID from the active lease::

            yield ctx.signal_bind("order-42", 2)
        """
        self._check_canceled()
        if not isinstance(inbox, str) or not inbox:
            raise ValueError("signal inbox must be a non-empty string")
        if (
            isinstance(generation, bool)
            or not isinstance(generation, int)
            or generation < 1
        ):
            raise ValueError("signal generation must be a positive integer")
        return SignalBindEffect(inbox=inbox, generation=generation)

    def signal_receive(
        self,
        inbox: str,
        signal: str,
        *,
        generation: int | None = None,
        cursor: int | None = None,
        wait: bool = False,
    ) -> SignalReceiveEffect:
        """Return a SignalReceiveEffect to yield.

        The engine supplies the task ID and acquisition version from the
        active lease. Keep the generation and cursor stable across replay so
        the same assignment is observed::

            delivery = yield ctx.signal_receive(
                "order-42", "approval", generation=2, cursor=0, wait=True
            )
        """
        self._check_canceled()
        if not isinstance(inbox, str) or not inbox:
            raise ValueError("signal inbox must be a non-empty string")
        if not isinstance(signal, str) or not signal:
            raise ValueError("signal name must be a non-empty string")
        if generation is not None and (
            isinstance(generation, bool)
            or not isinstance(generation, int)
            or generation < 1
        ):
            raise ValueError("signal generation must be a positive integer")
        if cursor is not None and (
            isinstance(cursor, bool) or not isinstance(cursor, int) or cursor < 0
        ):
            raise ValueError("signal cursor must be a non-negative integer")
        if not isinstance(wait, bool):
            raise TypeError("signal wait must be a boolean")
        return SignalReceiveEffect(
            inbox=inbox,
            signal=signal,
            generation=generation,
            cursor=cursor,
            wait=wait,
        )

    def race(self, *branches: RaceBranchEffect) -> RaceEffect:
        """Return a RaceEffect to yield, waiting for the first settlement.

        The winner is the branch with the lowest engine settlement sequence,
        which is the branch the engine settled first. A rejection counts as a
        settlement. Losers are left running and are never cancelled.

        Every branch must have a finite bound. Child calls and sleeps are
        bounded by their own timeouts; an external wait must be created with
        a finite ``timeout_at``. Use ``ctx.wait_for`` to bound an external
        wait whose caller may have created it with a far-future timeout.

        Usage::

            result = yield ctx.race(
                ctx.external("order-42/approval", timeout_at=deadline),
                ctx.sleep(30),
            )
        """
        self._check_canceled()
        return self._build_race(branches, allow_unbounded_external=False)

    def wait_for(
        self,
        awaited: RaceBranchEffect,
        timeout: float,
    ) -> RaceEffect:
        """Return a RaceEffect to yield, bounded by a workflow-owned timer.

        The timer is a child of this workflow, so it always carries the
        intended deadline even when a caller created the external wait first
        with a different timeout. The result is a ``TimedWaitResult`` whose
        ``timed_out`` says whether the timer won. An awaited rejection raises
        ``RaceRejectedError``.

        Usage::

            result = yield ctx.wait_for(ctx.external("order-42/approval"), 30)
            if result.timed_out:
                return "no decision"
        """
        self._check_canceled()
        if isinstance(awaited, SleepEffect):
            raise TypeError(
                "wait_for awaits a child call or external wait, not a timer"
            )
        if isinstance(timeout, bool) or not isinstance(timeout, (int, float)):
            raise TypeError("wait_for timeout must be a number of seconds")
        timer = self.sleep(float(timeout))
        return self._build_race(
            (awaited, timer),
            allow_unbounded_external=True,
            timed_wait=True,
            timer_index=1,
        )

    def _build_race(
        self,
        branches: tuple[RaceBranchEffect, ...],
        *,
        allow_unbounded_external: bool,
        timed_wait: bool = False,
        timer_index: int | None = None,
    ) -> RaceEffect:
        self._check_canceled()
        if not branches:
            raise ValueError("race requires at least one branch")
        seen: set[str] = set()
        for branch in branches:
            if not isinstance(
                branch, (LfiEffect, LfcEffect, SleepEffect, ExternalWaitEffect)
            ):
                raise TypeError(f"unsupported race branch: {type(branch).__name__}")
            if isinstance(branch, SleepEffect):
                if not math.isfinite(branch.duration) or branch.duration < 0:
                    raise RaceBranchTimeoutError(
                        "a race timer branch must have a finite duration"
                    )
            elif isinstance(branch, ExternalWaitEffect):
                if (
                    not allow_unbounded_external
                    and branch.timeout_at >= EXTERNAL_WAIT_TIMEOUT_AT
                ):
                    raise RaceBranchTimeoutError(
                        "an external race branch must have a finite timeout_at"
                    )
            branch_id = (
                branch.wait_id.value
                if isinstance(branch, ExternalWaitEffect)
                else branch.child_id
            )
            if branch_id in seen:
                raise ValueError(f"duplicate race branch promise: {branch_id}")
            seen.add(branch_id)
        return RaceEffect(
            choice_id=self._next_child_id(),
            branches=tuple(branches),
            timed_wait=timed_wait,
            timer_index=timer_index,
            allow_unbounded_external=allow_unbounded_external,
        )

    def detached(
        self,
        fn: str | Callable[..., Any],
        *args: Any,
        version: str | int | None = None,
        **kwargs: Any,
    ) -> DetachedEffect:
        """Return a DetachedEffect to yield (fire-and-forget).

        Usage::

            child_id = yield ctx.detached(my_fn, arg)
        """
        child_id = self._next_child_id()
        return DetachedEffect(
            child_id=child_id,
            fn=fn,
            args=args,
            kwargs=kwargs,
            version=normalize_function_version(version),
        )

    def version(self, change_id: str, latest: int) -> VersionEffect:
        """Return a VersionEffect to yield; it resolves to the version to follow.

        ``0`` means the code as it was before the change existed. Does not
        consume a sequence number::

            v = yield ctx.version("add-email-step", 1)
        """
        self._check_canceled()
        if not change_id:
            raise ValueError("change_id must not be empty")
        if isinstance(latest, bool) or not isinstance(latest, int) or latest < 1:
            raise ValueError(f"latest must be a positive integer, got {latest!r}")
        return VersionEffect(
            marker_id=f"{self._corr_id}/version/{change_id}",
            change_id=change_id,
            latest=latest,
            position=self._seq,
        )

    def now(self) -> NowEffect:
        """Return a NowEffect to yield; it resolves to the recorded wall-clock time.

        The value is integer milliseconds since the Unix epoch, recorded on
        first execution and returned unchanged on replay::

            started_at = yield ctx.now()
        """
        return NowEffect(child_id=self._next_child_id())

    def random(self) -> RandomEffect:
        """Return a RandomEffect to yield; it resolves to a recorded float in [0, 1).

        ::

            roll = yield ctx.random()
        """
        return RandomEffect(child_id=self._next_child_id())

    def uuid(self) -> UuidEffect:
        """Return a UuidEffect to yield; it resolves to a recorded UUID string.

        The value is an RFC 4122 version 4 UUID, generated on first execution
        and returned unchanged on replay::

            request_id = yield ctx.uuid()
        """
        return UuidEffect(child_id=self._next_child_id())

    def compensate(
        self,
        plan: CompensationPlan | list[CompensationActionDefinition],
        *,
        failure: Any = None,
        failure_child_id: str | None = None,
        original_failure: Any = None,
        allowed_resolutions: list[str] | tuple[str, ...] | None = None,
    ) -> CompensationEffect:
        """Declare and run a durable compensation plan for this run.

        The plan is persisted before any action runs. Completed actions replay
        from the engine record and never execute again.
        """
        self._check_canceled()
        if original_failure is None and failure is None:
            raise TypeError("ctx.compensate() requires failure or original_failure")
        workflow_allowed = (
            tuple(allowed_resolutions) if allowed_resolutions is not None else None
        )
        if workflow_allowed is not None:
            validate_allowed_resolutions(workflow_allowed)
        resolved_plan = (
            plan
            if isinstance(plan, CompensationPlan)
            else CompensationPlan.from_actions(list(plan))
        )
        actions = resolved_plan.resolve(self._corr_id)
        if workflow_allowed is not None:
            actions = tuple(
                action
                if action.allowed_resolutions is not None
                else replace(action, allowed_resolutions=workflow_allowed)
                for action in actions
            )
        if not actions:
            # An empty record could never reach a terminal outcome, so the root
            # would stay pending forever.
            raise ValueError(
                "ctx.compensate() requires at least one action; with nothing "
                "to undo, raise the original failure instead"
            )
        child_id = (
            failure_child_id if failure_child_id is not None else self._last_child_id
        )
        return CompensationEffect(
            run_id=self._corr_id,
            actions=tuple(actions),
            failure=failure,
            failure_child_id=child_id,
            original_failure=original_failure,
            allowed_resolutions=workflow_allowed,
        )

    def compensation(
        self,
        plan: CompensationPlan | list[CompensationActionDefinition],
        **kwargs: Any,
    ) -> CompensationEffect:
        """Alias for :meth:`compensate`."""
        return self.compensate(plan, **kwargs)

    def get_dependency(self, key: str) -> Any:
        """Return an injected dependency by key.

        Raises `KeyError` if the dependency is not registered.
        """
        return self._dependencies[key]
