"""A dependency is an authoring hint. Both the consumer and the implication need evidence."""

import json
import unittest
from unittest.mock import patch

import repository_checks
import repository_impact
from repository_dependencies import Graph
from test_repository_project import RepositoryCase

NAMES = ("consumer", "other", "left", "right", "shared", "link", "context")
SPECS = [{"id": name} for name in NAMES]
CONFIG = {
    "consumer": {"required": ["left", "right"], "background": ["context"], "implication": "link"},
    "left": {"required": ["shared"], "implication": "link"},
    "right": {"required": ["shared"], "implication": "link"},
    "other": {"alternatives": ["left", "right"], "implication": "link"},
}


class GraphTests(unittest.TestCase):
    def setUp(self):
        self.graph = Graph(SPECS, CONFIG)

    def affected(self, *names, edges=None):
        graph = self.graph if edges is None else Graph(SPECS, edges)
        result = graph.propagate(self.graph, {n: ["changed"] if n in names else [] for n in NAMES})
        return {n: reasons for n, reasons in result.items() if reasons}

    def test_shared_premise_and_separate_implication_each_run_once(self):
        plan = self.graph.describe("consumer")
        self.assertEqual(plan["order"], ["shared", "link", "left", "right", "consumer"])
        self.assertEqual(plan["consumers"]["shared"], ["left", "right"])
        self.assertFalse(plan["open_implications"])
        self.assertEqual(self.affected("consumer"), {"consumer": ["changed"]})
        self.assertEqual(self.affected("context"), {"context": ["changed"]})

    def test_provider_change_reaches_both_paths_but_an_alternative_can_still_match(self):
        result = self.affected("shared")
        self.assertEqual(set(result), set(NAMES) - {"context", "link"})
        self.assertEqual(
            result["consumer"], ["required check affected: left", "required check affected: right"]
        )
        self.assertEqual(result["other"], ["alternative affected: left", "alternative affected: right"])
        self.assertEqual(set(self.affected("left")), {"left", "consumer"})
        self.assertIn("implication check affected: link", self.affected("link")["other"])

    def test_citations_and_premises_cannot_stand_in_for_the_implication(self):
        edges = dict(CONFIG, left={"required": ["shared"], "background": ["link"]})
        result = self.affected(edges=edges)
        self.assertIn("missing implication check", result["left"])
        self.assertEqual(Graph(SPECS, edges).describe()["open_implications"], ["left"])
        self.assertIn("consumer", result)
        self.assertNotIn("other", result)
        edges = dict(CONFIG, consumer={**CONFIG["consumer"], "background": ["other"]})
        self.assertEqual(self.affected(edges=edges), {})

    def test_invalid_edges_and_path_to_a_cycle(self):
        with self.assertRaisesRegex(
            ValueError, "left -> shared -> consumer -> left|consumer -> left -> shared -> consumer"
        ):
            Graph(SPECS, dict(CONFIG, shared={"required": ["consumer"]}))
        for bad in (
            None,
            [],
            {"absent": {}},
            {"left": {"requires": ["shared"]}},
            {"left": {"required": ["absent"]}},
            {"left": {"required": ["link"], "implication": "link"}},
            {"left": {"implication": "link"}},
            {"left": {"alternatives": "right"}},
            {"left": {"required": [None]}},
            {"left": {"required": ["shared", "shared"]}},
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                Graph(SPECS, bad)
        with self.assertRaisesRegex(ValueError, "existing"):
            self.graph.select("missing")


class CheckoutTests(RepositoryCase):
    def test_consumer_focus_and_full_report_have_distinct_scope_and_order(self):
        self.example()
        config = json.loads(self.config.read_bytes())
        config["checks"] = [dict(config["checks"][0], id=name) for name in NAMES]
        config["dependencies"] = CONFIG
        self.config.write_text(json.dumps(config))
        self.commit()
        repo = self.load()
        runs = []

        def observe(spec, files):
            runs.append(spec["id"])
            return (
                spec["theorems"],
                [spec["control"]],
                {
                    "toolchain": repository_checks.ev.TOOLCHAIN,
                    "refuted": spec["theorems"][0],
                },
            )

        with patch.object(repository_checks, "_lean", side_effect=observe):
            focused = repository_impact.check(repo, None, "consumer")
            self.assertEqual(runs, ["shared", "link", "left", "right", "consumer"])
            self.assertEqual(focused["order"], runs)
            self.assertFalse(repo.session.exists())
            self.assertFalse((repo.state / "checks").exists())
            runs.clear()
            full = repository_impact.check(repo, None)
            self.assertEqual(runs, repo.graph.order)
            self.assertEqual([row["id"] for row in full["checks"]], list(NAMES))
            self.assertEqual(repository_impact.impact(repo, repo.commit)["affected"], [])
            config["checks"][2]["objective"] = "A revised premise"
            self.config.write_text(json.dumps(config))
            self.commit()
            runs.clear()
            changed = repository_impact.check(self.load(), repo.commit)
            self.assertEqual(runs, ["left", "consumer"])
            self.assertEqual(changed["affected"], runs)
            self.assertIn("other", changed["unchanged"])
