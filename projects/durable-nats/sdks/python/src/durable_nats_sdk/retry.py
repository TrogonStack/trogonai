"""Application retry policy for durable function execution.

Policies control how many times a function is retried after an application
exception and how long to wait between attempts. This is the application
retry budget only. Transport recovery, when the engine or broker is
unreachable, and worker replacement are separate mechanisms and never
consume this budget.

When the engine advertises ``task.retry_accounting.v1`` the worker commits
each charged failure as a retry decision and the engine retains the count
for the run. Without that capability the counter is worker-local and a
replacement worker starts with a fresh budget.
"""

from __future__ import annotations

import hashlib
import inspect
import math
import random
from collections import OrderedDict
from typing import Literal, Protocol

from durable_nats_sdk.errors import EffectInterruptedError, ResultWaitTimeoutError
from durable_nats_sdk.network import is_infrastructure_error
from durable_nats_sdk.wire import (
    RETRY_AFTER_MAX_MS,
    RetryFailureClass,
    validate_retry_policy_id,
)

RetryAttemptScope = Literal["run-wide", "worker-local"]


class RetryPolicy(Protocol):
    """Protocol for retry policies.

    The `next(attempt)` method returns the number of seconds to sleep before
    the given attempt, or `None` to stop retrying.

    Attempt numbering:
      - attempt=0: the initial execution (always runs, no policy check)
      - attempt=1: first retry
      - attempt=N: Nth retry
    """

    def next(self, attempt: int) -> float | None:
        """Return seconds to sleep before `attempt`, or None to stop."""
        ...


class ExponentialRetry:
    """Exponential backoff retry policy.

    delay * multiplier^(attempt-1), capped at max_delay_ms.
    Optionally adds uniform jitter in [0, delay].

    `max_attempts` is the total number of executions allowed in one run,
    including the initial execution, when the engine retains the retry
    envelope. Without that capability the budget is per worker process.
    """

    def __init__(
        self,
        max_attempts: int = 3,
        base_delay_ms: float = 100.0,
        max_delay_ms: float = 10_000.0,
        multiplier: float = 2.0,
        jitter: bool = True,
    ) -> None:
        self.max_attempts = max_attempts
        self.base_delay_ms = base_delay_ms
        self.max_delay_ms = max_delay_ms
        self.multiplier = multiplier
        self.jitter = jitter

    def next(self, attempt: int) -> float | None:
        if attempt >= self.max_attempts:
            return None
        delay_ms = min(
            self.base_delay_ms * (self.multiplier ** (attempt - 1)),
            self.max_delay_ms,
        )
        if self.jitter:
            delay_ms = random.uniform(0, delay_ms)
        return delay_ms / 1000.0


class NeverRetry:
    """Policy that never retries (0 retries after initial attempt)."""

    def next(self, attempt: int) -> float | None:
        return None


class FailedAttempts:
    """Application failures per task held in this worker process, bounded.

    In the fallback mode this is the counter behind the application retry
    budget: it is not durable, so a replacement worker starts empty. In
    run-wide mode it mirrors the engine-retained count for telemetry and the
    policy decision; the engine remains authoritative.

    A task finished by another worker sends this one no further signal, so
    entries that are never forgotten explicitly are evicted least recently
    failed first once `capacity` is reached. Eviction also resets the budget
    for that task in this process.
    """

    def __init__(self, capacity: int = 10_000) -> None:
        self._capacity = capacity
        self._counts: OrderedDict[str, int] = OrderedDict()

    def record_failure(self, task_id: str) -> int:
        attempt = self._counts.pop(task_id, 0) + 1
        self._counts[task_id] = attempt
        if len(self._counts) > self._capacity:
            self._counts.popitem(last=False)
        return attempt

    def count(self, task_id: str) -> int:
        """Return application failures charged to `task_id` in this process."""
        return self._counts.get(task_id, 0)

    def set_count(self, task_id: str, count: int) -> None:
        """Replace a task's count from the retained envelope.

        A zero count removes the entry so an idle task does not occupy the
        bounded cache.
        """
        if isinstance(count, bool) or not isinstance(count, int) or count < 0:
            raise ValueError("count must be a non-negative integer")
        self._counts.pop(task_id, None)
        if count == 0:
            return
        self._counts[task_id] = count
        if len(self._counts) > self._capacity:
            self._counts.popitem(last=False)

    def forget(self, task_id: str) -> None:
        self._counts.pop(task_id, None)

    def __contains__(self, task_id: object) -> bool:
        return task_id in self._counts

    def __len__(self) -> int:
        return len(self._counts)


