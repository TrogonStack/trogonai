"""Test-only allocation and clock inputs for the isolated FreeHand CLI."""

import inspect
import re


def _install(session, agent, session_id):
    import hashlib
    import time
    from types import FunctionType, SimpleNamespace
    from uuid import UUID

    def bind(fn, **inputs):
        # Keep the pinned code and change only its own global lookups. Patching
        # time globally would also affect deadlines, retries and journaling.
        bound = FunctionType(
            fn.__code__,
            fn.__globals__ | inputs,
            fn.__name__,
            fn.__defaults__,
            fn.__closure__,
        )
        bound.__kwdefaults__ = fn.__kwdefaults__
        return bound

    prefix, suffix = session_id.split("-")

    def strftime(pattern):
        return prefix if pattern == "%Y%m%d-%H%M%S" else time.strftime(pattern)

    session.sessions_dir = lambda: session.auth.home() / ".trogonai-agent" / "sessions"
    session.create = bind(
        session.create,
        time=SimpleNamespace(strftime=strftime),
        uuid=SimpleNamespace(uuid4=lambda: UUID(hex=suffix.ljust(32, "0"))),
    )
    # Only the model-facing host facts and status clock are virtual. The
    # loop still has its real wall clock, journal timestamps and deadlines.
    session.environment = bind(
        session.environment,
        platform=SimpleNamespace(
            system=lambda: "Linux", release=lambda: "6.12.0", machine=lambda: "aarch64"
        ),
        time=SimpleNamespace(
            strftime=lambda fmt: (
                "2026-12-13" if fmt == "%Y-%m-%d" else time.strftime(fmt)
            )
        ),
    )
    partition = hashlib.sha256(b"responses-cache-v1\0" + session_id.encode()).digest()[
        :16
    ]
    agent.__init__ = bind(
        agent.__init__,
        uuid=SimpleNamespace(uuid4=lambda: UUID(bytes=partition)),
    )
    status = agent.status_line

    def status_line(self):
        return bind(status, now=lambda: self.meta["t0"])(self)

    agent.status_line = status_line
    allocate = agent.out_path
    run = agent.tool_bash

    def out_path(self, k):
        directory = self.h / ".bash-output"
        directory.mkdir(mode=0o700, exist_ok=True)
        return directory / allocate(self, k).name

    def tool_bash(self, args, k):
        start = None

        def elapsed():
            nonlocal start
            current = time.monotonic_ns()
            if start is None:
                start = current
            return float((current - start) // 1_000_000_000)

        return bind(run, now=elapsed)(self, args, k)

    agent.out_path = out_path
    agent.tool_bash = tool_bash


# Capture the bootstrap before the collector deletes its private staging tree.
_BOOTSTRAP = (
    inspect.getsource(_install)
    + """
import sys
from freehand import session
from freehand.runtime.agent import Agent
from freehand.cli import main
_install(session, Agent, sys.argv.pop(1))
sys.exit(main())
"""
)


def controlled_command(cmd, *, session_id, recovery_name):
    """Run the original CLI with the fixture identity and its normal CLI arguments."""
    if (
        cmd[:4] != ["/usr/bin/python3", "-B", "-m", "freehand"]
        or not re.fullmatch(r"[0-9a-f]{5}-[0-9a-f]{6}", session_id)
        or recovery_name != "t001_c1.txt"
    ):
        raise ValueError("unsupported FreeHand control inputs")
    return [*cmd[:2], "-P", "-c", _BOOTSTRAP, session_id, *cmd[4:]]
