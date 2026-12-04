"""Read structured validation records from the pinned Protovalidate worker."""

import base64
from collections.abc import Mapping
import json
import os
from pathlib import Path
import subprocess
from typing import Literal, NotRequired, TypedDict


class ValidationCase(TypedDict):
    type: str
    payload: dict


class ViolationRecord(TypedDict):
    ruleId: str
    fieldPath: list[dict]
    message: str


class ValidationResult(TypedDict):
    kind: Literal["valid", "invalid", "parse_error", "runtime_error"]
    violations: list[ViolationRecord]
    message: NotRequired[str]
    stage: NotRequired[str]
    code: NotRequired[str]


class ValidationReportError(RuntimeError):
    def __init__(self, message, *, stage=None, code=None):
        self.stage = stage
        self.code = code
        detail = f" ({stage}: {code})" if stage is not None and code is not None else ""
        super().__init__(message + detail)


def binary_descriptor(
    buf: str, image_json: Path, output_binary: Path,
    env: Mapping[str, str] | None = None,
) -> Path:
    result = subprocess.run(
        [
            str(buf), "build", str(image_json), "--as-file-descriptor-set",
            "--exclude-source-info", "-o", str(output_binary),
        ],
        env=env, capture_output=True, text=True,
    )
    if result.returncode:
        raise ValidationReportError(f"Cannot build validation descriptor: {result.stderr}")
    return Path(output_binary)


def validate_cases(
    image_binary: Path, cases: list[ValidationCase],
    env: Mapping[str, str] | None = None, *, root: Path | None = None,
) -> list[ValidationResult]:
    root = Path(root) if root is not None else Path(__file__).resolve().parents[2]
    environment = os.environ if env is None else env
    worker = environment.get(
        "PROTO_VALIDATION_REPORT", str(root / ".config/mise/lib/proto-validation.mjs")
    )
    request = {
        "descriptorSetBase64": base64.b64encode(Path(image_binary).read_bytes()).decode(),
        "cases": cases,
    }
    try:
        process = subprocess.run(
            [worker], input=json.dumps(request), capture_output=True,
            text=True, env=environment,
        )
    except OSError as error:
        raise ValidationReportError("Cannot start the structured validation worker") from error
    if process.returncode:
        stage = code = None
        try:
            error = json.loads(process.stdout)["error"]
            if error["kind"] == "runtime_error":
                stage, code = error.get("stage"), error.get("code")
        except (KeyError, TypeError, ValueError):
            pass
        raise ValidationReportError(
            f"Structured validation worker failed: {process.stderr}", stage=stage, code=code
        )
    try:
        report = json.loads(process.stdout)
        results = report["results"]
        if not isinstance(results, list) or len(results) != len(cases):
            raise ValueError("validation result count does not match the request")
        for result in results:
            if result["kind"] not in ("valid", "invalid", "parse_error", "runtime_error"):
                raise ValueError("unknown validation result kind")
            violations = result["violations"]
            if not isinstance(violations, list):
                raise ValueError("violations must be a list")
            if (result["kind"] == "invalid") != bool(violations):
                raise ValueError("only invalid results have violations")
            for violation in violations:
                if not isinstance(violation["ruleId"], str) or not violation["ruleId"]:
                    raise ValueError("a violation must identify its rule")
                if not isinstance(violation["fieldPath"], list) or not all(
                    isinstance(element, dict) for element in violation["fieldPath"]
                ):
                    raise ValueError("a violation must have a structured field path")
                if not isinstance(violation["message"], str):
                    raise ValueError("a violation message must be text")
    except (KeyError, TypeError, ValueError) as error:
        raise ValidationReportError("Malformed structured validation report") from error
    return results
