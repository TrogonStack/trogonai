#!/usr/bin/env python3

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import copy
from enum import Enum
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib


def run(command, payload=None):
    return subprocess.run(
        command,
        input=payload,
        capture_output=True,
        text=True,
        check=False,
    )


def fail(message):
    print(message, file=sys.stderr)
    raise SystemExit(1)


class FailurePhase(Enum):
    VALIDATION = "validation"
    PARSE = "parse"


def patch_value(patch):
    value = patch["value"]
    if "repeat" not in patch:
        return copy.deepcopy(value)

    count = patch["repeat"]
    prefix = patch.get("prefix", "")
    if type(count) is not int or count < 0 or not isinstance(value, str) or not isinstance(prefix, str):
        fail(f"Fixture patch {patch['path']} requires a nonnegative repeat count and text.")

    text = prefix + value * count
    encoding = patch.get("encoding", "text")
    if encoding == "text":
        return text
    if encoding == "base64":
        return base64.b64encode(text.encode("utf-8")).decode("ascii")
    fail(f"Unsupported fixture patch encoding: {encoding}")


def patched_payload(payload, patches):
    result = copy.deepcopy(payload)
    for patch in patches:
        segments = [
            part.replace("~1", "/").replace("~0", "~")
            for part in patch["path"].split("/")[1:]
        ]
        target = result
        for segment in segments[:-1]:
            target = target[int(segment)] if isinstance(target, list) else target[segment]
        key = segments[-1]
        operation = patch["op"]
        if operation not in ("add", "replace", "remove"):
            fail(f"Unsupported fixture patch operation: {operation}")
        if isinstance(target, list):
            index = len(target) if key == "-" else int(key)
            if operation == "add":
                target.insert(index, patch_value(patch))
            elif operation == "replace":
                target[index] = patch_value(patch)
            else:
                del target[index]
        elif operation == "remove":
            del target[key]
        else:
            if operation == "replace" and key not in target:
                fail(f"Fixture patch cannot replace absent field: {patch['path']}")
            target[key] = patch_value(patch)
    return result


def descriptor_messages(descriptor):
    messages = {}

    def collect(parent, message):
        name = f"{parent}.{message['name']}" if parent else message["name"]
        messages[name] = message
        for nested in message.get("nestedType", []):
            collect(name, nested)

    for file in descriptor["file"]:
        for message in file.get("messageType", []):
            collect(file.get("package", ""), message)
    return messages


def unknown_fields(payload, message_type, messages, path=""):
    if not isinstance(payload, dict):
        return []
    if message_type in (
        "google.protobuf.Struct",
        "google.protobuf.Value",
        "google.protobuf.ListValue",
    ):
        return []
    if message_type == "google.protobuf.Any":
        type_url = payload.get("@type", "")
        embedded_type = type_url.rsplit("/", 1)[-1]
        embedded = {key: value for key, value in payload.items() if key != "@type"}
        return unknown_fields(embedded, embedded_type, messages, path)
    if message_type not in messages:
        return [f"{path}: unknown message type {message_type}"]
    fields = {}
    for field in messages[message_type].get("field", []):
        fields[field["name"]] = field
        fields[field.get("jsonName", field["name"])] = field
    unknown = []
    for key, value in payload.items():
        location = f"{path}/{key}"
        if key not in fields:
            unknown.append(location)
            continue
        field = fields[key]
        if field.get("type") != "TYPE_MESSAGE":
            continue
        child_type = field["typeName"].lstrip(".")
        child = messages[child_type]
        if child.get("options", {}).get("mapEntry"):
            value_field = next(item for item in child["field"] if item["name"] == "value")
            if value_field.get("type") == "TYPE_MESSAGE" and isinstance(value, dict):
                for map_key, map_value in value.items():
                    unknown.extend(
                        unknown_fields(
                            map_value,
                            value_field["typeName"].lstrip("."),
                            messages,
                            f"{location}/{map_key}",
                        )
                    )
        elif field.get("label") == "LABEL_REPEATED" and isinstance(value, list):
            for index, item in enumerate(value):
                unknown.extend(unknown_fields(item, child_type, messages, f"{location}/{index}"))
        else:
            unknown.extend(unknown_fields(value, child_type, messages, location))
    return unknown


