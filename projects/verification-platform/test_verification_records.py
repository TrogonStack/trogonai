"""Contract tests for the project-local evidence format."""

import json
import re
import unittest

from repository_project import digest, encode
from verification_records import parse


def ref(record):
    return digest(encode(record))


def record(kind, **fields):
    return dict(schema=1, project="example", scope="protocol", kind=kind, **fields)


def example():
    provider = record(
        "claim",
        name="append",
        revision=1,
        predicate="at most one append succeeds",
        domain="each guard",
        owner="store",
        required_evidence=["guarded"],
        assumptions=["original guard"],
        exclusions=["external effects"],
    )
    claim = dict(
        provider, name="retry", predicate="retry preserves the guard", assumptions=[]
    )
    manifest = record(
        "input",
        claim=ref(claim),
        producer_revision="a" * 40,
        sources={"journal.tla": "1" * 64},
        generated={},
        features=[],
        toolchain="2" * 64,
        checker="3" * 64,
        models={},
        configuration="4" * 64,
        limits={"states": 12},
        environment="5" * 64,
        policy="6" * 64,
        unknown_inputs=[],
    )
    prior = record(
        "attempt",
        id="a",
        request="retry-check",
        issuer="owner",
        tool="tlc",
        input=ref(manifest),
        budget_ms=12000,
        started_unix_ms=1700000000000,
        status="interrupted",
        artifacts=[],
        retry_of=None,
    )
    attempt = dict(
        prior,
        id="b",
        started_unix_ms=1700000001000,
        status="completed",
        artifacts=["7" * 64],
        retry_of=ref(prior),
    )
    result = record(
        "observation",
        item="guarded",
        attempt=ref(attempt),
        method="tlc",
        outcome="pass",
        artifact="7" * 64,
        diagnostic="state graph exhausted",
    )
    control = dict(result, item="refresh", outcome="violation", diagnostic="AtMostOnce")
    receipt = record(
        "receipt",
        manifest=ref(manifest),
        attempt=ref(attempt),
        inventory={"guarded": ref(result)},
        expected_controls={"refresh": "violation"},
        observed_controls={"refresh": ref(control)},
        verifier="reviewer",
        provenance="local check",
    )
    binding = record(
        "binding",
        consumer=ref(claim),
        provider=ref(provider),
        substitutions={"guard": "request.guard"},
        premises={"original guard": ref(result)},
        correspondence="retry loop",
        uncovered=["storage"],
    )
    return [
        provider,
        claim,
        manifest,
        prior,
        attempt,
        result,
        control,
        receipt,
        binding,
    ]


