import json
import os
import re
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import repository_cli as cli
import repository_preflight as preflight
import repository_scheduler as scheduler
from test_evidence import transcript
from test_repository_checks import HYDRO, LEAN, TLC


class RepositoryPreflightTest(unittest.TestCase):
    def setUp(self):
        self.repo = SimpleNamespace(profile="checks", checks=[LEAN, TLC, HYDRO, dict(LEAN, id="second")])
        self.pins = preflight.diagnostics.pins()
        self.cache = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "CI": "",
                    "GITHUB_ACTIONS": "",
                    "DOCKER_HOST": "",
                    "XDG_CACHE_HOME": str(self.cache),
                },
            )
        )
        self.launch = self.enterContext(patch.object(preflight.ev, "run_bounded", side_effect=self.probe))

    def probe(self, args, timeout, env):
        self.assertEqual(timeout, 3)
        self.assertEqual(env["MISE_OFFLINE"], "1")
        for name in ("MISE_AUTO_INSTALL", "MISE_EXEC_AUTO_INSTALL", "RUSTUP_AUTO_INSTALL"):
            self.assertEqual(env[name], "0")
        self.assertTrue({"SSH_AUTH_SOCK", "GITHUB_TOKEN", "DOCKER_HOST"}.isdisjoint(env))
        if args == ("mise", "--version"):
            return b"2026.12.6 macos-arm64\n"
        if args == ("mise", "exec", preflight.ev.TOOLCHAIN, "--", "lean", "--version"):
            return f"Lean (version {self.pins['lean']}, private build details)".encode()
        if args[:-2] == ("mise", "-C", str(preflight.HYDRO), "exec", "--"):
            self.assertIn(args[-2], ("rustc", "cargo"))
            self.assertEqual(args[-1], "--version")
            return f"{args[-2]} {self.pins['hydro-rust']} (private build details)".encode()
        if args == ("docker", "--version"):
            return b"Docker version 28.1.0, build private"
        if args == ("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"):
            return b"unix:///private/socket"
        if args[:3] == ("docker", "--host", "unix:///private/socket"):
            if args[3:] == ("version", "--format", "{{.Server.Version}}"):
                return b"28.1.0"
            if args[3:-1] == ("image", "inspect", "--format", "{{.Id}}"):
                self.assertRegex(args[-1], r"^eclipse-temurin@sha256:[0-9a-f]{64}$")
                return b"sha256:" + b"1" * 64
        self.fail("Unexpected probe")

    def inspect(self, only=None, ready=False):
        result = preflight.inspect(self.repo, only)
        self.assertEqual(result["stage"], "preflight")
        self.assertIs(result["ready"], ready)
        self.assertNotIn("private", json.dumps(result))
        self.assertNotIn(str(self.cache), json.dumps(result))
        rows = {}
        for row in result["tools"]:
            self.assertEqual(row.keys(), {"name", "required", "actual", "ready", "advice"})
            self.assertIsInstance(row["ready"], bool)
            self.assertTrue(all(isinstance(v, str) for k, v in row.items() if k != "ready"))
            self.assertEqual(bool(row["advice"]), not row["ready"])
            self.assertNotIn(row["name"], rows)
            rows[row["name"]] = row
        return rows

    def test_selection_is_by_id_and_never_launches_other_producers(self):
        rows = self.inspect("removal", ready=True)
        self.assertEqual(set(rows), {"mise", "lean"})
        self.assertEqual(rows["lean"]["actual"], self.pins["lean"])
        self.assertEqual(self.launch.call_count, 2)
        for invalid in ("lean", "", "unknown"):
            with self.assertRaisesRegex(ValueError, "check ID"):
                preflight.inspect(self.repo, invalid)
        self.repo.profile = "scheduler"
        with self.assertRaisesRegex(ValueError, "checks profile"):
            preflight.inspect(self.repo, "removal")
        self.assertEqual(self.launch.call_count, 2)

    def scheduler_inputs(self):
        self.repo = SimpleNamespace(
            profile="scheduler", root=self.cache, session=self.cache / "state/head", project="scheduler-local"
        )
        self.store = self.cache / ".trogonai/verification/evidence"
        self.enterContext(patch.object(scheduler.release, "ROOT", self.cache))
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "ATLAS_CHECKOUT": str(self.cache / "atlas"),
                    "AENEAS_DIR": str(self.cache / "proof"),
                    "VERIFY_MODEL_FILE": str(self.cache / "model"),
                    "PATH": str(self.cache / "bin"),
                },
                clear=True,
            )
        )
        for name in (
            "atlas/rsworkspace/target/debug/trogon-atlas",
            "proof/charon",
            "proof/charon-driver",
            "rsworkspace/target/debug/board-dev",
            "rsworkspace/target/debug/trogonai-agent",
            "rsworkspace/target/debug/trogon-verification",
            "bin/nats-server",
            "bin/llama-server",
            "bin/rustfmt",
            "bin/cargo",
            "bin/rustup",
            "bin/mise",
            "bin/openssl",
            "bin/ssh-keygen",
            "bin/git",
        ):
            binary = self.cache / name
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(b"not executed")
            binary.chmod(0o700)
        self.components = self.cache / "rsworkspace/target/components"
        self.components.mkdir()
        manifest = preflight.ev.ROOT / "rsworkspace/crates/harness/trogonai-harness-cli/tool_components/constants.rs"
        self.file_tools = re.findall(r'"(trogonai-[a-z-]+\.wasm)"', manifest.read_text())
        self.assertTrue(self.file_tools)
        for name in self.file_tools:
            (self.components / name).write_bytes(b"\0asm" + bytes(4))
        (self.cache / "model").write_bytes(b"GGUF" + bytes(20))

    def collect_design(self):
        name = preflight.ev.owner.JOURNAL
        with patch.object(preflight.ev, "execute", return_value=transcript(name).encode()):
            return preflight.ev.collect(self.store, name, 1)

    def test_scheduler_preflight_accepts_signed_import_with_only_the_atlas_cli(self):
        self.scheduler_inputs()
        self.collect_design()
        atlas = self.cache / "atlas/rsworkspace/target/debug"
        self.assertFalse((atlas / "trogon-atlas-server").exists())
        with (
            patch("sys.argv", ["trogon", str(self.cache), "verify", "preflight"]),
            patch.object(cli, "locate", return_value=(self.cache, self.repo.session.parent)),
            patch.object(cli.Project, "load", return_value=self.repo),
            patch("subprocess.Popen") as launch,
        ):
            self.assertTrue(cli.dispatch(cli.parse())["ready"])
            scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
            (atlas / "trogon-atlas").chmod(0o600)
            self.assertFalse(self.inspect()["ATLAS_CHECKOUT"]["ready"])
            launch.assert_not_called()
        self.assertFalse(self.repo.session.parent.exists())

    def test_scheduler_checks_every_component_in_the_harness_directory(self):
        self.scheduler_inputs()
        self.collect_design()
        rows = self.inspect(ready=True)
        self.assertCountEqual([name for name in rows if name.endswith(".wasm")], self.file_tools)
        for name in self.file_tools:
            with self.subTest(component=name):
                component = self.components / name
                component.unlink()
                try:
                    failed = [tool for tool, row in self.inspect().items() if not row["ready"]]
                    self.assertEqual(failed, [name])
                    with self.assertRaisesRegex(ValueError, re.escape(name)):
                        scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
                finally:
                    component.write_bytes(b"\0asm" + bytes(4))
        self.launch.assert_not_called()

    def test_scheduler_checks_installed_inputs_before_starting_work(self):
        self.scheduler_inputs()
        self.collect_design()
        self.inspect(ready=True)
        scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
        (self.cache / "model").write_bytes(b"private model details" * 3)
        (self.cache / "proof/charon-driver").chmod(0o600)
        (self.cache / "rsworkspace/target/components/trogonai-edit-tool.wasm").unlink()
        (self.cache / "bin/llama-server").unlink()
        os.environ["ATLAS_CHECKOUT"] = "private/relative"
        rows = self.inspect()
        self.assertEqual(
            {name for name, row in rows.items() if not row["ready"]},
            {
                "ATLAS_CHECKOUT",
                "AENEAS_DIR",
                "VERIFY_MODEL_FILE",
                "trogonai-edit-tool.wasm",
                "llama-server",
            },
        )
        with self.assertRaisesRegex(ValueError, "ATLAS_CHECKOUT") as error:
            scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
        self.assertNotIn("private", str(error.exception))
        self.launch.assert_not_called()

    def test_scheduler_requires_provider_tools_only_when_requested(self):
        self.scheduler_inputs()
        os.environ["VERIFY_DASHBOARD_PROVIDERS"] = "1"
        rows = self.inspect()
        for name in ("kind", "wash", "trogon-sandbox-k8s-worker"):
            self.assertFalse(rows[name]["ready"])
        os.environ["VERIFY_SHARED_INCARNATION"] = "private journal"
        with self.assertRaisesRegex(ValueError, "isolated release"):
            scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
        self.launch.assert_not_called()

    def test_provider_preflight_checks_cached_images_on_the_operator_socket(self):
        self.scheduler_inputs()
        (self.cache / "bin/docker").symlink_to("git")
        os.environ.update(VERIFY_DASHBOARD_PROVIDERS="1", DOCKER_HOST="unix:///private/engine")
        images = {"registry:2", "kindest/node:v1.37.0", "alpine:3.22"}
        cached = set(images)

        def probe(args, timeout, env):
            self.assertNotIn("DOCKER_HOST", env)
            if args == ("docker", "--host", "unix:///private/engine", "context", "show"):
                return b"default"
            if args == ("docker", "context", "inspect", "default", "--format", "{{.Endpoints.docker.Host}}"):
                return b"unix:///private/default"
            self.assertEqual(args[:-1], ("docker", "--host", "unix:///private/engine", "image", "inspect", "--format", "{{.Id}}"))
            self.assertIn(args[-1], images)
            return b"sha256:" + b"1" * 64 if args[-1] in cached else b""

        self.launch.side_effect = probe
        rows = self.inspect()
        self.assertTrue(rows["docker-context"]["ready"])
        self.assertEqual({row["required"] for row in rows.values() if row["ready"] and row["name"].endswith("-image")}, images)
        cached.remove("registry:2")
        rows = self.inspect()
        self.assertEqual(rows["registry-image"]["actual"], "uncached")
        self.assertFalse(rows["registry-image"]["ready"])

    def test_provider_images_are_loaded_from_the_integration_manifest(self):
        self.assertEqual(
            preflight.PROVIDER_IMAGES,
            {"registry": "registry:2", "kind_node": "kindest/node:v1.37.0", "alpine": "alpine:3.22"},
        )

    def test_provider_preflight_never_probes_a_remote_engine(self):
        self.scheduler_inputs()
        (self.cache / "bin/docker").symlink_to("git")
        os.environ.update(VERIFY_DASHBOARD_PROVIDERS="1", DOCKER_HOST="tcp://private")
        self.assertFalse(self.inspect()["docker-context"]["ready"])
        self.launch.assert_not_called()
        del os.environ["DOCKER_HOST"]
        for replies in ([b"other"], [b"default", b"ssh://private"]):
            with self.subTest(replies=replies):
                self.launch.side_effect = replies
                self.assertFalse(self.inspect()["docker-context"]["ready"])

    def test_new_submission_requires_the_newest_current_design_before_writing_state(self):
        self.scheduler_inputs()
        ev = preflight.ev
        with patch("subprocess.Popen") as launch:
            self.assertIn("prepare-dashboard", self.inspect()["scheduler-journal"]["advice"])
            first = self.collect_design()
            self.inspect(ready=True)
            os.utime(self.store / first, ns=(1, 1))
            packet = json.loads(ev.get(self.store, first))
            packet["inputs"][ev.RUNNER] = ev.put(self.store / "inputs", b"other runner")
            ev.put(self.store, ev.encode(packet))
            self.assertFalse(self.inspect()["scheduler-journal"]["ready"])
            state = self.repo.session.parent
            args = SimpleNamespace(action="submit", repo=self.cache, port=None)
            with (
                patch.object(cli, "locate", return_value=(self.cache, state)),
                patch.object(cli.Project, "load", return_value=self.repo),
                self.assertRaisesRegex(ValueError, "scheduler-journal.*prepare-dashboard"),
            ):
                cli.dispatch(args)
            self.assertFalse(state.exists())
            with self.assertRaisesRegex(scheduler.release.DesignUnavailable, "prepare-dashboard"):
                scheduler.release.launch(
                    SimpleNamespace(
                        release_dir=self.repo.session, project=self.repo.project, evidence=self.store
                    )
                )
            launch.assert_not_called()

    def test_restart_checks_only_the_saved_design_and_never_substitutes_a_new_receipt(self):
        self.scheduler_inputs()
        ev = preflight.ev
        first = self.collect_design()
        os.utime(self.store / first, ns=(1, 1))
        packet = json.loads(ev.get(self.store, first))
        packet["duration_ns"] += 1
        second = ev.put(self.store, ev.encode(packet))
        self.repo.session.mkdir(parents=True)
        manifest = self.repo.session / "journal.json"
        original = ev.encode({"design": first, "incarnation": "original", "project": self.repo.project})
        manifest.write_bytes(original)
        with patch("subprocess.Popen") as launch, patch.object(preflight.diagnostics, "newest") as scan:
            self.inspect(ready=True)
            saved = scheduler.release.journal_config(self.repo.session, self.repo.project, self.store)
            self.assertEqual(saved["design"], first)
            with patch.object(ev, "fingerprint", return_value={**packet["inputs"], ev.RUNNER: "f" * 64}):
                self.assertFalse(self.inspect()["scheduler-journal"]["ready"])
            (self.store / first).write_bytes(b"corrupt private details")
            self.assertIn("Restore", self.inspect()["scheduler-journal"]["advice"])
            (self.store / first).unlink()
            with self.assertRaisesRegex(ValueError, "Restore"):
                scheduler.check_scheduler_inputs(self.repo.session, self.repo.project)
            self.assertEqual(manifest.read_bytes(), original)
            self.assertTrue((self.store / second).exists())
            for invalid in (b"{}", b"private", original.replace(first.encode(), b"../private")):
                manifest.write_bytes(invalid)
                self.assertFalse(self.inspect()["scheduler-journal"]["ready"])
            manifest.unlink()
            (self.repo.session / "target").mkdir()
            self.assertFalse(self.inspect()["scheduler-journal"]["ready"])
            scan.assert_not_called()
            launch.assert_not_called()

    def test_cold_or_wrong_tlc_cache_stays_untouched(self):
        rows = self.inspect()
        self.assertEqual(rows["tlc"]["actual"], "uncached")
        self.assertFalse(list(self.cache.iterdir()))
        self.assertTrue(rows["java-image"]["ready"])
        self.assertEqual(rows["rustc"]["required"], self.pins["hydro-rust"])
        jar = self.cache / "trogonai/tla" / self.pins["tlc"] / "tla2tools.jar"
        jar.parent.mkdir(parents=True)
        jar.write_bytes(b"wrong")
        self.assertEqual(self.inspect("journal")["tlc"]["actual"], "mismatch")
        self.assertEqual(jar.read_bytes(), b"wrong")

    def test_missing_or_remote_docker_never_inspects_an_image(self):
        with patch.dict(os.environ, {"DOCKER_HOST": "tcp://private"}):
            self.assertEqual(self.inspect("journal")["docker-engine"]["actual"], "remote-skipped")
        self.assertEqual(self.launch.call_count, 2)
        self.launch.side_effect = [
            b"2026.12.6",
            b"Docker version 29.0.1",
            b"unix:///private",
            OSError("private"),
        ]
        rows = self.inspect("journal")
        self.assertTrue(rows["docker"]["ready"])
        self.assertEqual(rows["docker-engine"]["actual"], "unavailable")
        self.assertEqual(rows["java-image"]["actual"], "skipped")

    def test_ci_skips_hydro_probes_but_reports_required_versions(self):
        for variable in ("CI", "GITHUB_ACTIONS"):
            with patch.dict(os.environ, {variable: "true"}):
                rows = self.inspect("interleavings")
            self.assertEqual(rows["hydro"]["actual"], "CI")
            self.assertEqual(rows["cargo"]["actual"], "skipped")
            self.assertEqual(rows["rustc"]["required"], self.pins["hydro-rust"])
        self.assertEqual(self.launch.call_count, 2)

    def test_absent_image_is_distinct_from_an_unavailable_engine(self):
        def missing_image(args, timeout, env):
            if "image" in args:
                raise ValueError("private")
            return self.probe(args, timeout, env)

        self.launch.side_effect = missing_image
        rows = self.inspect("journal")
        self.assertTrue(rows["docker-engine"]["ready"])
        self.assertEqual(rows["java-image"]["actual"], "uncached")
        self.assertFalse(rows["java-image"]["ready"])

    def test_lean_does_not_read_other_pin_sources(self):
        with patch.object(Path, "read_text", side_effect=AssertionError("unrelated pin read")):
            self.inspect("removal", ready=True)
            self.repo.checks = [LEAN]
            self.inspect(ready=True)

    def test_selected_pin_files_are_required_only_for_their_method(self):
        tlc = self.cache / ".config/mise/tasks/tla/check"
        hydro = self.cache / "projects/hydro-verification/.config/mise/config.toml"
        with (
            patch.object(preflight.diagnostics.catalog, "ROOT", self.cache),
            patch.object(preflight, "TLC", tlc),
        ):
            for path, check in ((tlc, TLC), (hydro, HYDRO)):
                for state in ("missing", "malformed"):
                    if state == "malformed":
                        path.parent.mkdir(parents=True)
                        path.write_text("[invalid")
                    with self.subTest(method=check["method"], state=state):
                        self.launch.reset_mock()
                        with self.assertRaisesRegex(ValueError, "Restore the verification tool pins"):
                            preflight.inspect(self.repo, check["id"])
                        self.launch.assert_not_called()
                        self.inspect("removal", ready=True)
            hydro.write_text(f'[tools.rust]\nversion = "{self.pins["hydro-rust"]}"')
            self.inspect("interleavings", ready=True)
            hydro.unlink()
            tlc.write_text(
                f'readonly TLA_TOOLS_VERSION={self.pins["tlc"]}\n'
                "readonly JAVA_IMAGE=eclipse-temurin@sha256:" + "a" * 64
            )
            self.assertEqual(self.inspect("journal")["tlc"]["actual"], "uncached")

    def test_invalid_tool_pins_cannot_become_output_or_process_arguments(self):
        for key, check in (("lean", LEAN), ("hydro-rust", HYDRO), ("tlc", TLC)):
            for broken in ("/private", None):
                pins = {**self.pins, key: broken}
                with (
                    self.subTest(key=key, broken=broken),
                    patch.object(preflight.diagnostics, "pins", return_value=pins),
                ):
                    self.launch.reset_mock()
                    for only in (check["id"], None):
                        with self.assertRaisesRegex(
                            ValueError, "^Restore the verification tool pins in the trusted installation$"
                        ):
                            preflight.inspect(self.repo, only)
                    self.launch.assert_not_called()
                    self.inspect("interleavings" if key == "lean" else "removal", ready=True)

    def test_local_missing_compiler_and_wrong_version_are_distinct(self):
        self.launch.side_effect = [b"2026.12.6", FileNotFoundError("private"), b"cargo 1.0.0 (private)"]
        rows = self.inspect("interleavings")
        self.assertTrue(rows["hydro"]["ready"])
        self.assertEqual(rows["rustc"]["actual"], "unavailable")
        self.assertEqual(rows["cargo"]["actual"], "1.0.0")
        self.assertFalse(rows["cargo"]["ready"])

    def test_failed_or_malformed_probes_never_surface_raw_output(self):
        self.launch.side_effect = [ValueError("private"), b"private"]
        rows = self.inspect("second")
        self.assertEqual(rows["lean"]["actual"], "unavailable")
        self.assertFalse(rows["mise"]["ready"])
