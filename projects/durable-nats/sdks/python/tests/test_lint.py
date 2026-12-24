"""Static determinism lint."""

from __future__ import annotations

import textwrap

import pytest

from durable_nats_sdk.lint import lint_paths, lint_source, main


def _calls(source: str) -> list[str]:
    return [f.call for f in lint_source(textwrap.dedent(source))]


class TestHits:
    @pytest.mark.parametrize(
        "expr,call,replacement",
        [
            ("time.time()", "time.time", "ctx.now()"),
            ("time.monotonic()", "time.monotonic", "ctx.now()"),
            ("time.sleep(1)", "time.sleep", "ctx.sleep("),
            ("datetime.datetime.now()", "datetime.datetime.now", "ctx.now()"),
            ("datetime.datetime.utcnow()", "datetime.datetime.utcnow", "ctx.now()"),
            ("datetime.date.today()", "datetime.date.today", "ctx.now()"),
            ("random.random()", "random.random", "ctx.random()"),
            ("random.choice([1])", "random.choice", "ctx.random()"),
            ("uuid.uuid4()", "uuid.uuid4", "ctx.uuid()"),
            ("uuid.uuid1()", "uuid.uuid1", "ctx.uuid()"),
            ("os.getenv('A')", "os.getenv", "ctx.step"),
            ("os.environ['A']", "os.environ", "ctx.step"),
            ("os.environ.get('A')", "os.environ", "ctx.step"),
            ("open('f')", "open", "ctx.step"),
            ("requests.get('u')", "requests.get", "ctx.step"),
            ("httpx.get('u')", "httpx.get", "ctx.step"),
            ("urllib.request.urlopen('u')", "urllib.request.urlopen", "ctx.step"),
            ("asyncio.sleep(1)", "asyncio.sleep", "ctx.sleep("),
        ],
    )
    def test_reported_with_replacement(self, expr, call, replacement):
        source = f"""
        import time, datetime, random, uuid, os, requests, httpx, urllib.request, asyncio
        def wf(ctx):
            x = {expr}
            yield ctx.sleep(1)
        """
        findings = lint_source(textwrap.dedent(source), "wf.py")
        assert [f.call for f in findings] == [call]
        assert replacement in findings[0].replacement
        assert findings[0].line == 4
        assert findings[0].col == 9
        assert str(findings[0]).startswith("wf.py:4:9:")

    def test_aliases_and_from_imports(self):
        assert _calls(
            """
            import time as t
            from datetime import datetime as dt
            from random import randint
            from time import monotonic
            def wf(ctx):
                t.time()
                dt.now()
                randint(1, 2)
                monotonic()
                yield ctx.sleep(1)
            """
        ) == ["time.time", "datetime.datetime.now", "random.randint", "time.monotonic"]

    def test_uuid_aliases_and_from_imports(self):
        assert _calls(
            """
            import uuid as u
            from uuid import uuid4
            def wf(ctx):
                u.uuid1()
                uuid4()
                yield ctx.uuid()
            """
        ) == ["uuid.uuid1", "uuid.uuid4"]

    def test_annotated_context_first_param(self):
        assert _calls(
            """
            import time
            from durable_nats_sdk.context import Context
            def wf(context: Context, x):
                time.time()
                yield context.sleep(1)
            """
        ) == ["time.time"]

    def test_function_passed_to_register(self):
        assert _calls(
            """
            import time
            async def handler(ctx, x):
                return time.time()
            worker.register("h", handler)
            """
        ) == ["time.time"]

    def test_async_generator_style_and_nested_expressions(self):
        assert _calls(
            """
            import time
            def wf(ctx):
                if True:
                    y = [time.time() for _ in range(2)]
                yield ctx.sleep(1)
            """
        ) == ["time.time"]

    def test_retry_attempt_is_worker_local(self):
        findings = lint_source(
            textwrap.dedent(
                """
                def wf(ctx):
                    if ctx.retry_attempt > 0:
                        yield ctx.step(other)
                    yield ctx.sleep(1)
                """
            ),
            "wf.py",
        )
        assert [f.call for f in findings] == ["ctx.retry_attempt"]
        assert findings[0].kind == "worker-local retry counter"
        assert "telemetry" in findings[0].replacement


