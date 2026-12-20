"""Validate native libtest outcomes without treating build failures as mutation kills."""
from dataclasses import dataclass
import re

PREFIX = "processor::execution::wakeup::journal::tests::codec_properties_tests::"
TESTS = tuple(PREFIX + name for name in (
    "generated_semantic_round_trip", "generated_v1_wire_mapping", "generated_external_revision",
    "generated_rejects_version", "generated_rejects_identity", "generated_rejects_headers",
    "generated_rejects_guards_and_events", "generated_rejects_confirmations", "generated_rejects_malformed_schema",
))
CONTROLS = {
    "encoded-payload": (TESTS[1], "codec.wire"),
    "encoded-headers": (TESTS[1], "codec.wire"),
    "version-binding": (TESTS[3], "codec.reject.version"),
    "command-binding": (TESTS[4], "codec.reject.identity"),
    "schedule-binding": (TESTS[4], "codec.reject.identity"),
    "duplicate-headers": (TESTS[5], "codec.reject.headers"),
    "external-revision": (TESTS[2], "codec.revision"),
    "confirmed-position": (TESTS[1], "codec.wire"),
}
ANSI = re.compile(r"\x1b\[[0-9;]*m")
SETUP_PANIC = re.compile(
    r"called `(?:Option|Result)::(?:unwrap|expect)\(\)`|index out of bounds|attempt to \w+ with overflow"
)


@dataclass(frozen=True)
class Outcome:
    code: int | None
    output: str


def validate(outcome: Outcome, control: str) -> dict:
    expected = set(TESTS if control == "baseline" else (CONTROLS[control][0],))
    output = ANSI.sub("", outcome.output)
    results = re.findall(r"^test (\S+) \.\.\. (ok|FAILED|ignored)$", output, re.MULTILINE)
    if len(results) != len(expected) or {name for name, _ in results} != expected:
        raise ValueError("Missing, extra, duplicate or zero native tests")
    if outcome.code != (0 if control == "baseline" else 101):
        raise ValueError("Unexpected process exit, signal or timeout")
    if re.search(r"^error(?:\[|:| ).*", output, re.MULTILINE):
        errors = re.findall(r"^error.*$", output, re.MULTILINE)
        if any(not line.startswith("error: test failed,") for line in errors):
            raise ValueError("Compiler or tool failure")
    summaries = re.findall(
        r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; \d+ filtered out;",
        output, re.MULTILINE,
    )
    failed = sorted(name for name, status in results if status == "FAILED")
    passed = sorted(name for name, status in results if status == "ok")
    wanted_failed = [] if control == "baseline" else sorted(expected)
    if failed != wanted_failed or set(passed) != expected - set(wanted_failed):
        raise ValueError("Unexpected test failure or ignored test")
    summary = ("ok" if control == "baseline" else "FAILED", str(len(passed)), str(len(failed)), "0", "0")
    if summaries != [summary]:
        raise ValueError("Missing or inconsistent libtest summary")
    if control != "baseline":
        sections = re.findall(
            r"^---- (\S+) stdout ----\n(.*?)(?=^---- \S+ stdout ----$|^failures:$|\Z)",
            output, re.MULTILINE | re.DOTALL,
        )
        if len(sections) != 1 or sections[0][0] != CONTROLS[control][0]:
            raise ValueError("Missing or unexpected failure detail")
        detail = sections[0][1]
        if SETUP_PANIC.search(detail):
            raise ValueError("Setup, index or overflow panic")
        marker = re.escape(CONTROLS[control][1])
        if not re.search(rf"assertion[^\n]*{marker}|Test failed:[^\n]*{marker}|^{marker}$", detail, re.MULTILINE):
            raise ValueError("Intended semantic assertion did not fail")
    return {"status": "passed" if control == "baseline" else "caught", "passed": passed, "failed": failed}
