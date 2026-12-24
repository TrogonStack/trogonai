"""Inspect a reviewed Scheduler source, compile its guest or verify a signed build."""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from build_component import (
    RECIPE,
    RESUME,
    committed,
    dependencies,
    environment,
    file_bytes,
    git,
)
from local import ROOT, Rejected, digest, encode, require, run, save

HERE = Path(__file__).resolve().parent
NAMESPACE = "trogonai.scheduler.build.v1"
SIGNER = "workflow-builder"
DIGESTS = {"policy", "candidate_ref", "plan_ref", "source", "candidate_digest", "builder_key"}
FIELDS = DIGESTS | {"project", "incarnation", "build_key", "revision", "commit"}
COMPONENT = "schedules.wasm"
PROVENANCE = "provenance.json"


def unique(pairs):
    record = dict(pairs)
    require(len(record) == len(pairs), "duplicate JSON field")
    return record


def read_request(path):
    data = sys.stdin.buffer.read(16385) if str(path) == "-" else file_bytes(path, 16384)
    require(len(data) <= 16384, "oversized build request")
    value = json.loads(data, object_pairs_hook=unique)
    require(isinstance(value, dict) and value.keys() == FIELDS
            and all(isinstance(x, str) and x.isascii() and x.isprintable() and 0 < len(x) <= 256
                    for x in value.values())
            and all(re.fullmatch("[0-9a-f]{64}", value[k]) for k in DIGESTS)
            and all(re.fullmatch("[0-9a-f]{40}", value[k]) for k in ("revision", "commit"))
            and not value["project"].startswith("rehearsal-") and value["build_key"] == "scheduler-build",
            "invalid Scheduler build request")
    return value


def public_key(path, expected):
    raw = file_bytes(path, 8192)
    require(digest(raw) == expected, "wrong builder public key")
    line = raw.decode().strip()
    require(re.fullmatch(r"ssh-ed25519 [a-zA-Z0-9+/=]+(?: [^\r\n]*)?", line),
            "supply one OpenSSH Ed25519 public key")
    return " ".join(line.split(" ")[:2]).encode()


def sign(key, statement):
    require(os.environ.get("SSH_AUTH_SOCK"), "builder SSH agent unavailable")
    with tempfile.TemporaryDirectory() as scratch:
        public = Path(scratch) / "builder.pub"
        save(public, key + b"\n")
        env = {"PATH": os.environ["PATH"], "HOME": scratch, "SSH_AUTH_SOCK": os.environ["SSH_AUTH_SOCK"]}
        return run(["ssh-keygen", "-Y", "sign", "-n", NAMESPACE, "-f", public],
                   env=env, data=encode(statement), timeout=120).decode()


def verify_signature(key, statement, signed):
    require(isinstance(signed, str) and 0 < len(signed) < 4096, "invalid build signature")
    with tempfile.TemporaryDirectory() as scratch:
        folder = Path(scratch)
        save(folder / "allow", SIGNER.encode() + b" " + key + b"\n")
        save(folder / "signature", signed.encode())
        run(["ssh-keygen", "-Y", "verify", "-f", folder / "allow", "-I", SIGNER,
             "-n", NAMESPACE, "-s", folder / "signature"],
            env={"PATH": os.environ["PATH"], "HOME": scratch}, data=encode(statement))


def inspect(args, revision, candidate_digest, source):
    commit = committed(args.checkout, args.products, revision, candidate_digest)
    require(re.fullmatch("[0-9a-f]{64}", source), "expected a source receipt digest")
    env = environment()
    if "AENEAS_DIR" in os.environ:
        env["AENEAS_DIR"] = os.environ["AENEAS_DIR"]
    try:
        return json.loads(run(["mise", "exec", "github:leanprover/lean4@4.35.0-rc4", "--",
                               "python3", "-IBS", HERE / "build_proof.py", args.checkout,
                               args.evidence, source, commit, candidate_digest], env=env, timeout=120))
    except Rejected as error:
        raise Rejected("candidate proof or toolchain does not match the source receipt") from error


