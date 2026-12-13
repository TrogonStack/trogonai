"""Effect types yielded by generator coroutines.

Each effect describes an operation the coroutine engine must perform.
The engine intercepts each yield, performs the operation durably, then
feeds the result back into the generator via `gen.send(value)`.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

from durable_nats_sdk.waits import ExternalWaitId


@dataclass
class LfiEffect:
    """Local-first invocation: run child function locally (same process).

    child_id:  Deterministic promise ID for this invocation.
    fn:        The registered function name (str) or callable.
    args:      Positional arguments for the child function.
    kwargs:    Keyword arguments for the child function.
    """

    child_id: str
    fn: str | Callable[..., Any]
    args: tuple[Any, ...] = field(default_factory=tuple)
    kwargs: dict[str, Any] = field(default_factory=dict)
    version: str | None = None


@dataclass
class LfcEffect:
    """Local-first call (RPC): dispatch to a remote worker.

    Identical wire shape to LFI but the engine does not execute locally.
    """

    child_id: str
    fn: str
    args: tuple[Any, ...] = field(default_factory=tuple)
    kwargs: dict[str, Any] = field(default_factory=dict)
    version: str | None = None


@dataclass
class SleepEffect:
    """Suspend for `duration` seconds."""

    child_id: str
    duration: float


@dataclass
class DetachedEffect:
    """Fire-and-forget invocation (does not block the parent)."""

    child_id: str
    fn: str | Callable[..., Any]
    args: tuple[Any, ...] = field(default_factory=tuple)
    kwargs: dict[str, Any] = field(default_factory=dict)
    version: str | None = None


@dataclass
class VersionEffect:
    """Decide which version of a code change this run follows.

    Does not claim a sequence number. ``position`` is the sequence number the
    next child call would claim when ``ctx.version`` was called.
    """

    marker_id: str
    change_id: str
    latest: int
    position: int


@dataclass
class NowEffect:
    """Record the current wall-clock time as integer milliseconds since the Unix epoch."""

    child_id: str


@dataclass
class RandomEffect:
    """Record a random float in [0, 1)."""

    child_id: str


@dataclass
class UuidEffect:
    """Record an RFC 4122 version 4 UUID string."""

    child_id: str


@dataclass
class ExternalWaitEffect:
    """Wait for a one-time external settlement by application-supplied ID.

    Does not claim a sequence number: the promise store is the journal.
    """

    wait_id: ExternalWaitId
    timeout_at: int


@dataclass(frozen=True)
class SignalBindEffect:
    """Bind the current task's generation to a durable signal inbox."""

    inbox: str
    generation: int


@dataclass(frozen=True)
class SignalReceiveEffect:
    """Consume one signal message, or suspend the task while waiting."""

    inbox: str
    signal: str
    generation: int | None = None
    cursor: int | None = None
    wait: bool = False


RaceBranchEffect = LfiEffect | LfcEffect | SleepEffect | ExternalWaitEffect


@dataclass(frozen=True)
class CompensationEffect:
    """Declare and execute a durable compensation plan for this run."""

    run_id: str
    actions: tuple[Any, ...] = ()
    failure: Any = None
    failure_child_id: str | None = None
    original_failure: Any = None
    allowed_resolutions: tuple[str, ...] | None = None
    parent_timeout: int = 0


@dataclass(frozen=True)
class RaceEffect:
    """Wait for the first branch to settle in engine settlement order.

    ``choice_id`` is the child promise that records the winner. It claims one
    sequence number after the child-producing branches have claimed theirs.
    ``timed_wait`` marks a race built by ``ctx.wait_for`` so the engine can
    return a result that says whether the timer branch won.
    """

    choice_id: str
    branches: tuple[RaceBranchEffect, ...]
    timed_wait: bool = False
    timer_index: int | None = None
    allow_unbounded_external: bool = False


Effect = (
    LfiEffect
    | LfcEffect
    | SleepEffect
    | DetachedEffect
    | VersionEffect
    | NowEffect
    | RandomEffect
    | UuidEffect
    | ExternalWaitEffect
    | RaceEffect
    | SignalBindEffect
    | SignalReceiveEffect
    | CompensationEffect
)
