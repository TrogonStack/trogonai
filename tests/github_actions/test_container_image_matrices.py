"""Exercise the image catalog CLI used by both publisher jobs."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / ".config/mise/tasks/github/workflows/container-artifacts/image-matrices"


class ImageMatricesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.catalog = self.root / "devops/docker/images"
        self.output = self.root / "github-output"

    def image(self, service, descriptor=None, *, dockerfile=True):
        directory = self.catalog / service
        directory.mkdir(parents=True, exist_ok=True)
        if dockerfile:
            (directory / "Dockerfile").touch()
        if descriptor is not None:
            (directory / "image.json").write_text(descriptor, encoding="utf-8")

    def matrices(self, root=None, *, write_output=False):
        env = dict(os.environ, MISE_PROJECT_ROOT=str(root or self.root))
        env.pop("GITHUB_OUTPUT", None)
        if write_output:
            env["GITHUB_OUTPUT"] = str(self.output)
        return subprocess.run(
            [sys.executable, str(TASK)], env=env, text=True, capture_output=True
        )

    def test_explicit_descriptors_produce_both_matrices(self):
        self.image("tools", '{"kind":"tooling"}')
        self.image("developer-only")
        self.image("sandbox-worker", '{"kind":"rust"}')

        result = self.matrices(write_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        matrices = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
        self.assertEqual(json.loads(matrices["images"]), {"include": [
            {"service": "sandbox-worker", "tooling": False},
            {"service": "tools", "tooling": True},
        ]})
        self.assertEqual(json.loads(matrices["binary"]), {"include": [
            {"service": "sandbox-worker", "arch": arch, "runner": runner,
             "binaries": "sandbox-worker:sandbox-worker", "tools": "rust"}
            for arch, runner in [("amd64", "ubuntu-24.04"), ("arm64", "ubuntu-24.04-arm")]
        ]})

    def test_repository_catalog_preserves_provider_and_build_overrides(self):
        result = self.matrices(ROOT)
        self.assertEqual(result.returncode, 0, result.stderr)
        matrices = json.loads(result.stdout)
        images = {row["service"]: row["tooling"] for row in matrices["images"]["include"]}
        amd64 = {row["service"]: row for row in matrices["binary"]["include"] if row["arch"] == "amd64"}

        for service in ("trogon-sandbox-celesto-worker", "trogon-sandbox-instabox-worker", "trogon-sandbox-virtax-worker"):
            self.assertFalse(images[service])
            self.assertEqual(amd64[service]["binaries"], f"{service}:{service}")
        for service in ("sandbox-agent", "sandbox-browser"):
            self.assertTrue(images[service])
            self.assertNotIn(service, amd64)
        self.assertEqual(amd64["trogonai-gateway"]["binaries"], "trogon-gateway:trogon-gateway")
        self.assertEqual(amd64["trogonai-board"]["binaries"], "board-server:board-server")
        self.assertEqual(amd64["trogonai-board"]["tools"], "rust buf")
        self.assertFalse(images["trogon-team-rpc"])
        self.assertEqual(amd64["trogon-team-rpc"]["binaries"], "trogon-team-rpc:trogon-team-rpc")
        self.assertEqual(amd64["trogon-team-rpc"]["tools"], "rust")
        self.assertFalse(images["trogon-team-hierarchy"])
        self.assertEqual(amd64["trogon-team-hierarchy"]["binaries"].split(), [
            "trogon-team-rpc:project-lifecycle-feed",
            "trogon-team-rpc:agent-placement",
        ])
        self.assertEqual(amd64["trogon-team-hierarchy"]["tools"], "rust")
        self.assertFalse(images["trogon-team-review-grant"])
        self.assertEqual(
            amd64["trogon-team-review-grant"]["binaries"],
            "trogon-team-rpc:team-review-grant",
        )
        self.assertEqual(amd64["trogon-team-review-grant"]["tools"], "rust")
        self.assertFalse(images["trogon-team-peer"])
        self.assertEqual(
            amd64["trogon-team-peer"]["binaries"],
            "trogon-team-rpc:team-peer",
        )
        self.assertEqual(amd64["trogon-team-peer"]["tools"], "rust")
        self.assertEqual(amd64["trogon-sandbox-subprocess-worker"]["binaries"].split(), [
            "trogon-sandbox-subprocess-worker:trogon-sandbox-subprocess-worker",
            "trogon-sandbox-egress-proxy:trogon-sandbox-egress-proxyd",
        ])
        self.assertEqual(amd64["trogon-sandbox-wasmkernel-worker"]["binaries"].split(), [
            "trogon-sandbox-wasmkernel-worker:trogon-sandbox-wasmkernel-worker",
            "trogon-sandbox-wasmkernel-host:trogon-sandbox-wasmkernel-host",
        ])

    def test_same_crate_can_publish_two_distinct_binaries(self):
        self.image(
            "hierarchy-owner",
            '{"kind":"rust","binaries":["owner-crate:feed","owner-crate:placement"]}',
        )

        result = self.matrices(write_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        matrices = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
        self.assertEqual(json.loads(matrices["images"]), {"include": [
            {"service": "hierarchy-owner", "tooling": False},
        ]})
        self.assertEqual(json.loads(matrices["binary"]), {"include": [
            {"service": "hierarchy-owner", "arch": arch, "runner": runner,
             "binaries": "owner-crate:feed owner-crate:placement", "tools": "rust"}
            for arch, runner in [("amd64", "ubuntu-24.04"), ("arm64", "ubuntu-24.04-arm")]
        ]})

    def test_invalid_catalog_writes_no_partial_outputs(self):
        self.image("a-worker", '{"kind":"rust"}')
        cases = [
            ('{"kind":"rust"}', False, "missing Dockerfile"),
            ('{"kind":"tooling","tools":["rust"]}', True, "tooling images accept only kind"),
            ('{"kind":"rust","binaries":["a:same","b:same"]}', True, "distinct output names"),
            ('{"kind":"rust","binaries":["a:../escape"]}', True, "package:binary"),
            ('{"kind":"rust","tools":["rust","unknown"]}', True, "tools must be"),
            ('{"kind":"rust","kind":"tooling"}', True, "duplicate key"),
        ]
        for descriptor, dockerfile, diagnostic in cases:
            with self.subTest(diagnostic=diagnostic):
                self.image("z-worker", descriptor, dockerfile=dockerfile)
                result = self.matrices(write_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(diagnostic, result.stderr)
                self.assertFalse(self.output.exists())
