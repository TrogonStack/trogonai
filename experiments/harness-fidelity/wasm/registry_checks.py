"""Adversarial inputs for the hosted registry, isolated from configured storage."""

import secrets
import time
from unittest.mock import patch

from authorization import Invocation
from prove import Failure, require


def check(host, authority, request, events, label, mutate=None, reason=None):
    invocation = Invocation(authority, request)
    if mutate:
        mutate(invocation)
    result = invocation.execute(host, events)
    require(
        set(result) == {"error"} and (reason is None or reason in result["error"]),
        "unexpected verdict for " + label,
    )
    print("PASS refused", label, flush=True)


def proofs(registry, initial):
    host, authority = registry.host, registry.authority
    request = registry.request(
        {"position": None, "count": 0}, "register", registration=initial, proposal=None
    )
    for role in ("caller", "identity"):
        check(
            host,
            authority,
            request,
            (),
            "wrong " + role,
            lambda i, role=role: i.envelope.update({role: "00" * 64}),
            "invalid signature",
        )
    check(
        host,
        authority,
        request,
        (),
        "replayed challenge",
        lambda i: setattr(i, "nonce", secrets.token_hex(32)),
        "invalid signature",
    )
    for field, value in (
        ("project", "elsewhere"),
        ("operations", []),
        ("expires", int(time.time()) - 1),
        ("artifact", "00" * 32),
    ):
        with patch.dict(authority.document, {field: value}):
            check(
                host,
                authority,
                request,
                (),
                "policy " + field,
                reason="operation denied",
            )
    invocation = Invocation(authority, request)
    with patch.dict(authority.document, generation=2):
        try:
            with invocation.commit():
                pass
        except Failure:
            print("PASS refused withdrawn append", flush=True)
        else:
            raise Failure("unprotected append")


def activation(registry, reg, genesis, position, configuration):
    host, authority = registry.host, registry.authority
    header = {"position": position, "count": 1}
    request = registry.request(
        header, "register", registration=reg, proposal="change-command"
    )

    def alter(inv):
        other = Invocation(authority, request)
        inv.envelope["caller"] = other.envelope["caller"]
        inv.nonce = other.nonce
        inv.envelope["request"] = other.envelope["request"]

    check(
        host,
        authority,
        request,
        [genesis],
        "missing approval",
        lambda i: i.envelope.pop("approval"),
        "missing approval",
    )
    check(
        host,
        authority,
        request,
        [genesis],
        "replayed approval",
        alter,
        "invalid signature",
    )
    with patch.dict(authority.document, approver=authority.document["caller"]):
        check(
            host,
            authority,
            request,
            [genesis],
            "self approval",
            reason="independent approval",
        )
    request = registry.request(
        header, "launch", revision=1, configuration=configuration
    )
    snapshot = authority.policy()
    # Snapshot for signing, admission, first check and post-history check.
    # Withdraw just after the first provider dispatch.
    reads = 0

    def withdraw():
        nonlocal reads
        reads += 1
        return snapshot if reads <= 5 else ""

    with patch.object(authority, "policy", withdraw):
        check(
            host,
            authority,
            request,
            [genesis],
            "withdrawal during launch",
            reason="policy withdrawn",
        )
    require(reads >= 6, "withdrawal missed the running guest")


def varint(size):
    value = bytearray()
    while size >= 128:
        value.append((size & 127) | 128)
        size >>= 7
    return bytes(value) + bytes([size])


def field(tag, payload):
    return bytes([tag]) + varint(len(payload)) + payload


def annotated(agent, size):
    identity = field(10, agent.encode())
    # Two nested length-delimited fields with three-byte lengths.
    value = b"x" * (size - len(identity) - 11)
    payload = identity + field(18, field(10, b"k") + field(18, value))
    require(len(payload) == size, "wrong event size")
    return field(26, payload)


def limits(registry, genesis):
    from itertools import chain, repeat

    host, authority = registry.host, registry.authority

    def request(n):
        return registry.request({"position": n, "count": n}, "resolve", revision=None)

    def resolve(n, events):
        result = Invocation(authority, request(n)).execute(host, events)
        require(result.get("revision") == 1, "bounded history refused")
        print("PASS streamed", n, "events", flush=True)

    tiny = field(26, field(10, registry.agent.encode()))
    resolve(4096, chain([genesis], repeat(tiny, 4095)))
    check(
        host, authority, request(4097), (), "4097 events", reason="history count limit"
    )
    check(
        host, authority, request(2), [genesis], "truncated history", reason="truncated"
    )
    check(
        host, authority, request(1), [genesis, tiny], "extra history", reason="excess"
    )
    size = 262144
    huge = annotated(registry.agent, size)
    check(
        host,
        authority,
        request(2),
        [genesis, annotated(registry.agent, size + 1)],
        "oversize event",
        reason="event size limit",
    )
    prefix = next(i for i, b in enumerate(genesis[1:], 2) if b < 128)
    last = annotated(registry.agent, size - (len(genesis) - prefix))

    def full():
        return chain([genesis], repeat(huge, 255), [last])

    resolve(257, full())
    check(
        host,
        authority,
        request(258),
        chain(full(), [tiny]),
        "more than 64 MiB",
        reason="history size limit",
    )
