# /// script
# dependencies = ["wasmtime==46.0.1", "cryptography==51.0.1", "base58==2.1.1"]
# ///
"""Register and run a WASM agent with protected JetStream storage."""

import argparse
import json
import os
import subprocess
import time
from pathlib import Path

import hosted
import registry_checks
import run
from authorization import Authority, Invocation, TestAuthority
from prove import Failure, require

BRIDGE = run.REPO / "rsworkspace/target/debug/examples/agent_registry_io"


class Registry:
    def __init__(self, bridge, agent, host, authority):
        self.bridge = bridge
        self.agent = agent
        self.host = host
        self.artifact = host.artifact
        self.authority = authority

    def io(self, op, **fields):
        request = json.dumps({"op": op, **fields}, allow_nan=False)
        self.bridge.stdin.write(request + "\n")
        self.bridge.stdin.flush()
        line = self.bridge.stdout.readline()
        require(line, "storage transport unavailable")
        result = json.loads(line, object_pairs_hook=run._unique)
        require("error" not in result, "storage refused operation")
        return result

    def events(self, count):
        require(0 <= count <= 4096, "invalid storage event count")
        for _ in range(count):
            line = self.bridge.stdout.readline(524298)
            require(line.endswith("\n"), "incomplete event frame")
            yield bytes.fromhex(line)

    def history(self):
        header = self.io("history", agent=self.agent)
        return header | {
            "hashes": [run.digest(event) for event in self.events(header["count"])]
        }

    def request(self, header, op, **fields):
        return {
            "agent": self.agent,
            "artifact": self.artifact,
            "count": header["count"],
            "position": header["position"],
            "action": dict(op=op, **fields),
        }

    def invoke(self, op, **fields):
        header = self.io("history", agent=self.agent)
        stream = self.events(header["count"])
        try:
            invocation = Invocation(self.authority, self.request(header, op, **fields))
            result = invocation.execute(self.host, stream)
        finally:
            # An early refusal may precede any reads. Drain the declared frames
            # before treating the following line as another RPC response.
            for _ in stream:
                pass
        if "error" in result:
            require(set(result) == {"error"}, "unexpected effects")
            raise Refused("WASM refused " + op)
        with invocation.commit():
            if op == "register":
                written = self.io(
                    "append",
                    agent=self.agent,
                    position=header["position"],
                    event=result["event"],
                    artifact=result["artifact"],
                )
                result.update(position=written["position"], count=header["count"] + 1)
            elif op == "resolve":
                result.update(self.io("lookup", reference=result["reference"]))
        return result

    def register(self, registration, proposal):
        change = self.invoke("register", registration=registration, proposal=proposal)
        header = self.history()
        require(
            header["position"] == change["position"]
            and header["count"] == change["count"]
            and header["hashes"][-1] == run.digest(bytes.fromhex(change["event"])),
            "registration changed before confirmation",
        )
        revision, stored = self.resolve()
        require(
            revision == change["revision"] and stored == change["artifact"],
            "registration readback mismatch",
        )
        return revision

    def resolve(self, revision=None):
        selected = self.invoke("resolve", revision=revision)
        return selected["revision"], selected["artifact"]

    def launch(self, first=None):
        revision, configuration = self.resolve(first["revision"] if first else None)
        continuation = (
            {k: first[k] for k in ("plan", "checkpoint", "receipt")} if first else {}
        )
        turn = self.invoke(
            "launch",
            revision=revision,
            configuration=configuration,
            **continuation,
        )
        require(
            turn["passed"]
            and turn["agent"] == self.agent
            and turn["revision"] == revision
            and turn["resume"] == bool(first)
            and turn["workspace_verified"],
            "invalid guest evidence",
        )
        require(
            sum(f["type"] == "FileChanged" for f in turn["facts"]) == int(not first),
            "unexpected write count",
        )
        if first:
            require(
                turn["plan"] == first["plan"]
                and turn["settings"] == first["settings"]
                and not turn["mutate"],
                "restart changed the plan or grants",
            )
        else:
            require(turn["checkpoint"] and turn["receipt"], "missing checkpoint")
        return turn


class Refused(Failure):
    """The guest explicitly refused the command."""


def refuse(label, operation):
    try:
        operation()
    except Refused:
        print("PASS refused", label, flush=True)
        return
    raise Failure("accepted " + label)


