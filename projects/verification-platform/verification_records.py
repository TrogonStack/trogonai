"""Parse project-local evidence records without conferring verification authority."""

import argparse
import json
from dataclasses import dataclass
from graphlib import CycleError, TopologicalSorter
from pathlib import Path

from repository_project import (
    COMMIT,
    HEX,
    digest,
    encode,
    read,
    require,
    validate_project,
)


@dataclass(frozen=True)
class Records:
    canonical: bytes
    identities: tuple[str, ...]


class _Pairs(list):
    """Keep object pairs until the decoder knows the full field path."""


def _decode(value, path):
    if isinstance(value, _Pairs):
        result = {}
        for key, child in value:
            field = f"{path}.{key}"
            require(key not in result, f"{field}: duplicate key")
            result[key] = _decode(child, field)
        return result
    if isinstance(value, list):
        return [_decode(child, f"{path}[{i}]") for i, child in enumerate(value)]
    return value


def _text(value, path):
    require(
        isinstance(value, str)
        and value
        and value.isprintable()
        and value == value.strip()
        and len(value.encode()) <= 4096,
        f"{path}: expected nonempty printable text",
    )


def _sha(value, path):
    require(
        isinstance(value, str) and HEX.fullmatch(value), f"{path}: expected SHA-256"
    )


def _positive(value, path):
    require(
        type(value) is int and 0 < value < 2**64, f"{path}: expected a positive uint64"
    )


def _nullable(check):
    def validate(value, path):
        if value is not None:
            check(value, path)

    return validate


def _list(check):
    def validate(value, path):
        require(isinstance(value, list), f"{path}: expected an array")
        seen = set()
        for i, item in enumerate(value):
            check(item, f"{path}[{i}]")
            require(item not in seen, f"{path}[{i}]: duplicate item")
            seen.add(item)

    return validate


def _map(check):
    def validate(value, path):
        require(isinstance(value, dict), f"{path}: expected an object")
        for key, item in value.items():
            _text(key, f"{path}.<key>")
            check(item, f"{path}.{key}")

    return validate


def _revision(value, path):
    require(
        isinstance(value, str) and COMMIT.fullmatch(value),
        f"{path}: expected Git revision",
    )


def _files(value, path):
    _map(_sha)(value, path)
    for name in value:
        require(
            not name.startswith("~")
            and ":" not in name
            and "\\" not in name
            and all(part not in ("", ".", "..") for part in name.split("/")),
            f"{path}.<key>: expected a repository-relative file name",
        )


def _status(value, path):
    require(
        value
        in (
            "completed",
            "failed",
            "interrupted",
            "unavailable",
            "timed-out",
            "malformed",
            "skipped",
        ),
        f"{path}: unknown execution status",
    )


_COMMON = {"schema", "project", "kind", "scope"}
_FIELDS = {
    "claim": {
        "name": _text,
        "revision": _positive,
        "predicate": _text,
        "domain": _text,
        "assumptions": _list(_text),
        "exclusions": _list(_text),
        "owner": _text,
        "required_evidence": _list(_text),
    },
    "binding": {
        "consumer": _sha,
        "provider": _sha,
        "substitutions": _map(_text),
        "premises": _map(_nullable(_sha)),
        "correspondence": _text,
        "uncovered": _list(_text),
    },
    "input": {
        "claim": _sha,
        "producer_revision": _revision,
        "sources": _files,
        "generated": _files,
        "features": _list(_text),
        "toolchain": _sha,
        "checker": _sha,
        "models": _files,
        "configuration": _sha,
        "limits": _map(_positive),
        "environment": _sha,
        "policy": _sha,
        "unknown_inputs": _list(_text),
    },
    "attempt": {
        "request": _text,
        "id": _text,
        "issuer": _text,
        "tool": _text,
        "input": _sha,
        "budget_ms": _positive,
        "started_unix_ms": _positive,
        "status": _status,
        "artifacts": _list(_sha),
        "retry_of": _nullable(_sha),
    },
    "observation": {
        "attempt": _sha,
        "item": _text,
        "method": _text,
        "outcome": _text,
        "diagnostic": _text,
        "artifact": _sha,
    },
    "receipt": {
        "manifest": _sha,
        "attempt": _sha,
        "inventory": _map(_sha),
        "expected_controls": _map(_text),
        "observed_controls": _map(_sha),
        "verifier": _text,
        "provenance": _text,
    },
}


def _validate(record, path, project):
    require(isinstance(record, dict), f"{path}: expected a record")
    require(
        type(record.get("schema")) is int and record["schema"] == 1,
        f"{path}.schema: expected version 1",
    )
    require(
        record.get("project") == project, f"{path}.project: outside authorized project"
    )
    kind = record.get("kind")
    require(isinstance(kind, str) and kind in _FIELDS, f"{path}.kind: unknown record")
    _text(record.get("scope"), f"{path}.scope")
    fields = _FIELDS[kind]
    for key, check in fields.items():
        require(key in record, f"{path}.{key}: missing field")
        check(record[key], f"{path}.{key}")
    for key in record.keys() - _COMMON - fields.keys():
        raise ValueError(f"{path}.{key}: unexpected field")
    if kind == "claim":
        require(
            record["required_evidence"], f"{path}.required_evidence: empty requirements"
        )
    if kind == "input":
        require(record["sources"], f"{path}.sources: empty source manifest")


