import io
import os
import sys
import tempfile
import runpy
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch


TASK = Path(__file__).resolve().parents[2] / "tasks/rust/fix-proof"
ROOT = TASK.parents[4]


class FixProofCargoTests(unittest.TestCase):
    def commands(self, *args):
        task = runpy.run_path(str(TASK))
        run = task["Run"]
        commands = []
        cappeds = []

        def record(argv, timeout=None, capped=None):
            commands.append(argv)
            cappeds.append(capped)
            return run(0, "test example ... ok\n")

        with (
            tempfile.TemporaryDirectory() as directory,
            patch.dict(task["main"].__globals__, cargo=record),
            patch("signal.signal"),
            patch("sys.stdout", new_callable=io.StringIO),
        ):
            source = Path(directory) / "example.rs"
            source.write_text("let value = 1;\n")
            result = task["main"]([*args, "durable-nats", "example", f"{source}:1"])
            self.assertEqual(result, task["NOT_PROVEN"])
            self.assertEqual(source.read_text(), "let value = 1;\n")
        self.assertEqual(len(commands), 4)
        self.assertEqual(commands[:2], commands[2:])
        self.assertEqual(cappeds[:2], [None, None])
        self.assertTrue(all(cappeds[2:]))
        return commands[:2]

    def test_standalone_library_and_integration_test_use_the_same_manifest_on_both_runs(self):
        manifest = "projects/durable-nats/Cargo.toml"
        with patch.dict(os.environ, MISE_ORIGINAL_CWD=str(ROOT)):
            for selection in [["--lib"], ["--test", "schedule_state_machine_test"]]:
                for command in self.commands("--manifest-path", manifest, *selection):
                    self.assertIn(str(ROOT / manifest), command)
                    self.assertNotIn("--tests", command)
                    self.assertIn("--all-features", command)
                    for arg in selection:
                        self.assertIn(arg, command)

    def test_default_still_builds_and_runs_every_test_target(self):
        for command in self.commands():
            self.assertIn("--tests", command)
            self.assertNotIn("--manifest-path", command)

    def test_ignored_is_only_passed_to_the_test_harness(self):
        build, run = self.commands("--test", "debug_tick_delivery_test", "--ignored")
        self.assertNotIn("--ignored", build)
        self.assertIn("--ignored", run[run.index("--") + 1:])
        self.assertNotIn("--ignored", self.commands()[1])

    def test_the_wrapper_caps_lints_after_the_rustc_command_it_is_given(self):
        task = runpy.run_path(str(TASK))
        with tempfile.TemporaryDirectory() as directory:
            wrapper = task["capped_wrapper"](directory)
            result = subprocess.run([wrapper, "echo", "build"], capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout, "build --cap-lints=warn\n")

    def test_the_wrapper_keeps_the_hyphenated_variables_cargo_sets_for_rustc(self):
        task = runpy.run_path(str(TASK))
        name = "CARGO_BIN_EXE_some-hyphenated-bin"
        with tempfile.TemporaryDirectory() as directory:
            wrapper = task["capped_wrapper"](directory)
            result = subprocess.run(
                [wrapper, sys.executable, "-c", f"import os; print(os.environ.get({name!r}))"],
                env={**os.environ, name: "/path/to/bin"},
                capture_output=True,
                text=True,
                check=True,
            )
        self.assertEqual(result.stdout, "/path/to/bin\n")


# Recorded from a run on a host whose container engine could not start a container (#3735).
LIFELINE_PANIC = """\
thread 'request_is_answered' (41) panicked at crates/platform/trogon-nats/src/test_support/lifeline.rs:192:29:
start the test process lifeline container (attempts made: 3): failed to start a container: \
Docker responded with status code 500: failed to mount runtime directory for rootless netns
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"""
ASSERTION_PANIC = """\
thread 'request_is_answered' (41) panicked at crates/platform/trogon-nats/src/client/tests.rs:20:5:
assertion `left == right` failed
  left: 1
 right: 2"""