def prove(registry):
    initial = run.load(run.ROOT / "hybrid.json")
    next_reg = initial | {
        "revision": 2,
        "settings": initial["settings"] | {"command": "Pi"},
    }
    registry_checks.proofs(registry, initial)
    refuse("missing agent", lambda: registry.launch())
    registry.register(initial, None)
    first = registry.launch()
    require(first["settings"] == initial["settings"], "first settings changed")
    _, old_config = registry.resolve()
    header = registry.io("history", agent=registry.agent)
    (genesis,) = registry.events(header["count"])
    registry_checks.activation(
        registry, next_reg, genesis, header["position"], old_config
    )
    registry_checks.limits(registry, genesis)
    print("PASS provision and edit at revision 1", flush=True)
    refuse("reused revision", lambda: registry.register(initial, "duplicate"))
    refuse("revision gap", lambda: registry.register(next_reg | {"revision": 3}, "gap"))
    refuse("missing proposal", lambda: registry.register(next_reg, None))
    registry.register(next_reg, "change-command")
    history = registry.history()
    refuse(
        "reused proposal",
        lambda: registry.register(next_reg | {"revision": 3}, "change-command"),
    )
    refuse(
        "stale launch",
        lambda: registry.invoke("launch", revision=1, configuration=old_config),
    )
    refuse(
        "substituted artifact",
        lambda: registry.invoke("launch", revision=2, configuration=old_config),
    )
    second = registry.launch()
    require(
        second["revision"] == 2
        and second["settings"] == next_reg["settings"]
        and second["plan"] != first["plan"],
        "new session used old plan",
    )
    require(
        first["requests"][0]["tools"][1]["input_schema"]["required"]
        == ["command", "description"]
        and second["requests"][0]["tools"][1]["input_schema"]["required"]
        == ["command"],
        "command presentation unchanged",
    )
    refuse(
        "switched plan",
        lambda: registry.launch(first | {"revision": 2, "plan": second["plan"]}),
    )
    registry.launch(first)
    registry.launch(second)
    require(registry.history() == history, "read-only operations changed history")
    print("PASS new session at revision 2 and pinned restarts at 1 and 2", flush=True)
    return {
        "revisions": [1, 2],
        "turns": 4,
        "plans": [run.digest(bytes.fromhex(t["plan"])) for t in (first, second)],
        "events": history["hashes"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("prove", help="use disposable storage only")
    register = commands.add_parser("register")
    register.add_argument("agent", help="Ed25519 did:key")
    register.add_argument("registration", type=Path)
    register.add_argument("--proposal", help="approved proposal ID for activation")
    commands.add_parser("run").add_argument("agent")
    parser.add_argument("--policy", type=Path)
    for role in ("caller", "identity", "approval"):
        parser.add_argument("--" + role + "-socket", type=Path)
    args = parser.parse_args()
    testing = args.command == "prove"
    os.umask(0o077)
    started = time.time()
    try:
        if not testing and not (args.policy and args.caller_socket):
            parser.error("configured registry requires --policy and --caller-socket")
        host = hosted.Hosted()
        artifacts = host.artifacts
        artifact = host.artifact
        if testing:
            authority = TestAuthority(artifact)
            agent = authority.document["agent"]
        else:
            authority = Authority(
                args.policy,
                {
                    role: getattr(args, role + "_socket")
                    for role in ("caller", "identity", "approval")
                },
            )
            agent = args.agent
        revision, changes = run.output("git", "rev-parse", "HEAD"), run.sources()
        with subprocess.Popen(
            [BRIDGE, *(["--test-server"] if testing else [])],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        ) as bridge:
            registry = Registry(bridge, agent, host, authority)
            if testing:
                evidence = prove(registry)
            elif args.command == "register":
                number = registry.register(run.load(args.registration), args.proposal)
                print("Registered revision", number)
            else:
                first = registry.launch()
                registry.launch(first)
                print(
                    "Edit and read-only restart passed on revision", first["revision"]
                )
        require(bridge.returncode == 0, "storage transport failed")
        if testing:
            require(
                revision == run.output("git", "rev-parse", "HEAD")
                and changes == run.sources()
                and run.digest(hosted.WASM.read_bytes()) == artifact,
                "inputs changed during proof",
            )
            path = (
                run.REPO
                / ".trogonai/analysis"
                / f"wasm-registration-{time.time_ns()}.internal.trogonai.md"
            )
            path.parent.mkdir(exist_ok=True, parents=True)
            with path.open("x") as capture:
                json.dump(
                    dict(
                        started=started,
                        finished=time.time(),
                        revision=revision,
                        changes=changes,
                        artifacts=artifacts,
                        fuel=hosted.FUEL,
                        runtime="wasmtime-py 46.0.1",
                        **evidence,
                    ),
                    capture,
                )
            print("Private evidence", path.name)
    except (
        Failure,
        OSError,
        RuntimeError,
        ValueError,
        TypeError,
        KeyError,
        subprocess.SubprocessError,
    ) as error:
        print(
            "FAIL", str(error) if isinstance(error, Failure) else type(error).__name__
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