def _resolve(records, index):
    dependencies = TopologicalSorter()
    requests = {}
    first_attempts = set()
    observed = {}
    for identity, record in index.items():
        if record["kind"] == "observation":
            observed.setdefault(record["attempt"], set()).add(identity)

    def check_references(record, path):
        def resolve(key, kind, *, ref=None):
            target = index.get(record[key] if ref is None else ref)
            require(target and target["kind"] == kind, f"{path}.{key}: unbound {kind}")
            return target

        kind = record["kind"]
        if kind == "binding":
            consumer = resolve("consumer", "claim")
            provider = resolve("provider", "claim")
            dependencies.add(record["consumer"], record["provider"])
            require(
                record["scope"] == consumer["scope"],
                f"{path}.scope: wrong consumer scope",
            )
            require(
                record["premises"].keys() == set(provider["assumptions"]),
                f"{path}.premises: cover every provider assumption",
            )
            for premise, ref in record["premises"].items():
                if ref is not None:
                    field = f"premises.{premise}"
                    evidence = resolve(field, "observation", ref=ref)
                    attempt = resolve(field, "attempt", ref=evidence["attempt"])
                    manifest = resolve(field, "input", ref=attempt["input"])
                    require(
                        manifest["claim"] == record["consumer"],
                        f"{path}.{field}: wrong consumer",
                    )
        elif kind == "input":
            resolve("claim", "claim")
        elif kind == "attempt":
            manifest = resolve("input", "input")
            require(
                record["scope"] == manifest["scope"], f"{path}.scope: wrong input scope"
            )
            request = record["request"]
            require(
                requests.setdefault(request, record["input"]) == record["input"],
                f"{path}.request: inconsistent input",
            )
            if record["retry_of"] is None:
                require(
                    request not in first_attempts,
                    f"{path}.retry_of: missing retry link",
                )
                first_attempts.add(request)
            else:
                prior = resolve("retry_of", "attempt")
                require(
                    prior["request"] == request and prior["status"] != "completed",
                    f"{path}.retry_of: expected an unsuccessful attempt for this request",
                )
        elif kind == "observation":
            attempt = resolve("attempt", "attempt")
            require(
                record["artifact"] in attempt["artifacts"],
                f"{path}.artifact: unbound artifact",
            )
        elif kind == "receipt":
            attempt = resolve("attempt", "attempt")
            require(
                attempt["status"] == "completed",
                f"{path}.attempt: incomplete execution",
            )
            require(
                attempt["input"] == record["manifest"], f"{path}.manifest: wrong input"
            )
            require(
                attempt["scope"] == record["scope"],
                f"{path}.scope: wrong attempt scope",
            )
            require(record["inventory"], f"{path}.inventory: empty inventory")
            controls = record["observed_controls"]
            require(
                controls.keys() <= record["expected_controls"].keys(),
                f"{path}.observed_controls: unexpected control",
            )
            require(
                record["expected_controls"].keys().isdisjoint(record["inventory"]),
                f"{path}.inventory: control listed as inventory",
            )
            for group in ("inventory", "observed_controls"):
                for name, ref in record[group].items():
                    field = f"{group}.{name}"
                    item = resolve(field, "observation", ref=ref)
                    require(
                        item["attempt"] == record["attempt"] and item["item"] == name,
                        f"{path}.{field}: wrong attempt or item",
                    )
            refs = set(record["inventory"].values()) | set(controls.values())
            require(
                refs == observed.get(record["attempt"]),
                f"{path}.inventory: omitted observations",
            )

    for i, record in enumerate(records):
        check_references(record, f"$[{i}]")

    try:
        dependencies.prepare()
    except CycleError as error:
        raise ValueError("binding.provider: circular justification") from error


def parse(data: bytes, *, project: str) -> Records:
    validate_project(project)
    try:
        records = _decode(
            json.loads(data.decode("utf-8"), object_pairs_hook=_Pairs), "$"
        )
    except RecursionError:
        raise ValueError("$: excessive JSON nesting") from None
    require(
        isinstance(records, list) and records, "$: expected a nonempty record array"
    )
    index = {}
    logical = set()
    for i, record in enumerate(records):
        path = f"$[{i}]"
        _validate(record, path, project)
        identity = digest(encode(record))
        require(identity not in index, f"{path}: duplicate record")
        index[identity] = record
        if record["kind"] == "claim":
            key = ("claim", record["name"], record["revision"])
            require(key not in logical, f"{path}.revision: conflicting claim revision")
            logical.add(key)
        if record["kind"] == "attempt":
            key = ("attempt", record["id"])
            require(key not in logical, f"{path}.id: conflicting attempt identity")
            logical.add(key)
    _resolve(records, index)
    return Records(encode(records), tuple(index))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument("file", type=Path)
    args = parser.parse_args()
    try:
        print(*parse(read(args.file), project=args.project).identities, sep="\n")
    except (ValueError, OSError) as error:
        parser.error(str(error))
