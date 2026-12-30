"""Host-owned inputs to the WASM authority. Only test signers live in process."""

import fcntl
import json
import secrets
import socket
import time
from contextlib import contextmanager

import base58
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from hosted import encode
from prove import Failure, require
from run import _unique, digest


class Authority:
    def __init__(self, path, sockets):
        self.path = path
        self.sockets = sockets

    def policy(self):
        with self.path.open("rb") as stream:
            data = stream.read(16385)
        require(len(data) <= 16384, "oversized policy")
        return data.decode()

    @contextmanager
    def guard(self):
        # The policy publisher must take this same lock exclusively while
        # atomically replacing the file. Keep it through storage confirmation.
        with self.path.with_name(self.path.name + ".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            yield

    def sign(self, role, message):
        endpoint = self.sockets.get(role)
        require(endpoint, "missing " + role + " signer")
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(30)
            channel.connect(str(endpoint))
            channel.sendall(encode({"message": message}).encode() + b"\n")
            with channel.makefile("rb") as response:
                line = response.readline(130)
        require(len(line) == 129 and line.endswith(b"\n"), "signer refused operation")
        return line[:-1].decode()


class TestAuthority(Authority):
    """Ephemeral public identities on a disposable registry only."""

    def __init__(self, artifact):
        self.keys = {
            k: Ed25519PrivateKey.generate() for k in ("caller", "identity", "approval")
        }

        def did(role):
            key = self.keys[role].public_key().public_bytes_raw()
            return "did:key:z" + base58.b58encode(bytes([237, 1]) + key).decode()

        self.document = {
            "project": "harness-fidelity",
            "agent": did("identity"),
            "caller": did("caller"),
            "approver": did("approval"),
            "artifact": artifact,
            "operations": ["provision", "resolve", "activate", "launch"],
            "generation": 1,
            "expires": int(time.time()) + 1800,
        }

    def policy(self):
        return encode(self.document)

    @contextmanager
    def guard(self):
        yield

    def sign(self, role, message):
        return self.keys[role].sign(message.encode()).hex()


class Invocation:
    def __init__(self, authority, request):
        self.authority = authority
        self.nonce = secrets.token_hex(32)
        self.start = time.monotonic()
        self.snapshot = authority.policy()
        self.action = request["action"]["op"]
        raw = encode(request)

        def proof(role):
            digest_hex = digest(self.snapshot.encode())
            message = f"trogon.registry.v1\n{role}\n{self.nonce}\n{digest_hex}\n{raw}"
            return authority.sign(role, message)

        self.envelope = {"request": raw, "caller": proof("caller")}
        if self.action == "register":
            role = "approval" if request["count"] else "identity"
            self.envelope[role] = proof(role)

    def execute(self, host, events):
        return host.invoke(
            "registry-" + encode(self.envelope),
            nonce=self.nonce,
            events=events,
            policy=self.authority.policy,
        )

    @contextmanager
    def commit(self):
        with self.authority.guard():
            if (
                time.monotonic() - self.start >= 60
                or self.authority.policy() != self.snapshot
                or json.loads(self.snapshot, object_pairs_hook=_unique)["expires"]
                <= time.time()
            ):
                raise Failure("policy withdrawn before commit")
            yield
