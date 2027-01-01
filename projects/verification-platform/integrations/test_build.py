"""Authenticate guest builds without reading the operator's SSH agent."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
try:
    import build
    import build_component
    from local import ROOT, Rejected, digest, encode, run
finally:
    sys.path.pop(0)


@contextmanager
def builder():
    with tempfile.TemporaryDirectory() as home:
        sock = Path(home) / "sock"
        env = {"PATH": os.environ["PATH"], "HOME": home, "SSH_AUTH_SOCK": str(sock)}
        with subprocess.Popen(["ssh-agent", "-D", "-a", sock], env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as service:
            try:
                for _ in range(120):
                    if sock.is_socket():
                        break
                    time.sleep(0.025)
                if not sock.is_socket():
                    raise RuntimeError("Disposable SSH agent did not start")
                with subprocess.Popen(["openssl", "genpkey", "-algorithm", "Ed25519"],
                                      env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as key:
                    subprocess.run(["ssh-add", "-"], env=env, stdin=key.stdout, capture_output=True,
                                   timeout=10, check=True)
                    if key.wait(timeout=10) != 0:
                        raise RuntimeError("Disposable signing identity unavailable")
                public = Path(home) / "builder.pub"
                public.write_bytes(run(["ssh-add", "-L"], env=env))
                with patch.dict(os.environ, {"SSH_AUTH_SOCK": str(sock)}):
                    yield public
            finally:
                service.terminate()
                service.wait(timeout=10)


def request():
    return {"project": "test-scheduler", "incarnation": "123.456", "build_key": "scheduler-build",
            "revision": "0" * 40, "commit": "1" * 40, **{k: digest(k.encode()) for k in build.DIGESTS}}


class BuildTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.path = self.root / "request.json"

    def test_strict_request_shape(self):
        expected = request()
        self.path.write_text(json.dumps(expected, indent=2))
        self.assertEqual(build.read_request(self.path), expected)
        for update in ({"revision": "main"}, {"project": "rehearsal-project"}, {"build_key": "other"},
                       {"source": "0"}, {"plan_ref": 7}, {"new": "field"}, {"commit": "../relative"}):
            self.path.write_bytes(encode({**expected, **update}))
            with self.assertRaises(Rejected):
                build.read_request(self.path)
        self.path.write_bytes(b'{"commit":"other",' + encode(expected)[1:])
        with self.assertRaises(Rejected):
            build.read_request(self.path)

    def test_build_environment_separates_signing(self):
        with patch.dict(os.environ, {"SSH_AUTH_SOCK": "unused", "RUSTC_WRAPPER": "other",
                                     "CARGO_NET_OFFLINE": "false"}):
            self.assertTrue({"SSH_AUTH_SOCK", "RUSTC_WRAPPER", "CARGO_NET_OFFLINE"}.isdisjoint(
                build_component.environment()))
        with patch.dict(os.environ, {"SSH_AUTH_SOCK": ""}), self.assertRaises(Rejected):
            build.sign(b"unused", {})

    def test_guest_build_packages_and_validates_the_component_in_the_signed_recipe(self):
        workspace = self.root / "rsworkspace"
        inputs = {}
        for name in build_component.INPUTS:
            path = workspace / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"trusted input")
            inputs[name] = digest(path.read_bytes())
        artifact = b"\0asm\r\0\1\0"
        commands = []

        def invoke(argv, *, cwd, env, **kwargs):
            self.assertEqual(cwd, workspace)
            self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
            if argv[1] in ("-V", "-Vv", "--version"):
                return argv[0].encode()
            commands.append(argv)
            if argv[:2] == ["cargo", "build"]:
                core = cwd / build_component.CORE
                core.parent.mkdir(parents=True)
                core.write_bytes(b"core module")
            elif argv[:3] == ["wasm-tools", "component", "new"]:
                self.assertEqual((cwd / argv[3]).read_bytes(), b"core module")
                (cwd / argv[-1]).write_bytes(artifact)
            elif argv[:2] == ["wasm-tools", "validate"]:
                self.assertEqual((cwd / argv[2]).read_bytes(), artifact)

        with patch.object(build_component, "run", side_effect=invoke):
            binary, tools = build_component.compile_guest(self.root, inputs)
        self.assertEqual(binary, artifact)
        self.assertEqual(tools["component"], "wasm-tools")
        self.assertEqual(commands, build.RECIPE)
        self.assertEqual(commands[-1], ["wasm-tools", "validate", build_component.COMPONENT])

    def test_only_committed_candidate_allowed(self):
        source = self.root / build_component.RESUME
        source.parent.mkdir(parents=True)
        submitted = self.root / "candidate.rs"
        submitted.write_bytes(b"changed")
        source.write_bytes(submitted.read_bytes())
        revision, candidate = "0" * 40, digest(submitted.read_bytes())
        paths = build_component.RESUME.encode() + b"\0"
        responses = [revision.encode(), b"", b"1" * 40, b"", b"", paths, b"100644 blob ", b"changed"]
        for index, data in [(0, b"other"), (1, b" M Cargo.lock"), (3, b" M path"),
                            (5, paths + b"extra\0"), (6, b"120000 blob "), (7, b"different")]:
            with patch.object(build_component, "git", side_effect=responses[:index] + [data]), self.assertRaises(Rejected):
                build_component.committed(self.root, self.root, revision, candidate)
        with patch.object(build_component, "git", side_effect=responses):
            self.assertEqual(build_component.committed(self.root, self.root, revision, candidate), "1" * 40)
        submitted.unlink()
        submitted.symlink_to(source)
        with patch.object(build_component, "git", side_effect=responses), self.assertRaises(Rejected):
            build_component.committed(self.root, self.root, revision, candidate)

    @unittest.skipUnless(all(shutil.which(t) for t in ("ssh-add", "ssh-agent", "ssh-keygen", "openssl")),
                         "OpenSSH and OpenSSL required")
    def test_signed_component_and_request_are_indivisible(self):
        args = SimpleNamespace(output=self.root, checkout=ROOT)
        revision = build_component.git(ROOT, "rev-parse", "HEAD").decode().strip()
        artifact = b"\0asm\r\0\1\0"
        tools = {"rustc": "rustc test", "component": "wasm-tools test", "cargo": "cargo test"}
        with builder() as public:
            pin = digest(public.read_bytes())
            key = build.public_key(public, pin)
            with self.assertRaises(Rejected):
                build.public_key(public, "1" * 64)
            binding = dict(request(), revision=revision, commit=revision, builder_key=pin)
            body = build.statement(binding, tools, artifact, ROOT)
            signature = build.sign(key, body)

        envelope = {"statement": body, "signature": signature}
        packet = self.root / build.PROVENANCE
        packet.write_bytes(encode(envelope))
        wasm = self.root / build.COMPONENT
        wasm.write_bytes(artifact)
        self.assertEqual(build.verify(args, binding, key), envelope)
        packet.write_bytes(encode(dict(envelope, signature=None)))
        with patch.object(build, "sign") as sign, self.assertRaises(Rejected):
            build.verify(args, binding, key)
        sign.assert_not_called()
        packet.write_bytes(encode(envelope))
        for field in build.FIELDS:
            with self.assertRaises(Rejected):
                build.verify(args, {**binding, field: "different"}, key)
        wasm.write_bytes(artifact + b"other")
        with self.assertRaises(Rejected):
            build.verify(args, binding, key)
        changed = dict(body, artifact=digest(wasm.read_bytes()))
        packet.write_bytes(encode(dict(envelope, statement=changed)))
        with self.assertRaises(Rejected):
            build.verify(args, binding, key)


if __name__ == "__main__":
    unittest.main()