def load_fixtures(suite_path):
    fixtures = []
    for path in sorted((suite_path / "fixtures").glob("*.json")):
        group = json.loads(path.read_text())
        if isinstance(group, list):
            for case in group:
                fixtures.append(
                    {
                        "name": case["name"],
                        "type": case["type"],
                        "payload": case["message"],
                        "invalid": not case["valid"],
                        "violations": case.get("violations", []),
                        "expectedViolations": case.get("expectedViolations", []),
                        "failure_phase": case.get("failure_phase", "validation"),
                    }
                )
            continue
        templates = group["templates"]
        for case in group["cases"]:
            fixture = copy.deepcopy(case)
            template = templates[fixture["template"]]
            fixture["type"] = template["type"]
            fixture["payload"] = patched_payload(
                template["payload"], fixture.get("patch", [])
            )
            fixture["invalid"] = bool(fixture.get("violations") or fixture.get("expectedViolations"))
            fixtures.append(fixture)
    for fixture in fixtures:
        try:
            fixture["failure_phase"] = FailurePhase(fixture.get("failure_phase", "validation"))
        except (ValueError, TypeError):
            fail(f"Fixture {fixture['name']!r} has an unknown failure_phase.")
        violations = fixture.get("violations", [])
        if not isinstance(violations, list) or any(
            not isinstance(violation, str) or not violation for violation in violations
        ):
            fail(f"Fixture {fixture['name']!r} requires nonempty diagnostic strings.")
        if fixture["failure_phase"] is FailurePhase.PARSE and (
            not fixture["invalid"] or not violations or fixture.get("expectedViolations")
        ):
            fail(f"Fixture {fixture['name']!r} requires explicit parse diagnostics.")
    names = [fixture["name"] for fixture in fixtures]
    if len(set(names)) != len(names):
        fail(f"Fixture names in {suite_path.name} must be unique.")
    return fixtures


def violation_matches(expected, actual):
    if expected.get("ruleId") != actual["ruleId"] or not expected.get("ruleId"):
        return False
    expected_path = expected.get("fieldPath")
    actual_path = actual["fieldPath"]
    if not isinstance(expected_path, list) or len(expected_path) != len(actual_path):
        return False
    return all(
        isinstance(selector, dict)
        and bool(selector)
        and all(key in element and element[key] == value for key, value in selector.items())
        for selector, element in zip(expected_path, actual_path)
    )