# Default policy used when none is specified
DEFAULT_RETRY = NeverRetry()


def retry_policy_id(policy: RetryPolicy) -> str:
    """Return the stable engine identity for a registered retry policy.

    Built-in policies derive the id from every configuration value, and a
    custom policy may expose ``policy_id`` explicitly. Otherwise the id
    combines the class, its own state, and the ``next`` method source. State
    captured only in a closure is invisible, so such policies should set
    ``policy_id`` themselves. Changing any derived input changes the id.
    """
    explicit = getattr(policy, "policy_id", None)
    if explicit is not None:
        if callable(explicit):
            explicit = explicit()
        if not isinstance(explicit, str):
            raise TypeError("retry policy policy_id must be a string")
        return validate_retry_policy_id(explicit)
    if type(policy) is NeverRetry:
        return "never"
    if type(policy) is ExponentialRetry:
        return validate_retry_policy_id(
            "exponential;"
            f"max_attempts={policy.max_attempts};"
            f"base_delay_ms={policy.base_delay_ms!r};"
            f"max_delay_ms={policy.max_delay_ms!r};"
            f"multiplier={policy.multiplier!r};"
            f"jitter={1 if policy.jitter else 0}"
        )
    cls = type(policy)
    identity = "|".join(
        (
            f"{cls.__module__}.{cls.__qualname__}",
            _stable_identity(getattr(policy, "__dict__", {})),
            _callable_identity(policy.next),
        )
    )
    digest = hashlib.sha256(identity.encode("utf-8")).hexdigest()[:32]
    return validate_retry_policy_id(f"{cls.__name__.lower()}:{digest}")


def _stable_identity(value: object) -> str:
    if value is None or isinstance(value, (bool, int, float, str, bytes)):
        return repr(value)
    if isinstance(value, dict):
        items = sorted(
            (_stable_identity(key), _stable_identity(item))
            for key, item in value.items()
        )
        return "{" + ",".join(f"{key}:{item}" for key, item in items) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + ",".join(_stable_identity(item) for item in value) + "]"
    if isinstance(value, (set, frozenset)):
        return "{" + ",".join(sorted(_stable_identity(item) for item in value)) + "}"
    cls = type(value)
    return f"{cls.__module__}.{cls.__qualname__}"


def _callable_identity(fn: object) -> str:
    try:
        return inspect.getsource(fn)  # type: ignore[arg-type]
    except (OSError, TypeError):
        return getattr(fn, "__qualname__", type(fn).__qualname__)


def classify_retry_failure(error: BaseException) -> RetryFailureClass:
    """Map an SDK failure to the engine's retry envelope vocabulary.

    The SDK does not charge lease loss or cancellation through this path, so
    it only emits business, infrastructure, timeout, and unknown provider
    outcomes.
    """
    if isinstance(error, EffectInterruptedError):
        return "unknown_provider_outcome"
    if isinstance(error, (ResultWaitTimeoutError, TimeoutError)):
        return "timeout"
    if is_infrastructure_error(error):
        return "infrastructure"
    return "business"


def retry_after_ms(delay_seconds: float) -> int:
    """Convert a policy delay in seconds to the engine's millisecond window."""
    delay_ms = delay_seconds * 1000
    if math.isnan(delay_ms) or delay_ms <= 0:
        return 0
    if not math.isfinite(delay_ms):
        return RETRY_AFTER_MAX_MS
    return min(int(delay_ms), RETRY_AFTER_MAX_MS)
