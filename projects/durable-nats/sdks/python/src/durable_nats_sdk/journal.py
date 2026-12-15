"""Journal and call identity for replay safety.

A durable function's journal is the set of child promises whose IDs are
``<parent>/<seq>``. Each child records which call created it through the
``workflow:fn`` tag (falling back to ``workflow:target``) or the
``workflow:timer`` tag, which is what divergence detection compares.
"""

from __future__ import annotations

import hashlib
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Mapping

from durable_nats_sdk.wire import DurablePromise

FN_TAG = "workflow:fn"
TARGET_TAG = "workflow:target"
TIMER_TAG = "workflow:timer"
ARGS_TAG = "workflow:args"
VERSION_TAG = "workflow:version"
MARKER_TAG = "workflow:marker"
PARENT_TAG = "workflow:parent"
SCOPE_TAG = "workflow:scope"
GLOBAL_SCOPE = "global"
INFLIGHT_MARKER = "inflight"
RESERVED_PREFIX = "durable-nats:"
NOW_FN = RESERVED_PREFIX + "now"
RANDOM_FN = RESERVED_PREFIX + "random"
UUID_FN = RESERVED_PREFIX + "uuid"
RACE_FN = RESERVED_PREFIX + "race"
ERROR_HEADER = "workflow:error"
INTERRUPTED = "interrupted"


class DivergenceKind(StrEnum):
    IDENTITY = "identity"
    ARGS = "args"
    UNCONSUMED = "unconsumed"
    CHOICE = "choice"


def args_digest(canonical: bytes) -> str:
    """Lowercase hex SHA-256 of the canonical encoded arguments."""
    return hashlib.sha256(canonical).hexdigest()


@dataclass(frozen=True)
class CallIdentity:
    """Which kind of call created a child: a named function or a timer."""

    fn: str | None = None

    @classmethod
    def function(cls, name: str) -> "CallIdentity":
        return cls(fn=name)

    @classmethod
    def timer(cls) -> "CallIdentity":
        return cls(fn=None)

    @property
    def is_timer(self) -> bool:
        return self.fn is None

    @classmethod
    def from_tags(cls, tags: Mapping[str, str]) -> "CallIdentity | None":
        """Identity stored on a child, or None when it carries no identity tags."""
        if tags.get(TIMER_TAG, "") == "true":
            return cls.timer()
        name = tags.get(FN_TAG, "") or tags.get(TARGET_TAG, "")
        return cls.function(name) if name else None

    def __str__(self) -> str:
        return "timer" if self.is_timer else f"fn:{self.fn}"


@dataclass(frozen=True)
class Journal:
    """Children of a durable function found on the server, settled or pending."""

    children: Mapping[str, DurablePromise] = field(default_factory=dict)

    def __len__(self) -> int:
        return len(self.children)

    def get(self, child_id: str) -> DurablePromise | None:
        return self.children.get(child_id)