def panicked_at(path, message="boom"):
    return f"thread 'a' (41) panicked at {path}:1:2:\n{message}"


def binary_output(sections, binary="unittests src/lib.rs"):
    """What cargo test prints for one test binary; `sections` maps each failing test to its captured output."""
    results = "".join(f"test {name} ... FAILED\n" for name in sections)
    bodies = "".join(f"---- {name.removesuffix(' - should panic')} stdout ----\n\n{body}\n\n" for name, body in sections.items())
    names = "".join(f"    {name}\n" for name in sections)
    return (
        f"     Running {binary} (target/debug/deps/example-0123456789abcdef)\n\nrunning {len(sections)} tests\n"
        f"{results}\nfailures:\n\n{bodies}\nfailures:\n{names}\ntest result: FAILED.\n"
    )


class FixProofVerdictTests(unittest.TestCase):
    def verdict(self, without_fix):
        task = runpy.run_path(str(TASK))
        run = task["Run"]
        outputs = iter([run(0, ""), run(0, without_fix.replace("... FAILED", "... ok")), run(0, ""), run(101, without_fix)])
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.dict(task["main"].__globals__, cargo=lambda *_args, **_kwargs: next(outputs)),
            patch("signal.signal"),
            patch("sys.stdout", new_callable=io.StringIO) as printed,
        ):
            source = Path(directory) / "example.rs"
            source.write_text("let value = 1;\n")
            code = task["main"](["trogon-nats", "request", f"{source}:1"])
        names = {task[name]: name for name in ("PROVEN", "NOT_PROVEN", "USAGE", "INCONCLUSIVE")}
        return names[code], printed.getvalue()

    def test_a_fixture_that_does_not_start_proves_nothing_and_its_panic_is_printed(self):
        verdict, printed = self.verdict(binary_output({"request_is_answered": LIFELINE_PANIC}))
        self.assertEqual(verdict, "INCONCLUSIVE")
        self.assertIn("INCONCLUSIVE: 1 test(s) failed without the fix, but only in a container fixture", printed)
        self.assertIn("test_support/lifeline.rs:192:29", printed)
        self.assertIn("failed to mount runtime directory for rootless netns", printed)

    def test_an_assertion_proves_the_fix_and_its_panic_is_printed(self):
        verdict, printed = self.verdict(binary_output({"request_is_answered": ASSERTION_PANIC}))
        self.assertEqual(verdict, "PROVEN")
        self.assertIn("client/tests.rs:20:5", printed)
        self.assertIn("assertion `left == right` failed\n  left: 1\n right: 2", printed)

    def test_only_the_failures_outside_the_fixtures_are_counted(self):
        verdict, printed = self.verdict(binary_output({"one": ASSERTION_PANIC, "two": LIFELINE_PANIC}))
        self.assertEqual(verdict, "PROVEN")
        self.assertIn("PROVEN: 1 of 2 test(s) fail without the fix", printed)
        self.assertIn("Not counted, failed in a container fixture:\n  unittests src/lib.rs: two\n", printed)

    def test_two_binaries_with_the_same_test_name_are_judged_apart(self):
        for first, second in [(LIFELINE_PANIC, ASSERTION_PANIC), (ASSERTION_PANIC, LIFELINE_PANIC)]:
            output = binary_output({"same": first}) + binary_output({"same": second}, "tests/other.rs")
            verdict, printed = self.verdict(output)
            self.assertEqual(verdict, "PROVEN")
            self.assertIn("PROVEN: 1 of 2", printed)

    def test_every_way_a_fixture_failure_reaches_the_test(self):
        start_error = "start test container (attempts made: 3): failed to start a container: no such network"
        fixture = "crates/platform/trogon-nats/src/test_support"
        sections = {
            "fixture root": panicked_at(f"{fixture}.rs"),
            "nested fixture": panicked_at(f"{fixture}/tls_cluster/node.rs"),
            "absolute path from a standalone crate": panicked_at(f"/repo/rsworkspace/{fixture}/published_port.rs"),
            "no thread id": panicked_at(f"{fixture}.rs").replace(" (41)", ""),
            "unwrapped start error": panicked_at("crates/a/tests/a.rs", "start postgres: ContainerStartError { attempts: 3 }"),
            "unwrapped configured error": panicked_at(
                "crates/a/tests/a.rs", "start: Startup(ConfiguredFixtureStartupError { stage: ReadinessTimeout, .. })"
            ),
            "displayed start error": panicked_at("crates/a/tests/a.rs", start_error),
            "returned start error": f"Error: {start_error}",
            "fixture panic in a joined task": LIFELINE_PANIC + "\n\n" + panicked_at("crates/a/tests/a.rs", "JoinError::Panic(Id(9))"),
            "should panic - should panic": LIFELINE_PANIC + "\nnote: panic did not contain expected string",
        }
        for name, section in sections.items():
            with self.subTest(name):
                self.assertEqual(self.verdict(binary_output({name: section}))[0], "INCONCLUSIVE")

    def test_a_container_the_docker_command_could_not_start_proves_nothing(self):
        errors = {
            "docker run": '"docker run failed: docker: Error response from daemon: driver failed programming external connectivity\\n"',
            "podman run": '"docker run failed: Error: netavark: unable to append rule\\n"',
            "Zot not started": '"the Zot registry did not start: start test container (attempts made: 1): busy"',
            "Zot start timed out": '"the Zot registry did not start within 600s: the container engine is still pulling"',
            "zot not ready": '"zot did not become ready on port 41000"',
            "registry not ready": '"the registry did not become ready at 127.0.0.1:41000"',
            "S3 store not ready": '"the S3 store did not become ready on port 41000"',
            "stub server": '"start the stub server"',
            "conformance probe": '"the probe kept no container id, so its allocation is unknown"',
            "SpiceDB": "SpiceDB test server failed to start",
            "SpiceDB that exited": "SpiceDB port unavailable\n\nStack backtrace:\n   0: anyhow::error",
            "composed SpiceDB": 'secure composed Docker failed at "preflight": "owned fixture command docker failed: '
            'status=Some(125); stdout=; stderr=docker: Error response from daemon: busy"; cleanup_errors=[]',
        }
        for name, error in errors.items():
            with self.subTest(name):
                self.assertEqual(self.verdict(binary_output({name: f"a log line\nError: {error}"}))[0], "INCONCLUSIVE")

    def test_an_engine_error_from_the_code_under_test_still_proves_the_fix(self):
        errors = {
            "typed": 'Stage { operation: "docker run failed", source: Api { operation: "start_container", source: '
            'DockerResponseServerError { status_code: 500, message: "no such network" } } }',
            "with causes": "docker run failed\n\nCaused by:\n    0: start_container failed\n    1: Docker responded with status code 500",
            "in a refusal": 'Backend { message: "docker run failed: start_container failed: Docker responded with status code 500" }',
            "composed stack": 'secure composed Docker failed at "lease": "docker run failed: start_container failed"; cleanup_errors=[]',
            "SpiceDB refused the schema": "SpiceDB schema was not provisioned",
        }
        sections = {name: f"Error: {error}" for name, error in errors.items()}
        sections["after a logged start"] = 'Error: "docker run failed: busy"\nError: "refused"'
        sections["an assertion that quotes a start"] = panicked_at("crates/a/tests/a.rs", 'left: "docker run failed: busy"')
        for name, section in sections.items():
            with self.subTest(name):
                self.assertEqual(self.verdict(binary_output({name: section}))[0], "PROVEN")

    def test_failures_that_are_not_the_fixtures_still_prove_the_fix(self):
        fixture = "crates/platform/trogon-nats/src/test_support"
        sections = {
            "the fixture's own test": panicked_at(f"{fixture}/tests.rs"),
            "a nested test of the fixture": panicked_at(f"{fixture}/start_retries/tests.rs"),
            "another crate's test_support": panicked_at("crates/acp/acp-nats/src/agent/test_support.rs"),
            "an engine error from the code under test": panicked_at("crates/a/src/a.rs", "Docker responded with status code 409: busy"),
            "a returned error": "Error: refused",
            "a logged start that was retried": "start test container (attempts made: 1): busy\n" + ASSERTION_PANIC,
            "nothing printed": "",
        }
        for name, section in sections.items():
            with self.subTest(name):
                self.assertEqual(self.verdict(binary_output({name: section}))[0], "PROVEN")

    def test_the_fixtures_still_live_and_print_where_the_task_looks(self):
        task = runpy.run_path(str(TASK))
        crates = ROOT / "rsworkspace"
        fixture = crates / "crates/platform/trogon-nats/src/test_support"
        for path in [fixture.with_suffix(".rs"), fixture / "lifeline.rs"]:
            self.assertTrue(path.is_file(), path)
            self.assertTrue(task["FIXTURE_PATH"].search(path.relative_to(crates).as_posix()))
        for name, file in [
            ("ContainerStartError", "container_start_error.rs"),
            ("ConfiguredFixtureStartupError", "configured_fixture_startup_error.rs"),
        ]:
            source = (fixture / file).read_text()
            self.assertIn(f"pub struct {name} {{", source)
            self.assertIn("(attempts made: {attempts})", source)
            self.assertTrue(task["FIXTURE_ERROR"].search(f"{name} {{"))

    def test_the_docker_command_helpers_still_return_the_errors_the_task_looks_for(self):
        pattern = runpy.run_path(str(TASK))["DOCKER_CLI_ERROR"]
        crates = ROOT / "rsworkspace/crates"
        sandbox = "sandbox/trogon-sandbox"
        helpers = {
            f"{sandbox}-docker-worker/tests/zot_support/mod.rs": [
                '"the Zot registry did not start: ',
                '"the Zot registry did not start within ',
                '"zot did not become ready ',
            ],
            f"{sandbox}-snapshot-builder/src/security/attach/tests.rs": ['"docker run failed: ', '"the registry did not become ready '],
            f"{sandbox}-snapshot-builder/tests/end_to_end.rs": ['"docker run failed: ', '"the registry did not become ready '],
            f"{sandbox}-snapshot-builder/tests/cosign_sign.rs": ['"docker run failed: ', '"the registry did not become ready '],
            f"{sandbox}-volumes/tests/s3_roundtrip.rs": ['"docker run failed: ', '"the S3 store did not become ready '],
            f"{sandbox}-docker-worker/tests/egress_sidecar.rs": ['"start the stub server"'],
            f"{sandbox}-conformance/tests/owned_runtime.rs": ['"the probe kept no container id'],
            "board/board-server/tests/identity.rs": ["SpiceDB test server failed to start", "SpiceDB port unavailable"],
        }
        for path, errors in helpers.items():
            source = (crates / path).read_text()
            for error in errors:
                with self.subTest(path, error=error):
                    self.assertIn(error, source)
                    self.assertTrue(pattern.match(error))
        composed = crates / f"{sandbox}-docker-worker/tests"
        self.assertIn('"secure composed Docker failed at {}: {};', (composed / "composed_named_cancellation.rs").read_text())
        self.assertIn('"owned fixture command {} failed: ', (composed / "composed_named_support/process_support.rs").read_text())

    def test_test_output_stays_captured_so_each_failure_has_its_section(self):
        task = runpy.run_path(str(TASK))
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.dict(os.environ, RUST_TEST_NOCAPTURE="1", PATH=f"{directory}{os.pathsep}{os.environ['PATH']}"),
        ):
            cargo = Path(directory) / "cargo"
            cargo.write_text('#!/bin/sh\necho "nocapture=${RUST_TEST_NOCAPTURE-unset}"\n')
            cargo.chmod(0o755)
            self.assertEqual(task["cargo"](["test"]).output, "nocapture=unset\n")