class VerificationRecordTests(unittest.TestCase):
    def check(self, rows):
        return parse(json.dumps(rows, indent=2).encode(), project="example")

    def reject(self, rows, path):
        with self.assertRaisesRegex(ValueError, re.escape(path)):
            self.check(rows)

    def test_round_trip_preserves_order_and_each_identity(self):
        rows = example()
        parsed = self.check(rows)
        self.assertEqual(parsed.identities, tuple(map(ref, rows)))
        self.assertEqual(parse(parsed.canonical, project="example"), parsed)
        self.assertEqual(self.check(rows[::-1]).identities, parsed.identities[::-1])
        self.assertEqual(
            self.check([dict(reversed(list(r.items()))) for r in rows]), parsed
        )
        self.assertNotEqual(
            ref(rows[0]), ref(dict(rows[0], predicate="weaker statement"))
        )

    def test_duplicate_keys_include_the_parent_field_even_inside_maps(self):
        data = encode(example()).replace(b'"states":12', b'"states":12,"states":12')
        with self.assertRaisesRegex(
            ValueError, re.escape("$[2].limits.states: duplicate key")
        ):
            parse(data, project="example")

    def test_every_kind_requires_project_version_and_scope(self):
        for i in (0, 2, 3, 5, 7, 8):
            for key, value in (
                ("schema", 2),
                ("schema", True),
                ("scope", None),
                ("scope", " "),
                ("project", "outside"),
                ("extra", 1),
            ):
                with self.subTest(i=i, key=key, value=value):
                    rows = example()
                    if value is None:
                        rows[i].pop(key)
                    else:
                        rows[i][key] = value
                    self.reject(rows, f"$[{i}].{key}")

    def test_unbound_and_wrong_kind_references(self):
        for i, field in (
            (2, "claim"),
            (3, "input"),
            (4, "retry_of"),
            (5, "attempt"),
            (5, "artifact"),
            (7, "manifest"),
            (7, "attempt"),
            (8, "consumer"),
            (8, "provider"),
        ):
            with self.subTest(i=i, field=field):
                rows = example()
                rows[i][field] = "0" * 64
                self.reject(rows, f"$[{i}].{field}")
        rows = example()
        rows[8]["premises"]["original guard"] = ref(rows[0])
        self.reject(rows, "$[8].premises.original guard")

    def test_receipt_cannot_mix_attempts_relabel_or_hide_observations(self):
        for field, value in (
            ("attempt", ref(example()[3])),
            ("scope", "implementation"),
            ("inventory", {"guarded": ref(example()[6])}),
            ("inventory", {}),
            ("observed_controls", {"other": ref(example()[6])}),
        ):
            with self.subTest(field=field):
                rows = example()
                rows[7][field] = value
                self.reject(rows, f"$[7].{field}")
        rows = example()
        rows[7]["observed_controls"].clear()
        self.reject(rows, "$[7].inventory")
        rows[7]["inventory"]["refresh"] = ref(rows[6])
        self.reject(rows, "$[7].inventory")
        rows = example()
        rows.pop(6)
        self.reject(rows, "$[6].observed_controls.refresh")

    def test_unresolved_premises_and_unmet_controls_remain_visible(self):
        rows = example()
        rows[8]["premises"]["original guard"] = None
        rows[7]["expected_controls"]["missing"] = "pass"
        rows[7]["expected_controls"]["refresh"] = "pass"
        self.assertEqual(json.loads(self.check(rows).canonical), rows)

    def test_conflicting_identities_inconsistent_inputs_and_cycles(self):
        rows = example()
        self.reject(rows + [dict(rows[0], predicate="weaker")], "$[9].revision")
        self.reject(rows + [dict(rows[3], status="failed")], "$[9].id")
        self.reject(rows + [rows[7]], "$[9]: duplicate record")
        self.reject(rows + [dict(rows[3], id="c")], "$[9].retry_of")
        changed = dict(rows[2], checker="9" * 64)
        new = dict(rows[3], input=ref(changed), id="c")
        self.reject(rows + [changed, new], "$[10].request")
        inverse = dict(
            rows[8], provider=ref(rows[1]), consumer=ref(rows[0]), premises={}
        )
        self.reject(rows + [inverse], "binding.provider: circular justification")

    def test_missing_assumptions_and_wrong_consumer(self):
        rows = example()
        rows[8]["premises"].clear()
        self.reject(rows, "$[8].premises")
        rows = example()
        other = dict(rows[1], name="unrelated")
        rows[8]["consumer"] = ref(other)
        self.reject(rows + [other], "$[8].premises.original guard")

    def test_changed_content_breaks_existing_references(self):
        rows = example()
        rows[2]["sources"]["journal.tla"] = "a" * 64
        self.reject(rows, "$[3].input")
        rows = example()
        rows[1]["predicate"] = "weaker"
        self.reject(rows, "$[2].claim")

    def test_manifest_paths_are_portable_and_retry_needs_an_unsuccessful_attempt(self):
        for path in ("/private/file", "a/../b", "a//b", "~/home", "C:/src"):
            rows = example()
            rows[2]["sources"] = {path: "1" * 64}
            self.reject(rows, "$[2].sources")
        rows = example()
        self.reject(
            rows + [dict(rows[3], id="c", retry_of=ref(rows[4]))], "$[9].retry_of"
        )

    def test_scalar_types_nested_paths_and_noncanonical_digests(self):
        for i, key, value in (
            (0, "revision", True),
            (0, "assumptions", ["x", "x"]),
            (2, "sources", {"source": "A" * 64}),
            (2, "limits", {"states": False}),
            (3, "budget_ms", -1),
            (3, "status", "pass"),
            (5, "diagnostic", ""),
        ):
            with self.subTest(i=i, key=key):
                rows = example()
                rows[i][key] = value
                self.reject(rows, f"$[{i}].{key}")
