"""Typed result of an offline replay of a stored execution."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any, cast

from durable_nats_sdk.journal import CallIdentity, DivergenceKind

_REDACTED = {"redacted": True, "reason": "protected"}


def _redacted_value() -> dict[str, Any]:
    return dict(_REDACTED)


def _identity_export(value: CallIdentity | str) -> str:
    return value if isinstance(value, str) else str(value)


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
    COMPENSATION = "compensation"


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


@dataclass(frozen=True, repr=False)
class ReplayReport:
    root_id: str
    calls: tuple[ReplayedCall, ...]
    outcome: ReplayOutcome
    protected: bool = field(default=False, repr=False)

    def __repr__(self) -> str:
        calls = self.calls
        outcome = self.outcome
        if self.protected:
            calls = tuple(_redacted_call(call) for call in calls)
            outcome = _redacted_outcome(outcome)
        return (
            f"ReplayReport(root_id={self.root_id!r}, calls={calls!r}, "
            f"outcome={outcome!r})"
        )

    __str__ = __repr__

    def to_dict(self) -> dict[str, Any]:
        return {
            "root_id": self.root_id,
            "calls": [_call_export(call, redact=self.protected) for call in self.calls],
            "outcome": _outcome_export(self.outcome, redact=self.protected),
            "protected": self.protected,
        }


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


@dataclass(frozen=True, repr=False)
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
    protected: bool = field(default=False, repr=False)

    def __repr__(self) -> str:
        reports = self.reports
        if self.protected:
            reports = tuple(
                report
                if report.protected
                else ReplayReport(
                    report.root_id,
                    report.calls,
                    report.outcome,
                    protected=True,
                )
                for report in reports
            )
        return (
            f"PendingReplaySummary(function={self.function!r}, "
            f"reports={reports!r}, counts={self.counts!r}, "
            f"truncated={self.truncated!r}, "
            f"inventory_uncertain={self.inventory_uncertain!r})"
        )

    __str__ = __repr__

    def to_dict(self) -> dict[str, Any]:
        reports = []
        for report in self.reports:
            if self.protected and not report.protected:
                report = ReplayReport(
                    report.root_id,
                    report.calls,
                    report.outcome,
                    protected=True,
                )
            reports.append(report.to_dict())
        return {
            "function": self.function,
            "reports": reports,
            "counts": dict(self.counts),
            "truncated": self.truncated,
            "inventory_uncertain": self.inventory_uncertain,
            "safe_to_deploy": self.safe_to_deploy,
            "protected": self.protected,
        }

    @property
    def safe_to_deploy(self) -> bool:
        return (
            not self.truncated
            and not self.inventory_uncertain
            and not self.counts.get("Diverged")
            and not self.counts.get("NewEffect")
            and not self.counts.get("Corrupt")
        )


def _redacted_call(call: ReplayedCall) -> ReplayedCall:
    outcome = call.outcome
    value = None if outcome.state is OutcomeState.PENDING else _redacted_value()
    return ReplayedCall(
        seq=call.seq,
        child_id=call.child_id,
        kind=call.kind,
        fn=call.fn,
        outcome=StoredOutcome(outcome.state, value),
    )


def _redacted_outcome(outcome: ReplayOutcome) -> ReplayOutcome:
    if isinstance(outcome, Completed):
        return Completed(_redacted_value(), outcome.matches_stored)
    if isinstance(outcome, Failed):
        return Failed(cast(Any, _redacted_value()), outcome.matches_stored)
    return outcome


def _call_export(call: ReplayedCall, *, redact: bool) -> dict[str, Any]:
    outcome = call.outcome
    value = outcome.value
    if redact and outcome.state is not OutcomeState.PENDING:
        value = _redacted_value()
    return {
        "seq": call.seq,
        "child_id": call.child_id,
        "kind": call.kind.value,
        "fn": call.fn,
        "outcome": {
            "state": outcome.state.value,
            "value": value,
        },
    }


def _outcome_export(outcome: ReplayOutcome, *, redact: bool) -> dict[str, Any]:
    if isinstance(outcome, Completed):
        return {
            "type": "Completed",
            "value": _redacted_value() if redact else outcome.value,
            "matches_stored": outcome.matches_stored,
        }
    if isinstance(outcome, Failed):
        return {
            "type": "Failed",
            "error": _redacted_value() if redact else outcome.error,
            "matches_stored": outcome.matches_stored,
        }
    if isinstance(outcome, Diverged):
        return {
            "type": "Diverged",
            "child_id": outcome.child_id,
            "expected": _identity_export(outcome.expected),
            "found": _identity_export(outcome.found),
            "kind": outcome.kind.value,
        }
    if isinstance(outcome, NewEffect):
        return {
            "type": "NewEffect",
            "child_id": outcome.child_id,
            "kind": outcome.kind.value,
            "fn": outcome.fn,
        }
    if isinstance(outcome, Frontier):
        return {"type": "Frontier", "child_id": outcome.child_id}
    return {"type": "Corrupt", "error": outcome.error}
