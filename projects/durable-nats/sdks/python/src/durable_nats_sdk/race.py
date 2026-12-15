"""Typed results for durable races and timed waits.

A race returns the first branch the engine settled, not the first branch a
worker happened to observe. The winner is recorded in a choice child so every
replay returns the same branch and value.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any


@dataclass(frozen=True)
class RaceResult:
    """The resolved branch that won a race.

    ``index`` is the branch position in the ``ctx.race(...)`` call.
    ``settlement_seq`` is the engine's origin-scoped settlement order.
    """

    index: int
    promise_id: str
    value: Any
    settlement_seq: int
    state: str


@dataclass(frozen=True)
class TimedWaitResult:
    """The outcome of ``ctx.wait_for``.

    ``timed_out`` is true when the workflow-owned timer won. When it is
    false, ``value`` is the awaited branch's resolved value.
    """

    value: Any
    timed_out: bool
    index: int
    promise_id: str
    settlement_seq: int
    state: str