class TestNoFalsePositives:
    def test_plain_function_outside_workflow(self):
        assert _calls(
            """
            import time
            def helper(x):
                return time.time()
            def gen(x):
                yield time.time()
            """
        ) == []

    def test_non_generator_ctx_function_not_registered(self):
        assert _calls(
            """
            import time
            def plain(ctx):
                return time.time()
            """
        ) == []

    def test_step_nested_in_workflow_is_not_scanned(self):
        assert _calls(
            """
            import time
            def wf(ctx):
                def inner():
                    return time.time()
                yield ctx.step(inner)
            """
        ) == []

    def test_unrelated_names(self):
        assert _calls(
            """
            def wf(ctx, random):
                x = clock.time()
                y = my_random.random()
                z = ctx.random()
                yield ctx.now()
            """
        ) == []

    def test_recorded_uuid_is_safe(self):
        assert _calls(
            """
            def wf(ctx):
                request_id = yield ctx.uuid()
                yield ctx.step(use_id, request_id)
            """
        ) == []

    def test_legacy_attempt_is_a_constant_not_a_retry_counter(self):
        assert _calls(
            """
            def wf(ctx):
                branch = ctx.attempt
                yield ctx.sleep(1)
            """
        ) == []

    def test_module_level_and_class_bodies(self):
        assert _calls(
            """
            import time
            START = time.time()
            class C:
                def m(self, ctx):
                    yield time.time()
            """
        ) == []


class TestOptOut:
    def test_comment_on_def_line(self):
        assert _calls(
            """
            import time
            def wf(ctx):  # durable-nats: allow-nondeterminism
                time.time()
                yield ctx.sleep(1)
            """
        ) == []

    def test_comment_on_multiline_signature(self):
        assert _calls(
            """
            import time
            def wf(
                ctx,  # durable-nats: allow-nondeterminism
                x,
            ):
                time.time()
                yield ctx.sleep(1)
            """
        ) == []

    def test_comment_elsewhere_does_not_opt_out(self):
        assert _calls(
            """
            import time
            def wf(ctx):
                # durable-nats: allow-nondeterminism
                time.time()
                yield ctx.sleep(1)
            """
        ) == ["time.time"]

    def test_opt_out_is_per_function(self):
        assert _calls(
            """
            import time
            def a(ctx):  # durable-nats: allow-nondeterminism
                time.time()
                yield ctx.sleep(1)
            def b(ctx):
                time.time()
                yield ctx.sleep(1)
            """
        ) == ["time.time"]


class TestCli:
    def _write(self, tmp_path, body: str):
        f = tmp_path / "wf.py"
        f.write_text(textwrap.dedent(body))
        return f

    def test_default_exits_zero_and_prints(self, tmp_path, capsys):
        f = self._write(tmp_path, "import time\ndef wf(ctx):\n    time.time()\n    yield ctx.sleep(1)\n")
        assert main([str(f)]) == 0
        assert f"{f}:3:5:" in capsys.readouterr().out

    def test_strict_exits_nonzero_with_findings(self, tmp_path):
        f = self._write(tmp_path, "import time\ndef wf(ctx):\n    time.time()\n    yield ctx.sleep(1)\n")
        assert main(["--strict", str(f)]) == 1

    def test_strict_clean_exits_zero(self, tmp_path, capsys):
        f = self._write(tmp_path, "def wf(ctx):\n    yield ctx.now()\n")
        assert main(["--strict", str(f)]) == 0
        assert capsys.readouterr().out == ""

    def test_directory_recursion(self, tmp_path):
        sub = tmp_path / "pkg"
        sub.mkdir()
        (sub / "m.py").write_text("import time\ndef wf(ctx):\n    time.time()\n    yield ctx.now()\n")
        findings, errors = lint_paths([tmp_path])
        assert len(findings) == 1 and errors == []

    def test_syntax_error_reported_and_strict_fails(self, tmp_path, capsys):
        f = self._write(tmp_path, "def (:\n")
        assert main([str(f)]) == 0
        assert main(["--strict", str(f)]) == 1
        assert "wf.py" in capsys.readouterr().err

    def test_module_entry_point(self, tmp_path):
        import subprocess
        import sys

        f = self._write(tmp_path, "import time\ndef wf(ctx):\n    time.time()\n    yield ctx.now()\n")
        done = subprocess.run(
            [sys.executable, "-m", "durable_nats_sdk.lint", "--strict", str(f)],
            capture_output=True,
            text=True,
        )
        assert done.returncode == 1
        assert "time.time" in done.stdout