def validate_request(args, request):
    proof = inspect(args, request["revision"], request["candidate_digest"], request["source"])
    require(proof["commit"] == request["commit"], "build request references a different candidate commit")
    tree = git(ROOT, "rev-parse", request["revision"] + "^{tree}").decode().strip()
    identity = {"revision": request["revision"], "tree": tree, "path": RESUME,
                "candidate_digest": request["candidate_digest"]}
    require(digest(encode(identity)) == request["candidate_ref"], "build request references a different candidate")
    return public_key(args.builder_key, request["builder_key"])


def statement(request, tools, artifact, checkout):
    require(isinstance(tools, dict) and tools.keys() == {"rustc", "cargo", "component"}
            and all(isinstance(t, str) and 0 < len(t) <= 1024 for t in tools.values()), "invalid build tools")
    require(artifact.startswith(b"\0asm\r\0\1\0"), "expected a Wasm component")
    return {"schema": NAMESPACE, "builder": SIGNER, "request": request, "request_digest": digest(encode(request)),
            "tree": git(checkout, "rev-parse", request["commit"] + "^{tree}").decode().strip(),
            "dependencies": dependencies(ROOT, request["revision"]), "tools": tools, "recipe": RECIPE,
            "artifact": digest(artifact)}


def verify(args, request, key):
    data = file_bytes(args.output / PROVENANCE, 32768)
    envelope = json.loads(data, object_pairs_hook=unique)
    require(isinstance(envelope, dict) and envelope.keys() == {"statement", "signature"}
            and encode(envelope) == data, "expected canonical build provenance")
    claimed = envelope["statement"]
    require(claimed["request"] == request, "build request has changed")
    artifact = file_bytes(args.output / COMPONENT, 64 << 20)
    expected = statement(request, claimed["tools"], artifact, args.checkout)
    require(encode(expected) == encode(claimed), "build statement does not match the approved request or artifact")
    verify_signature(key, expected, envelope["signature"])
    return envelope


def release(args):
    request = read_request(args.request)
    key = validate_request(args, request)
    if args.action == "compile":
        require(os.environ.get("SSH_AUTH_SOCK"), "builder SSH agent unavailable")
        args.output.mkdir(mode=0o700, exist_ok=False)
        out = args.output / COMPONENT
        compiled = json.loads(run(["mise", "exec", "--", "python3", "-B", HERE / "build_component.py",
                                args.products / "candidate.rs", out], env=environment(),
                               data=encode(request), timeout=2700))
        require(key == validate_request(args, request), "reviewed inputs changed during the build")
        body = statement(request, compiled["tools"], file_bytes(out, 64 << 20), args.checkout)
        require(body["artifact"] == compiled["artifact"], "build output changed before signing")
        save(args.output / PROVENANCE, encode({"statement": body, "signature": sign(key, body)}))
    require(not args.output.is_symlink() and args.output.is_dir(), "expected an existing private build directory")
    return verify(args, request, key)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    common = argparse.ArgumentParser(add_help=False)
    for option in ("checkout", "products", "evidence"):
        common.add_argument("--" + option, type=lambda p: Path(p).absolute(), required=True)
    commands = parser.add_subparsers(dest="action", required=True)
    source = commands.add_parser("inspect", parents=[common])
    for option in ("revision", "candidate-digest", "source"):
        source.add_argument("--" + option, required=True)
    for name in ("compile", "verify"):
        build = commands.add_parser(name, parents=[common])
        build.add_argument("--builder-key", required=True, type=Path)
        build.add_argument("--request", required=True, type=Path)
        build.add_argument("--output", required=True, type=lambda p: Path(p).absolute())
    args = parser.parse_args()
    os.umask(0o077)
    try:
        result = (inspect(args, args.revision, args.candidate_digest, args.source)
                  if args.action == "inspect" else release(args))
        print(encode(result).decode())
    except Rejected as error:
        parser.exit(1, f"Build refused: {error}\n")
    except (OSError, TypeError, ValueError, KeyError, subprocess.SubprocessError):
        parser.exit(1, "Build refused: check approved input files and build tools\n")


if __name__ == "__main__":
    main()