def validation_report_module():
    spec = importlib.util.spec_from_file_location(
        "proto_validation_report", Path(__file__).with_name("validation_report.py")
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    parser = argparse.ArgumentParser(description="Validate protobuf contract fixtures")
    parser.add_argument(
        "--suite",
        action="append",
        help="Validate only this suite. May be supplied more than once.",
    )
    parser.add_argument("--case", help="Run only case names containing this text")
    parser.add_argument("--buf", help="Override the Buf executable selected by mise")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    pinned_buf = tomllib.loads((root / ".config" / "mise" / "config.toml").read_text())["tools"]["buf"]
    buf = args.buf
    if not buf:
        selected = run(["mise", "which", "buf", "--tool", f"buf@{pinned_buf}"])
        if selected.returncode:
            fail(selected.stderr)
        buf = selected.stdout.strip()
    version = run([buf, "--version"])
    if version.returncode or version.stdout.strip() != pinned_buf:
        fail(f"Run with the repository's pinned Buf {pinned_buf} through mise.")

    suites = sorted(
        path for path in Path(__file__).parent.iterdir() if (path / "fixtures").is_dir()
    )
    available = {suite.name for suite in suites}
    requested = set(args.suite or available)
    unknown = requested - available
    if unknown:
        fail(
            f"Unknown fixture suites: {', '.join(sorted(unknown))}. "
            f"Available suites: {', '.join(sorted(available))}."
        )
    suites = [suite for suite in suites if suite.name in requested]
    fixtures = []
    for suite in suites:
        for fixture in load_fixtures(suite):
            fixture["suite"] = suite.name
            fixtures.append(fixture)
    if args.case:
        fixtures = [fixture for fixture in fixtures if args.case in fixture["name"]]
    if not fixtures:
        fail("No protobuf fixtures selected.")

    failures = []
    valid = 0
    invalid = 0
    with tempfile.TemporaryDirectory(prefix="proto-contracts-") as directory:
        image = Path(directory) / "contracts.json"
        build = run(
            [
                buf,
                "build",
                str(root / "proto"),
                "--as-file-descriptor-set",
                "--exclude-source-info",
                "-o",
                str(image),
            ]
        )
        if build.returncode:
            fail(build.stderr)
        messages = descriptor_messages(json.loads(image.read_text()))

        def parse_fixture(fixture):
            label = f"{fixture['suite']}/{fixture['name']}"
            unknown = unknown_fields(fixture["payload"], fixture["type"], messages)
            if unknown:
                return None, [f"{label}: unknown fixture fields: {', '.join(unknown)}"]
            command = [
                buf,
                "convert",
                str(image),
                "--type",
                fixture["type"],
                "--from=-#format=json",
                "--to=-#format=json",
            ]
            payload = json.dumps(fixture["payload"])
            parsed = run(command, payload)
            if fixture["failure_phase"] is FailurePhase.PARSE:
                if not parsed.returncode:
                    return None, [f"{label}: expected parse rejection, payload parsed"]
                return None, [
                    f"{label}: expected {violation!r}: {parsed.stderr}"
                    for violation in fixture["violations"]
                    if violation not in parsed.stderr
                ]
            if parsed.returncode:
                return None, [f"{label}: fixture cannot parse: {parsed.stderr}"]
            return (fixture, command, payload), []

        with ThreadPoolExecutor(max_workers=os.cpu_count() or 1) as pool:
            parsed = list(pool.map(parse_fixture, fixtures))
        pending = []
        for fixture, (item, problems) in zip(fixtures, parsed):
            if fixture["failure_phase"] is FailurePhase.PARSE:
                invalid += 1
            if problems:
                failures.extend(problems)
            elif item is not None:
                pending.append(item)

        reporter = validation_report_module()
        try:
            binary_image = reporter.binary_descriptor(buf, image, Path(directory) / "contracts.binpb")
            reports = reporter.validate_cases(
                binary_image,
                [{"type": fixture["type"], "payload": fixture["payload"]} for fixture, _, _ in pending],
                root=root,
            )
        except reporter.ValidationReportError as error:
            fail(str(error))

        def check(item_and_report):
            (fixture, command, payload), report = item_and_report
            label = f"{fixture['suite']}/{fixture['name']}"
            if report["kind"] in ("parse_error", "runtime_error"):
                details = {key: report[key] for key in ("stage", "code", "message") if key in report}
                return None, [f"{label}: structured validation {report['kind']}: {json.dumps(details)}"]
            if not fixture["invalid"]:
                if report["kind"] == "invalid":
                    return "valid", [f"{label}: valid payload rejected: {json.dumps(report['violations'])}"]
                return "valid", []
            if report["kind"] == "valid":
                return "invalid", [f"{label}: invalid payload accepted"]
            problems = [
                f"{label}: expected violation {expected!r}: {json.dumps(report['violations'])}"
                for expected in fixture.get("expectedViolations", [])
                if not any(violation_matches(expected, actual) for actual in report["violations"])
            ]
            # Legacy display checks stay independent of the structured semantic result.
            if fixture.get("violations"):
                displayed = run([*command, "--validate"], payload)
                problems.extend(
                    f"{label}: expected {violation!r}: {displayed.stderr}"
                    for violation in fixture["violations"]
                    if violation not in displayed.stderr
                )
            return "invalid", problems

        # Buf runs in separate processes; map keeps the report in fixture order.
        with ThreadPoolExecutor(max_workers=os.cpu_count() or 1) as pool:
            for kind, problems in pool.map(check, zip(pending, reports)):
                if kind == "valid":
                    valid += 1
                elif kind == "invalid":
                    invalid += 1
                failures.extend(problems)
    for failure in failures:
        print(failure, file=sys.stderr)
    print(
        f"Protobuf contract fixtures: {valid} valid, {invalid} invalid, "
        f"{len(failures)} failures"
    )
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
