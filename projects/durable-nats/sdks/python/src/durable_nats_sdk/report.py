"""Typed result of an offline replay of a stored execution."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any

from durable_nats_sdk.journal import CallIdentity, DivergenceKind


class CallKind(StrEnum):
    STEP = "step"
    RPC = "rpc"
    DETACHED = "detached"
    SLEEP = "sleep"
    EXTERNAL = "external"
    RACE = "race"
    NOW = "now"
    RANDOM = "random"
    UUID = "uuid"
    SIGNAL_BIND = "signal_bind"
    SIGNAL_RECEIVE = "signal_receive"


class OutcomeState(StrEnum):
    RESOLVED = "resolved"
    REJECTED = "rejected"
    PENDING = "pending"


@dataclass(frozen=True)
class StoredOutcome:
    """What the journal holds for a child: its state and decoded value."""

    state: OutcomeState
    value: Any = None


@dataclass(frozen=True)
class ReplayedCall:
    seq: int | None
    child_id: str
    kind: CallKind
    fn: str | None
    outcome: StoredOutcome


@dataclass(frozen=True)
class Completed:
    """The function returned. ``matches_stored`` is None when the root is not settled."""

    value: Any
    matches_stored: bool | None = None


@dataclass(frozen=True)
class Failed:
    """The function raised. ``matches_stored`` is None when the root is not rejected."""

    error: str
    matches_stored: bool | None = None


@dataclass(frozen=True)
class Diverged:
    """A call did not match the stored child, or the function returned with stored children unconsumed.

    ``kind`` says which: identity, argument digest, or unconsumed journal.
    """

    child_id: str
    expected: CallIdentity | str
    found: CallIdentity | str
    kind: DivergenceKind = DivergenceKind.IDENTITY


@dataclass(frozen=True)
class NewEffect:
    """The code made a call past the end of the journal, or into a gap."""

    child_id: str
    kind: CallKind
    fn: str | None


@dataclass(frozen=True)
class Frontier:
    """The code reached a child that is still pending."""

    child_id: str


@dataclass(frozen=True)
class Corrupt:
    """Persisted input or output could not be decoded for replay."""

    error: str


ReplayOutcome = Completed | Failed | Diverged | NewEffect | Frontier | Corrupt


@dataclass(frozen=True)
class ReplayReport:
    root_id: str
    calls: tuple[ReplayedCall, ...]
    outcome: ReplayOutcome


class ReplayHalt(BaseException):
    """Stops a replay at the first call that would write or cannot be answered.

    A BaseException so user code catching ``Exception`` cannot swallow it.
    """

    def __init__(self, outcome: ReplayOutcome) -> None:
        super().__init__(type(outcome).__name__)
        self.outcome = outcome


@dataclass
class ReplayRecorder:
    """Collects calls while the engine runs in read-only replay mode."""

    calls: list[ReplayedCall] = field(default_factory=list)

    def record(self, call: ReplayedCall) -> None:
        self.calls.append(call)


@dataclass(frozen=True)
class PendingReplaySummary:
    """Replay reports for the pending root runs of one function.

    ``counts`` maps an outcome type name (``Completed``, ``Failed``,
    ``Diverged``, ``NewEffect``, ``Frontier``, ``Corrupt``) to the number of
    runs with it.
    ``truncated`` is true when the caller's limit stopped the inventory scan.
    ``safe_to_deploy`` is true only when the complete inventory was scanned,
    no run diverged, and none made a new effect.
    """

    function: str
    reports: tuple[ReplayReport, ...]
    counts: dict[str, int]
    truncated: bool = False
    inventory_uncertain: bool = False

    @property
    def safe_to_deploy(self) -> bool:
        return (
            not self.truncated
            and not self.inventory_uncertain
            and not self.counts.get("Diverged")
            and not self.counts.get("NewEffect")
            and not self.counts.get("Corrupt")
        )
